import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmod, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BotManager } from "../src/hub/bot-manager.js";
import { HubServer } from "../src/hub/server.js";
import { bringsNativeWorker, chosenWorker, findNativeWorker, nativeWorkerName, startWorker } from "../src/hub/worker-process.js";

const native = path.resolve("tests/fixtures/native-worker.mjs"), node = path.resolve("tests/fixtures/managed-bot-worker.mjs");
let root: string;
beforeEach(async () => { root = await mkdtemp(path.join(os.tmpdir(), "native-worker-")); });
afterEach(async () => { await rm(root, { recursive: true, force: true }); });

describe("choice of the Bot worker", () => {
  it("prefers the native worker and lets an operator keep a host or one Bot on Node", async () => {
    const file = path.join(root, "worker-runtime.json");
    expect(chosenWorker(root, "client_a", {})).toBe("native");
    await writeFile(file, JSON.stringify({ bots: { client_a: "node" } }));
    expect([chosenWorker(root, "client_a", {}), chosenWorker(root, "client_b", {})]).toEqual(["node", "native"]);
    await writeFile(file, JSON.stringify({ default: "node", bots: { client_a: "native" } }));
    expect([chosenWorker(root, "client_a", {}), chosenWorker(root, "client_b", {})]).toEqual(["native", "node"]);
    expect(chosenWorker(root, "client_a", { TAROBOT_BOT_WORKER: "node" })).toBe("node");
    for (const damaged of ["{", '{"default":"rust"}', "[]"]) {
      await writeFile(file, damaged);
      expect(chosenWorker(root, "client_a", {})).toBe("node");
    }
  });
  it("finds a packaged worker for this computer and ignores a missing one", async () => {
    const entrypoint = path.join(root, "dist", "src", "index.js");
    expect([findNativeWorker(entrypoint, {}), bringsNativeWorker(entrypoint, {})]).toEqual([undefined, false]);
    const directory = path.join(root, "dist", "native", `${process.platform}-${process.arch}`);
    await mkdir(directory, { recursive: true });
    expect([findNativeWorker(entrypoint, {}), bringsNativeWorker(entrypoint, {})]).toEqual([undefined, true]);
    const file = path.join(directory, nativeWorkerName());
    await writeFile(file, ""); await chmod(file, 0o755);
    expect(findNativeWorker(entrypoint, {})).toBe(file);
    expect(findNativeWorker(entrypoint, { TAROBOT_WORKER_BINARY: path.join(root, "absent") })).toBeUndefined();
  });
});

// The stand-in is a script with a `#!` line, which Windows cannot start.
describe.skipIf(process.platform === "win32")("native Bot worker", () => {
  const start = (mode = "") => startWorker({ entrypoint: node, nativeWorker: native, args: [], env: { PATH: process.env.PATH, TAROCUB_FIXTURE_NATIVE: mode } });
  const messages = (child: ReturnType<typeof start>) => { const seen: { type: string; text?: string }[] = []; child.on("message", value => seen.push(value as { type: string })); return seen; };

  it("exchanges messages, skips anything that is not one and reports a closed channel", async () => {
    const child = start("noise"), seen = messages(child), order: string[] = [];
    child.on("disconnect", () => order.push("disconnect")); child.on("exit", code => order.push(`exit ${code}`));
    expect(child.connected).toBe(true);
    const text = "第一行\n第二行 \u2028 🐦";
    await new Promise<void>((resolve, reject) => child.send({ type: "echo", text }, error => error ? reject(error) : resolve()));
    await vi.waitFor(() => expect(seen).toEqual([{ type: "echoed", text }]), 10_000);
    child.send({ type: "shutdown.now" });
    await vi.waitFor(() => expect(order).toEqual(["disconnect", "exit 0"]), 10_000);
    expect(child.connected).toBe(false);
    expect(await new Promise(resolve => child.send({ type: "echo" }, resolve))).toMatchObject({ code: "ERR_IPC_CHANNEL_CLOSED" });
  });
  it("delivers the last message before the exit", async () => {
    for (let round = 0; round < 5; round++) {
      const child = start("last-words"), order: string[] = [];
      child.on("message", value => order.push(`${(value as { type: string }).type} ${(value as { text: string }).text.length}`));
      await new Promise<void>(resolve => child.once("exit", code => { order.push(`exit ${code}`); resolve(); }));
      expect(order).toEqual(["last 200000", "exit 75"]);
    }
  });
  it("ends the worker when the Hub lets go of the channel", async () => {
    const child = start();
    const exit = new Promise(resolve => child.once("exit", resolve));
    child.disconnect();
    expect(await exit).toBe(0);
  });
  it("gives every worker a process group of its own", async () => {
    const stateDir = path.join(root, "bot"); await mkdir(stateDir);
    await writeFile(path.join(stateDir, "config.json"), "{}"); await writeFile(path.join(stateDir, "gateway.key"), "synthetic");
    const env = { PATH: process.env.PATH }, args = ["gateway", "run", "--state-dir", stateDir, "--bot-id", "client_a", "--hub-url", "ws://127.0.0.1:9"];
    for (const child of [start(), startWorker({ entrypoint: path.resolve("tests/fixtures/idle-worker.mjs"), args, env })]) {
      const exit = new Promise(resolve => child.once("exit", resolve));
      expect(Number(execFileSync("ps", ["-o", "pgid=", "-p", String(child.pid)], { encoding: "utf8" }))).toBe(child.pid);
      child.kill("SIGKILL"); await exit;
    }
  });
  it("reports a program that cannot be started", async () => {
    const child = startWorker({ entrypoint: node, nativeWorker: path.join(root, "absent"), args: [], env: {} });
    const error = await new Promise<NodeJS.ErrnoException>(resolve => child.once("error", resolve));
    expect([error.code, child.pid]).toEqual(["ENOENT", undefined]);
  });
});

describe.skipIf(process.platform === "win32")("Bots on the native worker", () => {
  let hub: HubServer, manager: BotManager | undefined;
  const spec = { requestId: "create_once", name: "研究助手", engine: "codex" as const, model: "gpt-6-astra", effort: "high" as const, workspace: "" };
  const open = (mode = "", nativeWorker: string | null = native, watchCli = false, entrypoint = node) => manager = new BotManager(hub.store, root, { entrypoint, nativeWorker, cliWatch: { enabled: watchCli },
    env: { PATH: process.env.PATH, CODEX_EXECUTABLE: process.execPath, HOME: root, USERPROFILE: root, TAROBOT_MODEL_DISCOVERY: "0", TAROCUB_FIXTURE_NATIVE: mode } }, () => hub.instanceUrl, async () => {});
  const online = async () => (await hub.store.bots("owner"))[0]?.online === 1;
  const starts = async (id: string) => (await readFile(path.join(root, "bots", id, "native-starts.log"), "utf8").catch(() => "")).split("\n").filter(Boolean).map(Number);
  beforeEach(async () => { hub = await HubServer.start({ stateDir: root }); });
  afterEach(async () => { await manager?.close(); manager = undefined; await hub.close(); });

  it("runs, restarts on request and stops through the same control messages", async () => {
    const bots = open(), bot = await bots.create("owner", spec);
    await vi.waitFor(async () => expect(await online()).toBe(true), 10_000);
    const [first] = await starts(bot.id);
    expect(bots.childPids().get(bot.id)).toBe(first);
    expect(await bots.restart(bot.id, "restart_once")).toMatchObject({ ok: true });
    await vi.waitFor(async () => expect(await starts(bot.id)).toHaveLength(2), 10_000);
    expect(bots.childPids().get(bot.id)).toBe((await starts(bot.id))[1]);
    await bots.close();
    expect(bots.shutdownComplete).toBe(true);
  });
  it.each([["unsupported", 1], ["crash", 3]] as const)("goes back to the Node worker when the native one is %s", async (mode, attempts) => {
    const bots = open(mode), bot = await bots.create("owner", spec);
    await vi.waitFor(async () => expect(await online()).toBe(true), 20_000);
    const tried = await starts(bot.id);
    expect(tried).toHaveLength(attempts);
    expect(tried).not.toContain(bots.childPids().get(bot.id));
  }, 30_000);
  it("starts the Node worker when the native one cannot be started or is switched off", async () => {
    const bots = open("", path.join(root, "absent")), bot = await bots.create("owner", spec);
    await vi.waitFor(async () => expect(await online()).toBe(true), 10_000);
    await bots.close();
    const off = open("", null); await off.restore();
    await vi.waitFor(() => expect(off.childPids().get(bot.id)).toBeGreaterThan(0), 10_000);
    expect(await starts(bot.id)).toEqual([]);
  });
  it("notes once that the native program is gone and uses it again when it is back", async () => {
    const file = path.join(root, "worker"), bots = manager = new BotManager(hub.store, root, { entrypoint: node, cliWatch: { enabled: false },
      env: { PATH: process.env.PATH, CODEX_EXECUTABLE: process.execPath, HOME: root, USERPROFILE: root, TAROBOT_MODEL_DISCOVERY: "0", TAROBOT_WORKER_BINARY: file } }, () => hub.instanceUrl, async () => {});
    const notes = async () => { await hub.store.flushAudit(); return hub.store.db.all<{ detail_json: string }>("SELECT detail_json FROM audit_log WHERE kind='bot.worker_fallback'"); };
    const bot = await bots.create("owner", spec);
    await vi.waitFor(async () => expect(await online()).toBe(true), 10_000);
    const pid = bots.childPids().get(bot.id);
    expect(await bots.restart(bot.id, "restart_missing")).toMatchObject({ ok: true });
    await vi.waitFor(() => { expect(bots.childPids().get(bot.id)).toBeGreaterThan(0); expect(bots.childPids().get(bot.id)).not.toBe(pid); }, 10_000);
    expect((await notes()).map(row => JSON.parse(row.detail_json))).toEqual([{ botId: bot.id, exitCode: -1, reason: "missing" }]);
    await vi.waitFor(async () => expect(await online()).toBe(true), 10_000);
    await symlink(native, file);
    expect(await bots.restart(bot.id, "restart_back")).toMatchObject({ ok: true });
    await vi.waitFor(async () => expect(await starts(bot.id)).toEqual([bots.childPids().get(bot.id)]), 10_000);
  }, 40_000);
  // Linux gives such a file to a shell, whose end counts like that of a worker.
  it.skipIf(process.platform === "linux")("starts the Node worker for a damaged native one, which spawn() refuses by throwing", async () => {
    const damaged = path.join(root, "damaged"); await writeFile(damaged, ""); await chmod(damaged, 0o755);
    const bots = open("", damaged); await bots.create("owner", spec);
    await vi.waitFor(async () => expect(await online()).toBe(true), 10_000);
  });
  // Return the chosen codes before running the normal fixture on a later attempt.
  async function exiting(codes: number[], fixture: string) {
    const program = path.join(root, "exiting.mjs");
    await writeFile(program, `#!/usr/bin/env node
import { readFileSync, writeFileSync } from "node:fs";
const file = import.meta.filename + ".json";
const codes = JSON.parse(readFileSync(file, "utf8"));
if (codes.length) {
  const code = codes.shift();
  writeFileSync(file, JSON.stringify(codes));
  process.exit(code);
}
await import(${JSON.stringify(pathToFileURL(fixture).href)});
`, { mode: 0o755 });
    await writeFile(program + ".json", JSON.stringify(codes));
    return program;
  }
  async function retries() {
    await hub.store.flushAudit();
    const rows = await hub.store.db.all<{ detail_json: string }>("SELECT detail_json FROM audit_log WHERE kind='bot.worker_stopped' ORDER BY rowid");
    return rows.map(row => {
      const { exitCode, recentFailures, retryAfterMs } = JSON.parse(row.detail_json);
      return [exitCode, recentFailures, retryAfterMs];
    });
  }
  it("retries four native lock conflicts promptly without spending or resetting the crash budget", async () => {
    const bots = open("", await exiting([1, 73, 73, 73, 73, 1, 1], native));
    const bot = await bots.create("owner", spec);
    await vi.waitFor(async () => expect(await online()).toBe(true), 25_000);
    expect(await retries()).toEqual([
      [1, 1, 1000], [73, 1, 500], [73, 1, 1000], [73, 1, 2000], [73, 1, 2000],
      [1, 2, 2000], [1, 0, 500],
    ]);
    expect(await starts(bot.id)).toEqual([]); // the third real crash switched to Node
  }, 30_000);
  it("counts exit 73 from Node as an ordinary failure", async () => {
    const bots = open("", null, false, await exiting([73], node));
    await bots.create("owner", spec);
    await vi.waitFor(async () => expect(await online()).toBe(true), 10_000);
    expect(await retries()).toEqual([[73, 1, 1000]]);
  });
  it("keeps the native worker while an earlier worker still holds the Bot", async () => {
    const bots = open("locked"), bot = await bots.create("owner", spec);
    await vi.waitFor(async () => expect(await online()).toBe(true), 25_000);
    const tried = await starts(bot.id);
    expect(tried).toHaveLength(4);
    expect(bots.childPids().get(bot.id)).toBe(tried[3]);
  }, 30_000);
  it("is closed only when the end of every worker has been reported", async () => {
    const bots = open("held"), bot = await bots.create("owner", spec);
    await vi.waitFor(async () => expect(await online()).toBe(true), 10_000);
    const child = (bots as unknown as { children: Map<string, ReturnType<typeof startWorker>> }).children.get(bot.id)!;
    process.kill(child.pid!, "SIGKILL");
    await vi.waitFor(() => expect(child.signalCode).toBe("SIGKILL"), { timeout: 10_000, interval: 5 });
    await bots.close();
    expect(bots.shutdownComplete).toBe(true);
  }, 30_000);
  it("ends the engine of a killed worker and leaves background work of a stopped one alone", async () => {
    const bots = open("engine"), bot = await bots.create("owner", spec), started: number[] = [];
    const engines = async (count: number) => { await vi.waitFor(async () => {
      const pids = (await readFile(path.join(root, "bots", bot.id, "native-engine.log"), "utf8")).split("\n").filter(Boolean).map(Number);
      expect(pids).toHaveLength(count); started.splice(0, count, ...pids);
    }, 15_000); return started.slice(-2); };
    const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
    try {
      const [first] = [await engines(2)];
      expect(first.map(alive)).toEqual([true, true]);
      process.kill(bots.childPids().get(bot.id)!, "SIGKILL");
      await vi.waitFor(() => expect(first.map(alive)).toEqual([false, false]), 10_000);
      const second = await engines(4);
      await vi.waitFor(async () => expect(await online()).toBe(true), 10_000);
      expect(await bots.restart(bot.id, "restart_once")).toMatchObject({ ok: true });
      const third = await engines(6);
      expect([...second, ...third].map(alive)).toEqual([true, true, true, true]);
      // A worker killed while the Hub closes is cleaned up before the Hub ends.
      process.kill(bots.childPids().get(bot.id)!, "SIGKILL");
      await bots.close();
      expect([...second, ...third].map(alive)).toEqual([true, true, false, false]);
    } finally { for (const pid of started) if (alive(pid)) process.kill(pid, "SIGKILL"); }
  }, 60_000);
  it("goes back to the Node worker during a CLI update as well", async () => {
    const bots = open("unsupported", native, true), id = `client_${createHash("sha256").update(`owner:${spec.requestId}`).digest("hex").slice(0, 24)}`;
    (bots as unknown as { cliUpdateRespawn: Map<string, string | null> }).cliUpdateRespawn.set(id, null);
    expect((await bots.create("owner", spec)).id).toBe(id);
    await vi.waitFor(async () => expect(await online()).toBe(true), 25_000);
    expect(await starts(id)).toHaveLength(1);
  }, 30_000);
});
