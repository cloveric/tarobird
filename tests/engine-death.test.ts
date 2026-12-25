import { copyFile, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, it, vi } from "vitest";

import { AntigravityAcpAdapter } from "../src/codex/antigravity-acp-adapter.js";
import { ProcessAntigravityAdapter } from "../src/codex/antigravity-adapter.js";
import { CodexAppServerAdapter } from "../src/codex/app-server-adapter.js";
import { ProcessCodexAdapter } from "../src/codex/process-adapter.js";
import type { CodexUserMessageInput } from "../src/codex/adapter.js";

type Engine = { sendUserMessage(sessionId: string, input: CodexUserMessageInput): Promise<unknown>; destroy?(): unknown };
let root = "", adapter: Engine | undefined;
const pids: number[] = [];
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
afterEach(async () => {
  await adapter?.destroy?.();
  for (const pid of pids.splice(0)) if (alive(pid)) process.kill(pid, "SIGKILL");
  await rm(root, { recursive: true, force: true });
});

// Its shell has a process group of its own and goes to init: nothing else would end the command.
it.skipIf(process.platform === "win32").each<[string, (executable: string, env: NodeJS.ProcessEnv) => Engine, string?]>([
  ["codex app-server", (executable, env) => new CodexAppServerAdapter(executable, root, { childEnv: env })],
  ["codex exec", (executable, env) => new ProcessCodexAdapter(executable, env, undefined, undefined, undefined, undefined, root)],
  ["agy acp", (executable, env) => new AntigravityAcpAdapter(executable, { childEnv: env, configPath: path.join(root, "config.json"), workspacePath: root })],
  ["agy on the print runtime", (executable, env) => new ProcessAntigravityAdapter(executable, env, undefined, undefined, path.join(root, "config.json"), root)],
  ["the agy of a /goal", (executable, env) => new ProcessAntigravityAdapter(executable, env, undefined, undefined, path.join(root, "config.json"), root), "/goal hello"],
])("a running command ends when %s dies", async (_name, create, text = "hello") => {
  root = await mkdtemp(path.join(os.tmpdir(), "engine-death-"));
  const executable = path.join(root, "engine");
  await copyFile(new URL("./fixtures/dying-engine.sh", import.meta.url), executable);
  await writeFile(path.join(root, "config.json"), JSON.stringify({ engine: "antigravity", approvalMode: "bypass" }));
  adapter = create(executable, { PATH: "/usr/bin:/bin", HOME: root, CODEX_HOME: root });
  const turn = adapter.sendUserMessage("tarobot-1", { text, files: [], onEngineEvent: () => undefined });
  turn.catch(() => undefined);
  const [engine, command] = await vi.waitFor(async () => {
    const line = (await readFile(path.join(root, "pids"), "utf8")).trim();
    return line.split(" ").map(Number) as [number, number];
  }, { timeout: 10_000 });
  pids.push(engine, command);
  await new Promise(resolve => setTimeout(resolve, 1_500));
  expect(alive(command)).toBe(true);
  process.kill(engine, "SIGKILL");
  await expect(turn).rejects.toThrow();
  await vi.waitFor(() => expect(alive(command)).toBe(false), { timeout: 5_000 });
}, 30_000);
