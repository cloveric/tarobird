import type { ChildProcess, SpawnOptions } from "node:child_process";
import { EventEmitter } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import { expect, it, vi } from "vitest";

import { failedTurnUsage } from "../src/codex/adapter.js";
import { OmpRpcAdapter } from "../src/codex/omp-rpc-adapter.js";
import { OMP_TITLE_ARGS, openOmpTitle } from "../src/codex/omp-title.js";
import { sideCanWriteTitle } from "../src/gateway/conversation-title.js";

const TITLE = '{"title":"Backup drive"}';
const reply = (extra: Record<string, unknown> = {}) => ({
  role: "assistant", content: [{ type: "text", text: TITLE }], stopReason: "stop",
  usage: { input: 80, output: 20, cacheRead: 40, cacheWrite: 0, totalTokens: 140, cost: { total: 0.001 } }, ...extra,
});
const USAGE = { inputTokens: 80, outputTokens: 20, cachedTokens: 40, costUsd: 0.001 };
type Command = Record<string, unknown> & { id: string; type: string };
type Process = EventEmitter & { pid: number; exitCode: number | null; args: string[]; options: SpawnOptions; received: Command[]; send(frame: Record<string, unknown>): void; exit(): void };
const finish = (process: Process, ...messages: unknown[]) => {
  for (const message of messages) process.send({ type: "message_end", message });
  process.send({ type: "agent_end" });
};

/** An OMP that is ready at once, knows one model and answers a prompt with `onPrompt`. */
function omp(onPrompt: (process: Process) => void = process => finish(process, reply()), fake: { silent?: boolean; refuses?: boolean } = {}) {
  const processes: Process[] = [];
  const spawnFn = (_command: string, args: string[], options: SpawnOptions): ChildProcess => {
    const stdin = new PassThrough(), stdout = new PassThrough();
    const process: Process = Object.assign(new EventEmitter(), {
      pid: 100 + processes.length, exitCode: null as number | null, stdin, stdout, stderr: new PassThrough(), args, options, received: [] as Command[],
      send: (frame: Record<string, unknown>) => { stdout.write(`${JSON.stringify(frame)}\n`); },
      exit: () => { if (process.exitCode !== null) return; process.exitCode = 0; process.emit("exit", 0, null); process.emit("close", 0, null); },
    });
    let buffer = "";
    stdin.on("data", (chunk: Buffer) => {
      buffer += chunk.toString("utf8");
      for (let end = buffer.indexOf("\n"); end >= 0; end = buffer.indexOf("\n")) {
        const command = JSON.parse(buffer.slice(0, end)) as Command;
        buffer = buffer.slice(end + 1);
        process.received.push(command);
        const known = command.type !== "set_model" || command.modelId === "known";
        process.send({ id: command.id, type: "response", command: command.type, success: known, ...(known ? { data: {} } : { error: "Model not found" }) });
        if (command.type === "prompt") onPrompt(process);
      }
    });
    processes.push(process);
    setImmediate(() => {
      // What OMP does with an option it does not know.
      if (fake.refuses) process.exit();
      else if (!fake.silent) process.send({ type: "ready", protocolVersion: 2, supportedProtocolVersions: [1, 2], maxFrameBytes: 1 << 20, maxReassembledFrameBytes: 1 << 26 });
    });
    return process as unknown as ChildProcess;
  };
  const killProcessTreeFn = vi.fn((pid: number | undefined) => { processes.find(process => process.pid === pid)?.exit(); });
  const open = (extra: { model?: { provider: string; modelId: string }; signal?: AbortSignal } = {}) => openOmpTitle({
    launch: { command: "omp", args: [] }, cwd: "/synthetic/workspace", env: { PATH: "/synthetic/bin" }, spawnFn, killProcessTreeFn, ...extra,
  });
  return { processes, spawnFn, killProcessTreeFn, open, alive: () => processes.filter(process => process.exitCode === null).length };
}
const never = () => new AbortController().signal;
const reason = (promise: Promise<unknown>) => promise.then(() => undefined, (error: unknown) => error);
const sent = (process: Process) => process.received.map(command => command.type).filter(type => type !== "negotiate_protocol");

it("asks one question in a process with nothing loaded", async () => {
  const f = omp(), title = await f.open({ model: { provider: "prov", modelId: "known" } }), [process] = f.processes as [Process];
  expect(OMP_TITLE_ARGS).toEqual(["--no-session", "--no-tools", "--no-extensions", "--no-skills", "--no-rules", "--no-context-files", "--no-title", "--no-lsp", "--thinking=low"]);
  expect(process.args).toEqual(["--mode", "rpc", ...OMP_TITLE_ARGS, "--system-prompt", expect.stringMatching(/^[A-Za-z .]+$/)]);
  expect(process.options).toMatchObject({ cwd: "/synthetic/workspace", env: { PATH: "/synthetic/bin" } });
  // The model has not been asked anything yet, and it was chosen by its exact name.
  expect(sent(process)).toEqual(["set_model"]);
  expect(process.received.at(-1)).toMatchObject({ provider: "prov", modelId: "known", thinkingLevel: "low" });
  await expect(title.ask("the excerpts", never())).resolves.toEqual({ text: TITLE, usage: USAGE });
  expect(sent(process)).toEqual(["set_model", "prompt"]);
  expect(process.received.at(-1)).toMatchObject({ message: "the excerpts" });
  await expect(title.ask("again", never())).rejects.toThrow("failed");
  await title.dispose(); await title.dispose();
  expect(f.alive()).toBe(0);
});

it("refuses a tool, a retry, another model and anything but one finished answer, and keeps the cost", async () => {
  for (const [onPrompt, cost] of [
    [(process: Process) => { process.send({ type: "message_end", message: reply() }); process.send({ type: "tool_execution_start", toolName: "read" }); }, USAGE],
    [(process: Process) => process.send({ type: "message_update", assistantMessageEvent: { type: "toolcall_start" } }), undefined],
    [(process: Process) => process.send({ type: "auto_retry_start", attempt: 1 }), undefined],
    [(process: Process) => process.send({ type: "retry_fallback_applied", to: "other" }), undefined],
    [(process: Process) => finish(process, reply({ stopReason: "length" })), USAGE],
    [(process: Process) => finish(process, reply({ content: [{ type: "toolCall", id: "1", name: "read", arguments: {} }] })), USAGE],
    [(process: Process) => finish(process, reply(), reply()), { inputTokens: 160, outputTokens: 40, cachedTokens: 80, costUsd: 0.002 }],
    [(process: Process) => finish(process), undefined],
    [(process: Process) => process.exit(), undefined],
  ] as const) {
    const f = omp(onPrompt), title = await f.open(), error = await reason(title.ask("x", never()));
    expect(error).toMatchObject({ message: "failed" });
    expect(failedTurnUsage(error)).toEqual(cost);
    await title.dispose();
    expect(f.alive()).toBe(0);
  }
});

it("does not fall back to another model or an OMP without these options", async () => {
  const unknown = omp();
  await expect(unknown.open({ model: { provider: "prov", modelId: "from-an-extension" } })).rejects.toThrow("unsupported");
  expect(sent(unknown.processes[0]!)).toEqual(["set_model"]);
  expect(unknown.alive()).toBe(0);
  const old = omp(undefined, { refuses: true });
  await expect(old.open()).rejects.toThrow("failed");
});

it("ends the process when the caller withdraws", async () => {
  const slow = omp(() => {}), title = await slow.open(), stop = new AbortController(), asking = reason(title.ask("x", stop.signal));
  await vi.waitFor(() => expect(sent(slow.processes[0]!)).toEqual(["prompt"]));
  stop.abort(new Error("stopped"));
  expect(await asking).toMatchObject({ message: "stopped" });
  expect(slow.alive()).toBe(0);

  const silent = omp(undefined, { silent: true }), quit = new AbortController(), opening = reason(silent.open({ signal: quit.signal }));
  await vi.waitFor(() => expect(silent.processes).toHaveLength(1));
  quit.abort(new Error("gone"));
  expect(await opening).toMatchObject({ message: "gone" });
  expect(silent.alive()).toBe(0);
});

it("serves the Bot without its /btw side, which can read files", async () => {
  const dir = await mkdtemp(path.join(os.tmpdir(), "omp-title-"));
  try {
    const f = omp(), adapter = new OmpRpcAdapter({
      launch: { command: "omp", args: [] }, workspacePath: dir, stateDir: dir, childEnv: { PATH: "/synthetic/bin" },
      spawnFn: f.spawnFn, killProcessTreeFn: f.killProcessTreeFn,
    });
    expect(sideCanWriteTitle(adapter.sideCapability())).toBe(false);
    expect(adapter.sideCapability()).toMatchObject({ context: "native", readOnly: "enforced" });
    expect(adapter.titleCapability()).toBe(true);
    const title = await adapter.openTitleSession({ sourceSessionId: "session_main" });
    await expect(title.send({ text: "the excerpts", turnInstructions: "private instructions", onEngineEvent: () => {}, abortSignal: never() })).resolves.toEqual({ text: TITLE, usage: USAGE });
    expect(JSON.stringify(f.processes[0]!.received)).not.toContain("private instructions");
    expect(sent(f.processes[0]!)).toEqual(["prompt"]);
    await title.dispose();
    await adapter.openTitleSession({ sourceSessionId: "session_main" });
    await adapter.destroy();
    expect(f.processes).toHaveLength(2);
    expect(f.alive()).toBe(0);
    await expect(adapter.openTitleSession({ sourceSessionId: "session_main" })).rejects.toThrow("destroyed");
  } finally { await rm(dir, { recursive: true, force: true }); }
});
