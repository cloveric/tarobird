import { createHash, randomUUID } from "node:crypto";
import { constants, createReadStream } from "node:fs";
import { chmod, copyFile, link, lstat, mkdir, open, readdir, rename, rm, stat } from "node:fs/promises";
import path from "node:path";
import { CHUNK_BYTES, MAX_FILE_BYTES, MESSAGE_ATTACHMENT_LIMIT, fileSizeSchema, uploadSchema, type Upload, type ClientFrame } from "../client-protocol/index.js";
import { HubError, HubStore, newId, type AttachmentRow } from "./store.js";
import { withFileMutex } from "../state/file-mutex.js";

/** Attachment ID of a blob, upload chunk or temporary file in the store. */
export function attachmentFileId(file: string): string | undefined { return /^(att_[A-Za-z0-9_-]+)\.(?:blob|[0-9]+\.chunk(?:\.[A-Za-z0-9_-]+)?)(?:\.tmp)?$/.exec(file)?.[1]; }

async function storedChunkSize(file: string): Promise<number | undefined> {
  const info = await lstat(file).catch((error: NodeJS.ErrnoException) => {
    if (error.code === "ENOENT") return undefined;
    throw error;
  });
  return info?.isFile() ? info.size : undefined;
}

// Only skip a second digest when both names identify the same regular file.
// An independent file of the same size still needs its own digest.
async function sameRegularFile(a: string, b: string): Promise<boolean> {
  const left = await lstat(a, { bigint: true });
  const right = await lstat(b, { bigint: true }).catch((error: NodeJS.ErrnoException) => {
    if (error.code === "ENOENT") return undefined;
    throw error;
  });
  return !!right?.isFile() && left.isFile() && left.ino !== 0n && left.ino === right.ino && left.dev === right.dev;
}

async function* verifiedSizeStream(file: string, size: number, highWaterMark?: number) {
  if (!Number.isSafeInteger(size) || size <= 0 || await storedChunkSize(file) !== size) return;
  // Cap reads even if the file grows between lstat and open.
  for await (const bytes of createReadStream(file, { end: size - 1, highWaterMark })) yield bytes as Buffer;
}

async function storedChunkMatches(file: string, size: number, sha256: string): Promise<boolean> {
  const hash = createHash("sha256");
  let read = 0;
  try {
    for await (const bytes of verifiedSizeStream(file, size)) {
      read += bytes.length;
      hash.update(bytes);
    }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return false;
    throw error;
  }
  return read === size && hash.digest("hex") === sha256;
}

type RecordedAttachment = AttachmentRow & { recording: number | null };

export class HubAttachments {
  private tails = new Map<string, Promise<unknown>>();
  // A direct retry can begin at any index. Cache only PUT checks, never status
  // or completion, and invalidate on replacement or modification of the blob.
  private readonly verifiedPuts = new Map<string, string>();
  readonly directory: string;
  readonly maxFileBytes: number;
  constructor(readonly store: HubStore, stateDir: string, maxFileBytes = MAX_FILE_BYTES) {
    this.directory = path.join(stateDir, "attachments"); this.maxFileBytes = fileSizeSchema.parse(maxFileBytes);
  }
  private checkSize(size: number): void { if (size > this.maxFileBytes) throw new HubError("file_too_large", 413); }
  async initialize(): Promise<void> { await mkdir(this.directory, { recursive: true, mode: 0o700 }); await chmod(this.directory, 0o700); }
  private serial<T>(id: string, action: () => Promise<T>): Promise<T> {
    const result = (this.tails.get(id) ?? Promise.resolve()).catch(() => undefined).then(action);
    this.tails.set(id, result);
    void result.finally(() => { if (this.tails.get(id) === result) this.tails.delete(id); }).catch(() => undefined);
    return result;
  }
  async create(
    userId: string,
    raw: unknown,
    validateInTransaction?: () => Promise<void>,
    forward?: { conversationId: string; clientMsgId: string },
  ): Promise<{ id: string; chunkBytes: number }> {
    const input = uploadSchema.parse(raw);
    if (forward && forward.conversationId !== input.conversationId) throw new HubError("invalid_request");
    const upload = await this.store.db.transaction(async () => {
      await validateInTransaction?.();
      await this.store.requireMember(userId, input.conversationId);
      this.checkSize(input.size);
      const scope = forward?.clientMsgId ?? null;
      if (forward) await this.store.requireCrossHostForwardActive(userId, input.conversationId, forward.clientMsgId);

      // Ordinary uploads keep their existing resume behavior. A forward can
      // only resume uploads belonging to its own request.
      const expectedRecording = input.recording === undefined ? null : input.recording ? 1 : 0;
      const old = await this.store.db.get<{ id: string; complete: number }>(`SELECT a.id,a.complete FROM attachments a
        LEFT JOIN attachment_recording ar ON ar.attachment_id=a.id
        LEFT JOIN cross_host_forward_uploads fu ON fu.attachment_id=a.id
        WHERE a.owner_id=? AND a.conversation_id=? AND a.sha256=? AND a.size=? AND a.name=? AND a.mime=? COLLATE NOCASE AND ar.recording IS ?
          AND fu.client_msg_id IS ? AND NOT EXISTS(SELECT 1 FROM failed_attachment_repairs f WHERE f.attachment_id=a.id)
          AND NOT EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=a.id)`,
        [userId, input.conversationId, input.sha256, input.size, input.name, input.mime, expectedRecording, scope]);
      if (old) return old;
      if (forward) {
        const count = await this.store.db.get<{ total: number }>(`SELECT COUNT(*) AS total FROM cross_host_forward_uploads fu
          JOIN attachments a ON a.id=fu.attachment_id WHERE fu.client_msg_id=? AND a.owner_id=? AND a.conversation_id=? AND NOT EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=a.id)`,
          [scope, userId, input.conversationId]);
        if (count && count.total >= MESSAGE_ATTACHMENT_LIMIT) throw new HubError("too_many_attachments", 400);
      }
      const id = newId("att");
      await this.store.db.run("INSERT INTO attachments VALUES(?,?,?,?,?,?,?,?,0,?)", [id, input.conversationId, userId, input.sha256, input.size, input.mime, input.name, `${id}.blob`, Date.now()]);
      if (expectedRecording !== null) await this.store.db.run("INSERT INTO attachment_recording(attachment_id, recording) VALUES(?, ?)", [id, expectedRecording]);
      if (forward) await this.store.db.run("INSERT INTO cross_host_forward_uploads VALUES(?,?)", [id, scope]);
      return { id, complete: 0 };
    });
    // Init returns an ID, never a completion claim. Invalidate missing bytes
    // now; verify full content at status, complete or the first direct PUT.
    if (attachmentFileId(`${upload.id}.blob`) !== upload.id) throw new HubError("upload_not_found", 404);
    if (upload.complete && await storedChunkSize(path.join(this.directory, `${upload.id}.blob`)) !== input.size) {
      await this.serial(upload.id, () => this.checkedUpload(userId, upload.id));
    }
    return { id: upload.id, chunkBytes: CHUNK_BYTES };
  }
  private async owned(userId: string, id: string): Promise<AttachmentRow> {
    return this.store.db.serial(async () => {
      const row = await this.store.db.get<AttachmentRow>("SELECT * FROM attachments a WHERE id=? AND NOT EXISTS(SELECT 1 FROM failed_attachment_repairs f WHERE f.attachment_id=a.id) AND NOT EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=a.id)", [id]);
      if (!row || row.owner_id !== userId) throw new HubError("upload_not_found", 404);
      await this.store.requireMember(userId, row.conversation_id);
      return row;
    });
  }
  // Run under the per-ID queue, never wait for that queue inside a DB
  // transaction. A missing blob invalidates receipts for already removed parts.
  private async checkedUpload(userId: string, id: string): Promise<AttachmentRow> {
    const row = await this.owned(userId, id);
    if (!row.complete) return row;
    if (attachmentFileId(`${id}.blob`) !== id) throw new HubError("upload_not_found", 404);
    const file = path.join(this.directory, `${id}.blob`);
    if (await storedChunkMatches(file, row.size, row.sha256)) return this.owned(userId, id);
    this.checkSize(row.size);
    await this.store.db.transaction(async () => {
      await this.store.requireMember(userId, row.conversation_id);
      const changed = await this.store.db.run(`UPDATE attachments SET complete=0 WHERE id=? AND owner_id=? AND complete=1
        AND NOT EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=attachments.id)`, [id, userId]);
      if (!changed.changes) throw new HubError("upload_not_found", 404);
      await this.store.db.run("DELETE FROM upload_chunks WHERE attachment_id=?", [id]);
    });
    await rm(file, { force: true });
    return { ...row, complete: 0 };
  }
  private async checkDirectPut(userId: string, id: string): Promise<AttachmentRow> {
    const row = await this.owned(userId, id);
    if (!row.complete) return row;
    if (attachmentFileId(`${id}.blob`) !== id) throw new HubError("upload_not_found", 404);
    const file = path.join(this.directory, `${id}.blob`);
    const info = await lstat(file, { bigint: true }).catch((error: NodeJS.ErrnoException) => {
      if (error.code !== "ENOENT") throw error;
    });
    const key = info?.isFile() && info.ino !== 0n
      ? [row.sha256, info.dev, info.ino, info.size, info.mtimeNs, info.ctimeNs].join(":") : undefined;
    if (key && this.verifiedPuts.get(id) === key) return row;
    this.verifiedPuts.delete(id);
    const checked = await this.checkedUpload(userId, id);
    if (checked.complete && key) {
      if (this.verifiedPuts.size >= 128) this.verifiedPuts.delete(this.verifiedPuts.keys().next().value!);
      this.verifiedPuts.set(id, key);
    }
    return checked;
  }
  async status(userId: string, id: string): Promise<{ complete: boolean; chunks: number[]; size: number; sha256: string }> {
    return this.serial(id, async () => {
      const row = await this.checkedUpload(userId, id);
      const recorded = await this.store.db.serial(() => this.store.db.all<{ chunk_index: number; size: number; sha256: string }>(
        "SELECT chunk_index,size,sha256 FROM upload_chunks WHERE attachment_id=? ORDER BY chunk_index", [id]));
      const chunks: number[] = [];
      for (const chunk of recorded) {
        if (row.complete || await storedChunkMatches(path.join(this.directory, `${id}.${chunk.chunk_index}.chunk`), chunk.size, chunk.sha256)) chunks.push(chunk.chunk_index);
      }
      return { complete: !!row.complete, chunks, size: row.size, sha256: row.sha256 };
    });
  }
  async putChunk(userId: string, id: string, index: number, data: Buffer, validate?: () => Promise<void>): Promise<void> {
    await validate?.();
    const initial = await this.owned(userId, id);
    if (!initial.complete) this.checkSize(initial.size);
    if (!Number.isSafeInteger(index) || index < 0 || index >= Math.ceil(initial.size / CHUNK_BYTES)) throw new HubError("invalid_chunk");
    const expected = Math.min(CHUNK_BYTES, initial.size - index * CHUNK_BYTES);
    if (data.length !== expected) throw new HubError("chunk_size_mismatch");
    // Hash and stage each chunk into a unique temp file outside the per-attachment
    // serial barrier so concurrent chunk uploads can write & fsync in parallel.
    const hash = createHash("sha256").update(data).digest("hex");
    const file = path.join(this.directory, `${id}.${index}.chunk`);
    const temporary = `${file}.${randomUUID()}.tmp`;
    let staged = false;
    try {
      if (!initial.complete) {
        const handle = await open(temporary, "w", 0o600);
        try { await handle.writeFile(data); await handle.sync(); staged = true; } finally { await handle.close(); }
      }
      await this.serial(id, async () => {
        await validate?.();
        // Peer uploads may skip status and race several chunks into this queue.
        const row = initial.complete ? await this.checkDirectPut(userId, id) : await this.owned(userId, id);
        if (!row.complete) this.checkSize(row.size);
        const previous = await this.store.db.serial(() => this.store.db.get<{ sha256: string }>("SELECT sha256 FROM upload_chunks WHERE attachment_id=? AND chunk_index=?", [id, index]));
        if (previous) {
          if (previous.sha256 !== hash) throw new HubError("chunk_conflict", 409);
          if (row.complete || await storedChunkMatches(file, expected, hash)) return;
        }
        if (row.complete) throw new HubError("upload_complete", 409);
        if (!staged) {
          const handle = await open(temporary, "w", 0o600);
          try { await handle.writeFile(data); await handle.sync(); staged = true; } finally { await handle.close(); }
        }
        await this.store.db.transaction(async () => {
          if (!await this.store.db.get("SELECT 1 FROM attachments a WHERE id=? AND complete=0 AND NOT EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=a.id)", [id])) throw new HubError("upload_not_found", 404);
          await rename(temporary, file);
          if (!previous) await this.store.db.run("INSERT INTO upload_chunks VALUES(?,?,?,?)", [id, index, hash, data.length]);
        });
      });
    } finally { await rm(temporary, { force: true }); }
  }
  async complete(userId: string, id: string, validate?: () => Promise<void>): Promise<AttachmentRow> {
    return this.serial(id, async () => {
      await validate?.();
      const row = await this.checkedUpload(userId, id);
      if (row.complete) return row;
      this.checkSize(row.size);
      const chunks = await this.store.db.serial(() => this.store.db.all<{ chunk_index: number; size: number; sha256: string }>("SELECT chunk_index,size,sha256 FROM upload_chunks WHERE attachment_id=? ORDER BY chunk_index", [id]));
      if (chunks.length !== Math.ceil(row.size / CHUNK_BYTES) || chunks.reduce((sum, c) => sum + c.size, 0) !== row.size) throw new HubError("upload_incomplete", 409);
      const target = path.join(this.directory, `${id}.blob`);
      const temporary = `${target}.tmp`;
      try {
        await rm(temporary, { force: true });
        const handle = await open(temporary, "wx", 0o600);
        const hash = createHash("sha256");
        try {
          for (const chunk of chunks) {
            if (chunk.size <= 0 || chunk.size > CHUNK_BYTES) throw new HubError("upload_incomplete", 409);
            // Reduce merge writes without relaxing the recorded file-length limit.
            for await (const data of verifiedSizeStream(path.join(this.directory, `${id}.${chunk.chunk_index}.chunk`), chunk.size, 256 * 1024)) {
              const buffer = data as Buffer; hash.update(buffer); await handle.writeFile(buffer);
            }
          }
          await handle.sync();
        } catch (error) {
          if ((error as NodeJS.ErrnoException).code === "ENOENT") throw new HubError("upload_incomplete", 409);
          throw error;
        } finally { await handle.close(); }
        if (hash.digest("hex") !== row.sha256) {
          let damaged = false;
          // Healthy uploads only hash each byte once. Diagnose individual
          // parts on failure so the next resume can request just those parts.
          for (const chunk of chunks) {
            const file = path.join(this.directory, `${id}.${chunk.chunk_index}.chunk`);
            if (await storedChunkMatches(file, chunk.size, chunk.sha256)) continue;
            await rm(file, { force: true });
            damaged = true;
          }
          if (damaged) throw new HubError("upload_incomplete", 409);
          // The parts agree with their receipts, but came from the wrong file.
          // Fence the failed upload before removing bytes so a staged PUT
          // cannot repopulate it. Never retire a published message reference.
          await this.store.db.transaction(async () => {
            await this.store.db.run(`INSERT OR IGNORE INTO retired_attachments SELECT id FROM attachments
              WHERE id=? AND complete=0 AND NOT EXISTS(SELECT 1 FROM message_attachments WHERE attachment_id=?)`, [id, id]);
            await this.store.db.run(`INSERT OR IGNORE INTO failed_attachment_repairs SELECT id FROM attachments
              WHERE id=? AND complete=0 AND EXISTS(SELECT 1 FROM message_attachments WHERE attachment_id=?)`, [id, id]);
            await this.store.db.run("DELETE FROM upload_chunks WHERE attachment_id=?", [id]);
          });
          for (const chunk of chunks) await rm(path.join(this.directory, `${id}.${chunk.chunk_index}.chunk`), { force: true });
          throw new HubError("sha256_mismatch", 422);
        }
        await this.store.db.transaction(async () => {
          if (!await this.store.db.get("SELECT 1 FROM attachments a WHERE id=? AND complete=0 AND NOT EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=a.id)", [id])) throw new HubError("upload_not_found", 404);
          await rename(temporary, target);
          await this.store.db.run("UPDATE attachments SET complete=1 WHERE id=?", [id]);
          await this.finishFailedRepairs(id, target);
        });
      } finally { await rm(temporary, { force: true }); }
      // Keep tiny chunk receipts for retry idempotency, remove redundant bytes.
      for (const chunk of chunks) await rm(path.join(this.directory, `${id}.${chunk.chunk_index}.chunk`), { force: true });
      return { ...row, complete: 1 };
    });
  }
  // Only a fresh, verified upload in the exact same scope can restore a
  // published ID after a failed repair. Recheck retirement at publication.
  private async finishFailedRepairs(id: string, file: string) {
    const db = this.store.db;
    const repairs = await db.all<{ id: string }>(`SELECT a.id FROM failed_attachment_repairs f
      JOIN attachments a ON a.id=f.attachment_id JOIN attachments b ON b.id=?
      LEFT JOIN attachment_recording x ON x.attachment_id=a.id LEFT JOIN attachment_recording y ON y.attachment_id=b.id
      LEFT JOIN cross_host_forward_uploads u ON u.attachment_id=a.id LEFT JOIN cross_host_forward_uploads v ON v.attachment_id=b.id
      WHERE a.complete=0 AND a.owner_id=b.owner_id AND a.conversation_id=b.conversation_id
        AND a.sha256=b.sha256 AND a.size=b.size AND a.name=b.name AND a.mime=b.mime COLLATE NOCASE
        AND x.recording IS y.recording AND u.client_msg_id IS v.client_msg_id
        AND NOT EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=a.id)`, [id]);
    for (const repair of repairs) {
      if (attachmentFileId(`${repair.id}.blob`) !== repair.id) throw new HubError("attachment_not_found", 404);
      const dest = path.join(this.directory, `${repair.id}.blob`);
      await rm(dest, { force: true });
      await link(file, dest).catch(async (error: NodeJS.ErrnoException) => {
        if (!["EXDEV", "EPERM", "ENOTSUP"].includes(error.code ?? "")) throw error;
        await copyFile(file, dest, constants.COPYFILE_EXCL | constants.COPYFILE_FICLONE);
      });
      await db.run("UPDATE attachments SET complete=1 WHERE id=?", [repair.id]);
      await db.run("DELETE FROM failed_attachment_repairs WHERE attachment_id=?", [repair.id]);
    }
  }
  async download(actor: { userId: string } | { botId: string }, id: string): Promise<{ row: AttachmentRow; path: string }> {
    const row = await this.store.db.serial(async () => {
      // Owner deletion (附件管理) retires the attachment but keeps its message
      // references; a recall or GC retirement has none and stays not-found.
      const found = await this.store.db.get<AttachmentRow & { retired: number; referenced: number }>(`SELECT a.*,
        EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=a.id) AS retired,
        EXISTS(SELECT 1 FROM message_attachments m WHERE m.attachment_id=a.id) AS referenced
        FROM attachments a WHERE id=? AND (complete=1 OR EXISTS(SELECT 1 FROM message_attachments m WHERE m.attachment_id=a.id))`, [id]);
      if (!found || found.retired && !found.referenced) throw new HubError("attachment_not_found", 404);
      if ("userId" in actor) await this.store.requireMember(actor.userId, found.conversation_id);
      else await this.store.requireBot(actor.botId, found.conversation_id);
      // Only after authorization does a member learn the owner deleted it.
      if (found.retired) throw new HubError("attachment_deleted", 410);
      if (!found.complete) throw new HubError("attachment_unavailable", 410);
      const { retired: _retired, referenced: _referenced, ...row } = found;
      return row;
    });
    // Never accept a path from HTTP, from a bot, or even from stored metadata.
    const file = path.join(this.directory, `${row.id}.blob`);
    await this.requireBlob(file, row.size);
    return { row, path: file };
  }
  /** Remove the blob and upload chunks of retired attachments now, under the
   * same maintenance lock as GC and export. The rows stay as tombstones so
   * messages can say 附件已删除; daily GC sweeps anything a failure left. */
  async purge(ids: readonly string[]): Promise<void> {
    if (!ids.length) return;
    const wanted = new Set(ids);
    await withFileMutex(path.join(path.dirname(this.directory), "maintenance"), async () => {
      const retired = new Set((await this.store.db.serial(() => this.store.db.all<{ attachment_id: string }>(
        `SELECT attachment_id FROM retired_attachments WHERE attachment_id IN (${ids.map(() => "?").join(",")})`, [...ids]))).map(row => row.attachment_id));
      const files = await readdir(this.directory).catch((error: NodeJS.ErrnoException) => { if (error.code === "ENOENT") return [] as string[]; throw error; });
      for (const file of files) { const id = attachmentFileId(file); if (id && wanted.has(id) && retired.has(id)) await rm(path.join(this.directory, file), { force: true }); }
      await this.store.db.transaction(async () => { for (const id of retired) await this.store.db.run("DELETE FROM upload_chunks WHERE attachment_id=?", [id]); });
    });
  }
  async forward(userId: string, input: Extract<ClientFrame, { type: "message.forward" }>, validate?: () => Promise<unknown>) {
    const created: string[] = [];
    try {
      return await this.store.forwardMessage(userId, input, async (row, id) => {
        const from = path.join(this.directory, `${row.id}.blob`), to = path.join(this.directory, `${id}.blob`);
        await this.requireBlob(from, row.size);
        // Complete blobs are immutable. A new link has an independent lifetime,
        // so source cleanup cannot break forwarded attachments or their backups.
        try { await link(from, to); }
        catch (error) {
          if (["ENOENT", "ENOTDIR", "EACCES"].includes((error as NodeJS.ErrnoException).code ?? "")) throw new HubError("attachment_unavailable", 410);
          if (!["EXDEV", "EPERM", "ENOTSUP"].includes((error as NodeJS.ErrnoException).code ?? "")) throw error;
          try { await copyFile(from, to, constants.COPYFILE_EXCL | constants.COPYFILE_FICLONE); }
          catch (copyError) {
            if (["ENOENT", "ENOTDIR", "EACCES", "EPERM"].includes((copyError as NodeJS.ErrnoException).code ?? "")) throw new HubError("attachment_unavailable", 410);
            throw copyError;
          }
        }
        created.push(to);
      }, validate);
    } catch (error) { await Promise.all(created.map((file) => rm(file, { force: true }))); throw error; }
  }
  async forwardCrossHost(userId: string, conversationId: string, rawInput: unknown, validate?: () => Promise<unknown>) {
    return this.store.forwardCrossHostMessage(
      userId,
      conversationId,
      rawInput,
      async (row) => { await this.requireBlob(path.join(this.directory, `${row.id}.blob`), row.size); },
      validate,
    );
  }
  async cancelCrossHostUploads(
    userId: string, conversationId: string, clientMsgId: string, validateInTransaction?: () => Promise<void>,
  ): Promise<{ discarded: number }> {
    const ids = await this.store.db.transaction(async () => {
      await validateInTransaction?.();
      await this.store.requireMember(userId, conversationId);
      // Fence late upload-init requests even when the client never received an attachment ID.
      await this.store.db.run("INSERT OR IGNORE INTO cancelled_cross_host_forwards VALUES(?,?,?,?)",
        [userId, conversationId, clientMsgId, Date.now()]);
      const rows = await this.store.db.all<{ id: string }>(`SELECT a.id FROM cross_host_forward_uploads fu
        JOIN attachments a ON a.id=fu.attachment_id WHERE fu.client_msg_id=? AND a.owner_id=? AND a.conversation_id=?
        AND NOT EXISTS(SELECT 1 FROM message_attachments m WHERE m.attachment_id=a.id)`, [clientMsgId, userId, conversationId]);
      // The reference check must share a transaction with retirement so a
      // concurrent forward either commits first or sees the cancellation.
      for (const { id } of rows) await this.store.db.run("INSERT OR IGNORE INTO retired_attachments VALUES(?)", [id]);
      return rows.map(({ id }) => id);
    });
    if (!ids.length) return { discarded: 0 };
    await this.purge(ids);
    await this.store.db.transaction(async () => {
      for (const id of ids) await this.store.db.run(
        "DELETE FROM attachments WHERE id=? AND EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=attachments.id) AND NOT EXISTS(SELECT 1 FROM message_attachments m WHERE m.attachment_id=attachments.id)", [id],
      );
    });
    return { discarded: ids.length };
  }
  private async requireBlob(file: string, size: number): Promise<void> {
    try { const info = await stat(file); if (!info.isFile() || info.size !== size) throw new HubError("attachment_unavailable", 410); }
    catch (error) {
      if (["ENOENT", "ENOTDIR", "EACCES", "EPERM"].includes((error as NodeJS.ErrnoException).code ?? "")) throw new HubError("attachment_unavailable", 410);
      throw error;
    }
  }
  private copyCandidate(row: RecordedAttachment, target: string, owner: string, id?: string) {
    return this.store.db.get<{ id: string; complete: number }>(`SELECT a.id, a.complete,
        EXISTS(SELECT 1 FROM message_attachments m WHERE m.attachment_id=a.id) AS published
      FROM attachments a
      LEFT JOIN attachment_recording ar ON ar.attachment_id=a.id
      WHERE a.owner_id=? AND a.conversation_id=? AND a.sha256=? AND a.size=? AND a.name=?
        AND a.mime=? COLLATE NOCASE AND ar.recording IS ?
        AND (a.complete=1 OR published) AND (? IS NULL OR a.id=?)
        AND NOT EXISTS(SELECT 1 FROM cross_host_forward_uploads fu WHERE fu.attachment_id=a.id)
        AND NOT EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=a.id)
      ORDER BY published DESC, a.complete DESC, a.rowid LIMIT 1`,
      [owner, target, row.sha256, row.size, row.name, row.mime, row.recording, id ?? null, id ?? null]);
  }
  /** Hardlink (or copy) a complete attachment into another conversation with an independent row and blob lifetime. */
  async copyToConversation(sourceAttachmentId: string, targetConversationId: string, ownerId: string): Promise<string> {
    const loadSource = async () => {
      const row = await this.store.db.get<RecordedAttachment>(`SELECT a.*, ar.recording FROM attachments a
        LEFT JOIN attachment_recording ar ON ar.attachment_id=a.id
        WHERE a.id=? AND a.complete=1 AND NOT EXISTS(SELECT 1 FROM retired_attachments r WHERE r.attachment_id=a.id)`, [sourceAttachmentId]);
      if (!row) throw new HubError("attachment_not_found", 404);
      await this.store.requireMember(ownerId, row.conversation_id);
      await this.store.requireMember(ownerId, targetConversationId);
      return row;
    };
    const row = await this.store.db.serial(loadSource);
    const from = path.join(this.directory, `${row.id}.blob`);
    if (attachmentFileId(`${row.id}.blob`) !== row.id) throw new HubError("attachment_not_found", 404);
    if (row.conversation_id === targetConversationId && row.owner_id === ownerId) {
      if (!await storedChunkMatches(from, row.size, row.sha256)) throw new HubError("attachment_unavailable", 410);
      await this.store.db.serial(loadSource);
      return row.id;
    }
    if (await storedChunkSize(from) !== row.size) throw new HubError("attachment_unavailable", 410);
    const id = newId("att");
    const to = path.join(this.directory, `${id}.blob`);
    let linked = false, published = false;
    try {
      try { await link(from, to); }
      catch (error) {
        if (["ENOENT", "ENOTDIR", "EACCES"].includes((error as NodeJS.ErrnoException).code ?? "")) throw new HubError("attachment_unavailable", 410);
        if (!["EXDEV", "EPERM", "ENOTSUP"].includes((error as NodeJS.ErrnoException).code ?? "")) throw error;
        try { await copyFile(from, to, constants.COPYFILE_EXCL | constants.COPYFILE_FICLONE); }
        catch (copyError) {
          if (["ENOENT", "ENOTDIR", "EACCES", "EPERM"].includes((copyError as NodeJS.ErrnoException).code ?? "")) throw new HubError("attachment_unavailable", 410);
          throw copyError;
        }
      }
      linked = true;
      if (!await storedChunkMatches(to, row.size, row.sha256)) throw new HubError("attachment_unavailable", 410);
      const inserted = await this.store.db.transaction(async () => {
        await loadSource();
        const dup = await this.copyCandidate(row, targetConversationId, ownerId);
        if (dup) return dup.id;
        await this.store.db.run(
          "INSERT INTO attachments VALUES(?,?,?,?,?,?,?,?,1,?)",
          [id, targetConversationId, ownerId, row.sha256, row.size, row.mime, row.name, `${id}.blob`, Date.now()],
        );
        if (row.recording !== null) await this.store.db.run("INSERT INTO attachment_recording VALUES(?,?)", [id, row.recording]);
        return id;
      });
      published = inserted === id;
      if (published) return id;
      // The staged file stays private until a short publication transaction.
      // Serialize with status, PUT and complete for this exact destination.
      return await this.serial(inserted, async () => {
        if (attachmentFileId(`${inserted}.blob`) !== inserted) throw new HubError("attachment_not_found", 404);
        const dest = path.join(this.directory, `${inserted}.blob`);
        const healthy = await sameRegularFile(to, dest) || await storedChunkMatches(dest, row.size, row.sha256);
        const stale = await this.store.db.transaction(async () => {
          await loadSource();
          const current = await this.copyCandidate(row, targetConversationId, ownerId, inserted);
          if (!current) throw new HubError("attachment_not_found", 404);
          // Never truncate in place: other messages can hold hardlinks.
          if (!healthy) await rename(to, dest);
          if (current.complete) return [];
          const parts = await this.store.db.all<{ chunk_index: number }>("SELECT chunk_index FROM upload_chunks WHERE attachment_id=?", [inserted]);
          await this.store.db.run("DELETE FROM upload_chunks WHERE attachment_id=?", [inserted]);
          await this.store.db.run("DELETE FROM failed_attachment_repairs WHERE attachment_id=?", [inserted]);
          await this.store.db.run("UPDATE attachments SET complete=1 WHERE id=?", [inserted]);
          return parts;
        });
        for (const part of stale) await rm(path.join(this.directory, `${inserted}.${part.chunk_index}.chunk`), { force: true });
        return inserted;
      });
    } finally {
      if (linked && !published) await rm(to, { force: true });
    }
  }
  async importForBot(botId: string, input: Upload, data: Buffer): Promise<string> {
    await this.store.db.serial(() => this.store.requireBot(botId, input.conversationId));
    if (input.size !== data.length || createHash("sha256").update(data).digest("hex") !== input.sha256) throw new HubError("sha256_mismatch", 422);
    // Bots use this only AFTER the existing delivery preflight in the instance.
    const conv = await this.store.conversationForBot(botId, input.conversationId);
    const { id } = await this.create(conv.ownerId, input);
    // Forwarded attachments have complete bytes but no upload chunk receipts.
    if (!(await this.status(conv.ownerId, id)).complete) {
      for (let offset = 0; offset < data.length; offset += CHUNK_BYTES) await this.putChunk(conv.ownerId, id, offset / CHUNK_BYTES, data.subarray(offset, offset + CHUNK_BYTES));
      await this.complete(conv.ownerId, id);
    }
    return id;
  }
}
