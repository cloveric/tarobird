// Expected results from the real board, Mini Bus and crew stores, for
// crates/board/tests. Run: npx tsx bot-worker/vectors/board.ts
import { chmodSync, cpSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import sqlite3 from "sqlite3";

import { parseBoardPlanOutput, renderBoardPlanPrompt } from "../../src/core/shared/board-plan.js";
import { BoardService } from "../../src/state/board-service.js";
import { normalizeBoardTaskId, parseBoardStoreState } from "../../src/state/board-store.js";
import { normalizeMiniBusCrewRole, normalizeMiniBusPeerName } from "../../src/state/mini-bus-store.js";
import { Stores, boardOperations, dump, mask, mutate, random, type Op, type Outcome } from "./board-lib.js";

const root = mkdtempSync(path.join(tmpdir(), "tb-board-vectors-"));
let folders = 0;
const folder = (): string => { const dir = path.join(root, `s${folders++}`); mkdirSync(dir, { mode: 0o700 }); return dir; };
const attempt = (work: () => unknown): unknown => { try { return { ok: work() }; } catch (error) { return { error: (error as Error).message }; } };

// --- JSON.parse -----------------------------------------------------------
const jsonSeeds = [
  '{"b":1,"10":2,"a":{"2":[],"1":null},"-1":0,"01":1,"4294967294":1,"4294967295":2}', '[1,-0,0.5,1e3,1E-2,-1.25e+2,true,false,null,"x"]', '  {"a" : [ {"b":"\\u4f60\\ud83d\\ude00\\n\\"/\\\\"} , 2 ] }\n',
  '{"a":1,"a":2,"__proto__":3}', '"text"', "12", "{}", "[]", '{"title":"你好，世界😀","list":["a","b"]}', '\ufeff{"a":1}', '{\n  "schemaVersion": 2,\n  "groups": {}\n}',
];
const next = random(20261225);
const json = [...new Set([...jsonSeeds, "", " ", "undefined", "[object Object]", "NaN", "Infinity", "01", "1.", "-", "1e", '{"a"}', "{a:1}", "[1,]", '{"a":1,}', '"\\x"', '"\\', '"\\好"', '"\\ÿ"', '["\\好",1,2,3,4,5,6,7,8,9,10,11,12]', '"\\u1好"', '"a\tb"', "tru", "x".repeat(50), `{"a":"${"y".repeat(60)}"}}`,
  ...Array.from({ length: 700 }, () => mutate(next, next() < 0.7 ? jsonSeeds[Math.floor(next() * jsonSeeds.length)]! : mutate(next, jsonSeeds[Math.floor(next() * jsonSeeds.length)]!)))])]
  .map((text) => ({ text, ...(attempt(() => JSON.stringify(JSON.parse(text))) as object) }));

// --- plan -----------------------------------------------------------------
const full = { tasks: [{ key: " a ", title: " First ", description: " d ", assignee: " ann ", dependsOn: ["b", 1, " "], acceptanceCriteria: [" ok ", ""], checklist: ["one", null], labels: "no", priority: "urgent", review: { required: 1, reviewer: " r " } }, { key: "b", title: "Second", priority: "huge", review: [] }, { key: "c", title: "Third", review: { required: "", reviewer: 3 } }] };
const plans = [
  JSON.stringify(full), "Here you go:\n```json\n" + JSON.stringify(full, null, 2) + "\n```\nDone", "```\n{\"tasks\":[{\"key\":\"k\",\"title\":\"T\"}]}\n```", 'text {"tasks":[{"key":"k","title":"T"}]} more', "no json", "", "} {", "{", '{"tasks":[]}', '{"tasks":{}}', '{"tasks":[1]}', '{"tasks":[[]]}', '{"tasks":[{"key":"k"}]}',
  '{"tasks":[{"key":"k","title":"T"},{"key":" ","title":"x"}]}', '{"tasks":[{"key":"k","title":"T"}]', '{"a":1} and {"b":2}', "```JSON\n{}\n```", '{"tasks":null}', "```json\nnothing\n```{\"tasks\":[{\"key\":\"k\",\"title\":\"T\"}]}",
].map((text) => ({ text, ...(attempt(() => parseBoardPlanOutput(text)) as object) }));
const prompts = ["zh", "en", "ja", "fr", "zh-CN", "ja_JP", "", " EN "].flatMap((locale) => ["Ship it", "目标 {0} {1} $&"].map((goal) => ({ locale, goal, out: renderBoardPlanPrompt(goal, locale) })));

// --- names ----------------------------------------------------------------
const names = ["B1", " b12 ", "B", "1", "B1x", "BB1", "", "C3", "b１", "Ann", "ann_b-c", "-x", "a".repeat(32), "a".repeat(33), " Writer ", "REVIEWER", "ana lyst", "你好", "B0", "B007", "\u00a0b3\ufeff"]
  .map((text) => ({ text, task: normalizeBoardTaskId(text), peer: normalizeMiniBusPeerName(text), role: normalizeMiniBusCrewRole(text) }));

// --- board state ----------------------------------------------------------
const createdBy = { chatId: 1, userId: 2, conversationKey: "c1" };
const base = { id: "B1", title: "T", status: "todo", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", createdBy };
const states = [
  {}, null, [], 1, { tasks: [] }, { nextTaskId: 9, nextRunId: 4.5, limits: { global: 2.9, perAssignee: 0, perConversation: -1, more: 1 } }, { tasks: [base] }, { tasks: [{ ...base, id: "b7", unknown: { x: 1 }, title: " token=abcdef " }] },
  { tasks: [{ ...base, title: "   " }, { ...base, id: "B3", status: "archived", archivedFromStatus: "done", retryCount: 3, nextRetryAt: "2026-02-01T00:00:00Z", zeta: 1, alpha: 2 }] },
  { tasks: [{ ...base, boardSlug: " Team ", parentTaskId: "b2", description: " d ", acceptanceCriteria: ["a", " a", "", "b"], priority: "high", labels: ["x", "x "], checklist: [{ id: "c4", text: " s ", done: true, createdAt: "t", completedAt: "u", note: 1 }, { id: "zz", text: "q", done: false, createdAt: "t" }, { id: "C1", text: "  ", done: false, createdAt: "t" }], artifacts: [{ kind: "file", value: " /tmp/a ", extra: 1 }, { kind: "k", value: "  " }], review: { required: true, reviewer: "", more: 1 }, summary: " s token=abcdef ", blockedReason: "", assignee: " ann ", dependencies: ["b1", "B1", "odd"], runs: [{ id: "r12", status: "succeeded", startedAt: "t", summary: "Bearer abcdef", attempt: 2, engine: "codex", foo: [1], costUsd: 0.25, inputTokens: 5 }, { id: "R3", status: "timed_out", startedAt: "t", error: "e", logText: "l", heartbeatNote: "h" }], workspace: { mode: "dir", path: " /x ", branch: " ", more: 2 }, scheduledAt: "s", timezone: "UTC", execution: { engine: " e ", model: " ", effort: "high", timeoutMs: 5, maxRetries: 0, more: 1 }, revision: 4 }] },
  { tasks: [{}] }, { tasks: "x" }, { tasks: [{ ...base, status: "new", priority: 1, createdBy: { chatId: "1" } }] }, { tasks: [{ ...base, revision: 0 }] }, { tasks: [{ ...base, runs: [{ id: "", status: "x" }] }] }, { limits: { global: "3" } }, { nextTaskId: "1" }, { tasks: [{ ...base, artifacts: [{ kind: "", value: "" }], execution: { timeoutMs: -1, maxRetries: 1.5 } }] },
].map((input) => ({ input, ...(attempt(() => parseBoardStoreState(input)) as object) }));

// --- error classes --------------------------------------------------------
const messages = ["board task not found: B1", "Board not found: x", "board main stale revision: expected 1, current 2", "global WIP limit reached: 3", "board claim conflict for B1: x", "board dependency cycle rejected: B1 -> B1", "board parent and child must belong to the same board", "board task B1 already running", "board task B1 must be ready before starting (current: todo)", "board task B1 cannot be blocked from done", "SQLITE_BUSY: database is locked", "Kanban database is missing", "invalid board store state: []", "State directory must be a directory and cannot be a symbolic link: /x", "board task title is required", "invalid board task id: x", "board workspace path must be absolute", "board plan can create at most 50 tasks", "board schedule must be a valid date-time", "idempotency key belongs to a different run start", "EACCES: permission denied", "", "board setting limits.global must be a positive integer", "State file x has schema version 9"];
const classes = [];
for (const message of messages) {
  const service = new BoardService("/nonexistent", { getLimits: () => { throw new Error(message); } } as never);
  classes.push(await service.getLimits().catch((error: Error & { code: string; cause: Error }) => ({ message: error.message, name: error.name, code: error.code, cause: error.cause.message })));
}

// --- sequences on a folder ------------------------------------------------
type Sequence = { name: string; files?: Record<string, string>; ops: Op[]; results: Outcome[]; after: unknown };
const sequences: Sequence[] = [];
async function sequence(name: string, ops: Op[], files: Record<string, string> = {}): Promise<void> {
  const dir = folder();
  for (const [file, text] of Object.entries(files)) {
    mkdirSync(path.dirname(path.join(dir, file)), { recursive: true, mode: 0o700 });
    writeFileSync(path.join(dir, file), text, { mode: 0o600 });
  }
  const stores = new Stores(dir);
  const results: Outcome[] = [];
  for (const op of ops) results.push(await stores.call(op));
  sequences.push(JSON.parse(mask(JSON.stringify({ name, files, ops, results, after: await dump(dir) }).replaceAll(dir, "<dir>"))) as Sequence);
}
const read: Op[] = [{ m: "board.listTasks", a: [] }, { m: "board.getLimits", a: [] }];
await sequence("random board 1", [...boardOperations(1, 90), ...read]);
await sequence("random board 2", [...boardOperations(2, 90), ...read]);
await sequence("empty board", read);

const legacy = { schemaVersion: 1, nextTaskId: 3, nextRunId: 2, limits: { global: 4, perAssignee: 2, perConversation: 2 }, ...(states[9]!.input as object) };
const now = Date.parse("2026-03-04T05:06:07.008Z");
const change: Op = { m: "board.createTask", a: [{ title: "After", createdBy }], o: { now } };
const legacyText = JSON.stringify(legacy, null, 2);
await sequence("legacy other board", [...read, change], { "board.json": legacyText });
await sequence("legacy blank artifact", read, { "board.json": legacyText.replace(" Team ", "").replace('"parentTaskId": "b2",', "").replace(/"b1",\s*"B1",\s*"odd"/, "") });
await sequence("legacy file", [...read, change, { m: "board.completeTask", a: ["B7"], o: { now } }], { "board.json": legacyText.replace(" Team ", " Main ").replace('"parentTaskId": "b2",', "").replace(/"b1",\s*"B1",\s*"odd"/, "").replace('"value": "  "', '"value": "v"') });
await sequence("legacy empty", [change, ...read], { "board.json": "{}" });
await sequence("legacy newer", read, { "board.json": '{"schemaVersion":3}' });
await sequence("legacy broken", read, { "board.json": '{"tasks":[' });
await sequence("legacy invalid", read, { "board.json": '{"tasks":[{"id":1}]}' });
await sequence("legacy null", read, { "board.json": "null" });
await sequence("legacy cycle", read, { "board.json": JSON.stringify({ tasks: [{ ...base, dependencies: ["B2"] }, { ...base, id: "B2", dependencies: ["B1"] }] }) });
await sequence("legacy two active runs", read, { "board.json": JSON.stringify({ tasks: [{ ...base, status: "running", runs: [{ id: "R1", status: "running", startedAt: "t" }, { id: "R2", status: "running", startedAt: "t" }] }] }) });
await sequence("legacy missing dependency", read, { "board.json": JSON.stringify({ tasks: [{ ...base, dependencies: ["B9"] }] }) });
await sequence("legacy unknown board", read, { "board.json": JSON.stringify({ tasks: [{ ...base, boardSlug: "team" }] }) });
await sequence("legacy sentinel alone", read, { "board.json": '{"kind":"tarocub-kanban-migrated"}' });
await sequence("legacy same id twice", read, { "board.json": JSON.stringify({ tasks: [base, { ...base, id: "b1", title: "Again" }] }) });
await sequence("database not a database", read, { "kanban.sqlite": "text that is not a database file, long enough to be read as one".repeat(20) });
await sequence("database empty", read, { "kanban.sqlite": "" });

// --- Mini Bus -------------------------------------------------------------
const peer = (chatId: number, name: string, more: object = {}): Op => ({ m: "mini.upsertPeer", a: [{ name, chatId, conversationKey: `k:${name}`, ...more }] });
const look = (chatId: number): Op[] => [{ m: "mini.getGroup", a: [chatId] }, { m: "mini.listPeers", a: [chatId] }];
await sequence("mini bus", [
  ...look(1), peer(-100, "Ann"), peer(-100, " bob ", { messageThreadId: 7 }), peer(20, "x"), peer(3, "y"), peer(-100, "bad name"), peer(-100, "ann", { messageThreadId: 9 }), { m: "mini.setParallel", a: [-100, ["ann", "ANN", "bad name", "zed"]] }, { m: "mini.setChain", a: [-100, ["bob", "ann"]] },
  { m: "mini.setVerifier", a: [-100, "Bob"] }, { m: "mini.setRole", a: [-100, "writer", "ann"] }, { m: "mini.setRole", a: [-100, "analyst", "bob"] }, { m: "mini.setRole", a: [-100, "writer", "bob"] }, { m: "mini.setRole", a: [-100, "writer", ""] }, ...look(-100), { m: "mini.getPeer", a: [-100, "ANN"] }, { m: "mini.getPeer", a: [-100, "none"] }, { m: "mini.getPeer", a: [-100, "?"] },
  { m: "mini.removePeer", a: [-100, "bob"] }, { m: "mini.removePeer", a: [-100, "bob"] }, { m: "mini.removePeer", a: [-100, "!"] }, { m: "mini.removePeer", a: [77, "bob"] }, { m: "mini.setVerifier", a: [20, "x"] }, { m: "mini.setVerifier", a: [20, null] }, { m: "mini.setVerifier", a: [3, "not valid"] }, { m: "mini.setChain", a: [5, []] }, ...look(-100), ...look(20),
]);
const miniFile = { extra: 1, groups: { "-5": { peers: [{ name: " Ann ", chatId: -5, conversationKey: "a", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "x", more: { "2": 1, "1": 2 } }, { name: "??", chatId: -5, conversationKey: "b", createdAt: "c", updatedAt: "u" }, { name: "ann", chatId: -5, messageThreadId: 3, conversationKey: "c", createdAt: "2026-01-02T00:00:00.000Z", updatedAt: "u" }], parallel: ["ANN", "ann"], verifier: "Ann", roles: { Writer: "ann", nobody: "ann", writer: "bob", analyst: "??" }, crew: { maxResearchQuestions: 2.9, maxRevisionRounds: 0, more: 1 }, gone: 1 }, "9": {}, "8": { crew: { maxResearchQuestions: -1, maxRevisionRounds: -1 } } } };
await sequence("mini bus file", [...look(-5), ...look(9), peer(-5, "ann"), peer(10, "zoe"), ...look(8)], { "mini-bus.json": JSON.stringify(miniFile) });
await sequence("mini bus invalid", [...look(1), peer(1, "a")], { "mini-bus.json": '{"groups":{"1":{"peers":[{"name":""}]}}}' });
await sequence("mini bus broken", [...look(1), peer(1, "a")], { "mini-bus.json": '{"groups":' });
await sequence("mini bus newer", [...look(1), peer(1, "a")], { "mini-bus.json": '{"schemaVersion":3,"groups":{}}' });
await sequence("mini bus list", look(1), { "mini-bus.json": "[]" });

// --- crew -----------------------------------------------------------------
const stamp = "2026-01-02T03:04:05.678Z";
const crew = (runId: string, more: object = {}): object => ({ runId, workflow: "research-report", status: "running", currentStage: "decomposition", coordinator: "main", chatId: -1, userId: 2, locale: "zh", originalPrompt: "调研", createdAt: stamp, updatedAt: stamp, stages: {}, ...more });
const update = (runId: string, change_: object): Op => ({ m: "crew.update", a: [runId, change_] });
await sequence("crew", [
  { m: "crew.create", a: [crew("r1", { odd: 1 })] }, { m: "crew.load", a: ["r1"] }, { m: "crew.load", a: ["none"] }, update("none", {}), update("r1", { merge: { decomposition: { status: "running", updatedAt: stamp } } }),
  update("r1", { stages: { decomposition: { status: "completed", updatedAt: stamp, output: "o", subQuestions: ["a", "b"] } }, set: { currentStage: "research" }, merge: { research: { status: "running", updatedAt: stamp, subQuestions: [] } } }), update("r1", { fail: "stopped" }), update("r1", { merge: { research: { status: "failed", detail: "d" } }, set: { status: "failed", lastError: "x" } }),
  update("r1", { set: { status: "cancelled" }, remove: ["lastError"] }), { m: "crew.load", a: ["r1"] }, update("r1", { set: { status: "odd" } }), { m: "crew.load", a: ["r1"] },
]);
await sequence("crew files", [{ m: "crew.load", a: ["bad"] }, { m: "crew.load", a: ["broken"] }, { m: "crew.load", a: ["time"] }, { m: "crew.load", a: ["order"] }, { m: "crew.prune", a: [Date.parse("2026-02-01T03:04:05.678Z")] }, { m: "crew.prune", a: [Date.parse("2026-02-01T03:04:05.679Z")] }], {
  "crew-runs/bad.json": "{}", "crew-runs/broken.json": "{", "crew-runs/time.json": JSON.stringify(crew("time", { updatedAt: "2026-01-02" })), "crew-runs/order.json": JSON.stringify({ zeta: 1, ...crew("order"), stages: { other: 1, review: { status: "completed", updatedAt: stamp, more: 1, verdict: "pass" } } }), "crew-runs/done.json": JSON.stringify(crew("done", { status: "completed" })), "crew-runs/note.txt": "x",
});

// --- a database written by the original -----------------------------------
const fixture = folder();
const stores = new Stores(fixture);
for (const op of boardOperations(3, 60)) await stores.call(op);
const settled = new sqlite3.Database(path.join(fixture, "kanban.sqlite"));
await new Promise<void>((resolve, reject) => settled.exec("INSERT INTO boards (slug, name, settings_json, created_at, updated_at) VALUES ('team', 'Team', '{\"global\":1,\"limits\":{\"perAssignee\":7},\"circuitOpenUntil\":\"2026-01-01T00:00:00Z\",\"automaticReview\":true,\"revision\":5,\"keep\":1}', 'c', 'u'); INSERT INTO claims (task_id, owner, lease_token, expires_at, heartbeat_at, created_at) SELECT id, 'worker', 'lease', 'e', 'h', 'c' FROM tasks WHERE status IN ('todo', 'ready') LIMIT 1; PRAGMA wal_checkpoint(TRUNCATE)", (error) => error ? reject(error) : settled.close(() => resolve())));
const bytes = readFileSync(path.join(fixture, "kanban.sqlite")).toString("base64");
const claimed = path.join(folder(), "copy");
cpSync(fixture, claimed, { recursive: true });
chmodSync(claimed, 0o700);
for (const name of readdirSync(claimed)) if (name !== "kanban.sqlite") rmSync(path.join(claimed, name), { recursive: true });
const again = new Stores(claimed);
const followUps: Op[] = [...read, { m: "board.setLimits", a: [{ global: 9, perConversation: 9, perAssignee: 9 }], o: { now, expectedRevision: 1 } }, { m: "board.setLimits", a: [{ global: 9, perConversation: 9 }], o: { now } }, { m: "board.createTask", a: [{ title: "Team task", createdBy, boardSlug: "team" }], o: { now } }, { m: "board.createTask", a: [{ title: "Second", createdBy, boardSlug: "TEAM" }], o: { now } }, ...boardOperations(4, 60), ...read];
const results: Outcome[] = [];
for (const op of followUps) results.push(await again.call(op));
const continued = { bytes, ops: followUps, results, after: await dump(claimed) };

writeFileSync(new URL("./board.json", import.meta.url), JSON.stringify({ json, plans, prompts, names, states, classes, sequences, continued }) + "\n");
rmSync(root, { recursive: true });
