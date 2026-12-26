import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { copyFile, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { CHUNK_BYTES } from "../src/client-protocol/index.js";
import { retireAttachments } from "../src/hub/attachment-admin.js";
import { HubAttachments } from "../src/hub/attachments.js";
import { HubAuth } from "../src/hub/auth.js";
import { HubStore } from "../src/hub/store.js";
import { backupHubState } from "../src/hub/state-backup.js";
import { loadSteerMedia } from "../src/hub/steering-media.js";

vi.mock(import("node:fs"), async original => {
  const fs = await original();
  return { ...fs, createReadStream: vi.fn(fs.createReadStream) };
});

let store: HubStore, files: HubAttachments, root: string, source: string, target: string;
const owner = "owner", binary = "application/octet-stream";
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAwUBAScY42YAAAAASUVORK5CYII=", "base64");
const hash = (data: Buffer) => createHash("sha256").update(data).digest("hex");
const blob = (id: string) => path.join(files.directory, id + ".blob");
const input = (data = png, mime = binary, name = "demo.png", recording?: boolean, conversationId = source) =>
  ({ conversationId, name, mime, recording, size: data.length, sha256: hash(data) });
const send = async (id: string, conversationId = source) =>
  (await store.sendMessage(owner, { conversationId, clientMsgId: "use_" + id, text: "", attachments: [id] })).message;

beforeEach(async () => {
  root = await mkdtemp(path.join(os.tmpdir(), "upload-recovery-"));
  const dir = path.join(root, "hub");
  store = await HubStore.open(dir);
  await HubAuth.open(store, dir);
  files = new HubAttachments(store, dir);
  await files.initialize();
  await store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('alpha','Alpha','fixture')");
  source = (await store.createConversation(owner, ["alpha"], "Source", "source")).id;
  target = (await store.createConversation(owner, ["alpha"], "Target", "target")).id;
});
afterEach(async () => {
  await store.db.close();
  await rm(root, { recursive: true, force: true });
});

async function upload(meta = input(), bytes = png) {
  const { id } = await files.create(owner, meta);
  if (!(await files.status(owner, id)).complete) {
    await files.putChunk(owner, id, 0, bytes);
    await files.complete(owner, id);
  }
  return id;
}

it.each(["missing", "truncated", "corrupted"])("repairs a %s blob under concurrent retry and backs up its original message", async damage => {
  const id = await upload(), message = await send(id);
  const saved = () => store.db.get("SELECT * FROM messages WHERE id=?", [message.id]);
  const original = await saved();
  if (damage === "missing") await rm(blob(id));
  else await writeFile(blob(id), damage === "truncated" ? png.subarray(1) : Buffer.alloc(png.length));
  expect(await files.status(owner, id)).toMatchObject({ complete: false, chunks: [] });
  await expect(files.complete(owner, id)).rejects.toMatchObject({ code: "upload_incomplete" });
  const [a, b] = await Promise.all([upload(), upload()]);
  expect(a).toBe(b);
  expect(await readFile((await files.download({ userId: owner }, id)).path)).toEqual(png);
  expect(await saved()).toEqual(original);
  expect(await readdir(files.directory)).toEqual([id + ".blob"]);
  await store.db.close();
  try {
    const backup = await backupHubState(path.join(root, "hub"), path.join(root, "backup"));
    expect(backup.entries).toContainEqual(expect.objectContaining({ path: "attachments/" + id + ".blob", sha256: hash(png) }));
  } finally { store = await HubStore.open(path.join(root, "hub")); }
});

it.each(["reverse", "parallel"])("keeps all direct retry chunks after equal-size corruption (%s)", async order => {
  const data = Buffer.alloc(CHUNK_BYTES + 7, 65), meta = input(data);
  const { id } = await files.create(owner, meta);
  const put = (index: number) => files.putChunk(owner, id, index, data.subarray(index * CHUNK_BYTES, (index + 1) * CHUNK_BYTES));
  await put(0); await put(1); await files.complete(owner, id);
  const reads = vi.mocked(createReadStream);
  reads.mockClear();
  await put(1); await put(0);
  expect(reads.mock.calls.filter(([file]) => file === blob(id))).toHaveLength(1);
  const damaged = Buffer.from(data);
  damaged[0] = 0;
  await writeFile(blob(id), damaged);
  expect((await files.create(owner, meta)).id).toBe(id);
  if (order === "parallel") await Promise.all([put(1), put(0)]);
  else { await put(1); await put(0); }
  await files.complete(owner, id);
  expect(hash(await readFile(blob(id)))).toBe(meta.sha256);
});

it("rejects direct completion of a corrupt blob and fences owner deletion during recovery", async () => {
  const id = await upload(), message = await send(id);
  await store.acknowledgeDelivery("alpha", message.id);
  await writeFile(blob(id), Buffer.alloc(png.length));
  await expect(files.complete(owner, id)).rejects.toMatchObject({ code: "upload_incomplete" });
  await files.putChunk(owner, id, 0, png);
  const retired = await retireAttachments(store, owner, { ids: [id] });
  expect(retired.ids).toEqual([id]);
  await files.purge(retired.ids);
  await expect(files.complete(owner, id)).rejects.toMatchObject({ status: 404 });
  expect(await upload()).not.toBe(id);
  await expect(files.download({ userId: owner }, id)).rejects.toMatchObject({ code: "attachment_deleted" });
  expect((await readdir(files.directory)).some(name => name.startsWith(id))).toBe(false);
});

it.each([4, CHUNK_BYTES + 4])("fences late writes after whole digest failure (%i bytes)", async size => {
  const bytes = Buffer.alloc(size, 65), meta = input(bytes);
  const { id } = await files.create(owner, meta);
  const last = Math.floor(size / CHUNK_BYTES);
  if (last) await files.putChunk(owner, id, 0, bytes.subarray(0, CHUNK_BYTES));
  await files.putChunk(owner, id, last, Buffer.from("EDIT"));
  await expect(files.complete(owner, id)).rejects.toMatchObject({ status: 422, code: "sha256_mismatch" });
  const [a, b] = await Promise.all([files.create(owner, meta), files.create(owner, meta)]);
  expect(a.id).not.toBe(id);
  expect(b.id).toBe(a.id);
  await expect(files.putChunk(owner, id, last, Buffer.from("EDIT"))).rejects.toMatchObject({ status: 404 });
  expect(await store.db.all("SELECT * FROM upload_chunks WHERE attachment_id=?", [id])).toEqual([]);
  expect(await readdir(files.directory)).toEqual([]);
  for (let i = 0; i <= last; ++i) await files.putChunk(owner, a.id, i, bytes.subarray(i * CHUNK_BYTES, (i + 1) * CHUNK_BYTES));
  await files.complete(owner, a.id);
  expect(hash(await readFile(blob(a.id)))).toBe(meta.sha256);
});

it("fences a failed repair across restart without certifying an incomplete backup", async () => {
  const id = await upload();
  await send(id);
  await rm(blob(id));
  expect((await files.create(owner, input())).id).toBe(id);
  await files.putChunk(owner, id, 0, Buffer.alloc(png.length));
  await expect(files.complete(owner, id)).rejects.toMatchObject({ code: "sha256_mismatch" });
  await store.db.close();
  const dir = path.join(root, "hub");
  try {
    await expect(backupHubState(dir, path.join(root, "backup"))).rejects.toThrow("hub_backup_attachment_mismatch");
  } finally { store = await HubStore.open(dir); }
  files = new HubAttachments(store, dir);
  await expect(files.putChunk(owner, id, 0, png)).rejects.toMatchObject({ status: 404 });
  await upload({ ...input(), conversationId: target });
  await expect(files.download({ userId: owner }, id)).rejects.toMatchObject({ status: 410 });
  expect(await upload()).not.toBe(id);
  expect(await readFile((await files.download({ userId: owner }, id)).path)).toEqual(png);
});

it("resumes only healthy parts and rejects a conflicting retry", async () => {
  const bytes = Buffer.alloc(CHUNK_BYTES + 4), meta = input(bytes);
  const { id } = await files.create(owner, meta);
  await files.putChunk(owner, id, 0, bytes.subarray(0, CHUNK_BYTES));
  await files.putChunk(owner, id, 1, Buffer.alloc(4));
  await writeFile(path.join(files.directory, id + ".1.chunk"), "EDIT");
  expect((await files.create(owner, meta)).id).toBe(id);
  expect((await files.status(owner, id)).chunks).toEqual([0]);
  await expect(files.putChunk(owner, id, 1, Buffer.from("EDIT"))).rejects.toMatchObject({ code: "chunk_conflict" });
  await files.putChunk(owner, id, 1, Buffer.alloc(4));
  expect((await files.complete(owner, id)).sha256).toBe(meta.sha256);
});

it.each([true, false])("separates MIME, preserves history and steers one real PNG (generic first %s)", async genericFirst => {
  const first = await upload(input(png, genericFirst ? binary : "image/png"));
  const before = await send(first);
  const second = await upload(input(png, genericFirst ? "IMAGE/PNG" : binary));
  expect(second).not.toBe(first);
  const [generic, image] = genericFirst ? [first, second] : [second, first];
  expect((await files.create(owner, input(png, "image/PNG"))).id).toBe(image);
  const originalMime = genericFirst ? "IMAGE/PNG" : "image/png";
  expect((await files.download({ userId: owner }, image!)).row.mime).toBe(originalMime);
  expect((await send(first)).blocks).toEqual(before.blocks);
  await expect(loadSteerMedia(files, owner, source, [image!], "images", "")).resolves.toEqual([{ mime: "image/png", data: png.toString("base64") }]);
  await expect(loadSteerMedia(files, owner, source, [generic!], "images", "")).rejects.toMatchObject({ code: "steer_media_unsupported" });
  await expect(loadSteerMedia(files, owner, source, [image!], "images", "/command")).rejects.toMatchObject({ code: "steer_media_unsupported" });
  const copied = await files.copyToConversation(generic!, target, owner);
  const copiedImage = await files.copyToConversation(image!, target, owner);
  expect(copiedImage).not.toBe(copied);
  expect((await files.download({ userId: owner }, copiedImage)).row.mime).toBe(originalMime);
  await expect(loadSteerMedia(files, owner, target, [copiedImage], "images", "")).resolves.toEqual([{ mime: "image/png", data: png.toString("base64") }]);
});

it("reuses a case-only MIME match without rewriting either conversation's metadata", async () => {
  const original = await upload(input(png, "Image/PNG"));
  const existing = await upload(input(png, "image/Png", "demo.png", undefined, target));
  expect(await files.copyToConversation(original, target, owner)).toBe(existing);
  expect((await files.download({ userId: owner }, original)).row.mime).toBe("Image/PNG");
  expect((await files.download({ userId: owner }, existing)).row.mime).toBe("image/Png");
});

it.each([false, true])("retains mixed-case MIME through copying and forwarding (recording %s)", async recording => {
  const bytes = Buffer.from("audio"), name = "voice-1730000000000.webm", mime = "Audio/webm";
  const id = await upload(input(bytes, mime, name, recording), bytes);
  const original = await send(id);
  const copy = await files.copyToConversation(id, target, owner);
  expect((await files.create(owner, input(bytes, "audio/WEBM", name, recording, target))).id).toBe(copy);
  const { message } = await files.forward(owner, {
    v: 1, type: "message.forward", conversationId: target, sourceMessageId: original.id, clientMsgId: "forward", mentions: [],
  });
  for (const item of [original, await send(copy, target), message]) {
    const block = item.blocks.find(b => b.type === "audio" || b.type === "file")!;
    expect(block).toMatchObject(recording ? { type: "audio", recording: true } : { type: "file", mime });
    expect((await files.download({ userId: owner }, block.attachmentId)).row.mime).toBe(mime);
  }
});

it.each(["voice-1730000000000.wav", "normal.wav"])("keeps all three voice states across copies of %s", async name => {
  const bytes = Buffer.from("audio"), seen = new Set<string>();
  for (const recording of [false, true, undefined]) {
    const original = await upload(input(bytes, "audio/wav", name, recording), bytes);
    const a = await send(original);
    const [id, duplicate] = await Promise.all([files.copyToConversation(original, target, owner), files.copyToConversation(original, target, owner)]);
    expect(duplicate).toBe(id);
    expect(id).not.toBe(original);
    expect(seen.has(id)).toBe(false);
    seen.add(id);
    expect((await send(id, target)).blocks).toEqual(a.blocks.map(block => ({ ...block, attachmentId: id })));
    expect((await files.create(owner, input(bytes, "AuDio/Wav", name, recording, target))).id).toBe(id);
  }
});

it("keeps uploads scoped by member, conversation and forwarding request", async () => {
  await store.db.run("INSERT INTO users VALUES('member','Member','member')");
  await store.db.run("INSERT INTO conversation_members VALUES(?,'user','member',0)", [source]);
  const id = await upload();
  expect((await files.create("member", input())).id).not.toBe(id);
  expect((await files.create(owner, { ...input(), conversationId: target })).id).not.toBe(id);
  await expect(files.status("member", id)).rejects.toMatchObject({ status: 404 });
  expect((await files.create(owner, input(), undefined, { conversationId: source, clientMsgId: "forward" })).id).not.toBe(id);
});

// Remove the directory entry before writing any damage: the original target
// may be a hardlink to the source on this filesystem.
async function copiedMessage() {
  const original = await upload();
  const copy = () => files.copyToConversation(original, target, owner);
  const id = await copy(), message = await send(id, target);
  await store.acknowledgeDelivery("alpha", message.id);
  await rm(blob(id));
  return { original, copy, id, message };
}

it.each(["missing", "truncated", "same-size", "partial"])("repairs a %s destination on the first copy without replacing its message", async damage => {
  const { original, copy, id, message } = await copiedMessage();
  if (damage === "truncated" || damage === "same-size") {
    await copyFile(blob(original), blob(id));
    await writeFile(blob(id), Buffer.alloc(png.length - Number(damage === "truncated")));
  }
  if (damage === "partial") {
    expect((await files.status(owner, id)).complete).toBe(false);
    await files.putChunk(owner, id, 0, Buffer.alloc(png.length));
  }
  const prior = await store.db.get("SELECT * FROM messages WHERE id=?", [message.id]);
  expect(await copy()).toBe(id);
  expect(await readFile((await files.download({ userId: owner }, id)).path)).toEqual(png);
  expect(await readFile(blob(original))).toEqual(png);
  expect(await store.db.get("SELECT * FROM messages WHERE id=?", [message.id])).toEqual(prior);
  expect(await store.db.all("SELECT id FROM attachments WHERE conversation_id=?", [target])).toEqual([{ id }]);
  expect(await copy()).toBe(id);
  expect((await readdir(files.directory)).sort()).toEqual([id + ".blob", original + ".blob"].sort());
});

it("concurrent repair keeps one published ID and cannot revive a retired destination", async () => {
  const { original, copy, id } = await copiedMessage();
  expect(await Promise.all([copy(), copy(), copy()])).toEqual([id, id, id]);
  expect((await retireAttachments(store, owner, { ids: [id] })).ids).toEqual([id]);
  // Interrupted purge: bytes may still exist but the tombstone wins.
  const fresh = await copy();
  expect(fresh).not.toBe(id);
  await files.purge([id]);
  await expect(files.download({ userId: owner }, id)).rejects.toMatchObject({ code: "attachment_deleted" });
  expect(await readFile(blob(fresh))).toEqual(png);
  expect(await readFile(blob(original))).toEqual(png);
  expect(await copy()).toBe(fresh);
});

it("does not copy from a corrupt source or return a foreign owner's identical destination", async () => {
  const { original, id, copy } = await copiedMessage();
  await store.db.run("INSERT INTO users VALUES('member','Member','member')");
  const memberCopy = () => files.copyToConversation(original, target, "member");
  await store.db.run("INSERT INTO conversation_members VALUES(?,'user','member',0)", [target]);
  await expect(memberCopy()).rejects.toMatchObject({ status: 403 });
  await store.db.run("INSERT INTO conversation_members VALUES(?,'user','member',0)", [source]);
  const foreign = await memberCopy();
  expect(foreign).not.toBe(id);
  await store.db.run("DELETE FROM conversation_members WHERE conversation_id=? AND member_id='member'", [target]);
  await expect(memberCopy()).rejects.toMatchObject({ status: 403 });
  await rm(blob(original));
  await writeFile(blob(original), Buffer.alloc(png.length));
  await expect(copy()).rejects.toMatchObject({ code: "attachment_unavailable" });
  expect(await readFile(blob(foreign))).toEqual(png);
  await expect(readFile(blob(id))).rejects.toMatchObject({ code: "ENOENT" });
});

it("reads a reused multi-part blob only once across init and status, and always checks new damage", async () => {
  const bytes = Buffer.alloc(CHUNK_BYTES + 1, 6), meta = input(bytes);
  const { id } = await files.create(owner, meta);
  const parts = [bytes.subarray(0, CHUNK_BYTES), bytes.subarray(CHUNK_BYTES)];
  await Promise.all(parts.map((part, i) => files.putChunk(owner, id, i, part)));
  await files.complete(owner, id);
  const reads = vi.mocked(createReadStream);
  reads.mockClear();
  expect((await files.create(owner, meta)).id).toBe(id);
  expect((await files.status(owner, id)).complete).toBe(true);
  expect(reads.mock.calls.filter(([file]) => file === blob(id))).toHaveLength(1);
  bytes[CHUNK_BYTES] = 7;
  await writeFile(blob(id), bytes);
  expect(await files.status(owner, id)).toMatchObject({ complete: false, chunks: [] });
});

it("direct upload without status can repair an equal-size rewrite", async () => {
  const id = await upload();
  await writeFile(blob(id), Buffer.alloc(png.length));
  expect((await files.create(owner, input())).id).toBe(id);
  await files.putChunk(owner, id, 0, png);
  expect((await files.complete(owner, id)).complete).toBe(1);
  expect(await readFile(blob(id))).toEqual(png);
});

it.each(["delete", "revoke"])("rechecks the destination after %s during its hash without blocking the DB", async action => {
  const { original, copy, id } = await copiedMessage();
  await writeFile(blob(id), Buffer.alloc(png.length));
  const { createReadStream: stream } = await vi.importActual<typeof import("node:fs")>("node:fs");
  let signalRead!: () => void, resume!: () => void;
  const reached = new Promise<void>(resolve => { signalRead = resolve; });
  const release = new Promise<void>(resolve => { resume = resolve; });
  const reads = vi.mocked(createReadStream);
  reads.mockImplementationOnce(stream).mockImplementationOnce((file, options) => {
    expect(file).toBe(blob(id));
    const real = stream(file, options);
    const iterate = real[Symbol.asyncIterator].bind(real);
    Object.defineProperty(real, Symbol.asyncIterator, { value: async function* () {
      signalRead();
      await release;
      yield* { [Symbol.asyncIterator]: iterate };
    } });
    return real;
  });
  const copying = copy();
  try {
    await reached;
    if (action === "delete") expect((await retireAttachments(store, owner, { ids: [id] })).ids).toEqual([id]);
    else await store.db.transaction(async () => {
      await store.db.run("DELETE FROM conversation_members WHERE conversation_id=? AND member_id=?", [target, owner]);
    });
  } finally { resume(); }
  await expect(copying).rejects.toMatchObject({ status: action === "delete" ? 404 : 403 });
  await expect(files.download({ userId: owner }, id)).rejects.toMatchObject({ status: action === "delete" ? 410 : 403 });
  expect(await readFile(blob(original))).toEqual(png);
  expect(await readFile(blob(id))).toEqual(Buffer.alloc(png.length));
  expect((await readdir(files.directory)).sort()).toEqual([id + ".blob", original + ".blob"].sort());
});
