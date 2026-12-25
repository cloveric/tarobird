// Lets the original Agent Bus and crates/bus talk to each other on this
// computer, in every combination, and compares what each caller gets.
// Run: npx tsx bot-worker/vectors/bus-cross.ts <path of the example bus_driver>
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import { promisify } from "node:util";

import { delegateToInstance } from "../../src/bus/bus-client.js";
import { createBusTalkHandler } from "../../src/bus/bus-handler.js";
import { deregisterInstance, listActiveInstances, listRegisteredInstances, pruneStaleInstances, registerInstance } from "../../src/bus/bus-registry.js";
import { createBusServer, startBusServer, stopBusServer } from "../../src/bus/bus-server.js";
import { BusProtocolError } from "../../src/bus/bus-protocol.js";

const driver = process.argv[2]!, root = mkdtempSync(path.join(tmpdir(), "tb-bus-cross-"));
const rust = async (...args: string[]) => (await promisify(execFile)(driver, args, { maxBuffer: 64 << 20 })).stdout;
const bot = (name: string, bus: object) => { const dir = path.join(root, name); mkdirSync(dir, { recursive: true }); writeFileSync(path.join(dir, "config.json"), JSON.stringify({ bus })); return dir; };
const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

// --- the two servers, with the same Bot behind them --------------------------
const cancelled: string[] = [];
const bridge = { handleAuthorizedMessage: async ({ text, abortSignal }: { text: string; abortSignal?: AbortSignal }) => {
  const aborted = new Promise<never>((_resolve, reject) => abortSignal!.addEventListener("abort", () => reject(abortSignal!.reason), { once: true }));
  aborted.catch(() => {});
  if (text.includes("[slow]")) await Promise.race([wait(400), aborted]);
  if (text.includes("[hold]")) await aborted.catch(error => { cancelled.push("typescript"); throw error; });
  if (text.includes("[fail]")) throw new Error("engine failed");
  return { text: text.includes("[large]") ? "长\u{1F600}".repeat(500_000) : `echo: ${text}` };
} };
const caller = bot("caller", { peers: ["typescript", "rust", "strict", "nobody", "wrong"], secret: "caller-secret" });
const peers = { peers: ["caller"], secret: "peer-secret" };
const tsDir = bot("typescript", peers);
const server = createBusServer("typescript", tsDir, createBusTalkHandler({ bridge: bridge as never, stateDir: tsDir, instanceName: "typescript" } as never), "peer-secret");
const tsPort = await startBusServer(server, 0);
await registerInstance(root, "typescript", tsPort, "peer-secret");
const child = spawn(driver, ["serve", bot("rust", peers), "rust"], { stdio: ["pipe", "pipe", "inherit"] });
const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
const rustPort = JSON.parse((await lines.next()).value).port as number;
void (async () => { for (let line; !(line = await lines.next()).done;) if (JSON.parse(line.value).cancelled) cancelled.push("rust"); })();

// --- the two callers ----------------------------------------------------------
type Call = (target: string, prompt: string, timeoutMs?: number, cancelAfterMs?: number) => Promise<Record<string, unknown>>;
const callers: Record<string, Call> = {
  typescript: async (target, prompt, timeoutMs, cancelAfterMs) => {
    const stop = new AbortController();
    if (cancelAfterMs) setTimeout(() => stop.abort(), cancelAfterMs);
    try {
      const answer = await delegateToInstance({ fromInstance: "caller", targetInstance: target, prompt, depth: 0, stateDir: caller, abortSignal: stop.signal, ...(timeoutMs ? { timeoutMs } : {}) });
      return { text: answer.text, from: answer.fromInstance };
    } catch (error) {
      assert(error instanceof BusProtocolError);
      return { code: error.code, message: error.message, retryable: error.retryable };
    }
  },
  rust: async (target, prompt, timeoutMs, cancelAfterMs) => JSON.parse(await rust("delegate", caller, "caller", target, prompt, ...(timeoutMs ? [String(timeoutMs)] : []), ...(cancelAfterMs ? [String(cancelAfterMs)] : []))),
};
let checks = 0;
/** The same call in all four combinations gives the same, but for the names. */
async function same(what: string, prompt: string, timeoutMs?: number, cancelAfterMs?: number): Promise<Record<string, unknown>> {
  const results = [];
  for (const [from, call] of Object.entries(callers)) for (const target of ["typescript", "rust"]) {
    const result = await call(target, prompt, timeoutMs, cancelAfterMs);
    results.push({ from, target, text: JSON.stringify(result).replaceAll(target, "<peer>").replace(/port \d+|:\d{4,5}/g, "<port>") });
  }
  for (const result of results) assert.equal(result.text, results[0]!.text, `${what}: ${result.from} -> ${result.target}`);
  checks += results.length;
  return JSON.parse(results[0]!.text);
}

try {
  assert.deepEqual(await same("a task", "你好 \"\\\u2028\n<b>\u{1F600}"), { text: "echo: 你好 \"\\\u2028\n<b>\u{1F600}", from: "<peer>" });
  assert.equal((await same("a large answer", "[large]")).text, "长\u{1F600}".repeat(500_000));
  await same("a large task", "x".repeat(200_000));
  assert.equal((await same("a task over the limit", "x".repeat(300_000))).code !== undefined, true);
  console.log("failed turn", await same("a failed turn", "[fail]"));
  console.log("deadline", await same("a deadline", "[slow]", 100));
  console.log("cancelled", await same("a cancelled task", "[hold]", 5000, 300));
  for (let left = 100; cancelled.length < 4 && left; left--) await wait(20);
  assert.deepEqual(cancelled.toSorted(), ["rust", "rust", "typescript", "typescript"]);

  // Twelve callers of both kinds at once: eight are admitted, the others wait.
  for (const target of ["typescript", "rust"]) {
    const answers = await Promise.all(Array.from({ length: 12 }, (_, index) => callers[index % 2 ? "rust" : "typescript"]!(target, `[slow] ${index}`)));
    answers.forEach((answer, index) => assert.deepEqual(answer, { text: `echo: [slow] ${index}`, from: target }));
    checks += answers.length;
  }

  // Refusals: not a peer, unknown, a secret that is no longer valid.
  for (const name of ["typescript", "rust"]) bot(name, { peers: ["somebody"], secret: "peer-secret" });
  console.log("not allowed", await same("not a peer", "x"));
  for (const name of ["typescript", "rust"]) bot(name, { peers: ["caller"], secret: "another-secret" });
  assert.equal((await same("a secret changed after the start", "x")).text, "echo: x");
  await registerInstance(root, "typescript", tsPort, "wrong"); await registerInstance(root, "rust", rustPort, "wrong");
  console.log("wrong secret", await same("a wrong secret", "x"));
  await registerInstance(root, "typescript", tsPort, "peer-secret"); await registerInstance(root, "rust", rustPort, "peer-secret");
  for (const target of ["stranger", "nobody"]) {
    const [mine, theirs] = [await callers.rust!(target, "x"), await callers.typescript!(target, "x")];
    assert.deepEqual(mine, theirs);
    console.log(target, mine);
    checks += 2;
  }

  // One registry for both, written at the same time.
  const shared = path.join(root, "shared"), names = Array.from({ length: 16 }, (_, index) => `bot-${index}`);
  mkdirSync(shared);
  await Promise.all(names.map((name, index) => index % 2 ? rust("register", shared, name, String(20_000 + index), "s") : registerInstance(shared, name, 20_000 + index, "s")));
  const listed = await listRegisteredInstances(shared);
  assert.deepEqual(listed.map(item => item.name).toSorted(), names.toSorted());
  const fields = (items: { name: string; port: number; pid: number; secret: string }[]) => items.map(({ name, port, pid, secret }) => ({ name, port, pid, secret }));
  assert.deepEqual(JSON.parse(await rust("list", shared)).registered, fields(listed));
  await Promise.all(names.slice(0, 8).map((name, index) => index % 2 ? deregisterInstance(shared, name) : rust("deregister", shared, name)));
  assert.deepEqual((await listRegisteredInstances(shared)).map(item => item.name).toSorted(), names.slice(8).toSorted());
  // Both write the same text for the same content.
  const file = path.join(shared, ".bus-registry.json"), strip = (text: string) => text.replace(/"pid": \d+/g, "pid").replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, "time");
  for (const name of names.slice(8)) await deregisterInstance(shared, name);
  await registerInstance(shared, "only", 20_100, "s");
  const theirs = strip(readFileSync(file, "utf8"));
  await rust("register", shared, "only", "20100", "s");
  assert.equal(strip(readFileSync(file, "utf8")), theirs);
  checks += 4;

  // Each sees the other's running Bot, and prunes only the one that is gone.
  assert.deepEqual(JSON.parse(await rust("list", root)).active, fields(await listActiveInstances(root)));
  assert.deepEqual((await listActiveInstances(root)).map(item => [item.name, item.port]).toSorted(), [["rust", rustPort], ["typescript", tsPort]]);
  for (const prune of [async () => JSON.parse(await rust("prune", root)).removed as number, async () => await pruneStaleInstances(root)]) {
    // The driver has ended by the time its registration is looked at.
    await rust("register", root, "gone", "9", "s");
    assert.equal(await prune(), 1);
    assert.deepEqual((await listRegisteredInstances(root)).map(item => item.name).toSorted(), ["rust", "typescript"]);
  }
  checks += 4;
  child.stdin.end();
  await new Promise(resolve => child.once("exit", resolve));
  assert.equal(child.exitCode, 0);
  assert.deepEqual((await listRegisteredInstances(root)).map(item => item.name), ["typescript"]);
  console.log(`${checks} checks between the original and crates/bus passed`);
} finally {
  child.kill();
  await stopBusServer(server);
  rmSync(root, { recursive: true, force: true });
}
