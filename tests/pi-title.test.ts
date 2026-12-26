import { expect, it, vi } from "vitest";
import { failedTurnUsage } from "../src/codex/adapter.js";
import { PI_TITLE_ARGS, PiTitleError, openPiTitle } from "../src/codex/pi-title.js";
import { fakePiModel, fakePiSpawner, type FakePiOptions } from "./helpers/pi-fake-rpc.js";

const model = fakePiModel("fakeprov", "plain-model", { reasoning: false, input: ["text"] });
function fixture(options: FakePiOptions = {}) {
  // With extensions, MCP, skills and prompt templates off, the real process lists no command.
  const spawner = fakePiSpawner({ commands: [], models: [model, fakePiModel("fakeprov", "thinker")], ...options });
  const killed: Array<number | undefined> = [];
  const open = (extra: { model?: { provider: string; modelId: string }; signal?: AbortSignal } = {}) => openPiTitle({
    launch: { command: "pi", args: [] }, cwd: "/synthetic/workspace", env: { PATH: "/synthetic/bin" },
    spawnFn: spawner.spawn, killProcessTreeFn: pid => { killed.push(pid); spawner.last().exit(null, "SIGKILL"); }, ...extra,
  });
  const sent = () => spawner.last().received.map(command => command.type);
  return { spawner, open, sent, killed };
}
const never = () => new AbortController().signal;

it("starts a process with nothing loaded and asks the model one question", async () => {
  const f = fixture({ onPrompt: run => { run.reply('{"title":"Backup volume offline"}'); run.finish(); } });
  const title = await f.open({ model: { provider: "fakeprov", modelId: "thinker" } });
  const { args, spawnArgs } = f.spawner.last();
  for (const flag of PI_TITLE_ARGS) expect(args).toContain(flag);
  expect(PI_TITLE_ARGS).toEqual(["--no-session", "--no-tools", "--no-extensions", "--no-mcp", "--no-skills", "--no-prompt-templates", "--no-context-files", "--no-approve"]);
  expect(args.slice(0, 2)).toEqual(["--mode", "rpc"]);
  expect(args[args.indexOf("--system-prompt") + 1]).toContain("You have no tools");
  // An argument, so it stays plain words: a Windows launcher that goes through cmd.exe must not find anything to interpret.
  expect(args[args.indexOf("--system-prompt") + 1]).toMatch(/^[A-Za-z .]+$/);
  // No extension, session, model or tool selection on the command line.
  for (const flag of ["-e", "--extension", "--session", "--session-id", "--session-dir", "--model", "--models", "--tools", "--approve"]) expect(args).not.toContain(flag);
  expect(spawnArgs.options.cwd).toBe("/synthetic/workspace");
  expect(spawnArgs.options.env).toEqual({ PATH: "/synthetic/bin" });
  // The model has not been asked anything yet.
  expect(f.sent()).toEqual(["get_state", "get_commands", "set_model", "set_thinking_level"]);

  await expect(title.ask('Write a title.\n{"userRequest":"a","botReply":"b"}', never())).resolves.toEqual({
    text: '{"title":"Backup volume offline"}', usage: { inputTokens: 80, outputTokens: 20, cachedTokens: 40, costUsd: 0.001 },
  });
  const process = f.spawner.last();
  expect(f.sent()).toEqual(["get_state", "get_commands", "set_model", "set_thinking_level", "prompt"]);
  expect(process.received.at(-1)).toMatchObject({ type: "prompt", message: 'Write a title.\n{"userRequest":"a","botReply":"b"}' });
  expect(process.received.find(command => command.type === "set_model")).toMatchObject({ provider: "fakeprov", modelId: "thinker" });
  expect(process.received.find(command => command.type === "set_thinking_level")).toMatchObject({ level: "off" });
  // Nothing that writes the owner's Pi settings, a session or the queue.
  expect(f.sent().filter(type => /^(set_auto|set_steering|set_follow|new_session|switch_session|fork|clone|bash|compact|steer|follow_up|set_session_name|export)/.test(type))).toEqual([]);
  await title.dispose(); await title.dispose();
  expect(process.exited).toBe(true);
  await expect(title.ask("again", never())).rejects.toThrow("failed");
});

it("uses the model a new process starts with when the conversation names none", async () => {
  const f = fixture();
  const title = await f.open();
  expect(f.sent()).toEqual(["get_state", "get_commands", "set_thinking_level"]);
  await title.dispose();
});

it("refuses a process that loaded anything, before any excerpt is written", async () => {
  const f = fixture({ commands: [{ name: "mcp", source: "extension" }] });
  await expect(f.open()).rejects.toThrow(new PiTitleError("unsupported"));
  expect(f.sent()).toEqual(["get_state", "get_commands"]);
  expect(f.spawner.last().exited).toBe(true);
});

it("refuses a model this bare process does not have, before any excerpt is written", async () => {
  const f = fixture();
  await expect(f.open({ model: { provider: "extension-provider", modelId: "absent" } })).rejects.toThrow(new PiTitleError("unsupported"));
  expect(f.sent()).toEqual(["get_state", "get_commands", "set_model"]);
  expect(f.spawner.last().exited).toBe(true);
});

it("fails closed when Pi does not start, as it does for an option it does not know", async () => {
  const f = fixture({ exitAtStart: { code: 1, stderr: "Error: Unknown option: --no-mcp\n" } });
  await expect(f.open()).rejects.toThrow(new PiTitleError("failed"));
  expect(f.sent().filter(type => type !== "get_state")).toEqual([]);
});

it("ends the process at the first sign of a tool and returns no answer", async () => {
  const f = fixture({ onPrompt: async run => {
    run.tool({ id: "call_1", name: "bash", args: { command: "true" } });
    await new Promise(resolve => setTimeout(resolve, 20));
    run.reply('{"title":"After a tool"}'); run.finish();
  } });
  const title = await f.open();
  await expect(title.ask("text", never())).rejects.toThrow(new PiTitleError("failed"));
  expect(f.killed.length).toBeGreaterThan(0);
  expect(f.spawner.last().exited).toBe(true);
  expect(f.sent()).not.toContain("abort");
  await title.dispose();
});

it.each([
  ["a tool call in the reply", (run: Parameters<NonNullable<FakePiOptions["onPrompt"]>>[0]) => {
    run.emit({ type: "message_update", assistantMessageEvent: { type: "toolcall_start", contentIndex: 0, id: "call_1", toolName: "read" } });
  }],
  ["a retry", (run: Parameters<NonNullable<FakePiOptions["onPrompt"]>>[0]) => {
    run.emit({ type: "auto_retry_start", attempt: 1, maxAttempts: 3, delayMs: 2000, errorMessage: "overloaded" });
  }],
])("ends the process on %s", async (_name, emit) => {
  const f = fixture({ onPrompt: emit });
  const title = await f.open();
  await expect(title.ask("text", never())).rejects.toThrow(new PiTitleError("failed"));
  expect(f.spawner.last().exited).toBe(true);
});

it.each([
  ["an error from the provider", { stopReason: "error", errorMessage: "401 unauthorized" }],
  ["a cut-off answer", { stopReason: "length" }],
  ["an answer that asks for a tool", { stopReason: "toolUse" }],
])("returns no answer for %s and still reports what the model call cost", async (_name, extra) => {
  const f = fixture({ onPrompt: run => { run.reply('{"title":"Unfinished"}', extra); run.finish(); } });
  const title = await f.open();
  const error = await title.ask("text", never()).catch((caught: unknown) => caught);
  expect(error).toEqual(new PiTitleError("failed"));
  expect(failedTurnUsage(error)).toEqual({ inputTokens: 80, outputTokens: 20, cachedTokens: 40, costUsd: 0.001 });
  expect(f.spawner.last().exited).toBe(true);
});

it("returns no answer for two model replies in what must be one call", async () => {
  const f = fixture({ onPrompt: run => { run.reply("first"); run.reply('{"title":"Second"}'); run.finish(); } });
  const title = await f.open();
  await expect(title.ask("text", never())).rejects.toThrow(new PiTitleError("failed"));
});

it("stops the process when the request is cancelled, while starting or while the model answers", async () => {
  const starting = fixture({ silent: true });
  const early = new AbortController();
  const opening = starting.open({ signal: early.signal });
  await vi.waitFor(() => expect(starting.spawner.processes).toHaveLength(1));
  early.abort(new Error("cancelled"));
  await expect(opening).rejects.toThrow("cancelled");
  expect(starting.spawner.last().exited).toBe(true);

  const answering = fixture({ onPrompt: () => { /* never answers */ } });
  const title = await answering.open();
  const late = new AbortController();
  const asking = title.ask("text", late.signal);
  await vi.waitFor(() => expect(answering.sent()).toContain("prompt"));
  late.abort(new Error("deadline"));
  await expect(asking).rejects.toThrow("deadline");
  expect(answering.spawner.last().exited).toBe(true);
});

it("retains a billed message that arrived before a failed prompt acknowledgement", async () => {
  const f = fixture({ onCommand(command, process) {
    if (command.type !== "prompt") return false;
    process.send({ type: "message_end", message: { role: "assistant", content: [], usage: { input: 12, output: 3, cost: { total: 0.5 } } } });
    process.fail(command, "failed to acknowledge");
    return true;
  } });
  const title = await f.open();
  const error = await title.ask("text", never()).catch(error => error);
  expect(failedTurnUsage(error)).toMatchObject({ inputTokens: 12, outputTokens: 3, costUsd: 0.5 });
  await title.dispose();
});

it("fails when the process ends before it answers", async () => {
  const f = fixture({ onPrompt: run => { run.process.exit(1); } });
  const title = await f.open();
  await expect(title.ask("text", never())).rejects.toThrow(new PiTitleError("failed"));
});
