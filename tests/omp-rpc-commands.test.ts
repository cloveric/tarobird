import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { mkdtemp, readFile, realpath, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it } from "vitest";
import type { EngineStreamEvent } from "../src/codex/adapter.js";
import { OmpRpcAdapter } from "../src/codex/omp-rpc-adapter.js";

type Frame = Record<string, unknown>;

/** Like omp, it works on an active goal by itself only when its settings allow RPC hosts. */
class FakeOmp extends EventEmitter {
  static all: FakeOmp[] = [];
  static left: Frame | null = null;
  readonly stdin = new PassThrough();
  readonly stdout = new PassThrough();
  readonly stderr = new PassThrough();
  readonly pid = 61_717;
  exitCode: number | null = null;
  readonly commands: string[] = [];
  readonly prompts: Frame[] = [];
  goal: Frame | null = FakeOmp.left;
  holdAbort = false;
  releaseAbort?: () => void;
  failDrop = false;
  busy = false;

  constructor(readonly args: string[]) {
    super();
    FakeOmp.all.push(this);
    let rest = "";
    this.stdin.on("data", (chunk: Buffer) => {
      const lines = (rest + chunk.toString("utf8")).split("\n");
      rest = lines.pop()!;
      for (const line of lines) this.receive(JSON.parse(line) as Frame);
    });
    this.stdin.on("end", () => this.kill());
    setImmediate(() => this.send({ type: "ready", protocolVersion: 1, supportedProtocolVersions: [1, 2], maxFrameBytes: 1048576 }));
  }
  send(...frames: Frame[]): void { for (const frame of frames) this.stdout.write(`${JSON.stringify(frame)}\n`); }
  kill = () => {
    if (this.exitCode !== null) return true;
    this.exitCode = 0;
    this.emit("exit", 0, null);
    this.emit("close", 0, null);
    return true;
  };
  config(): string | undefined { return this.args[this.args.indexOf("--config") + 1 || this.args.length]; }
  say(text: string, more: Frame = {}): void { this.send({ type: "message_update", assistantMessageEvent: { type: "text_delta", delta: text } }, { type: "message_end", message: { role: "assistant", content: [{ type: "text", text }], ...more } }); }
  change(status: string): void { this.goal = { ...this.goal, status }; this.send({ type: "goal_updated", goal: this.goal }); }
  settle(): void { this.busy = false; this.send({ type: "agent_end", messages: [] }, { type: "session_settled" }); }
  private receive(command: Frame): void {
    const reply = (data: Frame) => this.send({ id: command.id, type: "response", command: command.type, success: true, data });
    this.commands.push(command.type === "goal" ? `goal ${command.op}` : String(command.type));
    if (command.type === "get_state") return reply({ isStreaming: this.busy, isSettled: !this.busy, sessionFile: "" });
    if (command.type === "get_entries") return reply({ entries: [], leafId: null });
    if (command.type === "get_available_commands") return reply({ commands: [{ name: "fresh", source: "builtin" }] });
    if (command.type === "abort_and_restore_queue" && this.holdAbort) {
      this.releaseAbort = () => { this.busy = false; reply({}); };
      return;
    }
    if (command.type === "goal" && command.op === "drop" && this.failDrop) {
      return this.send({ id: command.id, type: "response", command: command.type, success: false, error: "drop refused" });
    }
    if (command.type === "goal") {
      if (command.op === "create") this.goal = { objective: command.objective, status: "active", tokensUsed: 0, timeUsedSeconds: 0 };
      if (command.op === "resume") this.goal = { ...this.goal, status: "active" };
      if (command.op === "pause") this.goal = { ...this.goal, status: "paused" };
      if (command.op === "drop") this.goal = null;
      if (command.op === "create" || command.op === "resume") this.busy = !!this.config();
      return reply({ goal: this.goal });
    }
    if (command.type === "abort_and_restore_queue") this.busy = false;
    reply({});
    if (command.type !== "prompt") return;
    this.prompts.push(command);
    if (command.message === "/fresh") {
      this.send({ type: "command_output", text: "Fresh provider session started (0 provider states pruned)." },
        { type: "prompt_result", id: command.id, agentInvoked: true, status: "aborted", sessionSettled: true });
      return;
    }
    this.send({ type: "agent_start" });
    this.say("Answered");
    this.send({ type: "prompt_result", id: command.id, agentInvoked: true, status: "completed", sessionSettled: true });
  }
}

let dir: string, adapter: OmpRpcAdapter, events: EngineStreamEvent[], stop: AbortController;
const omp = () => FakeOmp.all.at(-1)!;
const watch = (more: Partial<Parameters<OmpRpcAdapter["watchThreadGoal"]>[1]> = {}) =>
  adapter.watchThreadGoal("s", { objective: "Ship it", abortSignal: stop.signal, onEngineEvent: event => { events.push(event); }, ...more });
const runs = () => expect.poll(() => events.some(event => event.type === "session")).toBe(true);

beforeEach(async () => {
  dir = await realpath(await mkdtemp(path.join(os.tmpdir(), "omp-goal-")));
  FakeOmp.all = [];
  FakeOmp.left = null;
  events = [];
  stop = new AbortController();
  adapter = new OmpRpcAdapter({
    launch: { command: "/nonexistent/omp", args: [] }, workspacePath: dir, stateDir: dir, childEnv: {},
    spawnFn: ((_command: string, args: string[]) => new FakeOmp(args)) as never,
    killProcessTreeFn: () => {},
  });
});
afterEach(async () => { await adapter.destroy(); await rm(dir, { recursive: true, force: true }); });

it("works on a goal until the session settles, with the last answer after the goal is complete", async () => {
  const watched = watch({ tokenBudget: 900 });
  await runs();
  expect(await readFile(omp().config()!, "utf8")).toBe("goal:\n  continuationModes: [interactive, rpc]\n");
  omp().send({ type: "agent_start" });
  omp().change("complete");
  omp().say("Shipped");
  await expect.poll(() => JSON.stringify(events)).toContain("Shipped");
  expect(await Promise.race([watched, "still watched"])).toBe("still watched");
  omp().settle();
  expect((await watched).goal).toMatchObject({ objective: "Ship it", status: "complete" });
});

it("starts the process of a goal anew, in the same folders, and leaves messages to an ordinary one", async () => {
  await adapter.sendUserMessage("s", { text: "Hello", files: [], workspaceOverride: dir, extraWorkspaces: ["/extra"] });
  expect(omp().config()).toBeUndefined();
  const watched = watch({ workspaceOverride: dir });
  await runs();
  expect(FakeOmp.all.map(one => one.exitCode)).toEqual([0, null]);
  expect(omp().args).toContain("--add-dir=/extra");
  omp().change("complete");
  omp().settle();
  await watched;
});

it("does not start with a goal that an earlier process has left active", async () => {
  FakeOmp.left = { objective: "Old", status: "active" };
  const watched = watch();
  await runs();
  const commands = omp().commands.filter(command => /^goal|abort/.test(command));
  expect(commands).toEqual(["goal get", "abort_and_restore_queue", "goal pause", "goal drop", "goal create"]);
  omp().change("complete");
  omp().settle();
  await watched;
});

it("pauses a goal that omp has stopped working on, and tells why when the model failed", async () => {
  let watched = watch();
  await runs();
  omp().say("No more ideas");
  omp().settle();
  expect((await watched).goal).toMatchObject({ status: "paused" });
  events = [];
  watched = watch({ mode: "resume" });
  await runs();
  expect(omp().commands.at(-2)).toBe("goal resume");
  omp().say("", { stopReason: "error", errorMessage: "402 Insufficient balance" });
  omp().settle();
  await expect(watched).rejects.toThrow("402 Insufficient balance");
  expect(omp().goal).toMatchObject({ status: "paused" });
});

it("reserves the session before starting a goal and refuses to replace its watcher", async () => {
  const first = watch();
  await expect(watch({ mode: "observe" })).rejects.toThrow(/work in the background/);
  await runs();
  const before = [...omp().commands];
  await expect(watch({ objective: "second" })).rejects.toThrow(/work in the background/);
  await expect(adapter.setThreadGoal("s", { objective: "second" })).rejects.toThrow(/work in the background/);
  expect(omp().commands).toEqual(before);
  omp().change("complete");
  omp().settle();
  expect((await first).goal?.objective).toBe("Ship it");
});

it.each(["abort", "clear"])("holds ownership through %s and cancels the goal's confirmation", async kind => {
  let signal: AbortSignal | undefined;
  const watched = watch({ onApprovalRequest: request => new Promise(resolve => {
    signal = request.abortSignal;
    signal?.addEventListener("abort", () => resolve({ behavior: "deny" }), { once: true });
  }) });
  await runs();
  omp().send({ type: "extension_ui_request", method: "confirm", id: "ask", title: "Continue?" });
  await expect.poll(() => signal?.aborted).toBe(false);
  omp().holdAbort = true;
  const clearing = kind === "clear" ? adapter.clearThreadGoal("s") : stop.abort();
  await expect.poll(() => !!omp().releaseAbort).toBe(true);
  expect(signal?.aborted).toBe(true);
  expect(adapter.hasPendingNativeWork()).toBe(true);
  await expect(watch({ abortSignal: undefined })).rejects.toThrow(/work in the background/);
  await expect(adapter.sendUserMessage("s", { text: "next", files: [] })).rejects.toThrow(/work in the background/);
  omp().releaseAbort!();
  await clearing;
  expect((await watched).goal?.status ?? null).toBe(kind === "clear" ? null : "paused");
  expect(adapter.hasPendingNativeWork()).toBe(false);
});

it("does not report a cleared goal when the native drop fails", async () => {
  const watched = watch();
  await runs();
  omp().failDrop = true;
  await Promise.all([
    expect(watched).rejects.toThrow(/drop refused/),
    expect(adapter.clearThreadGoal("s")).rejects.toThrow(/drop refused/),
  ]);
});

it("ends the run with its goal", async () => {
  let watched = watch();
  await runs();
  expect(await adapter.clearThreadGoal("s")).toMatchObject({ cleared: true });
  expect((await watched).goal).toBeNull();
  expect(omp().busy).toBe(false);
  events = [];
  watched = watch();
  await runs();
  stop.abort();
  expect((await watched).goal).toMatchObject({ status: "paused" });
  expect(omp().busy).toBe(false);
});

it("gives a message that arrives during a goal to the running work", async () => {
  const watched = watch();
  await runs();
  expect((await adapter.sendUserMessage("s", { text: "Also this", files: [] })).text).toBe("Answered");
  expect(omp().prompts).toMatchObject([{ streamingBehavior: "steer" }]);
  omp().change("complete");
  omp().settle();
  expect((await watched).goal).toMatchObject({ status: "complete" });
});

it("takes /fresh as done, although omp reports the prompt that carried it as aborted", async () => {
  expect((await adapter.sendUserMessage("s", { text: "/fresh", authoredText: "/fresh", files: [] })).text).toContain("Fresh provider session started");
});
