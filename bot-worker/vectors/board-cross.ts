// Lets the original and the Rust version take turns on the same state folder
// and compares every answer, file and row with a folder only the original
// used; then lets both write at the same time.
//   cargo build -p tb-board --example board_driver
//   npx tsx bot-worker/vectors/board-cross.ts <board_driver> [seeds] [operations]
import { spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";

import { Stores, boardOperations, canonical, dump, dumpDatabase, mask, mutate, random, type Op, type Outcome } from "./board-lib.js";

const [driver, seeds = "12", operations = "150"] = process.argv.slice(2);
if (!driver) throw new Error("usage: board-cross.ts <board_driver> [seeds] [operations]");
const root = mkdtempSync(path.join(tmpdir(), "tb-board-cross-"));

class Rust {
  private readonly child = spawn(driver!, [], { stdio: ["pipe", "pipe", "inherit"] });
  private readonly waiting = new Map<number, (out: Outcome) => void>();
  private next = 0;
  constructor() {
    createInterface({ input: this.child.stdout }).on("line", (line) => {
      const { id, out } = JSON.parse(line) as { id: number; out: Outcome };
      this.waiting.get(id)!(out);
      this.waiting.delete(id);
    });
  }
  /** `fresh` starts with new stores, as a restarted worker does. */
  call(dir: string, op: Op, fresh = false): Promise<Outcome> {
    const id = this.next++;
    return new Promise((resolve) => {
      this.waiting.set(id, resolve);
      this.child.stdin.write(`${JSON.stringify({ id, dir, op, fresh })}\n`);
    });
  }
  end(): void { this.child.stdin.end(); }
}

const folder = (name: string): string => { const dir = path.join(root, name); mkdirSync(dir, { mode: 0o700 }); return dir; };
const fail = (message: string): never => { console.error(message); process.exit(1); };
const same = (where: string, expected: string, actual: string): void => {
  if (expected === actual) return;
  let at = 0;
  while (expected[at] === actual[at]) at += 1;
  fail(`${where} differs at ${at}\n  original: ${expected.slice(Math.max(0, at - 200), at + 300)}\n  mixed:    ${actual.slice(Math.max(0, at - 200), at + 300)}`);
};
const times = (text: string): string => text.replace(/"(createdAt|updatedAt)":"20[^"]*"/g, '"$1":"*"');

/** Mini Bus and crew operations; their times are the clock's. */
function otherOperations(seed: number, count: number): Op[] {
  const next = random(seed);
  const pick = <T>(items: readonly T[]): T => items[Math.floor(next() * items.length)]!;
  const chat = () => pick([-100, 7, 12]), name = () => pick(["ann", "Bob", "cy", "bad name", ""]);
  const stamp = "2026-01-02T03:04:05.678Z";
  const run = () => pick(["r1", "r2", "r3"]);
  const stage = () => ({ [pick(["decomposition", "research", "review"])]: { status: pick(["running", "completed"]), updatedAt: stamp, ...(next() < 0.5 ? { output: "o", findings: ["f"] } : {}) } });
  const make: (() => Op)[] = [
    () => ({ m: "mini.upsertPeer", a: [{ name: name(), chatId: chat(), conversationKey: `k${Math.floor(next() * 3)}`, ...(next() < 0.5 ? { messageThreadId: 4 } : {}) }] }),
    () => ({ m: pick(["mini.setChain", "mini.setParallel"]), a: [chat(), [name(), name()]] }), () => ({ m: "mini.setVerifier", a: [chat(), pick([null, name()])] }), () => ({ m: "mini.setRole", a: [chat(), pick(["writer", "analyst", "reviewer"]), name()] }),
    () => ({ m: "mini.removePeer", a: [chat(), name()] }), () => ({ m: "mini.getGroup", a: [chat()] }), () => ({ m: "mini.getPeer", a: [chat(), name()] }),
    () => ({ m: "crew.create", a: [{ runId: run(), workflow: "research-report", status: "running", currentStage: "decomposition", coordinator: "main", chatId: 1, userId: 2, locale: "en", originalPrompt: "p", createdAt: stamp, updatedAt: stamp, stages: {} }] }),
    () => ({ m: "crew.update", a: [run(), { ...(next() < 0.5 ? { stages: stage() } : { merge: stage() }), set: { currentStage: pick(["research", "review"]), ...(next() < 0.3 ? { status: pick(["completed", "running", "failed"]), lastError: "x" } : {}) }, ...(next() < 0.2 ? { remove: ["lastError"] } : {}) }] }),
    () => ({ m: "crew.load", a: [run()] }),
  ];
  return Array.from({ length: count }, () => pick(make)());
}

/** Boards from before SQLite, which whoever comes first has to import. */
function legacyBoard(seed: number): string {
  const next = random(seed);
  const stamp = "2025-12-01T00:00:00.000Z";
  const tasks = Array.from({ length: 1 + Math.floor(next() * 5) }, (_, index) => {
    const running = next() < 0.3;
    return {
      id: `B${index + 1}`, title: `Old ${index}`, status: running ? "running" : next() < 0.5 ? "todo" : "done", createdAt: stamp, updatedAt: stamp, createdBy: { chatId: 1, userId: 2, conversationKey: "old" },
      ...(next() < 0.5 ? { labels: ["a", " a", "b"], keep: { z: 1, "2": 1, "1": 2 } } : {}), ...(index && next() < 0.5 ? { dependencies: [`b${index}`] } : {}), runs: running ? [{ id: `R${index + 1}`, status: "running", startedAt: stamp, attempt: 2, costUsd: 0.1 }] : [],
      ...(next() < 0.3 ? { checklist: [{ id: "c1", text: "step", done: true, createdAt: stamp, completedAt: stamp }], artifacts: [{ kind: "file", value: "/tmp/a" }] } : {}),
    };
  });
  return JSON.stringify({ schemaVersion: 1, limits: { global: 5, perAssignee: 3, perConversation: 3 }, tasks }, null, 2);
}

const rust = new Rust();
let answers = 0, good = 0;
for (let seed = 100; seed < 100 + Number(seeds); seed += 1) {
  const [alone, mixed] = [folder(`alone-${seed}`), folder(`mixed-${seed}`)];
  if (seed % 3 === 0) for (const dir of [alone, mixed]) writeFileSync(path.join(dir, "board.json"), legacyBoard(seed), { mode: 0o600 });
  const original = new Stores(alone);
  let turns = new Stores(mixed);
  const next = random(seed);
  const ops = [...boardOperations(seed, Number(operations)), ...otherOperations(seed, Number(operations))];
  // Runs of one side, so that each also finds its own earlier state.
  let rusty = next() < 0.5;
  for (const [index, op] of ops.entries()) {
    if (next() < 0.4) rusty = !rusty;
    const expected = await original.call(op);
    const fresh = next() < 0.05;
    if (fresh && !rusty) turns = new Stores(mixed);
    const actual = rusty ? await rust.call(mixed, op, fresh) : await turns.call(op);
    const clean = (value: Outcome) => op.m.startsWith("board.") ? canonical(value) : times(canonical(value));
    same(`seed ${seed} step ${index} (${rusty ? "Rust" : "original"}) ${JSON.stringify(op)}`, clean(expected), clean(actual));
    answers += 1;
    if ("ok" in expected) good += 1;
  }
  same(`seed ${seed} stored state`, mask(JSON.stringify(await dump(alone))), mask(JSON.stringify(await dump(mixed))));
}
console.log(`${answers} answers equal (${good} successful) and all stored state equal`);

// JSON.parse: the same values, key order and error texts for damaged files.
{
  const stores = new Stores(folder("json"));
  const next = random(7);
  const seedTexts = [legacyBoard(1), legacyBoard(2), '{"b":1,"10":2,"a":{"2":[],"1":null},"-1":0,"01":1}', '[1,-0,0.5,1e3,1E-2,-1.25e+2,true,false,null,"x"]', '  {"a" : [ {"b":"\\u4f60\\ud83d\\ude00\\n\\"/\\\\"} , 2 ] }\n', '{"title":"你好，世界😀","list":["a","b"]}'];
  for (let count = 0; count < 20_000; count += 1) {
    let text = seedTexts[Math.floor(next() * seedTexts.length)]!;
    if (text.length > 200 && next() < 0.8) { const at = Math.floor(next() * text.length); text = text.slice(at, at + 90).toWellFormed(); }
    for (let change = 0; change < 1 + next() * 2; change += 1) text = mutate(next, text);
    const op: Op = { m: "json.parse", a: [text] };
    // Half an emoji (in a value, or in the excerpt of an error) is U+FFFD in Rust, as in any UTF-8 output.
    const whole = (outcome: unknown) => JSON.stringify(outcome, (_, value: unknown) => typeof value === "string" ? value.toWellFormed().replace(/\\ud[89a-f][0-9a-f]{2}/g, "\ufffd") : value);
    same(`JSON.parse of ${JSON.stringify(text)}`, whole(await stores.call(op)), whole(await rust.call("json", op)));
  }
  console.log("20000 damaged JSON texts: equal values and errors");
}

// Both processes write one database at the same time. It exists already: only
// the real file mutex, not the one in pending.rs, lets them create it together.
for (let round = 0; round < 5; round += 1) {
  const dir = folder(`together-${round}`);
  const [first, second] = [new Stores(dir), new Stores(dir)];
  await first.call({ m: "board.getLimits", a: [] });
  const createdBy = { chatId: 1, userId: 2, conversationKey: "c1" };
  const count = 40;
  const outcomes = await Promise.all(Array.from({ length: count }, (_, index) => {
    const op: Op = { m: "board.createTask", a: [{ title: `T${index}`, createdBy }], o: { now: Date.parse("2026-01-01T00:00:00Z") + index } };
    return index % 2 ? rust.call(dir, op) : (index % 4 ? first : second).call(op);
  }));
  const failed = outcomes.filter((outcome) => "error" in outcome);
  if (failed.length) fail(`together: ${JSON.stringify(failed[0])}`);
  const ids = new Set(outcomes.map((outcome) => ((outcome as { ok: { id: string } }).ok).id));
  const stored = await dumpDatabase(path.join(dir, "kanban.sqlite"));
  if (ids.size !== count || (stored["rows tasks"] as unknown[]).length !== count || (stored["rows events"] as unknown[]).length !== count) fail(`together: ${ids.size} ids`);
  const claims = await Promise.all(Array.from({ length: 6 }, (_, index) => { const op: Op = { m: "board.startTask", a: ["B1"] }; return index % 2 ? rust.call(dir, op) : first.call(op); }));
  if (claims.filter((outcome) => "ok" in outcome).length !== 1) fail(`together: B1 started ${JSON.stringify(claims.map((outcome) => "ok" in outcome))}`);
}
console.log("5 rounds of writing at the same time: no lost, double or failed write");
rust.end();
rmSync(root, { recursive: true });
