import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import os from "node:os";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BotManager } from "../src/hub/bot-manager.js";
import { HubServer } from "../src/hub/server.js";
import { installedWorker } from "../src/host-cli/standalone-worker.js";

vi.mock("../src/host-cli/standalone-worker.js", async original => ({
  ...await original<typeof import("../src/host-cli/standalone-worker.js")>(), standalonePackage: true, installedWorker: vi.fn(),
}));

// This stand-in uses a Unix shebang. The installed package smoke additionally
// inspects the live Rust PID on the target OS.
describe.skipIf(process.platform === "win32")("standalone Bot policy", () => {
  let root: string, hub: HubServer, manager: BotManager;
  const native = path.resolve("tests/fixtures/native-worker.mjs");
  const spec = { requestId: "once", name: "Fixture", engine: "codex" as const, model: "", effort: "" as const, workspace: "" };
  beforeEach(async () => {
    root = await mkdtemp(path.join(os.tmpdir(), "cli-rust-"));
    hub = await HubServer.start({ stateDir: root });
    await writeFile(path.join(root, "worker-runtime.json"), '{"default":"node"}');
    vi.mocked(installedWorker).mockReset().mockReturnValue(native);
  });
  afterEach(async () => {
    await manager?.close();
    await hub.close();
    await rm(root, { recursive: true, force: true });
  });
  function open(mode: string) {
    manager = new BotManager(hub.store, root, {
      entrypoint: path.resolve("tests/fixtures/managed-bot-worker.mjs"), nativeWorker: null, cliWatch: { enabled: false },
      env: { PATH: process.env.PATH, HOME: root, CODEX_EXECUTABLE: process.execPath, TAROBOT_MODEL_DISCOVERY: "0",
        TAROBOT_BOT_WORKER: "node", TAROBOT_WORKER_BINARY: "/absent", TAROCUB_FIXTURE_NATIVE: mode },
    }, () => hub.instanceUrl, async () => {});
    return manager;
  }
  it.each([["locked", 4], ["unsupported", 2], ["crash", 4]] as const)("retries %s using only Rust", async (mode, attempts) => {
    const bot = await open(mode).create("owner", spec);
    const starts = async () => (await readFile(path.join(root, "bots", bot.id, "native-starts.log"), "utf8").catch(() => "")).trim().split("\n").filter(Boolean);
    await vi.waitFor(async () => expect((await starts()).length).toBeGreaterThanOrEqual(attempts), 20000);
    if (mode === "locked") {
      // native-worker.mjs appends a trailing newline, so split().length is
      // already 2 on launch one. Exactly three owners report 73 before ready.
      await vi.waitFor(async () => expect((await hub.store.bots("owner"))[0]?.online).toBe(1), 10000);
      const pids = (await starts()).map(Number);
      expect(pids).toHaveLength(4);
      expect(manager.childPids().get(bot.id)).toBe(pids[3]);
      await hub.store.flushAudit();
      const stops = await hub.store.db.all<{ detail_json: string }>("SELECT detail_json FROM audit_log WHERE kind='bot.worker_stopped' ORDER BY rowid");
      expect(stops.map(row => {
        const { exitCode, recentFailures, retryAfterMs } = JSON.parse(row.detail_json);
        return [exitCode, recentFailures, retryAfterMs];
      })).toEqual([[73, 0, 500], [73, 0, 1000], [73, 0, 2000]]);
    } else expect((await hub.store.bots("owner"))[0]?.online).toBe(0);
    await hub.store.flushAudit();
    expect(await hub.store.db.all("SELECT * FROM audit_log WHERE kind='bot.worker_fallback'")).toEqual([]);
  }, 35000);
  it("leaves the Bot offline on a missing worker", async () => {
    vi.mocked(installedWorker).mockImplementation(() => { throw new Error("standalone_worker_missing"); });
    const bot = await open("").create("owner", spec);
    expect(manager.childPids().has(bot.id)).toBe(false);
    expect(installedWorker).toHaveBeenCalled();
    await expect(manager.restart(bot.id)).resolves.toMatchObject({ ok: false, error: "operation_failed" });
    expect(manager.childPids().has(bot.id)).toBe(false);
  });
});
