// Calls the board, Mini Bus and crew stores by name with JSON arguments, and
// reads back everything they stored. Shared by board.ts and board-cross.ts;
// crates/board/tests/support does the same for the Rust version.
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import path from "node:path";
import sqlite3 from "sqlite3";

import { BoardService } from "../../src/state/board-service.js";
import { CrewRunStore } from "../../src/state/crew-run-store.js";
import { MiniBusStore, type MiniBusCrewRole } from "../../src/state/mini-bus-store.js";

export type Op = { m: string; a: unknown[]; o?: Record<string, unknown> };
export type Outcome = { ok: unknown } | { error: { name: string; code: string | null; message: string } };

export class Stores {
  readonly board: BoardService;
  readonly mini: MiniBusStore;
  readonly crew: CrewRunStore;

  constructor(stateDir: string) {
    this.board = new BoardService(stateDir);
    this.mini = new MiniBusStore(stateDir);
    this.crew = new CrewRunStore(stateDir);
  }

  async call(op: Op): Promise<Outcome> {
    try {
      return { ok: JSON.parse(JSON.stringify(await this.run(op) ?? null)) };
    } catch (error) {
      const { name, message, code } = error as Error & { code?: string };
      return { error: { name, code: code ?? null, message } };
    }
  }

  private async run({ m, a, o }: Op): Promise<unknown> {
    const args = a.map((value) => value ?? undefined);
    const [store, method] = m.split(".") as [string, string];
    if (store === "json") return JSON.stringify(JSON.parse(args[0] as string));
    if (store === "mini") {
      if (method === "setVerifier") return await this.mini.setVerifier(args[0] as number, (args[1] as string | undefined) ?? null);
      if (method === "setRole") return await this.mini.setRole(args[0] as number, args[1] as MiniBusCrewRole, args[2] as string);
      return await (this.mini as unknown as Record<string, (...values: unknown[]) => Promise<unknown>>)[method]!(...args);
    }
    if (store === "crew") {
      if (method === "create") return await this.crew.create(args[0] as never);
      if (method === "load") return await this.crew.load(args[0] as string);
      if (method === "prune") return await this.crew.pruneTerminalRuns(args[0] as number);
      const { set = {}, remove = [], stages = {}, merge = {}, fail } = args[1] as Record<string, any>;
      return await this.crew.update(args[0] as string, (record) => {
        if (fail) throw new Error(fail);
        Object.assign(record, set);
        for (const key of remove) delete (record as Record<string, unknown>)[key];
        const target = record.stages as Record<string, unknown>;
        for (const [name, value] of Object.entries(stages)) target[name] = value;
        for (const [name, value] of Object.entries(merge)) target[name] = { ...(target[name] ?? {}), ...(value as object) };
      });
    }
    if (method === "recoverStaleRuns") {
      const { now, ...input } = args[0] as { now?: number; olderThanMs: number };
      return await this.board.recoverStaleRuns({ ...input, ...(now === undefined ? {} : { now: new Date(now) }) });
    }
    if (method === "heartbeatTask" && typeof args[2] === "number") args[2] = new Date(args[2]);
    const options = o && { ...o, ...(typeof o.now === "number" ? { now: new Date(o.now) } : {}) };
    // Positional optionals must be there before the options.
    const position = { listTasks: 1, heartbeatTask: 3, completeTask: 2, completeRunningRun: 3 }[method];
    while (options && position !== undefined && args.length < position) args.push(undefined);
    return await (this.board as unknown as Record<string, (...values: unknown[]) => Promise<unknown>>)[method]!(...args, ...(options ? [options] : []));
  }
}

function rows(database: sqlite3.Database, sql: string): Promise<Record<string, unknown>[]> {
  return new Promise((resolve, reject) => database.all(sql, (error, found) => error ? reject(error) : resolve(found as Record<string, unknown>[])));
}

const VOLATILE: Record<string, string[]> = { boards: ["created_at", "updated_at"], migration_history: ["backup_path", "completed_at"] };

/** The schema and every row of the database, without the values that differ from run to run. */
export async function dumpDatabase(file: string): Promise<Record<string, unknown>> {
  const database = await new Promise<sqlite3.Database>((resolve, reject) => {
    const opened = new sqlite3.Database(file, sqlite3.OPEN_READONLY, (error) => error ? reject(error) : resolve(opened));
  });
  try {
    const schema = await rows(database, "SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name");
    const dump: Record<string, unknown> = { schema };
    for (const pragma of ["user_version", "journal_mode", "page_size", "encoding", "auto_vacuum"]) dump[pragma] = Object.values((await rows(database, `PRAGMA ${pragma}`))[0]!)[0];
    for (const { name, type } of schema) {
      if (type !== "table") continue;
      dump[`rows ${String(name)}`] = (await rows(database, `SELECT * FROM "${String(name)}" ORDER BY rowid`).catch(() => rows(database, `SELECT * FROM "${String(name)}" ORDER BY 1, 2`)))
        .map((row) => { for (const column of VOLATILE[String(name)] ?? []) row[column] = "*"; return row; });
    }
    return dump;
  } finally {
    await new Promise<void>((resolve, reject) => database.close((error) => error ? reject(error) : resolve()));
  }
}

export const mask = (text: string): string => text
  .replace(/kanban\.sqlite\.[0-9a-f-]{36}\.tmp/g, "kanban.sqlite.*.tmp")
  .replace(/"(createdAt|updatedAt|completedAt)": "20[^"]*"/g, '"$1": "*"')
  .replace(/(\\"completedAt\\":\\")20[^"\\]*/g, "$1*")
  .replace(/board\.json\.migration-\d{8}T\d{9}Z-[0-9a-f-]{36}\.bak/g, "board.json.migration-*.bak");

/** Names, modes and texts of everything under `root` except the database itself. */
export function dumpFiles(root: string, folder = root): Record<string, unknown> {
  const found: Record<string, unknown> = {};
  for (const name of readdirSync(folder).sort()) {
    const file = path.join(folder, name);
    const info = statSync(file);
    const key = mask(path.relative(root, file));
    const mode = (info.mode & 0o777).toString(8);
    if (info.isDirectory()) Object.assign(found, { [`${key}/`]: mode }, dumpFiles(root, file));
    else if (/\.sqlite-(wal|shm)$/.test(name)) continue;
    else found[key] = name.endsWith(".sqlite") ? mode : { mode, text: mask(readFileSync(file, "utf8")) };
  }
  return found;
}

export async function dump(stateDir: string): Promise<Record<string, unknown>> {
  const file = path.join(stateDir, "kanban.sqlite");
  return { files: dumpFiles(stateDir), database: existsSync(file) ? await dumpDatabase(file).catch(() => null) : null };
}

/** JSON with sorted object keys: what a caller can see of a record. */
export function canonical(value: unknown): string {
  return JSON.stringify(value, (_key, nested) => nested && typeof nested === "object" && !Array.isArray(nested)
    ? Object.fromEntries(Object.entries(nested).sort(([a], [b]) => a < b ? -1 : 1)) : nested);
}

/** mulberry32 */
export function random(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
  };
}

const noise = ["", "{", "}", "[", "]", ",", ":", '"', "\\", "\\u12", "0", "-", ".", "e", "t", "nul", "tru", " ", "\n", "你", "😀", "\u0001", "'", "//", "NaN"];

/** Breaks a text in one place. */
export function mutate(next: () => number, text: string): string {
  const units = Array.from(text);
  const at = Math.floor(next() * (units.length + 1));
  const kind = next();
  if (kind < 0.35) units.splice(at, 1 + Math.floor(next() * 3));
  else if (kind < 0.75) units.splice(at, 0, noise[Math.floor(next() * noise.length)]!);
  else if (kind < 0.9) units.length = at;
  else units.splice(at, 1, noise[Math.floor(next() * noise.length)]!);
  return units.join("");
}

const START = Date.parse("2026-01-02T03:04:05.678Z");
const texts = ["Write the report", "  spaced  ", "整理发布说明 😀", `token=${"abc123456789 in text"}`, "Authorization: Bearer abc.def", "", "   ", "a\nb\t\"q\" \\ back", "x".repeat(60), "e\u0301 ﬁ", "C1", "0"];

/** A long, mostly sensible sequence of board operations with odd ones between. */
export function boardOperations(seed: number, count: number): Op[] {
  const next = random(seed);
  const pick = <T>(items: readonly T[]): T => items[Math.floor(next() * items.length)]!;
  const maybe = <T>(value: () => T, chance = 0.5): T | undefined => next() < chance ? value() : undefined;
  let now = START, created = 0, runs = 0;
  const actor = () => {
    const chat = pick([-100200, 42, 7]);
    return { chatId: chat, userId: pick([1, 2]), ...(next() < 0.4 ? { messageThreadId: 5 } : {}), conversationKey: `c${chat}`, ...(next() < 0.1 ? { via: "token=abcdefghijk" } : {}) };
  };
  const id = () => next() < 0.03 ? pick(["", "X1", "B", "B999", "b 1"]) : pick(["B", "b", " B"]) + String(1 + Math.floor(next() * Math.max(1, Math.min(created * 0.7, 14))));
  const run = () => next() < 0.1 ? pick(["", "R999", " R1 "]) : `R${1 + Math.floor(next() * Math.max(1, runs * 0.4))}`;
  const list = () => Array.from({ length: Math.floor(next() * 4) }, () => pick(texts));
  const review = () => ({ required: next() < 0.5, ...(next() < 0.5 ? { reviewer: pick(["", " ", "ann", " bob "]) } : {}) });
  const workspace = () => ({ mode: pick(["default", "dir", "worktree", "scratch"]), ...(next() < 0.6 ? { path: pick(["/tmp/x", " /tmp/y ", "relative", ""]) } : {}), ...(next() < 0.4 ? { branch: pick(["main", " feat/x ", ""]) } : {}) });
  const card = () => ({
    ...(next() < 0.4 ? { description: pick(texts) } : {}), ...(next() < 0.4 ? { acceptanceCriteria: list() } : {}), ...(next() < 0.4 ? { priority: pick(["low", "normal", "high", "urgent"]) } : {}),
    ...(next() < 0.4 ? { labels: list() } : {}), ...(next() < 0.3 ? { checklist: list() } : {}), ...(next() < 0.2 ? { artifacts: [{ kind: pick(["file", " ", "url"]), value: pick(texts) }] } : {}),
  });
  const task = () => ({
    ...card(), ...(next() < 0.5 ? { assignee: pick(["ann", " bob ", " ", "token=secretsecret"]) } : {}), ...(next() < 0.4 ? { review: review() } : {}),
    ...(next() < 0.1 ? { scheduledAt: pick(["2026-01-01T00:00:00Z", "2027-02-03T04:05:06+08:00", "never", " "]), timezone: pick(["Asia/Shanghai", " "]) } : {}),
    ...(next() < 0.1 ? { status: pick(["triage", "todo", "scheduled"]) } : {}), ...(next() < 0.15 ? { parentTaskId: id() } : {}), ...(next() < 0.05 ? { boardSlug: pick(["main", " MAIN ", "other", "bad slug"]) } : {}),
    ...(next() < 0.2 ? { execution: { engine: pick(["codex", " "]), model: " m ", timeoutMs: pick([0, 1000]), maxRetries: 2 } } : {}),
  });
  const kinds: [number, () => Op][] = [
    [14, () => { created += 1; return { m: "board.createTask", a: [{ title: next() < 0.9 ? `Task ${created}` : pick(texts), createdBy: actor(), ...task() }] }; }],
    [3, () => {
      const size = 1 + Math.floor(next() * 4);
      created += size;
      return { m: "board.createPlan", a: [{ createdBy: actor(), tasks: Array.from({ length: size }, (_, index) => ({ key: next() < 0.95 ? `k${index}` : pick(["k0", " "]), title: `Plan ${index}`, ...task(), dependsOn: Array.from({ length: Math.floor(next() * 2.4) }, () => next() < 0.9 ? ` k${Math.floor(next() * Math.max(1, index + 0.2))}` : pick(["k9", `k${index}`])) })) }] };
    }],
    [4, () => ({ m: "board.updateTaskCard", a: [id(), card()] })],
    [3, () => ({ m: "board.appendAcceptanceCriterion", a: [id(), pick(texts)] })],
    [4, () => ({ m: "board.appendChecklistItem", a: [id(), pick(texts)] })],
    [4, () => ({ m: "board.setChecklistItemDone", a: [id(), pick(["C1", " c2 ", "C9", "x"]), next() < 0.6] })],
    [2, () => ({ m: "board.setLimits", a: [{ ...(next() < 0.7 ? { global: pick([2, 5, 9, 2.7, 0, -1]) } : {}), ...(next() < 0.6 ? { perAssignee: pick([1, 3, 8]) } : {}), ...(next() < 0.6 ? { perConversation: pick([1, 4, 8]) } : {}) }] })],
    [2, () => ({ m: "board.setTaskWorkspace", a: [id(), workspace()] })],
    [3, () => ({ m: "board.setReviewGate", a: [id(), review()] })],
    [3, () => ({ m: "board.assignTask", a: [id(), pick(["ann", "bob", " ", "cy"])] })],
    [5, () => ({ m: "board.addDependency", a: [id(), id()] })],
    [12, () => ({ m: "board.markReady", a: [id()] })],
    [8, () => { runs += 1; return { m: "board.startTask", a: [id()] }; }],
    [8, () => { runs += 1; return { m: "board.startReadyTask", a: [id()] }; }],
    [5, () => ({ m: "board.heartbeatTask", a: [id(), maybe(() => pick(texts)) ?? null] })],
    [2, () => ({ m: "board.recoverStaleRuns", a: [{ olderThanMs: pick([0, 90_000, 600_000.9, -5, 150_000]), now, ...(next() < 0.4 ? { reason: pick(texts) } : {}), ...(next() < 0.4 ? { actor: actor() } : {}) }] })],
    [4, () => ({ m: "board.failTask", a: [id(), pick(texts)] })],
    [4, () => ({ m: "board.failRunningRun", a: [id(), run(), pick(texts)] })],
    [4, () => ({ m: "board.blockTask", a: [id(), pick(texts)] })],
    [7, () => ({ m: "board.unblockTask", a: [id()] })],
    [10, () => ({ m: "board.completeTask", a: [id(), maybe(() => next() < 0.1 ? "s".repeat(4100) : pick(texts)) ?? null] })],
    [6, () => ({ m: "board.completeRunningRun", a: [id(), run(), maybe(() => pick(texts)) ?? null] })],
    [6, () => ({ m: "board.approveTask", a: [id()] })],
    [3, () => ({ m: "board.rejectTask", a: [id(), pick(texts)] })],
    [2, () => ({ m: "board.getLimits", a: [] })],
    [2, () => ({ m: "board.listTasks", a: next() < 0.5 ? [] : [pick(["todo", "ready", "running", "blocked", "done"])] })],
    [3, () => ({ m: "board.getTask", a: [id()] })],
  ];
  const total = kinds.reduce((sum, [weight]) => sum + weight, 0);
  const keys: string[] = [];
  return Array.from({ length: count }, (_, index) => {
    if (index < 6) { created += 1; return { m: "board.createTask", a: [{ title: `Task ${created}`, createdBy: actor(), ...card() }], o: { now } }; }
    if (index === 6) return { m: "board.setLimits", a: [{ global: 6, perAssignee: 3, perConversation: 4 }], o: { now } };
    now += Math.floor(next() * 90_000);
    let left = next() * total;
    const op = kinds.find(([weight]) => (left -= weight) < 0)![1]();
    if (/\.(get|list|recover)/.test(op.m)) return op;
    const o: Record<string, unknown> = { now };
    if (next() < 0.2) o.actor = actor();
    if (next() < 0.15) {
      if (next() < 0.6 || !keys.length) keys.push(`key-${keys.length} `);
      o.idempotencyKey = pick(keys);
    }
    if (next() < 0.06) o.expectedRevision = pick([1, 2, 3]);
    return { ...op, o };
  });
}
