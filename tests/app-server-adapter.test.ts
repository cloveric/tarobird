import { TEAMWORK_STOP_REASON } from "../src/runtime/turn-cancellation.js";
import { answerFakeCodexModelList } from "./helpers/codex-fake-catalog.js";
import { applyCoreEngineEvent, initialCoreRunState, renderCoreRunCard } from "../src/core/card-renderer.js";
import { withChannelProfile } from "../src/core/channel-profile.js";
import { EventEmitter } from "node:events";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { removeTempRoot } from "./helpers/temp-files.js";

import { describe, expect, it, vi } from "vitest";
import type { AppPlatformTools, EngineApprovalDecision, EngineApprovalRequest, EngineStreamEvent } from "../src/codex/adapter.js";
import { failedTurnUsage } from "../src/codex/adapter.js";
import { recordFailedTurnUsage } from "../src/runtime/bridge-turn.js";
import { UsageStore } from "../src/state/usage-store.js";
import { createRunRecord, recordRunEvent } from "../src/core/run-record.js";
import { classifyFailure } from "../src/runtime/error-classification.js";
import * as processTree from "../src/codex/process-tree.js";

import {
  CODEX_APP_SERVER_INITIALIZE_TIMEOUT_MS,
  CODEX_APP_SERVER_INACTIVITY_TIMEOUT_MS,
  CODEX_APP_SERVER_GOAL_RPC_TIMEOUT_MS,
  CODEX_APP_SERVER_THREAD_READ_TIMEOUT_MS,
  CODEX_APP_SERVER_TURN_TIMEOUT_MS,
  CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS,
  CODEX_GOAL_FINAL_TURN_TIMEOUT_MS,
  CodexAppServerAdapter,
  codexPlanTodos,
  extractCodexToolItem,
} from "../src/codex/app-server-adapter.js";

describe("extractCodexToolItem", () => {
  it("maps a command execution item to a Bash tool event", () => {
    expect(extractCodexToolItem({
      id: "c1",
      type: "commandExecution",
      command: "npm test",
      aggregatedOutput: "ok",
      exitCode: 0,
      status: "completed",
    })).toEqual({
      toolName: "Bash",
      toolInput: { command: "npm test" },
      toolUseId: "c1",
      output: "ok",
      exitCode: 0,
      isError: false,
    });
  });

  it("preserves actual diffs, exit duration and structured MCP results", () => {
    expect(extractCodexToolItem({ type: "commandExecution", command: "false", exitCode: 2, durationMs: 1200 })).toMatchObject({ exitCode: 2, durationMs: 1200, isError: true });
    const changes = [{ path: "/work/report.md", diff: "@@ -1 +1 @@\n-old\n+new" }];
    expect(extractCodexToolItem({ type: "fileChange", changes })).toMatchObject({ toolInput: { file_path: "/work/report.md" }, changes });
    expect(extractCodexToolItem({ type: "mcpToolCall", result: { content: [{ type: "text", text: "full output" }] } })?.output).toContain("full output");
    expect(extractCodexToolItem({ type: "webSearch", query: "docs", sources: [{ url: "https://example.com", title: "Example" }, null] })?.sources).toEqual([{ url: "https://example.com", title: "Example" }]);
  });
  it("normalizes native add/delete full-file receipts without losing an empty file", () => {
    const change = (type: string, diff: string) => extractCodexToolItem({ type: "fileChange", changes: [{ path: "/work/file.ts", kind: { type }, diff }] })?.changes?.[0]?.diff;
    expect(change("add", "one\ntwo\n")).toBe("@@ -0,0 +1,2 @@\n+one\n+two");
    expect(change("delete", "")).toBe("");
    expect(change("delete", "old")).toBe("@@ -1,1 +0,0 @@\n-old\n\\ No newline at end of file");
    expect(change("add", "")).toBe("@@ -0,0 +0,0 @@");
    expect(change("update", "@@ -1 +1 @@\n-old\n+new")).toBe("@@ -1 +1 @@\n-old\n+new");
  });

  it("flags a non-zero command exit as a tool error", () => {
    expect(extractCodexToolItem({ type: "command_execution", command: "false", exit_code: 1 }))
      .toMatchObject({ toolName: "Bash", isError: true });
  });

  it("maps file change, mcp tool call, and web search items", () => {
    expect(extractCodexToolItem({ type: "fileChange", path: "/a/b.ts", status: "completed" }))
      .toMatchObject({ toolName: "Edit", toolInput: { file_path: "/a/b.ts" }, isError: false });
    expect(extractCodexToolItem({ type: "mcpToolCall", server: "web", tool: "search", arguments: { q: "x" } }))
      .toMatchObject({ toolName: "web.search", toolInput: { q: "x" } });
    expect(extractCodexToolItem({ type: "webSearch", query: "tarocub" }))
      .toMatchObject({ toolName: "WebSearch", toolInput: { query: "tarocub" } });
  });

  it("does not report an MCP error or declined edit as successful completion", () => {
    expect(extractCodexToolItem({ type: "mcpToolCall", status: "completed", result: { isError: true, content: [{ type: "text", text: "access denied" }] } })).toMatchObject({ isError: true });
    expect(extractCodexToolItem({ type: "mcpToolCall", status: "failed", error: { message: "server unavailable" } })).toMatchObject({ isError: true, output: '{"message":"server unavailable"}' });
    expect(extractCodexToolItem({ type: "fileChange", status: "declined" })).toMatchObject({ isError: true });
  });

  it("returns null for non-tool items", () => {
    expect(extractCodexToolItem({ type: "agentMessage", text: "hi" })).toBeNull();
    expect(extractCodexToolItem(null)).toBeNull();
    expect(extractCodexToolItem("nope")).toBeNull();
  });

  it("maps a Codex plan item to a TodoWrite event (so the plan panel renders)", () => {
    // Shape confirmed from the Codex app-server: turn/plan/updated → { plan: [{step, status}] }.
    expect(extractCodexToolItem({
      type: "plan",
      plan: [
        { step: "Read the code", status: "completed" },
        { step: "Write tests", status: "in_progress" },
        { step: "Ship", status: "pending" },
      ],
    })).toMatchObject({
      toolName: "TodoWrite",
      toolInput: { todos: [
        { content: "Read the code", status: "completed" },
        { content: "Write tests", status: "in_progress" },
        { content: "Ship", status: "pending" },
      ] },
    });
  });
});

describe("Codex public collaboration visibility", () => {
  it("keeps native collaboration tool requests and returned agent reports", () => {
    expect(extractCodexToolItem({ type: "collabAgentToolCall", id: "delegate-1", tool: "wait", status: "completed",
      receiverThreadIds: ["child-1"], prompt: "Review the fixture", model: "fixture-model", reasoningEffort: "xhigh",
      agentsStates: { "child-1": { status: "completed", message: "Confirmed the fixture bug." } } })).toMatchObject({
      toolName: "CodexAgent", toolUseId: "delegate-1", isError: false,
      toolInput: { action: "wait", receiverThreadIds: ["child-1"], prompt: "Review the fixture" },
      output: expect.stringContaining("Confirmed the fixture bug."),
    });
    expect(extractCodexToolItem({ type: "collabAgentToolCall", id: "delegate-2", tool: "spawnAgent", status: "failed", agentsStates: {} })).toMatchObject({ isError: true });
  });

  it("records typed child activities only in the owning turn without completing the parent", async () => {
    const f = await goalFixture();
    try {
      f.emit("turn/started", { turn: { id: "owned-turn" } });
      for (const kind of ["started", "interacted", "interrupted", "completed"]) {
        const item = { type: "subAgentActivity", id: `activity-${kind}`, kind, agentThreadId: "child-1", agentPath: "/root/reviewer", model: "fixture-model", reasoningEffort: "xhigh" };
        f.emit("item/completed", { turnId: "owned-turn", item });
        f.emit("item/completed", { turnId: "foreign-turn", item: { ...item, id: `foreign-${kind}` } });
        f.emit("item/completed", { threadId: "child-1", turnId: "owned-turn", item: { ...item, id: `child-${kind}` } });
      }
      expect(f.events.filter((e: any) => e.type === "subagent_activity")).toEqual(
        ["started", "interacted", "interrupted", "completed"].map(kind => ({ type: "subagent_activity", id: `activity-${kind}`, kind, agentId: "child-1", label: "/root/reviewer", model: "fixture-model", effort: "xhigh", sessionId: f.goal.threadId })));
      expect(f.events.some((e: any) => e.type === "result")).toBe(false);
      expect(f.frames().map(frame => frame.method)).not.toContain("thread/read");
      f.emit("item/completed", { turnId: "owned-turn", item: { type: "subAgentActivity", id: "bad", kind: "invented", agentThreadId: "child-1", agentPath: "/root/reviewer" } });
      expect(f.events.filter((e: any) => e.type === "subagent_activity")).toHaveLength(4);
    } finally { f.abort.abort(); f.adapter.destroy(); }
  });

  it("captures foreground receipts on started and completed, merging native ids without admitting foreign work", async () => {
    const f = await foregroundFixture();
    try {
      for (const kind of ["started", "interacted", "interrupted", "completed"]) {
        const item = { type: "subAgentActivity", id: `receipt-${kind}`, kind, agentThreadId: "child", agentPath: "/root/reviewer" };
        f.emit("item/started", { turnId: f.turnId, item });
        expect(f.record.entries.some(entry => entry.callId === item.id)).toBe(true);
        f.emit("item/completed", { turnId: f.turnId, item });
        for (const method of ["item/started", "item/completed"]) {
          f.emit(method, { turnId: "foreign", item: { ...item, id: "foreign-receipt" } });
          f.emit(method, { threadId: "child", turnId: f.turnId, item: { ...item, id: "child-receipt" } });
        }
      }
      expect(f.record.entries).toHaveLength(4);
      expect(f.record.phase).toBe("thinking");
      expect(f.record.endedAt).toBeUndefined();
      expect(f.record.entries.every(entry => entry.kind === "text" && entry.status === "done" && !entry.endedAt)).toBe(true);

      const item = { type: "collabAgentToolCall", id: "collab", tool: "wait", status: "inProgress", receiverThreadIds: [] };
      for (const method of ["item/started", "item/completed"]) {
        f.emit(method, { turnId: "foreign", item: { ...item, id: "foreign-collab" } });
        f.emit(method, { threadId: "child", turnId: f.turnId, item: { ...item, id: "child-collab" } });
      }
      f.emit("item/started", { turnId: f.turnId, item });
      expect(f.record.entries.find(entry => entry.callId === "collab")?.status).toBe("running");
      const agentsStates = Object.fromEntries(Array.from({ length: 4 }, (_, i) => [`child-${i}`, { status: "completed", message: "report".repeat(5000) }]));
      f.emit("item/completed", { turnId: f.turnId, item: { ...item, status: "completed", receiverThreadIds: Object.keys(agentsStates), agentsStates } });
      const tools = f.record.entries.filter(entry => entry.kind === "tool");
      expect(tools).toHaveLength(1);
      expect(tools[0]).toMatchObject({ callId: "collab", status: "done", truncated: true });
      expect(JSON.parse(tools[0]!.input!).receiverThreadIds).toEqual(Object.keys(agentsStates));
      expect(Object.keys(JSON.parse(tools[0]!.output!))).toEqual(Object.keys(agentsStates));
      expect(f.record.endedAt).toBeUndefined();
      expect(f.frames().map(frame => frame.method)).not.toContain("thread/read");
      await f.finish();
      const events = f.events.length;
      f.emit("item/completed", { turnId: f.turnId, item: { type: "subAgentActivity", id: "late", kind: "completed", agentThreadId: "child", agentPath: "/root/reviewer" } });
      expect(f.events).toHaveLength(events);
    } finally { f.adapter.destroy(); }
  });

  it("routes buffered foreground and goal receipts separately after turn/start confirms ownership", async () => {
    const f = await goalFixture(), ordinaryRecord = createRunRecord();
    try {
      f.emit("turn/started", { turn: { id: "goal-live" } });
      const ordinary = f.adapter.sendUserMessage(f.goal.threadId, { text: "ordinary", files: [], onEngineEvent: event => { recordRunEvent(ordinaryRecord, event); } });
      void ordinary.catch(() => {});
      await waitFor(() => f.frames().some(frame => frame.method === "turn/start"));
      for (const turnId of ["ordinary", "goal-live", "foreign"]) {
        const item = { type: "subAgentActivity", id: "shared-receipt", kind: "started", agentThreadId: `${turnId}-child`, agentPath: `/root/${turnId}` };
        const collab = { type: "collabAgentToolCall", id: "shared-tool", tool: "spawnAgent", status: "inProgress" };
        f.emit("item/started", { turnId, item });
        f.emit("item/completed", { turnId, item });
        f.emit("item/started", { turnId, item: collab });
        f.emit("item/completed", { turnId, item: { ...collab, status: "completed", receiverThreadIds: [`${turnId}-child`], agentsStates: { [`${turnId}-child`]: { status: "running", message: null } } } });
        f.emit("item/completed", { threadId: `${turnId}-child`, turnId, item: { ...item, id: "child-owned" } });
      }
      expect(ordinaryRecord.entries).toHaveLength(0);
      expect(f.events.filter((event: any) => ["subagent_activity", "tool_use", "tool_result"].includes(event.type))).toHaveLength(0);
      await f.respond("turn/start", { turn: { id: "ordinary" } });
      await waitFor(() => ordinaryRecord.entries.length === 2);
      const goalRecord = createRunRecord();
      for (const event of f.events) recordRunEvent(goalRecord, event as EngineStreamEvent);
      for (const [record, owner] of [[ordinaryRecord, "ordinary"], [goalRecord, "goal-live"]] as const) {
        expect(record.entries).toHaveLength(2);
        expect(record.entries.find(entry => entry.kind === "text")?.input).toContain(`${owner}-child`);
        expect(JSON.parse(record.entries.find(entry => entry.kind === "tool")!.output!)).toEqual({ [`${owner}-child`]: { status: "running", message: null } });
        expect(record.endedAt).toBeUndefined();
        expect(JSON.stringify(record)).not.toContain("foreign");
        expect(JSON.stringify(record)).not.toContain("child-owned");
      }
      f.emit("turn/completed", { turn: { id: "ordinary", status: "completed", items: [{ type: "agentMessage", text: "ordinary final" }] } });
      expect((await ordinary).text).toBe("ordinary final");
      expect(f.frames().map(frame => frame.method)).not.toContain("thread/read");
    } finally { f.abort.abort(); f.adapter.destroy(); }
  });
});

describe("codexPlanTodos", () => {
  it("converts Codex plan steps to TodoWrite todos", () => {
    expect(codexPlanTodos([{ step: "A", status: "completed" }, { step: "B", status: "pending" }])).toEqual([
      { content: "A", status: "completed", activeForm: "A" },
      { content: "B", status: "pending", activeForm: "B" },
    ]);
  });
  it("accepts a { steps: [...] } wrapper and drops empty steps", () => {
    expect(codexPlanTodos({ steps: [{ step: "X", status: "in_progress" }, { step: "  ", status: "pending" }] }))
      .toEqual([{ content: "X", status: "in_progress", activeForm: "X" }]);
  });
  it("returns null for nothing usable", () => {
    expect(codexPlanTodos(undefined)).toBeNull();
    expect(codexPlanTodos([])).toBeNull();
    expect(codexPlanTodos("nope")).toBeNull();
  });
});

async function waitFor(condition: () => boolean): Promise<void> {
  for (let attempt = 0; attempt < 50; attempt++) {
    if (condition()) {
      return;
    }

    await new Promise((resolve) => setTimeout(resolve, 0));
  }

  throw new Error("Condition was not met in time");
}

async function goalFixture() {
  const { child, spawnFn } = createSpawnHarness();
  const adapter = new CodexAppServerAdapter("codex", "/tmp/goal-fixture", spawnFn), abort = new AbortController(), events: unknown[] = [];
  const goal = { threadId: "goal-thread", objective: "goal work", status: "active", tokenBudget: null, tokensUsed: 0, timeUsedSeconds: 0, createdAt: 1, updatedAt: 1 };
  const watch = adapter.watchThreadGoal("telegram-goal-fixture", { objective: goal.objective, abortSignal: abort.signal, onEngineEvent: (event) => { events.push(event); } });
  void watch.catch(() => {});
  const frames = () => child.stdin.lines.map((line) => JSON.parse(line));
  const respond = async (method: string, result: unknown, count = 1) => {
    await waitFor(() => frames().filter((frame) => frame.method === method).length >= count);
    child.stdout.emitData(JSON.stringify({ id: frames().filter((frame) => frame.method === method)[count - 1]!.id, result }) + "\n");
  };
  const emit = (method: string, fields: Record<string, unknown>) => child.stdout.emitData(JSON.stringify({ method, params: { threadId: goal.threadId, ...fields } }) + "\n");
  await respond("initialize", {}); await respond("thread/start", { thread: { id: goal.threadId } });
  await respond("thread/goal/clear", { cleared: false }); await respond("thread/goal/set", { goal });
  return { adapter, abort, events, goal, watch, frames, respond, emit };
}

async function foregroundFixture() {
  const { child, spawnFn } = createSpawnHarness();
  const adapter = new CodexAppServerAdapter("codex", "/tmp/collaboration-fixture", spawnFn);
  const threadId = "foreground-thread", turnId = "foreground-turn", events: EngineStreamEvent[] = [], record = createRunRecord();
  const turn = adapter.sendUserMessage("tarobot-collaboration", { text: "Review", files: [], onEngineEvent: event => { events.push(event); recordRunEvent(record, event); } });
  void turn.catch(() => {});
  const frames = () => child.stdin.lines.map(line => JSON.parse(line));
  for (const [method, result] of [["initialize", {}], ["thread/start", { thread: { id: threadId } }], ["turn/start", { turn: { id: turnId } }]] as const) {
    await waitFor(() => frames().some(frame => frame.method === method));
    child.stdout.emitData(JSON.stringify({ id: frames().find(frame => frame.method === method)!.id, result }) + "\n");
  }
  await new Promise(resolve => setImmediate(resolve));
  const emit = (method: string, fields: Record<string, unknown>) => child.stdout.emitData(JSON.stringify({ method, params: { threadId, ...fields } }) + "\n");
  const finish = async () => {
    emit("turn/completed", { turn: { id: turnId, status: "completed", items: [{ type: "agentMessage", text: "Done" }] } });
    await turn;
  };
  return { adapter, events, record, frames, emit, finish, threadId, turnId, turn, child };
}

class FakeStream extends EventEmitter {
  emitData(chunk: string | Buffer) {
    this.emit("data", chunk);
  }
}

class FakeWritable {
  lines: string[] = [];

  constructor(private readonly emit: (chunk: string) => void) {}
  modelListRequests = 0;
  nextError: Error | null = null;

  write(chunk: string, callback?: (error?: Error | null) => void): boolean {
    const text = chunk.toString().trim();
    if (text) {
      if (!this.nextError && answerFakeCodexModelList(text, this.emit)) this.modelListRequests++;
      else this.lines.push(text);
    }
    const error = this.nextError;
    this.nextError = null;
    callback?.(error);
    return true;
  }
}

class FakeChildProcess extends EventEmitter {
  stdout = new FakeStream();
  stdin = new FakeWritable(data => this.stdout.emitData(data));
  stderr = new FakeStream();
  killCalls = 0;

  kill() {
    this.killCalls += 1;
  }

  close(code: number | null) {
    this.emit("close", code);
  }
}

function createSpawnHarness() {
  const child = new FakeChildProcess();
  const calls: Array<{
    command: string;
    args: string[];
    options: {
      stdio: ["pipe", "pipe", "pipe"];
      shell?: boolean;
      env?: NodeJS.ProcessEnv;
      cwd?: string;
      windowsHide?: boolean;
    };
  }> = [];

  const spawnFn = (
    command: string,
    args: string[],
    options: {
      stdio: ["pipe", "pipe", "pipe"];
      shell?: boolean;
      env?: NodeJS.ProcessEnv;
      cwd?: string;
      windowsHide?: boolean;
    },
  ) => {
    calls.push({ command, args, options });
    return child;
  };

  return { child, calls, spawnFn };
}

describe("Codex native user input lifecycle", () => {
  const question = { threadId: "thread-question", turnId: "turn-question", itemId: "question-item", isBlocking: true, questions: [{ id: "color", header: "Color", question: "Choose a color", options: [{ label: "Blue", description: "Calm" }, { label: "Green", description: "Fresh" }] }] };
  async function boot(onApprovalRequest: (request: EngineApprovalRequest) => Promise<EngineApprovalDecision>, configPath?: string, engineHomePath?: string) {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, engineHomePath, configPath);
    const controller = new AbortController(), onEngineEvent = vi.fn();
    const turn = adapter.sendUserMessage("new-question", { text: "Ask", files: [], onApprovalRequest, onEngineEvent, abortSignal: controller.signal });
    void turn.catch(() => undefined);
    const frames = () => child.stdin.lines.map(line => JSON.parse(line));
    const replies = [
      ["initialize", { platformOs: "macos" }],
      ["thread/resume", { thread: { id: question.threadId } }],
      ["turn/start", { turn: { id: question.turnId } }],
    ] as const;
    for (const [method, result] of replies) {
      await waitFor(() => frames().some(frame => frame.method === method));
      const request = frames().find(frame => frame.method === method)!;
      child.stdout.emitData(JSON.stringify({ id: request.id, result }) + "\n");
    }
    await new Promise((resolve) => setImmediate(resolve));
    const request = (params: unknown = question, method = "item/tool/requestUserInput") => child.stdout.emitData(JSON.stringify({ id: "native-question", method, params }) + "\n");
    const finish = () => child.stdout.emitData(JSON.stringify({ method: "turn/completed", params: { threadId: question.threadId, turn: { id: question.turnId, status: "completed", items: [{ type: "agentMessage", text: "Done" }] } } }) + "\n");
    const responses = () => child.stdin.lines.map((s) => JSON.parse(s)).filter((s) => s.id === "native-question");
    return { adapter, child, controller, onEngineEvent, turn, request, finish, responses };
  }

  it.each(["normal", "bypass", "full-auto"])("asks for a real answer in %s mode without widening tool approvals", async (approvalMode) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-question-"));
    const configPath = path.join(root, "config.json"); await writeFile(configPath, JSON.stringify({ approvalMode }));
    const callback = vi.fn().mockResolvedValue({ behavior: "allow", updatedInput: { answers: { "Choose a color": "Blue" } } });
    const h = await boot(callback, configPath);
    try {
      h.request(); await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0]).toEqual({ jsonrpc: "2.0", id: "native-question", result: { answers: { color: { answers: ["Blue"] } } } });
      expect(callback).toHaveBeenCalledWith(expect.objectContaining({ engine: "codex", toolName: "AskUserQuestion", abortSignal: expect.any(AbortSignal) }));
      expect(h.onEngineEvent).toHaveBeenCalledWith(expect.objectContaining({ toolUseId: question.itemId, toolName: "AskUserQuestion" }));
      expect(JSON.parse(h.child.stdin.lines[2]!).params.approvalPolicy).toBe(approvalMode === "normal" ? "on-request" : "never");
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); await removeTempRoot(root); }
  });

  it.each(["abort", "resolved", "complete", "child"])("retires an unanswered form on %s and ignores the late answer", async (reason) => {
    let answer!: (decision: EngineApprovalDecision) => void;
    let signal: AbortSignal | undefined;
    const callback = vi.fn((request: EngineApprovalRequest) => { signal = request.abortSignal; return new Promise<EngineApprovalDecision>((resolve) => { answer = resolve; }); });
    const h = await boot(callback);
    try {
      h.request(); await waitFor(() => callback.mock.calls.length === 1);
      if (reason === "abort") h.controller.abort();
      else if (reason === "complete") h.finish();
      else if (reason === "child") h.child.close(1);
      else {
        h.child.stdout.emitData(JSON.stringify({ method: "serverRequest/resolved", params: { threadId: "other-thread", requestId: "native-question" } }) + "\n");
        expect(signal!.aborted).toBe(false);
        h.child.stdout.emitData(JSON.stringify({ method: "serverRequest/resolved", params: { threadId: question.threadId, requestId: "native-question" } }) + "\n");
      }
      await waitFor(() => signal!.aborted);
      answer({ behavior: "allow", updatedInput: { answers: { "Choose a color": "Green" } } });
      await new Promise((resolve) => setImmediate(resolve));
      expect(h.responses()).toEqual(["abort", "complete"].includes(reason) ? [{ jsonrpc: "2.0", id: "native-question", result: { answers: {} } }] : []);
      if (reason === "resolved") h.finish();
      await h.turn.catch(() => undefined);
    } finally { h.adapter.destroy(); }
  });

  it.each(["wrong-thread", "wrong-turn", "bad-options"])("declines %s without dispatching to another conversation or ending the turn", async (kind) => {
    const callback = vi.fn().mockResolvedValue({ behavior: "deny" });
    const h = await boot(callback);
    try {
      const params = kind === "wrong-thread" ? { ...question, threadId: "other" } : kind === "wrong-turn" ? { ...question, turnId: "other" } : { ...question, questions: [{ ...question.questions[0], options: [null] }] };
      h.request(params); await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result).toEqual({ answers: {} }); expect(callback).not.toHaveBeenCalled();
      h.finish(); await expect(h.turn).resolves.toMatchObject({ text: "Done" });
    } finally { h.adapter.destroy(); }
  });

  it.each([false, true])("routes MCP elicitation through the same scoped form (native config: %s)", async (configured) => {
    const callback = vi.fn(async (input: EngineApprovalRequest): Promise<EngineApprovalDecision> => {
      const value = input.toolInput as { questions: { question: string }[] };
      return { behavior: "allow", updatedInput: { answers: { [value.questions[0]!.question]: "Blue" } } };
    });
    const engineHome = await mkdtemp(path.join(os.tmpdir(), "codex-mcp-home-"));
    if (configured) {
      await writeFile(path.join(engineHome, "config.toml"), 'model = "gpt-6-astra"\nmodel_reasoning_effort = "medium"\n');
    }
    const h = await boot(callback, undefined, engineHome);
    try {
      expect(h.child.stdin.modelListRequests).toBe(configured ? 0 : 1);
      h.request({ threadId: question.threadId, turnId: question.turnId, serverName: "fixture", mode: "form", message: "Pick", requestedSchema: { type: "object", properties: { color: { type: "string", oneOf: [{ const: "blue", title: "Blue" }] } }, required: ["color"] } }, "mcpServer/elicitation/request");
      await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result).toEqual({ action: "accept", content: { color: "blue" } });
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); await removeTempRoot(engineHome); }
  });

  it("cancels unsupported MCP forms without failing the model turn", async () => {
    const callback = vi.fn().mockResolvedValue({ behavior: "allow" });
    const h = await boot(callback);
    try {
      h.request({ threadId: question.threadId, serverName: "fixture", mode: "url", message: "Authenticate", url: "https://example.com/login", elicitationId: "auth-1" }, "mcpServer/elicitation/request");
      await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result).toEqual({ action: "cancel" }); expect(callback).not.toHaveBeenCalled();
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); }
  });

  it.each(["normal", "bypass", "full-auto"])("forwards explicit MCP consent and persistence in %s mode", async (approvalMode) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-consent-"));
    const config = path.join(root, "config.json"); await writeFile(config, JSON.stringify({ approvalMode }));
    let answer!: () => void;
    const callback = vi.fn((input: EngineApprovalRequest) => new Promise<EngineApprovalDecision>((resolve) => {
      const value = input.toolInput as { questions: { question: string; options: { label: string }[] }[] };
      expect(value.questions[0]!.options.map((o) => o.label)).toEqual(["允许本次", "本会话允许", "始终允许", "拒绝"]);
      answer = () => resolve({ behavior: "allow", updatedInput: { answers: { [value.questions[0]!.question]: "始终允许" } } });
    }));
    const h = await boot(callback, config);
    try {
      h.request({ threadId: question.threadId, turnId: question.turnId, serverName: "fixture", mode: "form",
        message: 'Allow Computer Use to use "Example Browser"?', requestedSchema: { type: "object", properties: {} },
        _meta: { codex_approval_kind: "mcp_tool_call", persist: ["session", "always"] },
      }, "mcpServer/elicitation/request");
      await waitFor(() => callback.mock.calls.length === 1);
      expect(h.responses()).toEqual([]);
      answer(); // Explicit user selection, not approval-mode auto-accept.
      await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result).toEqual({ action: "accept", content: {}, _meta: { persist: "always" } });
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); await removeTempRoot(root); }
  });

  it.each(["abort", "resolved", "complete", "child"])("retires MCP consent on %s and ignores a late persistent grant", async (reason) => {
    let answer!: () => void, signal: AbortSignal | undefined;
    const callback = vi.fn((input: EngineApprovalRequest) => new Promise<EngineApprovalDecision>((resolve) => {
      signal = input.abortSignal;
      const value = input.toolInput as { questions: { question: string }[] };
      answer = () => resolve({ behavior: "allow", updatedInput: { answers: { [value.questions[0]!.question]: "始终允许" } } });
    }));
    const h = await boot(callback);
    try {
      h.request({ threadId: question.threadId, turnId: question.turnId, serverName: "fixture", mode: "form",
        message: "Allow synthetic consent?", requestedSchema: { type: "object", properties: {} },
        _meta: { codex_approval_kind: "mcp_tool_call", persist: ["session", "always"] },
      }, "mcpServer/elicitation/request");
      await waitFor(() => callback.mock.calls.length === 1);
      if (reason === "abort") h.controller.abort();
      else if (reason === "complete") h.finish();
      else if (reason === "child") h.child.close(1);
      else h.child.stdout.emitData(JSON.stringify({ method: "serverRequest/resolved", params: { threadId: question.threadId, requestId: "native-question" } }) + "\n");
      await waitFor(() => signal!.aborted);
      answer(); await new Promise((resolve) => setImmediate(resolve));
      expect(h.responses()).toEqual(["abort", "complete"].includes(reason) ? [{ jsonrpc: "2.0", id: "native-question", result: { action: "cancel" } }] : []);
      if (reason === "resolved") h.finish();
      await h.turn.catch(() => undefined);
    } finally { h.adapter.destroy(); }
  });

  it.each(["item/commandExecution/requestApproval", "item/fileChange/requestApproval"])("retires %s on process replacement and ignores late approval", async (method) => {
    let answer!: (decision: EngineApprovalDecision) => void;
    let signal: AbortSignal | undefined;
    const callback = vi.fn((request: EngineApprovalRequest) => { signal = request.abortSignal; return new Promise<EngineApprovalDecision>((resolve) => { answer = resolve; }); });
    const h = await boot(callback);
    try {
      h.request({ threadId: question.threadId, turnId: question.turnId, command: "fixture-command" }, method);
      await waitFor(() => callback.mock.calls.length === 1);
      h.child.close(1);
      expect(signal?.aborted).toBe(true);
      const replacement = new FakeChildProcess();
      (h.adapter as unknown as { child: FakeChildProcess }).child = replacement;
      answer({ behavior: "allow", scope: "session" });
      await new Promise(resolve => setImmediate(resolve));
      expect(replacement.stdin.lines).toEqual([]);
      await h.turn.catch(() => undefined);
    } finally { h.adapter.destroy(); }
  });

  it.each(["abort", "resolved", "complete"])("cancels command approval on %s without accepting a late click", async (reason) => {
    let answer!: (decision: EngineApprovalDecision) => void;
    let signal: AbortSignal | undefined;
    const callback = vi.fn((request: EngineApprovalRequest) => { signal = request.abortSignal; return new Promise<EngineApprovalDecision>((resolve) => { answer = resolve; }); });
    const h = await boot(callback);
    try {
      h.request({ threadId: question.threadId, turnId: question.turnId }, "item/commandExecution/requestApproval");
      await waitFor(() => callback.mock.calls.length === 1);
      if (reason === "abort") h.controller.abort();
      else if (reason === "complete") h.finish();
      else h.child.stdout.emitData(JSON.stringify({ method: "serverRequest/resolved", params: { threadId: question.threadId, requestId: "native-question" } }) + "\n");
      expect(signal?.aborted).toBe(true);
      answer({ behavior: "allow" });
      await new Promise(resolve => setImmediate(resolve));
      expect(h.responses()).toEqual(reason === "resolved" ? [] : [{ jsonrpc: "2.0", id: "native-question", result: { decision: "decline" } }]);
      if (reason === "resolved") h.finish();
      await h.turn.catch(() => undefined);
    } finally { h.adapter.destroy(); }
  });

  const permission = { threadId: question.threadId, turnId: question.turnId, itemId: "permission-item", cwd: "/workspace", startedAtMs: 123,
    permissions: { fileSystem: { read: ["/tmp/native-fixture"] }, network: { enabled: true } }, reason: "Read the fixture" };
  async function bootPermission(callback: (request: EngineApprovalRequest) => Promise<EngineApprovalDecision>, approvalMode = "normal") {
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-permissions-"));
    const config = path.join(root, "config.json"); await writeFile(config, JSON.stringify({ approvalMode }));
    const h = await boot(callback, config);
    return { ...h, cleanup: async () => { h.adapter.destroy(); await removeTempRoot(root); } };
  }
  it.each(["once", "session", "deny"])("returns a native permission profile for %s without turning it into a command decision", async (choice) => {
    const callback = vi.fn().mockResolvedValue(choice === "deny" ? { behavior: "deny" } : { behavior: "allow", scope: choice });
    const h = await bootPermission(callback);
    try {
      h.request(permission, "item/permissions/requestApproval"); await waitFor(() => h.responses().length === 1);
      expect(callback).toHaveBeenCalledWith(expect.objectContaining({ toolName: "Codex additional permissions", cwd: permission.cwd,
        approvalScopes: { once: "turn", session: "session" }, abortSignal: expect.any(AbortSignal), toolInput: expect.objectContaining({ permissions: permission.permissions }) }));
      expect(h.responses()[0].result).toEqual({ permissions: choice === "deny" ? {} : permission.permissions, scope: choice === "session" ? "session" : "turn" });
      expect(h.onEngineEvent).toHaveBeenCalledWith(expect.objectContaining({ toolUseId: permission.itemId }));
      expect(h.onEngineEvent).toHaveBeenCalledWith(expect.objectContaining({ type: "tool_result", toolUseId: permission.itemId, isError: choice === "deny" }));
      h.finish(); await h.turn;
    } finally { await h.cleanup(); }
  });
  it.each(["bypass", "full-auto"])("does not silently grant unexpected native permissions in %s", async (mode) => {
    const callback = vi.fn().mockResolvedValue({ behavior: "allow" }), h = await bootPermission(callback, mode);
    try {
      h.request(permission, "item/permissions/requestApproval"); await waitFor(() => h.responses().length === 1);
      expect(callback).not.toHaveBeenCalled(); expect(h.responses()[0].result).toEqual({ permissions: {}, scope: "turn" });
      h.finish(); await h.turn;
    } finally { await h.cleanup(); }
  });
  it("keeps a sent native permission response settled if its progress renderer fails", async () => {
    const h = await bootPermission(async () => ({ behavior: "allow" }));
    h.onEngineEvent.mockImplementation((event) => { if (event.type === "tool_result") throw new Error("progress unavailable"); });
    try {
      h.request(permission, "item/permissions/requestApproval"); await waitFor(() => h.responses().length === 1);
      h.finish(); await expect(h.turn).resolves.toMatchObject({ text: "Done" });
      expect(h.responses()[0].result).toEqual({ permissions: permission.permissions, scope: "turn" });
    } finally { await h.cleanup(); }
  });
  it.each(["abort", "resolved", "complete", "child"])("retires native permission requests on %s and ignores late grants", async (reason) => {
    let answer!: (decision: EngineApprovalDecision) => void, signal: AbortSignal | undefined;
    const callback = vi.fn((request: EngineApprovalRequest) => { signal = request.abortSignal; return new Promise<EngineApprovalDecision>((resolve) => { answer = resolve; }); });
    const h = await bootPermission(callback);
    try {
      h.request(permission, "item/permissions/requestApproval"); await waitFor(() => callback.mock.calls.length === 1);
      if (reason === "abort") h.controller.abort();
      else if (reason === "complete") h.finish();
      else if (reason === "child") h.child.close(1);
      else h.child.stdout.emitData(JSON.stringify({ method: "serverRequest/resolved", params: { threadId: permission.threadId, requestId: "native-question" } }) + "\n");
      await waitFor(() => signal!.aborted);
      answer({ behavior: "allow", scope: "session" }); await new Promise((resolve) => setImmediate(resolve));
      expect(h.responses()).toEqual(["abort", "complete"].includes(reason) ? [{ jsonrpc: "2.0", id: "native-question", result: { permissions: {}, scope: "turn" } }] : []);
      if (reason === "resolved") h.finish();
      await h.turn.catch(() => undefined);
    } finally { await h.cleanup(); }
  });
  it.each(["wrong-thread", "wrong-turn", "unknown-profile"])("denies %s permission requests without failing the turn", async (kind) => {
    const callback = vi.fn().mockResolvedValue({ behavior: "allow" }), h = await bootPermission(callback);
    try {
      h.request({ ...permission, ...(kind === "wrong-thread" ? { threadId: "other" } : kind === "wrong-turn" ? { turnId: "other" } : { permissions: { network: { enabled: true, unknownConstraint: true } } }) }, "item/permissions/requestApproval");
      await waitFor(() => h.responses().length === 1);
      expect(callback).not.toHaveBeenCalled(); expect(h.responses()[0].result).toEqual({ permissions: {}, scope: "turn" });
      h.finish(); await expect(h.turn).resolves.toMatchObject({ text: "Done" });
    } finally { await h.cleanup(); }
  });
});

function createAdapterWithWriterLockProbe(
  spawnFn: ReturnType<typeof createSpawnHarness>["spawnFn"] | (() => FakeChildProcess),
  findThreadWriterLockHolder: () => Promise<{
    pid: number;
    command?: string;
    isOwnChild: boolean;
    appLabel?: string;
  } | null>,
): CodexAppServerAdapter {
  return new CodexAppServerAdapter(
    "codex",
    process.cwd(),
    spawnFn,
    undefined,
    undefined,
    undefined,
    undefined,
    CODEX_APP_SERVER_TURN_TIMEOUT_MS,
    CODEX_APP_SERVER_INACTIVITY_TIMEOUT_MS,
    CODEX_APP_SERVER_THREAD_READ_TIMEOUT_MS,
    { findThreadWriterLockHolder },
  );
}

describe("CodexAppServerAdapter", () => {
  it("stops before dispatch when the initial session observer never returns", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const controller = new AbortController();
    let release!: () => void;
    const held = new Promise<void>(resolve => { release = resolve; });
    let observed = false;
    let outcome: unknown;
    let settled = false;
    const result = adapter.sendUserMessage("tarobot-held-session", {
      text: "sample", files: [], abortSignal: controller.signal,
      onEngineEvent: event => {
        if (event.type === "session") { observed = true; return held; }
      },
    });
    void result.then(() => { settled = true; }, error => { settled = true; outcome = error; });
    const frames = () => child.stdin.lines.map(line => JSON.parse(line));
    try {
      for (const [method, response] of [["initialize", {}], ["thread/start", { thread: { id: "held-session" } }]] as const) {
        await waitFor(() => frames().some(frame => frame.method === method));
        child.stdout.emitData(JSON.stringify({ id: frames().find(frame => frame.method === method)!.id, result: response }) + "\n");
      }
      await waitFor(() => observed);
      controller.abort();
      await waitFor(() => settled);
      expect(outcome).toEqual(new Error("Codex app-server turn aborted"));
      expect(frames().some(frame => frame.method === "turn/start")).toBe(false);
      expect(Reflect.get(adapter, "isIdle").call(adapter)).toBe(true);
    } finally {
      release();
      await result.catch(() => {});
      await adapter.destroy();
    }
  });

  it.each([false, true])("captures native in-turn compaction and rejects foreign turns (throwing observer=%s)", async throwing => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const events: EngineStreamEvent[] = [];
    try {
      const result = adapter.sendUserMessage("tarobot-auto-compact", { text: "continue", files: [], onEngineEvent: event => {
        events.push(event); if (throwing && event.type === "context_compaction") throw new Error("observer failed");
      } });
      await waitFor(() => child.stdin.lines.length >= 1);
      const emit = (value: unknown) => child.stdout.emitData(JSON.stringify(value) + "\n");
      emit({ id: JSON.parse(child.stdin.lines[0]).id, result: { platformOs: "macos" } });
      await waitFor(() => child.stdin.lines.length >= 2);
      emit({ id: JSON.parse(child.stdin.lines[1]).id, result: { thread: { id: "native-compact" } } });
      await waitFor(() => child.stdin.lines.length >= 3);
      emit({ id: JSON.parse(child.stdin.lines[2]).id, result: { turn: { id: "turn-current" } } });
      // Let the turn/start response bind its native ID before delivering a
      // deliberately stale notification (the transport callback is async).
      await new Promise(resolve => setImmediate(resolve));
      const compact = (method: string, turnId = "turn-current") => emit({ method, params: { threadId: "native-compact", turnId, item: { type: "contextCompaction", id: "compact-item" } } });
      compact("item/started", "old-turn"); compact("item/completed", "old-turn");
      compact("item/started"); compact("item/completed");
      expect(events.filter(e => e.type === "context_compaction").map(e => [e.id, e.status])).toEqual([["compact-item", "started"], ["compact-item", "completed"]]);
      emit({ method: "item/agentMessage/delta", params: { threadId: "native-compact", turnId: "turn-current", delta: "continued" } });
      emit({ method: "turn/completed", params: { threadId: "native-compact", turn: { id: "turn-current", status: "completed", items: [], error: null } } });
      await expect(result).resolves.toMatchObject({ text: "continued" });
    } finally { await adapter.destroy(); }
  });
  it("allows active long-running turns up to six hours by default", () => {
    expect(CODEX_APP_SERVER_TURN_TIMEOUT_MS).toBe(6 * 60 * 60_000);
  });

  it("defaults the inactivity diagnostic interval to thirty minutes", () => {
    expect(CODEX_APP_SERVER_INACTIVITY_TIMEOUT_MS).toBe(30 * 60_000);
  });

  describe("native compaction belongs to the user's turn", () => {
    async function start(used: number, signal?: AbortSignal) {
      const { child, spawnFn } = createSpawnHarness();
      const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
      const threadId = "thread-compact";
      const emit = (message: unknown) => child.stdout.emitData(JSON.stringify(message) + "\n");
      const frames = () => child.stdin.lines.map(line => JSON.parse(line));
      const next = async (index: number, method: string) => {
        await waitFor(() => child.stdin.lines.length > index);
        const request = frames()[index];
        expect(request.method).toBe(method);
        return request;
      };
      const answer = async (index: number, method: string, result: unknown) => emit({ id: (await next(index, method)).id, result });
      const notify = (method: string, params: object) => emit({ method, params: { threadId, ...params } });
      const usage = (turnId: string, totalTokens: number) => notify("thread/tokenUsage/updated", {
        turnId, tokenUsage: { last: { totalTokens }, total: { totalTokens: 999999 }, modelContextWindow: 100000 },
      });
      const finish = (id: string, text: string) => notify("turn/completed", {
        turn: { id, status: "completed", items: [{ type: "agentMessage", text }] },
      });
      const initial = adapter.sendUserMessage("tarobot-compact", { text: "first", files: [] });
      await answer(0, "initialize", { platformOs: "macos" });
      await answer(1, "thread/start", { thread: { id: threadId } });
      await answer(2, "turn/start", { turn: { id: "first" } });
      notify("turn/started", { turn: { id: "first" } });
      usage("first", used);
      finish("first", "first answer");
      await expect(initial).resolves.toMatchObject({ text: "first answer", sessionId: threadId });
      const events: EngineStreamEvent[] = [];
      const send = () => adapter.sendUserMessage(threadId, { text: "second", files: [], abortSignal: signal, onEngineEvent: e => { events.push(e); } });
      const compact = (phase: "started" | "completed", turnId = "second") =>
        notify("item/" + phase, { turnId, item: { type: "contextCompaction", id: "native" } });
      return { adapter, threadId, send, notify, compact, answer, next, frames, finish, usage,
        progress: () => events.filter(e => e.type === "context_compaction").map(e => e.status) };
    }

    it.each([79999, 80000, 82240, 100000])("submits on the same thread at %i tokens without predicting the CLI's threshold", async used => {
      const f = await start(used);
      try {
        expect(await f.adapter.getContextUsage(f.threadId)).toEqual({ pressureTokens: used, contextWindow: 100000 });
        const result = f.send();
        expect((await f.next(3, "turn/start")).params.threadId).toBe(f.threadId);
        f.compact("completed", "first");
        f.finish("first", "late old answer");
        await f.answer(3, "turn/start", { turn: { id: "second" } });
        f.finish("second", "current answer");
        await expect(result).resolves.toMatchObject({ text: "current answer" });
        expect(f.progress()).toEqual([]);
        expect(f.frames()).toHaveLength(4);
      } finally { await f.adapter.destroy(); }
    });

    it("steers the actual turn during compression and waits for its answer, including delayed receipts", async () => {
      const f = await start(94000);
      try {
        const result = f.send();
        await f.answer(3, "turn/start", { turn: { id: "second" } });
        f.notify("turn/started", { turn: { id: "second" } });
        f.compact("started");
        expect(f.progress()).toEqual(["started"]);
        expect(Reflect.get(f.adapter, "isIdle").call(f.adapter)).toBe(false);
        await expect(f.adapter.sendUserMessage(f.threadId, { text: "racing", files: [] })).rejects.toThrow("in-flight turn");
        const steer = f.adapter.steerActiveTurn(f.threadId, { text: "add this", throwOnError: true });
        expect((await f.next(4, "turn/steer")).params).toMatchObject({
          threadId: f.threadId, expectedTurnId: "second", input: [{ type: "text", text: "add this" }],
        });
        await f.answer(4, "turn/steer", { turnId: "second" });
        await expect(steer).resolves.toBe(true);
        f.compact("completed");
        f.notify("thread/compacted", { turnId: "second" });
        f.usage("second", 7500);
        f.finish("second", "continued");
        await expect(result).resolves.toMatchObject({ text: "continued" });
        expect(f.progress()).toEqual(["started", "completed"]);
        expect(await f.adapter.getContextUsage(f.threadId)).toEqual({ pressureTokens: 7500, contextWindow: 100000 });
        const follow = f.send();
        await f.next(5, "turn/start");
        f.compact("started");
        f.notify("thread/compacted", { turnId: "second" });
        f.finish("second", "stale");
        await f.answer(5, "turn/start", { turn: { id: "third" } });
        f.finish("third", "new answer");
        await expect(follow).resolves.toMatchObject({ text: "new answer" });
        expect(f.frames()).toHaveLength(6);
        expect(f.progress()).toEqual(["started", "completed"]);
      } finally { await f.adapter.destroy(); }
    });

    it("keeps the original thread on a failed native turn without silently replaying the message", async () => {
      const f = await start(99000);
      try {
        const result = f.send();
        await f.answer(3, "turn/start", { turn: { id: "second" } });
        f.compact("started");
        f.notify("turn/completed", { turn: { id: "second", status: "failed", error: { message: "summary unavailable" }, items: [] } });
        await expect(result).rejects.toThrow("summary unavailable");
        expect(f.frames()).toHaveLength(4);
        expect(f.progress()).not.toContain("completed");
        await expect(f.adapter.steerActiveTurn(f.threadId, { text: "late" })).resolves.toBe(false);
        const retry = f.send();
        expect((await f.next(4, "turn/start")).params.threadId).toBe(f.threadId);
        await f.answer(4, "turn/start", { turn: { id: "retry" } });
        f.finish("retry", "recovered");
        await expect(retry).resolves.toMatchObject({ text: "recovered" });
      } finally { await f.adapter.destroy(); }
    });

    it("preserves buffered goal progress when a new start acknowledges the stopped turn", async () => {
      const f = await goalFixture(), stop = new AbortController();
      try {
        const foreground = f.adapter.sendUserMessage(f.goal.threadId, { text: "first", files: [], abortSignal: stop.signal });
        const stopped = expect(foreground).rejects.toThrow(/aborted/);
        await f.respond("turn/start", { turn: { id: "old" } });
        await new Promise(resolve => setImmediate(resolve));
        stop.abort();
        await stopped;
        await f.respond("turn/interrupt", {});
        const next = f.adapter.sendUserMessage(f.goal.threadId, { text: "second", files: [] });
        const uncertain = expect(next).rejects.toMatchObject({ reason: "merged" });
        await f.respond("thread/resume", { thread: { id: f.goal.threadId } });
        await waitFor(() => f.frames().filter(frame => frame.method === "turn/start").length === 2);
        f.emit("turn/started", { turn: { id: "pursuit" } });
        f.emit("item/agentMessage/delta", { turnId: "pursuit", delta: "preserved" });
        await f.respond("turn/start", { turn: { id: "old" } }, 2);
        await uncertain;
        await waitFor(() => f.events.some(e => (e as { text?: string }).text === "preserved"));
      } finally { f.abort.abort(); await f.adapter.destroy(); }
    });

    it("ends without replay if the new start response names a retired turn", async () => {
      const stop = new AbortController();
      const f = await start(91000, stop.signal);
      try {
        const cancelled = expect(f.send()).rejects.toThrow(/aborted/);
        await f.answer(3, "turn/start", { turn: { id: "second" } });
        f.compact("started");
        stop.abort();
        await f.answer(4, "turn/interrupt", {});
        await cancelled;
        const next = f.adapter.sendUserMessage(f.threadId, { text: "new input", files: [] });
        const uncertain = expect(next).rejects.toMatchObject({ name: "EngineCancellationUnconfirmedError", reason: "merged" });
        await f.answer(5, "thread/resume", { thread: { id: f.threadId } });
        await f.answer(6, "turn/start", { turn: { id: "second" } });
        await uncertain;
        f.finish("second", "ambiguous");
        expect(Reflect.get(f.adapter, "isIdle").call(f.adapter)).toBe(true);
        expect(f.frames()).toHaveLength(7);
      } finally { await f.adapter.destroy(); }
    });

    it("ignores late compression after an inactivity timeout on the same thread", async () => {
      const f = await start(96000);
      try {
        Reflect.set(f.adapter, "turnInactivityTimeoutMs", 25);
        const inactive = expect(f.send()).rejects.toThrow(/became inactive/);
        await f.answer(3, "turn/start", { turn: { id: "second" } });
        f.compact("started");
        await inactive;
        await f.answer(4, "turn/interrupt", {});
        Reflect.set(f.adapter, "turnInactivityTimeoutMs", null);
        const next = f.send();
        await f.answer(5, "thread/resume", { thread: { id: f.threadId } });
        await f.next(6, "turn/start");
        f.compact("completed");
        f.finish("second", "lost owner");
        await f.answer(6, "turn/start", { turn: { id: "fresh" } });
        f.finish("fresh", "new answer");
        await expect(next).resolves.toMatchObject({ text: "new answer" });
        expect(f.progress()).toEqual(["started"]);
      } finally { await f.adapter.destroy(); }
    });

    it("does not leak a stopped foreground turn to the goal watching that thread", async () => {
      const f = await goalFixture(), stop = new AbortController();
      try {
        const turn = f.adapter.sendUserMessage(f.goal.threadId, { text: "temporary", files: [], abortSignal: stop.signal });
        const cancelled = expect(turn).rejects.toThrow(/aborted/);
        await f.respond("turn/start", { turn: { id: "foreground" } });
        await new Promise(resolve => setImmediate(resolve));
        f.emit("turn/started", { turn: { id: "foreground" } });
        stop.abort();
        await cancelled;
        f.emit("item/agentMessage/delta", { turnId: "foreground", delta: "late" });
        f.emit("turn/completed", { turn: { id: "foreground", status: "interrupted", items: [] } });
        f.emit("turn/started", { turn: { id: "goal" } });
        f.emit("item/agentMessage/delta", { turnId: "goal", delta: "goal only" });
        await waitFor(() => f.events.some(e => (e as { text?: string }).text === "goal only"));
        expect(f.events).not.toContainEqual(expect.objectContaining({ text: "late" }));
        expect(f.frames().filter(frame => frame.method === "turn/interrupt").map(frame => frame.params.turnId)).toEqual(["foreground"]);
      } finally { f.abort.abort(); await f.adapter.destroy(); }
    });

    it("ends the shell commands of a stopped turn and leaves the terminals of others", async () => {
      const controller = new AbortController();
      const f = await start(97000, controller.signal);
      const command = (phase: string, turnId: string, id: string) => f.notify(`item/${phase}`, { turnId, item: { type: "commandExecution", id, command: "sleep 300", status: phase === "started" ? "inProgress" : "completed" } });
      try {
        // Left running on purpose by the turn before.
        command("started", "first", "exec-server");
        const cancelled = expect(f.send()).rejects.toThrow(/aborted/);
        await f.answer(3, "turn/start", { turn: { id: "second" } });
        command("started", "second", "exec-done");
        command("completed", "second", "exec-done");
        command("started", "second", "exec-sleep");
        controller.abort();
        await cancelled;
        // Written before Codex took the interrupt.
        command("started", "second", "exec-late");
        await f.answer(4, "turn/interrupt", {});
        expect((await f.next(5, "thread/backgroundTerminals/list")).params).toEqual({ threadId: f.threadId });
        await f.answer(5, "thread/backgroundTerminals/list", { data: ["server", "sleep", "late"].map(name => ({ itemId: `exec-${name}`, processId: `process-${name}` })), nextCursor: null });
        expect((await f.next(6, "thread/backgroundTerminals/terminate")).params).toEqual({ threadId: f.threadId, processId: "process-sleep" });
        await f.answer(6, "thread/backgroundTerminals/terminate", { terminated: true });
        expect((await f.next(7, "thread/backgroundTerminals/terminate")).params).toEqual({ threadId: f.threadId, processId: "process-late" });
        await f.answer(7, "thread/backgroundTerminals/terminate", { terminated: true });
        expect(f.frames()).toHaveLength(8);
      } finally { await f.adapter.destroy(); }
    });

    it("interrupts the owned turn during compaction and ignores its late completion", async () => {
      const controller = new AbortController();
      const f = await start(95000, controller.signal);
      try {
        const result = f.send();
        await f.answer(3, "turn/start", { turn: { id: "second" } });
        f.notify("turn/started", { turn: { id: "second" } });
        f.compact("started");
        const cancelled = expect(result).rejects.toThrow(/abort|stop|cancel/i);
        controller.abort();
        expect((await f.next(4, "turn/interrupt")).params).toMatchObject({ threadId: f.threadId, turnId: "second" });
        await f.answer(4, "turn/interrupt", {});
        await cancelled;
        const next = f.adapter.sendUserMessage(f.threadId, { text: "after stop", files: [] });
        await f.answer(5, "thread/resume", { thread: { id: f.threadId } });
        expect((await f.next(6, "turn/start")).params.threadId).toBe(f.threadId);
        f.compact("completed");
        expect(Reflect.get(f.adapter, "pendingTurns").get(f.threadId).turnId).toBeFalsy();
        f.notify("turn/completed", { turn: { id: "second", status: "interrupted", items: [] } });
        await f.answer(6, "turn/start", { turn: { id: "third" } });
        f.finish("third", "fresh reply");
        await expect(next).resolves.toMatchObject({ text: "fresh reply" });
        expect(f.progress()).toEqual(["started"]);
        expect(f.frames()).toHaveLength(7);
      } finally { await f.adapter.destroy(); }
    });
  });

  it("sets a Codex thread goal through the app-server protocol", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", "/tmp/default-workspace", spawnFn);

    const promise = adapter.setThreadGoal("telegram-12345", {
      objective: "ship the release",
      tokenBudget: null,
      workspaceOverride: "/tmp/project",
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
    child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);

    await waitFor(() => child.stdin.lines.length >= 2);
    const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
    expect(threadStart.method).toBe("thread/start");
    expect(threadStart.params.cwd).toBe("/tmp/project");
    child.stdout.emitData(`{"id":${threadStart.id},"result":{"thread":{"id":"thread-123"}}}\n`);

    await waitFor(() => child.stdin.lines.length >= 3);
    const goalClear = JSON.parse(child.stdin.lines[2] ?? "{}");
    expect(goalClear).toMatchObject({ method: "thread/goal/clear", params: { threadId: "thread-123", origin: "user" } });
    child.stdout.emitData(JSON.stringify({ id: goalClear.id, result: { cleared: false } }) + "\n");
    await waitFor(() => child.stdin.lines.length >= 4);
    const goalSet = JSON.parse(child.stdin.lines[3] ?? "{}");
    expect(goalSet).toMatchObject({
      method: "thread/goal/set",
      params: {
        threadId: "thread-123",
        objective: "ship the release",
        tokenBudget: null,
        status: "active",
        origin: "user",
      },
    });
    child.stdout.emitData(`{"id":${goalSet.id},"result":{"goal":{"threadId":"thread-123","objective":"ship the release","status":"active","tokenBudget":null,"tokensUsed":0,"timeUsedSeconds":0,"createdAt":1,"updatedAt":1}}}\n`);

    await expect(promise).resolves.toEqual({
      goal: {
        threadId: "thread-123",
        objective: "ship the release",
        status: "active",
        tokenBudget: null,
        tokensUsed: 0,
        timeUsedSeconds: 0,
        createdAt: 1,
        updatedAt: 1,
      },
      sessionId: "thread-123",
    });
  });

  it("does not set a goal when stopped during native session publication", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", "/tmp/default-workspace", spawnFn);
    const abort = new AbortController();
    const promise = adapter.watchThreadGoal("telegram-publish-stop", {
      objective: "must not start", abortSignal: abort.signal,
      onEngineEvent: async (event) => { if (event.type === "session") abort.abort(); },
    });
    await waitFor(() => child.stdin.lines.length >= 1);
    const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
    child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);
    await waitFor(() => child.stdin.lines.length >= 2);
    const start = JSON.parse(child.stdin.lines[1] ?? "{}");
    child.stdout.emitData(`{"id":${start.id},"result":{"thread":{"id":"thread-stopped"}}}\n`);
    await expect(promise).resolves.toEqual({ goal: null, sessionId: "thread-stopped" });
    expect(child.stdin.lines.map((line) => JSON.parse(line).method)).not.toContain("thread/goal/set");
    adapter.destroy();
  });

  it("clears any existing goal before setting when watching, and resolves on the live status (not the stale set result)", async () => {
    // Regression: re-running /goal on a thread that already had a COMPLETE goal made
    // thread/goal/set return the stale "complete" status + old usage, so the watch
    // resolved instantly (e.g. a fresh "review the bugs" goal showing 432937 tokens as
    // done). watchThreadGoal must clear first so the new objective starts fresh.
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", "/tmp/default-workspace", spawnFn);
    const onEngineEvent = vi.fn();

    const promise = adapter.watchThreadGoal("telegram-12345", {
      objective: "review the bugs",
      tokenBudget: null,
      workspaceOverride: "/tmp/project",
      onEngineEvent,
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
    child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);

    await waitFor(() => child.stdin.lines.length >= 2);
    const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
    expect(threadStart.method).toBe("thread/start");
    child.stdout.emitData(`{"id":${threadStart.id},"result":{"thread":{"id":"thread-123"}}}\n`);

    // The fix: clear BEFORE set.
    await waitFor(() => child.stdin.lines.length >= 3);
    const goalClear = JSON.parse(child.stdin.lines[2] ?? "{}");
    expect(goalClear.method).toBe("thread/goal/clear");
    expect(onEngineEvent).toHaveBeenCalledWith({ type: "session", sessionId: "thread-123" });
    expect(goalClear.params).toMatchObject({ threadId: "thread-123" });
    child.stdout.emitData(`{"id":${goalClear.id},"result":{"cleared":true}}\n`);

    await waitFor(() => child.stdin.lines.length >= 4);
    const goalSet = JSON.parse(child.stdin.lines[3] ?? "{}");
    expect(goalSet).toMatchObject({
      method: "thread/goal/set",
      params: { threadId: "thread-123", objective: "review the bugs", tokenBudget: null },
    });
    // Set returns a fresh "active" goal (0 usage); the watch must NOT resolve on this.
    child.stdout.emitData(`{"id":${goalSet.id},"result":{"goal":{"threadId":"thread-123","objective":"review the bugs","status":"active","tokenBudget":null,"tokensUsed":0,"timeUsedSeconds":0,"createdAt":1,"updatedAt":1}}}\n`);

    child.stdout.emitData(JSON.stringify({ method: "item/started", params: { threadId: "thread-123", item: { id: "command-live", type: "commandExecution", command: "echo hi" } } }) + "\n");
    expect(onEngineEvent).toHaveBeenCalledWith(expect.objectContaining({ type: "tool_use", toolUseId: "command-live", toolInput: { command: "echo hi" } }));
    child.stdout.emitData(JSON.stringify({ method: "item/commandExecution/outputDelta", params: { threadId: "thread-123", itemId: "command-live", delta: "hi" } }) + "\n");
    expect(onEngineEvent).toHaveBeenCalledWith(expect.objectContaining({ type: "tool_progress", toolUseId: "command-live", text: "hi" }));
    child.stdout.emitData(JSON.stringify({ method: "item/completed", params: { threadId: "thread-123", item: { id: "command-live", type: "commandExecution", command: "echo hi", aggregatedOutput: "hi", exitCode: 0, durationMs: 100 } } }) + "\n");
    expect(onEngineEvent).toHaveBeenCalledWith(expect.objectContaining({ type: "tool_result", toolUseId: "command-live", output: "hi", exitCode: 0, durationMs: 100 }));

    // It resolves only when Codex's autonomous pursuit actually reaches complete.
    child.stdout.emitData(`{"method":"thread/goal/updated","params":{"threadId":"thread-123","goal":{"threadId":"thread-123","objective":"review the bugs","status":"complete","tokenBudget":null,"tokensUsed":1234,"timeUsedSeconds":56,"createdAt":1,"updatedAt":2}}}\n`);

    await waitFor(() => child.stdin.lines.some(line => JSON.parse(line).method === "thread/goal/get"));
    const confirmGoal = child.stdin.lines.map(line => JSON.parse(line)).find(frame => frame.method === "thread/goal/get");
    child.stdout.emitData(JSON.stringify({ id: confirmGoal.id, result: { goal: { threadId: "thread-123", objective: "review the bugs", status: "complete", tokenBudget: null, tokensUsed: 1234, timeUsedSeconds: 56, createdAt: 1, updatedAt: 2 } } }) + "\n");
    const result = await promise;
    expect(result.goal?.status).toBe("complete");
    expect(result.goal?.tokensUsed).toBe(1234);
  });

  it("ends an aborted goal setup when the initial session observer never returns", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", "/tmp/default-workspace", spawnFn);
    const stop = new AbortController();
    const event = vi.fn(() => new Promise<void>(() => undefined));
    const outcome = vi.fn();
    const watch = adapter.watchThreadGoal("telegram-12345", {
      objective: "work in a fixture", abortSignal: stop.signal, onEngineEvent: event,
    });
    void watch.then(outcome);
    try {
      await waitFor(() => child.stdin.lines.some(line => JSON.parse(line).method === "initialize"));
      const init = child.stdin.lines.map(line => JSON.parse(line)).find(frame => frame.method === "initialize");
      child.stdout.emitData(JSON.stringify({ id: init.id, result: { platformOs: "macos" } }) + "\n");
      await waitFor(() => child.stdin.lines.some(line => JSON.parse(line).method === "thread/start"));
      const started = child.stdin.lines.map(line => JSON.parse(line)).find(frame => frame.method === "thread/start");
      child.stdout.emitData(JSON.stringify({ id: started.id, result: { thread: { id: "fixture-thread" } } }) + "\n");
      await waitFor(() => event.mock.calls.length > 0);
      stop.abort();
      await waitFor(() => outcome.mock.calls.length > 0);
      expect(outcome).toHaveBeenCalledWith({ goal: null, sessionId: "fixture-thread" });
      expect(child.stdin.lines.some(line => JSON.parse(line).method.startsWith("thread/goal/"))).toBe(false);
    } finally { adapter.destroy(); }
  });

  it("rejects goal watchers when the app-server child exits instead of reporting a normal goal end", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", "/tmp/default-workspace", spawnFn);

    const promise = adapter.watchThreadGoal("telegram-12345", {
      objective: "keep shipping",
      tokenBudget: null,
      workspaceOverride: "/tmp/project",
      onEngineEvent: () => {},
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
    child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);

    await waitFor(() => child.stdin.lines.length >= 2);
    const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
    child.stdout.emitData(`{"id":${threadStart.id},"result":{"thread":{"id":"thread-123"}}}\n`);

    await waitFor(() => child.stdin.lines.length >= 3);
    const goalClear = JSON.parse(child.stdin.lines[2] ?? "{}");
    child.stdout.emitData(`{"id":${goalClear.id},"result":{"cleared":true}}\n`);

    await waitFor(() => child.stdin.lines.length >= 4);
    const goalSet = JSON.parse(child.stdin.lines[3] ?? "{}");
    child.stdout.emitData(`{"id":${goalSet.id},"result":{"goal":{"threadId":"thread-123","objective":"keep shipping","status":"active","tokenBudget":null,"tokensUsed":7,"timeUsedSeconds":2,"createdAt":1,"updatedAt":1}}}\n`);

    const failed = expect(promise).rejects.toThrow(/app-server.*exit|not running|stopped|destroyed/i);
    child.close(1);
    await failed;
  });

  it.each([false, true])("disarms an aborted goal without interrupting ordinary work (goal turn already ended: %s)", async (goalTurnEnded) => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", "/tmp/default-workspace", spawnFn);
    const abort = new AbortController();
    const watch = adapter.watchThreadGoal("telegram-goal-stop", { objective: "write a long story", abortSignal: abort.signal });
    const frames = () => child.stdin.lines.map((line) => JSON.parse(line));
    const respond = async (method: string, result: unknown) => {
      await waitFor(() => frames().some((frame) => frame.method === method));
      const frame = frames().reverse().find((frame) => frame.method === method)!;
      child.stdout.emitData(JSON.stringify({ id: frame.id, result }) + "\n");
    };
    await respond("initialize", { platformOs: "macos" });
    await respond("thread/start", { thread: { id: "thread-stop-goal" } });
    await respond("thread/goal/clear", { cleared: false });
    await respond("thread/goal/set", { goal: { threadId: "thread-stop-goal", objective: "write a long story", status: "active", tokenBudget: null, tokensUsed: 0, timeUsedSeconds: 0, createdAt: 1, updatedAt: 1 } });
    child.stdout.emitData(JSON.stringify({ method: "turn/started", params: { threadId: "thread-stop-goal", turn: { id: "autonomous-turn" } } }) + "\n");

    // Ordinary work shares the thread but owns a different native turn. Its
    // turn/started must never replace the goal's cancellation target.
    const ordinary = adapter.sendUserMessage("thread-stop-goal", { text: "ordinary question", files: [] });
    await respond("turn/start", { turn: { id: "ordinary-turn" } });
    child.stdout.emitData(JSON.stringify({ method: "turn/started", params: { threadId: "thread-stop-goal", turn: { id: "ordinary-turn" } } }) + "\n");
    if (goalTurnEnded) child.stdout.emitData(JSON.stringify({ method: "turn/completed", params: { threadId: "thread-stop-goal", turn: { id: "autonomous-turn", status: "completed" } } }) + "\n");
    abort.abort();
    await waitFor(() => frames().filter((f) => f.method === "thread/goal/clear").length === 2);
    expect(frames().filter((f) => f.method === "turn/interrupt")).toHaveLength(0);
    await respond("thread/goal/clear", { cleared: true });
    await watch;
    const interrupts = frames().filter((f) => f.method === "turn/interrupt");
    expect(interrupts).toHaveLength(goalTurnEnded ? 0 : 1);
    if (!goalTurnEnded) {
      expect(interrupts[0].params).toEqual({ threadId: "thread-stop-goal", turnId: "autonomous-turn" });
      child.stdout.emitData(JSON.stringify({ id: interrupts[0].id, result: {} }) + "\n");
    }
    child.stdout.emitData(JSON.stringify({ method: "turn/completed", params: { threadId: "thread-stop-goal", turn: { id: "autonomous-turn", status: "interrupted" } } }) + "\n");
    child.stdout.emitData(JSON.stringify({ method: "turn/completed", params: { threadId: "thread-stop-goal", turn: { id: "ordinary-turn", status: "completed", items: [{ type: "agentMessage", text: "ordinary answer" }] } } }) + "\n");
    expect((await ordinary).text).toBe("ordinary answer");
    adapter.destroy();
  });

  it("does not start a goal stopped during its initial clear", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", "/tmp/default-workspace", spawnFn);
    const abort = new AbortController();
    const watch = adapter.watchThreadGoal("telegram-stop-before-set", { objective: "must not start", abortSignal: abort.signal });
    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData(JSON.stringify({ id: JSON.parse(child.stdin.lines[0]!).id, result: {} }) + "\n");
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData(JSON.stringify({ id: JSON.parse(child.stdin.lines[1]!).id, result: { thread: { id: "thread-startup-stop" } } }) + "\n");
    await waitFor(() => child.stdin.lines.length >= 3);
    abort.abort();
    child.stdout.emitData(JSON.stringify({ id: JSON.parse(child.stdin.lines[2]!).id, result: { cleared: false } }) + "\n");
    await watch;
    expect(child.stdin.lines.map((line) => JSON.parse(line).method)).not.toContain("thread/goal/set");
    expect(child.stdin.lines.map((line) => JSON.parse(line).method)).not.toContain("turn/interrupt");
    adapter.destroy();
  });

  it("replays buffered goal start and completion after the ordinary turn gets its id", async () => {
    const f = await goalFixture();
    try {
      const ordinary = f.adapter.sendUserMessage(f.goal.threadId, { text: "ordinary", files: [] });
      await waitFor(() => f.frames().some((r) => r.method === "turn/start"));
      f.emit("turn/started", { turn: { id: "autonomous" } });
      f.emit("turn/completed", { turn: { id: "autonomous", status: "completed", items: [{ type: "agentMessage", text: "goal final" }] } });
      await f.respond("turn/start", { turn: { id: "ordinary" } });
      await Promise.resolve();
      f.emit("thread/goal/updated", { goal: { ...f.goal, status: "complete" } });
      await f.respond("thread/goal/get", { goal: { ...f.goal, status: "complete" } });
      expect((await f.watch).goal?.status).toBe("complete");
      expect(f.events).toContainEqual({ type: "result", text: "goal final", sessionId: f.goal.threadId });
      f.emit("turn/completed", { turn: { id: "ordinary", status: "completed", items: [{ type: "agentMessage", text: "ordinary final" }] } });
      expect((await ordinary).text).toBe("ordinary final");
    } finally { f.adapter.destroy(); }
  });

  it("never adopts a retired goal id while the next ordinary turn waits for its id", async () => {
    const f = await goalFixture();
    try {
      f.emit("turn/started", { turn: { id: "retired-goal" } });
      const ordinary = f.adapter.sendUserMessage(f.goal.threadId, { text: "ordinary", files: [] });
      await waitFor(() => f.frames().some((r) => r.method === "turn/start"));
      f.abort.abort(); await f.respond("thread/goal/clear", { cleared: true }, 2); await f.watch;
      f.emit("item/agentMessage/delta", { turnId: "retired-goal", delta: "wrong answer" });
      f.emit("turn/completed", { turn: { id: "retired-goal", status: "interrupted", items: [{ type: "agentMessage", text: "wrong answer" }] } });
      await f.respond("turn/start", { turn: { id: "ordinary" } });
      f.emit("turn/completed", { turn: { id: "ordinary", status: "completed", items: [{ type: "agentMessage", text: "right answer" }] } });
      expect((await ordinary).text).toBe("right answer");
    } finally { f.adapter.destroy(); }
  });

  it("does not reclassify an aborted unidentified ordinary turn as goal work", async () => {
    const f = await goalFixture();
    try {
      f.emit("turn/started", { turn: { id: "real-goal" } });
      const abort = new AbortController(), ordinary = f.adapter.sendUserMessage(f.goal.threadId, { text: "ordinary", files: [], abortSignal: abort.signal });
      const rejected = expect(ordinary).rejects.toThrow("aborted");
      await waitFor(() => f.frames().some((r) => r.method === "turn/start"));
      abort.abort(); await rejected;
      f.emit("turn/started", { turn: { id: "aborted-ordinary" } });
      f.emit("item/agentMessage/delta", { turnId: "aborted-ordinary", delta: "must not enter goal" });
      await f.respond("turn/start", { turn: { id: "aborted-ordinary" } });
      f.abort.abort();
      // Ordinary abort invalidates only our loaded-thread cache. Goal cleanup
      // already owns the exact native thread; never re-resolve into a fallback.
      await f.respond("thread/goal/clear", { cleared: true }, 2); await f.watch;
      expect(f.frames().filter((r) => r.method === "thread/resume")).toHaveLength(0);
      expect(f.frames().filter((r) => r.method === "turn/interrupt").map((r) => r.params.turnId)).toEqual(["aborted-ordinary", "real-goal"]);
      expect(JSON.stringify(f.events)).not.toContain("must not enter goal");
    } finally { f.adapter.destroy(); }
  });

  it("keeps a final answer streaming beyond one minute while its owned turn is active", async () => {
    const f = await goalFixture();
    f.emit("turn/started", { turn: { id: "long-final" } });
    vi.useFakeTimers();
    try {
      f.emit("thread/goal/updated", { goal: { ...f.goal, status: "complete" } });
      await vi.advanceTimersByTimeAsync(0);
      await f.respond("thread/goal/get", { goal: { ...f.goal, status: "complete" } });
      await vi.advanceTimersByTimeAsync(40_000);
      f.emit("item/agentMessage/delta", { turnId: "long-final", delta: "still writing" });
      await vi.advanceTimersByTimeAsync(40_000);
      expect(f.frames().filter((r) => r.method === "turn/interrupt")).toHaveLength(0);
      f.emit("turn/completed", { turn: { id: "long-final", status: "completed", items: [{ type: "agentMessage", text: "finished answer" }] } });
      expect((await f.watch).goal?.status).toBe("complete");
    } finally { f.adapter.destroy(); vi.useRealTimers(); }
  });

  it.each([false, true])("retains a completed goal's final native turn, with bounded failure (missing end: %s)", async (missingEnd) => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", "/tmp/default-workspace", spawnFn);
    const onEngineEvent = vi.fn();
    const watch = adapter.watchThreadGoal("telegram-final-goal", { objective: "compute", onEngineEvent });
    const frames = () => child.stdin.lines.map((line) => JSON.parse(line));
    const respond = async (method: string, result: unknown) => {
      await waitFor(() => frames().some((f) => f.method === method));
      child.stdout.emitData(JSON.stringify({ id: frames().find((f) => f.method === method).id, result }) + "\n");
    };
    await respond("initialize", {});
    await respond("thread/start", { thread: { id: "thread-final-goal" } });
    await respond("thread/goal/clear", { cleared: false });
    const goal = { threadId: "thread-final-goal", objective: "compute", status: "active", tokenBudget: null, tokensUsed: 0, timeUsedSeconds: 0, createdAt: 1, updatedAt: 1 };
    await respond("thread/goal/set", { goal });
    child.stdout.emitData(JSON.stringify({ method: "turn/started", params: { threadId: goal.threadId, turn: { id: "goal-final-turn" } } }) + "\n");
    let settled = false; void watch.then(() => { settled = true; }, () => { settled = true; });
    if (missingEnd) vi.useFakeTimers();
    try {
      child.stdout.emitData(JSON.stringify({ method: "thread/goal/updated", params: { threadId: goal.threadId, goal: { ...goal, status: "complete" } } }) + "\n");
      for (let i = 0; i < 16; i++) await Promise.resolve();
      await respond("thread/goal/get", { goal: { ...goal, status: "complete" } });
      for (let i = 0; i < 16; i++) await Promise.resolve();
      expect(settled).toBe(false);
      if (missingEnd) {
        const failure = expect(watch).rejects.toThrow("final native turn did not finish");
        await vi.advanceTimersByTimeAsync(CODEX_GOAL_FINAL_TURN_TIMEOUT_MS);
        await failure;
        expect(frames().find((f) => f.method === "turn/interrupt")?.params).toEqual({ threadId: goal.threadId, turnId: "goal-final-turn" });
      } else {
        child.stdout.emitData(JSON.stringify({ method: "turn/completed", params: { threadId: goal.threadId, turn: { id: "goal-final-turn", status: "completed", items: [{ type: "agentMessage", text: "SUM:456" }] } } }) + "\n");
        expect((await watch).goal?.status).toBe("complete");
        expect(onEngineEvent).toHaveBeenCalledWith({ type: "result", text: "SUM:456", sessionId: goal.threadId });
        expect(frames().filter((f) => f.method === "turn/interrupt")).toHaveLength(0);
      }
    } finally { adapter.destroy(); if (missingEnd) vi.useRealTimers(); }
  });

  it("times out a wedged goal RPC instead of leaving the watcher permanently busy", async () => {
    vi.useFakeTimers();
    try {
      const { child, spawnFn } = createSpawnHarness();
      const adapter = new CodexAppServerAdapter("codex", "/tmp/default-workspace", spawnFn);
      const promise = adapter.watchThreadGoal("telegram-12345", {
        objective: "bounded goal rpc",
        workspaceOverride: "/tmp/project",
      });

      await vi.advanceTimersByTimeAsync(0);
      const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
      child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);
      await vi.advanceTimersByTimeAsync(0);
      const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
      child.stdout.emitData(`{"id":${threadStart.id},"result":{"thread":{"id":"thread-goal-timeout"}}}\n`);
      await vi.advanceTimersByTimeAsync(0);
      expect(JSON.parse(child.stdin.lines[2] ?? "{}").method).toBe("thread/goal/clear");

      const assertion = expect(promise).rejects.toThrow(/thread\/goal\/(set|clear)|not running/);
      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_GOAL_RPC_TIMEOUT_MS);
      await vi.advanceTimersByTimeAsync(0);
      await assertion;
      expect(child.killCalls).toBe(1);
      expect((adapter as unknown as { isIdle(): boolean }).isIdle()).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("times out and destroys app-server when initialize never replies", async () => {
    vi.useFakeTimers();
    try {
      const { child, spawnFn } = createSpawnHarness();
      const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
      });

      await vi.advanceTimersByTimeAsync(0);
      expect(child.stdin.lines).toHaveLength(1);
      expect(JSON.parse(child.stdin.lines[0] ?? "{}").method).toBe("initialize");

      const assertion = expect(promise).rejects.toThrow("Codex app-server initialize timed out");
      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_INITIALIZE_TIMEOUT_MS);
      await assertion;
      expect(child.killCalls).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("ignores late stdout from a retired app-server before its replacement starts", async () => {
    vi.useFakeTimers();
    const childA = new FakeChildProcess();
    const childB = new FakeChildProcess();
    const children = [childA, childB];
    const spawnFn = () => {
      const child = children.shift();
      if (!child) {
        throw new Error("no more fake children");
      }
      return child;
    };
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn as never);

    try {
      const firstInitialize = adapter.validateExternalSession("telegram-first");
      await vi.advanceTimersByTimeAsync(0);
      const initializeA = JSON.parse(childA.stdin.lines[0] ?? "{}");
      childA.stdout.emitData(`{"id":${initializeA.id},"result":{"platformOs":"macos"}}\n`);
      await expect(firstInitialize).resolves.toBeUndefined();

      adapter.destroy();
      childA.stdout.emitData("iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB");

      const secondInitialize = adapter.validateExternalSession("telegram-second");
      const assertion = expect(secondInitialize).resolves.toBeUndefined();
      await vi.advanceTimersByTimeAsync(0);
      const initializeB = JSON.parse(childB.stdin.lines[0] ?? "{}");
      childB.stdout.emitData(`{"id":${initializeB.id},"result":{"platformOs":"macos"}}\n`);
      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_INITIALIZE_TIMEOUT_MS);

      await assertion;
    } finally {
      adapter.destroy();
      vi.useRealTimers();
    }
  });

  it("times out and destroys app-server when thread/start never replies", async () => {
    vi.useFakeTimers();
    try {
      const childA = new FakeChildProcess();
      const childB = new FakeChildProcess();
      const children = [childA, childB];
      const spawnFn = () => {
        const child = children.shift();
        if (!child) {
          throw new Error("no more fake children");
        }
        return child;
      };
      const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn as never);

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
      });

      await vi.advanceTimersByTimeAsync(0);
      childA.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await vi.advanceTimersByTimeAsync(0);
      expect(childA.stdin.lines).toHaveLength(2);
      expect(JSON.parse(childA.stdin.lines[1] ?? "{}").method).toBe("thread/start");

      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_THREAD_READ_TIMEOUT_MS);
      await vi.advanceTimersByTimeAsync(0);
      expect(childA.killCalls).toBe(1);
      const retryInitialize = JSON.parse(childB.stdin.lines[0] ?? "{}");
      expect(retryInitialize.method).toBe("initialize");
      childB.stdout.emitData(`{"id":${retryInitialize.id},"result":{"platformOs":"windows"}}\n`);
      await vi.advanceTimersByTimeAsync(0);
      expect(JSON.parse(childB.stdin.lines[1] ?? "{}").method).toBe("thread/start");

      const assertion = expect(promise).rejects.toMatchObject({
        name: "ThreadReadTimeoutError",
        message: expect.stringContaining("Codex app-server thread/start timed out"),
      });
      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_THREAD_READ_TIMEOUT_MS);
      await assertion;
      expect(childB.killCalls).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("retries thread/start once on a fresh app-server after a read timeout", async () => {
    vi.useFakeTimers();
    try {
      const childA = new FakeChildProcess();
      const childB = new FakeChildProcess();
      const children = [childA, childB];
      const spawnFn = () => {
        const child = children.shift();
        if (!child) {
          throw new Error("no more fake children");
        }
        return child;
      };
      const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn as never);

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
      });

      await vi.advanceTimersByTimeAsync(0);
      childA.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await vi.advanceTimersByTimeAsync(0);
      expect(JSON.parse(childA.stdin.lines[1] ?? "{}").method).toBe("thread/start");

      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_THREAD_READ_TIMEOUT_MS);
      await vi.advanceTimersByTimeAsync(0);
      expect(childA.killCalls).toBe(1);
      const retryInitialize = JSON.parse(childB.stdin.lines[0] ?? "{}");
      expect(retryInitialize.method).toBe("initialize");

      childB.stdout.emitData(`{"id":${retryInitialize.id},"result":{"platformOs":"windows"}}\n`);
      await vi.advanceTimersByTimeAsync(0);
      const retryThreadStart = JSON.parse(childB.stdin.lines[1] ?? "{}");
      childB.stdout.emitData(`{"id":${retryThreadStart.id},"result":{"thread":{"id":"thread-retry"}}}\n`);
      await vi.advanceTimersByTimeAsync(0);
      expect(JSON.parse(childB.stdin.lines[2] ?? "{}").method).toBe("turn/start");
      childB.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-retry","item":{"type":"agentMessage","text":"ok after retry"}}}\n');
      childB.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-retry","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');

      await expect(promise).resolves.toEqual({
        text: "ok after retry",
        sessionId: "thread-retry",
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it("overrides approval policy when resuming and starting a turn", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const onEngineEvent = vi.fn();

    const promise = adapter.sendUserMessage("thread-existing", {
      text: "Hello",
      files: [],
      onEngineEvent,
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
    child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);

    await waitFor(() => child.stdin.lines.length >= 2);
    const resume = JSON.parse(child.stdin.lines[1] ?? "{}");
    expect(resume).toMatchObject({
      method: "thread/resume",
      params: {
        threadId: "thread-existing",
        approvalPolicy: "never",
        excludeTurns: true,
      },
    });
    child.stdout.emitData(`{"id":${resume.id},"result":{"thread":{"id":"thread-existing"}}}\n`);

    await waitFor(() => child.stdin.lines.length >= 3);
    const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
    expect(turnStart).toMatchObject({
      method: "turn/start",
      params: {
        threadId: "thread-existing",
        approvalPolicy: "on-request",
      },
    });
    child.stdout.emitData(`{"id":${turnStart.id},"result":{"turn":{"id":"turn-1"}}}\n`);
    child.stdout.emitData('{"jsonrpc":"2.0","id":99,"method":"item/commandExecution/requestApproval","params":{"threadId":"thread-existing","turnId":"turn-1","itemId":"item-1","command":"outside workspace","cwd":"/tmp"}}\n');
    await waitFor(() => child.stdin.lines.some(line => JSON.parse(line).id === 99));
    expect(child.stdin.lines.map(line => JSON.parse(line))).toContainEqual(expect.objectContaining({ id: 99, result: { decision: "decline" } }));
    expect(onEngineEvent).not.toHaveBeenCalledWith(expect.objectContaining({ type: "permission_request" }));
    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-existing","item":{"type":"agentMessage","text":"ok"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-existing","turn":{"id":"turn-1","status":"completed"}}}\n');

    await expect(promise).resolves.toMatchObject({
      text: "ok",
    });
  });

  it.each(["normal", "bypass"])("states each turn's exact writable project folders in %s, so a thread never keeps another group's", async mode => {
    const { child, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-folders-")), configPath = path.join(root, "config.json");
    await writeFile(configPath, JSON.stringify({ approvalMode: mode }));
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, undefined, configPath);
    const sent = (method: string) => child.stdin.lines.map(line => JSON.parse(line)).filter(message => message.method === method);
    const turn = async (count: number, extraWorkspaces?: string[]) => {
      const reply = adapter.sendUserMessage("thread-existing", { text: "x", files: [], ...(extraWorkspaces ? { extraWorkspaces } : {}), onApprovalRequest: async () => ({ behavior: "deny" }) });
      if (count === 1) {
        await waitFor(() => sent("initialize").length === 1); child.stdout.emitData(`{"id":${sent("initialize")[0].id},"result":{"platformOs":"macos"}}\n`);
        await waitFor(() => sent("thread/resume").length === 1); child.stdout.emitData(`{"id":${sent("thread/resume")[0].id},"result":{"thread":{"id":"thread-existing"}}}\n`);
      }
      await waitFor(() => sent("turn/start").length === count);
      child.stdout.emitData(`{"id":${sent("turn/start")[count - 1].id},"result":{"turn":{"id":"turn-${count}"}}}\n`);
      child.stdout.emitData(`{"method":"item/completed","params":{"threadId":"thread-existing","turnId":"turn-${count}","item":{"type":"agentMessage","text":"ok"}}}\n`);
      child.stdout.emitData(`{"method":"turn/completed","params":{"threadId":"thread-existing","turn":{"id":"turn-${count}","status":"completed"}}}\n`);
      await reply;
      return sent("turn/start")[count - 1].params.sandboxPolicy;
    };
    try {
      const full = { type: "dangerFullAccess" };
      expect(await turn(1, ["/tmp/api", "/tmp/docs"])).toEqual(mode === "bypass" ? full : { type: "workspaceWrite", writableRoots: ["/tmp/api", "/tmp/docs"] });
      expect(await turn(2)).toEqual(mode === "bypass" ? full : { type: "workspaceWrite" });
    } finally { adapter.destroy(); await removeTempRoot(root); }
  });

  it.each(["normal", "full-auto", "bypass"])("overrides saved thread sandbox and approval policy when resuming in %s", async (mode) => {
    const { child, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-resume-permissions-"));
    const configPath = path.join(root, "config.json");
    await writeFile(configPath, JSON.stringify({ approvalMode: mode }));
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, undefined, configPath);
    try {

      const promise = adapter.sendUserMessage("thread-existing", {
        text: "Hello",
        files: [],
        onApprovalRequest: vi.fn().mockResolvedValue({ behavior: "deny" }),
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
      child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);

      await waitFor(() => child.stdin.lines.length >= 2);
      const resume = JSON.parse(child.stdin.lines[1] ?? "{}");
      expect(resume).toMatchObject({
        method: "thread/resume",
        params: {
          threadId: "thread-existing",
          approvalPolicy: "never",
          excludeTurns: true,
          sandbox: mode === "bypass" ? "danger-full-access" : "workspace-write",
        },
      });
      child.stdout.emitData(`{"id":${resume.id},"result":{"thread":{"id":"thread-existing"}}}\n`);

      await waitFor(() => child.stdin.lines.length >= 3);
      const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
      expect(turnStart).toMatchObject({
        method: "turn/start",
        params: {
          threadId: "thread-existing",
          approvalPolicy: mode === "normal" ? "on-request" : "never",
          sandboxPolicy: { type: mode === "bypass" ? "dangerFullAccess" : "workspaceWrite" },
        },
      });
      child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-existing","item":{"type":"agentMessage","text":"ok"}}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-existing","turn":{"id":"turn-1","status":"completed"}}}\n');

      await expect(promise).resolves.toMatchObject({
        text: "ok",
      });
    } finally { adapter.destroy(); await removeTempRoot(root); }
  });

  it("responds to app-server command approval requests instead of leaving the turn hanging", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const onEngineEvent = vi.fn();
    const onApprovalRequest = vi.fn().mockResolvedValue({ behavior: "allow", scope: "session" });
    // Approvals are only forwarded in "normal" mode; this test exercises that flow,
    // so the instance is configured normal (the default is bypass → policy "never").
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");
    await writeFile(configPath, JSON.stringify({ approvalMode: "normal" }) + "\n", "utf8");
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, undefined, configPath);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
      onApprovalRequest, onEngineEvent,
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
    child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);

    await waitFor(() => child.stdin.lines.length >= 2);
    const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
    child.stdout.emitData(`{"id":${threadStart.id},"result":{"thread":{"id":"thread-123"}}}\n`);

    await waitFor(() => child.stdin.lines.length >= 3);
    const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
    expect(turnStart).toMatchObject({
      method: "turn/start",
      params: {
        threadId: "thread-123",
        approvalPolicy: "on-request",
      },
    });
    child.stdout.emitData('{"jsonrpc":"2.0","id":99,"method":"item/commandExecution/requestApproval","params":{"threadId":"thread-123","turnId":"turn-1","itemId":"item-1","startedAtMs":1,"command":"tmux new-session","cwd":"/tmp/project","reason":"requires unsandboxed command"}}\n');

    await waitFor(() => child.stdin.lines.length >= 4);
    const approvalResponse = JSON.parse(child.stdin.lines[3] ?? "{}");
    expect(approvalResponse).toEqual({
      jsonrpc: "2.0",
      id: 99,
      result: {
        decision: "acceptForSession",
      },
    });
    expect(onEngineEvent).toHaveBeenCalledWith(expect.objectContaining({ type: "permission_request", toolUseId: "item-1" }));
    expect(onApprovalRequest).toHaveBeenCalledWith(expect.objectContaining({
      engine: "codex",
      toolName: "Codex command approval",
      cwd: "/tmp/project",
      approvalScopes: { once: "once", session: "session" },
      sessionId: "thread-123",
    }));

    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"approved ok"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","status":"completed"}}}\n');

    await expect(promise).resolves.toMatchObject({
      text: "approved ok",
    });
    await removeTempRoot(root);
  });

  it("declines app-server approval denials while allowing the turn to continue", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const onApprovalRequest = vi.fn().mockResolvedValue({ behavior: "deny" });
    // Forwarding (and thus this user-driven deny) only happens in "normal" mode.
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");
    await writeFile(configPath, JSON.stringify({ approvalMode: "normal" }) + "\n", "utf8");
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, undefined, configPath);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
      onApprovalRequest,
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
    child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);

    await waitFor(() => child.stdin.lines.length >= 2);
    const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
    child.stdout.emitData(`{"id":${threadStart.id},"result":{"thread":{"id":"thread-123"}}}\n`);

    await waitFor(() => child.stdin.lines.length >= 3);
    child.stdout.emitData('{"jsonrpc":"2.0","id":99,"method":"item/fileChange/requestApproval","params":{"threadId":"thread-123","turnId":"turn-1","itemId":"item-1","cwd":"/tmp/project","reason":"needs write access"}}\n');

    await waitFor(() => child.stdin.lines.length >= 4);
    expect(JSON.parse(child.stdin.lines[3] ?? "{}")).toEqual({
      jsonrpc: "2.0",
      id: 99,
      result: {
        decision: "decline",
      },
    });

    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"declined ok"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","status":"completed"}}}\n');

    await expect(promise).resolves.toMatchObject({
      text: "declined ok",
    });
    expect(onApprovalRequest).toHaveBeenCalled();
    await removeTempRoot(root);
  });

  it("times out and destroys app-server when thread/resume never replies", async () => {
    vi.useFakeTimers();
    try {
      const childA = new FakeChildProcess();
      const childB = new FakeChildProcess();
      const children = [childA, childB];
      const spawnFn = () => {
        const child = children.shift();
        if (!child) {
          throw new Error("no more fake children");
        }
        return child;
      };
      const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn as never);

      const promise = adapter.sendUserMessage("thread-previous", {
        text: "Hello",
        files: [],
      });

      await vi.advanceTimersByTimeAsync(0);
      childA.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await vi.advanceTimersByTimeAsync(0);
      expect(childA.stdin.lines).toHaveLength(2);
      expect(JSON.parse(childA.stdin.lines[1] ?? "{}").method).toBe("thread/resume");

      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_THREAD_READ_TIMEOUT_MS);
      await vi.advanceTimersByTimeAsync(0);
      expect(childA.killCalls).toBe(1);
      const retryInitialize = JSON.parse(childB.stdin.lines[0] ?? "{}");
      expect(retryInitialize.method).toBe("initialize");
      childB.stdout.emitData(`{"id":${retryInitialize.id},"result":{"platformOs":"windows"}}\n`);
      await vi.advanceTimersByTimeAsync(0);
      expect(JSON.parse(childB.stdin.lines[1] ?? "{}").method).toBe("thread/resume");

      const assertion = expect(promise).rejects.toMatchObject({
        name: "ThreadReadTimeoutError",
        message: expect.stringContaining("Codex app-server thread/resume timed out"),
      });
      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_THREAD_READ_TIMEOUT_MS);
      await assertion;
      expect(childB.killCalls).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("times out waiting for idle app-server state", async () => {
    vi.useFakeTimers();
    try {
      const adapter = new CodexAppServerAdapter("codex", process.cwd()) as unknown as {
        pendingTurns: Map<string, unknown>;
        waitForIdle: () => Promise<void>;
      };
      adapter.pendingTurns.set("turn-1", {});

      const waitPromise = adapter.waitForIdle();
      const assertion = expect(waitPromise).rejects.toThrow(
        `Codex app-server did not become idle within ${CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS}ms`,
      );
      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS);
      await assertion;
    } finally {
      vi.useRealTimers();
    }
  });

  it("treats live goal watchers as non-idle app-server work", async () => {
    vi.useFakeTimers();
    try {
      const adapter = new CodexAppServerAdapter("codex", process.cwd()) as unknown as {
        goalWatchers: Map<string, unknown>;
        waitForIdle: () => Promise<void>;
      };
      adapter.goalWatchers.set("thread-goal", {});

      const waitPromise = adapter.waitForIdle();
      const assertion = expect(waitPromise).rejects.toThrow(
        `Codex app-server did not become idle within ${CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS}ms`,
      );
      await vi.advanceTimersByTimeAsync(CODEX_APP_SERVER_WAIT_FOR_IDLE_TIMEOUT_MS);
      await assertion;
    } finally {
      vi.useRealTimers();
    }
  });

  it("creates a logical TaroBot session placeholder", async () => {
    const adapter = new CodexAppServerAdapter("codex", process.cwd());
    await expect(adapter.createSession(12345)).resolves.toEqual({
      sessionId: "tarobot-12345",
    });
  });

  it("inherits CODEX_HOME from the parent env so bots track the main CLI", async () => {
    const original = process.env.CODEX_HOME;
    process.env.CODEX_HOME = "/tmp/codex-shared-test";
    try {
      const adapter = new CodexAppServerAdapter("codex", process.cwd()) as unknown as { childEnv: NodeJS.ProcessEnv };
      expect(adapter.childEnv.CODEX_HOME).toBe("/tmp/codex-shared-test");
    } finally {
      if (original === undefined) {
        delete process.env.CODEX_HOME;
      } else {
        process.env.CODEX_HOME = original;
      }
    }
  });

  it("starts a persistent thread for a logical session and returns the real thread id", async () => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const progressUpdates: string[] = [];

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: ["a.txt"],
      onProgress: (text) => progressUpdates.push(text),
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
    expect(initialize.method).toBe("initialize");
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');

    await waitFor(() => child.stdin.lines.length >= 2);
    const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
    expect(threadStart.method).toBe("thread/start");
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');

    await waitFor(() => child.stdin.lines.length >= 3);
    const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
    expect(turnStart.method).toBe("turn/start");
    expect(turnStart.params.threadId).toBe("thread-123");
    expect(turnStart.params.input).toEqual([
      {
        type: "text",
        text: "Hello\nAttachment: a.txt",
        text_elements: [],
      },
    ]);

    child.stdout.emitData('{"method":"item/agentMessage/delta","params":{"threadId":"thread-123","delta":"READY"}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null,"usage":{"input_tokens":12,"output_tokens":5,"cached_input_tokens":2,"cost_usd":0.001}}}}\n');

    await expect(promise).resolves.toEqual({
      text: "READY",
      sessionId: "thread-123",
      usage: {
        inputTokens: 10, // Two of the twelve input tokens were cached.
        outputTokens: 5,
        cachedTokens: 2,
        costUsd: 0.001,
      },
    });
    expect(progressUpdates).toEqual(["READY"]);
    expect(calls[0]?.command).toBe("codex");
    expect(calls[0]?.args).toEqual(["app-server"]);
    expect(calls[0]?.options.windowsHide).toBe(true);
  });

  it("decodes UTF-8 JSON correctly when a multibyte character crosses stdout chunks", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const promise = adapter.sendUserMessage("telegram-12345", { text: "Hello", files: [] });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-utf8"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    const delta = Buffer.from('{"method":"item/agentMessage/delta","params":{"threadId":"thread-utf8","delta":"你好🙂"}}\n');
    const marker = delta.indexOf(Buffer.from("好"));
    child.stdout.emitData(delta.subarray(0, marker + 1));
    child.stdout.emitData(delta.subarray(marker + 1));
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-utf8","turn":{"id":"turn-1","status":"completed"}}}\n');

    await expect(promise).resolves.toMatchObject({ text: "你好🙂", sessionId: "thread-utf8" });
  });

  it("processes the final JSON-RPC event when app-server exits without a newline", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const promise = adapter.sendUserMessage("telegram-12345", { text: "Hello", files: [] });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-final"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);
    child.stdout.emitData('{"method":"item/agentMessage/delta","params":{"threadId":"thread-final","delta":"FINAL"}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-final","turn":{"id":"turn-1","status":"completed"}}}');
    child.close(0);

    await expect(promise).resolves.toMatchObject({ text: "FINAL", sessionId: "thread-final" });
  });

  it("loads instructions from agent.md and isolates CODEX_HOME", async () => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const instructionsPath = path.join(root, "agent.md");
    const engineHomePath = path.join(root, "engine-home");

    try {
      await writeFile(instructionsPath, "You are isolated.", "utf8");
      const adapter = new CodexAppServerAdapter(
        "codex",
        process.cwd(),
        undefined,
        spawnFn,
        instructionsPath,
        engineHomePath,
      );

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await waitFor(() => child.stdin.lines.length >= 2);
      child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
      await waitFor(() => child.stdin.lines.length >= 3);

      const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
      expect(turnStart.params.input[0].text).toBe("[System Instructions]\nYou are isolated.\n[End Instructions]\nHello");
      expect(calls[0]?.options.env?.CODEX_HOME).toBe(engineHomePath);

      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
      await waitFor(() => child.stdin.lines.length >= 4);
      const threadRead = JSON.parse(child.stdin.lines[3] ?? "{}");
      expect(threadRead.method).toBe("thread/read");
      child.stdout.emitData(JSON.stringify({ id: JSON.parse(child.stdin.lines[3]!).id, result: {"thread":{"turns":[{"id":"turn-1","items":[{"type":"agentMessage","text":"READY isolated"}]}]}} }) + "\n");
      await promise;
    } finally {
      await removeTempRoot(root);
    }
  });

  it.each(["normal", "full-auto"])("starts app-server in workspace-write mode for %s instances", async (mode) => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");

    try {
      await writeFile(configPath, JSON.stringify({ approvalMode: mode }) + "\n", "utf8");
      const adapter = new CodexAppServerAdapter(
        "codex",
        process.cwd(),
        undefined,
        spawnFn,
        undefined,
        undefined,
        configPath,
      );

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
        onApprovalRequest: vi.fn().mockResolvedValue({ behavior: "allow", scope: "once" }),
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      expect(calls[0]?.args).toEqual(["app-server", "-c", 'sandbox_mode="workspace-write"']);
      child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await waitFor(() => child.stdin.lines.length >= 2);
      expect(JSON.parse(child.stdin.lines[1]!).params.sandbox).toBe("workspace-write");
      child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
      await waitFor(() => child.stdin.lines.length >= 3);
      const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
      // full-auto opts out of approvals: even though onApprovalRequest was passed,
      // the turn runs with policy "never" (Codex won't prompt) — only "normal" mode
      // forwards approvals. The workspace-write sandbox still bounds what can run.
      expect(turnStart).toMatchObject({
        method: "turn/start",
        params: {
          approvalPolicy: mode === "normal" ? "on-request" : "never",
          sandboxPolicy: { type: "workspaceWrite" },
        },
      });
      child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
      await promise;
    } finally {
      await removeTempRoot(root);
    }
  });

  it("starts app-server in danger-full-access mode for bypass instances", async () => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");

    try {
      await writeFile(configPath, JSON.stringify({ approvalMode: "bypass" }) + "\n", "utf8");
      const adapter = new CodexAppServerAdapter(
        "codex",
        process.cwd(),
        undefined,
        spawnFn,
        undefined,
        undefined,
        configPath,
      );

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      expect(calls[0]?.args).toEqual(["app-server", "-c", 'sandbox_mode="danger-full-access"']);
      child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await waitFor(() => child.stdin.lines.length >= 2);
      child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
      await waitFor(() => child.stdin.lines.length >= 3);
      child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
      await promise;
    } finally {
      await removeTempRoot(root);
    }
  });

  it("runs bypass instances with approvalPolicy never even when onApprovalRequest is provided", async () => {
    // Operator report: a yolo/bypass Codex instance still prompted to approve `rm -rf`.
    // bypass = danger-full-access + no approvals, so the turn must use policy "never"
    // and ignore any onApprovalRequest (matching the Claude/Antigravity/process adapters,
    // which gate approval forwarding on `approvalMode === "normal"`).
    const { child, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");

    try {
      await writeFile(configPath, JSON.stringify({ approvalMode: "bypass" }) + "\n", "utf8");
      const onApprovalRequest = vi.fn().mockResolvedValue({ behavior: "allow", scope: "session" });
      const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, undefined, configPath);

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
        onApprovalRequest,
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
      child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);
      await waitFor(() => child.stdin.lines.length >= 2);
      const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
      child.stdout.emitData(`{"id":${threadStart.id},"result":{"thread":{"id":"thread-123"}}}\n`);
      await waitFor(() => child.stdin.lines.length >= 3);
      const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
      expect(turnStart).toMatchObject({
        method: "turn/start",
        params: { approvalPolicy: "never" },
      });

      child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","status":"completed"}}}\n');
      await promise;
      expect(onApprovalRequest).not.toHaveBeenCalled();
    } finally {
      await removeTempRoot(root);
    }
  });

  it("uses the turn's captured approval mode when starting an app-server turn", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");

    try {
      await writeFile(configPath, JSON.stringify({ approvalMode: "normal" }) + "\n", "utf8");
      const onApprovalRequest = vi.fn().mockResolvedValue({ behavior: "allow", scope: "session" });
      const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, undefined, configPath);
      const internal = adapter as unknown as {
        currentApprovalMode: string;
        loadRuntimeOptions: () => Promise<unknown>;
      };
      const loadRuntimeOptions = internal.loadRuntimeOptions.bind(adapter);
      internal.loadRuntimeOptions = async () => {
        const runtimeOptions = await loadRuntimeOptions();
        internal.currentApprovalMode = "bypass";
        return runtimeOptions;
      };

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
        onApprovalRequest,
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
      child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);
      await waitFor(() => child.stdin.lines.length >= 2);
      const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
      child.stdout.emitData(`{"id":${threadStart.id},"result":{"thread":{"id":"thread-123"}}}\n`);
      await waitFor(() => child.stdin.lines.length >= 3);
      const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
      expect(turnStart).toMatchObject({
        method: "turn/start",
        params: { approvalPolicy: "on-request" },
      });

      child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","status":"completed"}}}\n');
      await promise;
    } finally {
      await removeTempRoot(root);
    }
  });

  it("defaults configured app-server instances without approval mode to danger-full-access", async () => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");

    try {
      await writeFile(configPath, "{}\n", "utf8");
      const adapter = new CodexAppServerAdapter(
        "codex",
        process.cwd(),
        undefined,
        spawnFn,
        undefined,
        undefined,
        configPath,
      );

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      expect(calls[0]?.args).toEqual(["app-server", "-c", 'sandbox_mode="danger-full-access"']);
      child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await waitFor(() => child.stdin.lines.length >= 2);
      child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
      await waitFor(() => child.stdin.lines.length >= 3);
      child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
      await promise;
    } finally {
      await removeTempRoot(root);
    }
  });

  it("forwards model, effort, and Codex fast mode into app-server startup config", async () => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");

    try {
      await writeFile(configPath, JSON.stringify({ model: "gpt-5.6-luna", effort: "max", codexServiceTier: "fast" }) + "\n", "utf8");
      const adapter = new CodexAppServerAdapter(
        "codex",
        process.cwd(),
        undefined,
        spawnFn,
        undefined,
        undefined,
        configPath,
      );

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      expect(calls[0]?.args).toEqual([
        "app-server",
        "-c",
        'sandbox_mode="danger-full-access"',
        "-c",
        'model_reasoning_effort="max"',
        "-c",
        'model="gpt-5.6-luna"',
        "--enable",
        "fast_mode",
        "-c",
        'service_tier="fast"',
      ]);
      child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await waitFor(() => child.stdin.lines.length >= 2);
      child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
      await waitFor(() => child.stdin.lines.length >= 3);
      child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
      await promise;
    } finally {
      await removeTempRoot(root);
    }
  });

  it("defers ordinary settings while busy but rejects tasks under stale permissions", async () => {
    const childA = Object.assign(new FakeChildProcess(), { pid: 12345 });
    const childB = new FakeChildProcess();
    const children = [childA, childB];
    const calls: Array<{ command: string; args: string[] }> = [];
    const spawnFn = (command: string, args: string[]) => {
      calls.push({ command, args });
      const child = children.shift();
      if (!child) {
        throw new Error("no more fake children");
      }
      return child;
    };
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");
    let markShutdownStarted!: () => void;
    let finishShutdown!: () => void;
    const shutdownStarted = new Promise<void>((resolve) => { markShutdownStarted = resolve; });
    const shutdown = new Promise<void>((resolve) => { finishShutdown = resolve; });
    const terminate = vi.spyOn(processTree, "killProcessTree").mockImplementation(() => {
      markShutdownStarted();
      return shutdown;
    });

    try {
      await writeFile(configPath, JSON.stringify({ approvalMode: "normal" }) + "\n", "utf8");
      const adapter = new CodexAppServerAdapter(
        "codex",
        process.cwd(),
        undefined,
        spawnFn as never,
        undefined,
        undefined,
        configPath,
      );

      const firstPromise = adapter.sendUserMessage("telegram-100", {
        text: "First",
        files: [],
      });

      await waitFor(() => childA.stdin.lines.length >= 1);
      const initA = JSON.parse(childA.stdin.lines[0] ?? "{}");
      childA.stdout.emitData(`{"id":${initA.id},"result":{"platformOs":"windows"}}\n`);
      await waitFor(() => childA.stdin.lines.length >= 2);
      const startThreadA = JSON.parse(childA.stdin.lines[1] ?? "{}");
      childA.stdout.emitData(`{"id":${startThreadA.id},"result":{"thread":{"id":"thread-a"}}}\n`);
      await waitFor(() => childA.stdin.lines.length >= 3);

      await writeFile(configPath, JSON.stringify({ approvalMode: "bypass" }) + "\n", "utf8");
      await expect(adapter.sendUserMessage("telegram-blocked", { text: "Must not run under old permissions", files: [] })).rejects.toThrow("approval mode changed while busy");
      expect(childA.stdin.lines).toHaveLength(3);
      await writeFile(configPath, JSON.stringify({ approvalMode: "normal", effort: "low", model: "gpt-6-astra" }));
      const secondPromise = adapter.sendUserMessage("telegram-200", {
        text: "Second",
        files: [],
      });

      await new Promise((resolve) => setTimeout(resolve, 10));
      expect(calls).toHaveLength(1);
      expect(terminate).not.toHaveBeenCalled();

      // Busy config changes are deferred immediately. The second chat keeps
      // running on the old child/config instead of waiting up to 30 seconds.
      await waitFor(() => childA.stdin.lines.length >= 4);
      const startThreadBOnOldConfig = JSON.parse(childA.stdin.lines[3] ?? "{}");
      childA.stdout.emitData(`{"id":${startThreadBOnOldConfig.id},"result":{"thread":{"id":"thread-b-old"}}}\n`);
      await waitFor(() => childA.stdin.lines.length >= 5);
      childA.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-b-old","item":{"type":"agentMessage","text":"second ok"}}}\n');
      childA.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-b-old","turn":{"id":"turn-b","items":[],"status":"completed","error":null}}}\n');
      await expect(secondPromise).resolves.toEqual({
        text: "second ok",
        sessionId: "thread-b-old",
      });

      childA.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-a","item":{"type":"agentMessage","text":"first ok"}}}\n');
      childA.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-a","turn":{"id":"turn-a","items":[],"status":"completed","error":null}}}\n');
      await expect(firstPromise).resolves.toEqual({
        text: "first ok",
        sessionId: "thread-a",
      });

      const thirdPromise = adapter.sendUserMessage("telegram-300", {
        text: "Third",
        files: [],
      });

      void thirdPromise.catch(() => undefined);
      await shutdownStarted;
      expect(terminate).toHaveBeenCalledExactlyOnceWith(childA.pid);
      expect(calls).toHaveLength(1);
      finishShutdown();

      await waitFor(() => childB.stdin.lines.length >= 1);
      expect(calls[1]?.args).toEqual(["app-server", "-c", 'sandbox_mode="workspace-write"', "-c", 'model_reasoning_effort="low"', "-c", 'model="gpt-6-astra"']);

      const initB = JSON.parse(childB.stdin.lines[0] ?? "{}");
      childB.stdout.emitData(`{"id":${initB.id},"result":{"platformOs":"windows"}}\n`);
      await waitFor(() => childB.stdin.lines.length >= 2);
      const startThreadC = JSON.parse(childB.stdin.lines[1] ?? "{}");
      childB.stdout.emitData(`{"id":${startThreadC.id},"result":{"thread":{"id":"thread-c"}}}\n`);
      await waitFor(() => childB.stdin.lines.length >= 3);
      childB.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-c","item":{"type":"agentMessage","text":"third ok"}}}\n');
      childB.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-c","turn":{"id":"turn-c","items":[],"status":"completed","error":null}}}\n');

      await expect(thirdPromise).resolves.toEqual({
        text: "third ok",
        sessionId: "thread-c",
      });
    } finally {
      finishShutdown();
      terminate.mockRestore();
      await removeTempRoot(root);
    }
  });

  it.each([
    { label: "both settings", model: "gpt-5.6-sol", effort: "low" },
    { label: "max on GPT-6.2-Astra", model: "gpt-6.2-astra", effort: "max" },
    { label: "ultra on GPT-6.2-Sol", model: "gpt-6.2-sol", effort: "ultra" },
    { label: "ultra on GPT-6.3-Astra", model: "gpt-6.3-astra", effort: "ultra" },
    { label: "persistent on GPT-6.3-Astra", model: "gpt-6.3-astra", effort: "persistent" },
    { label: "default effort", model: "gpt-5.6-sol", effort: undefined },
    { label: "default model", model: undefined, effort: "low" },
    { label: "no Bot overrides", model: undefined, effort: undefined },
  ])("resumes the selected native thread with $label after a config save", async ({ model, effort }) => {
    const original = createSpawnHarness(), replacement = createSpawnHarness();
    const spawnFn = vi.fn()
      .mockImplementationOnce(original.spawnFn)
      .mockImplementationOnce(replacement.spawnFn);
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-resume-model-"));
    const configPath = path.join(root, "config.json");
    const adapter = new CodexAppServerAdapter("codex", root, undefined, spawnFn, undefined, undefined, configPath);
    const requests = (child: FakeChildProcess, method: string) => child.stdin.lines.map(line => JSON.parse(line)).filter(frame => frame.method === method);
    const respond = async (child: FakeChildProcess, method: string, result: unknown) => {
      await waitFor(() => requests(child, method).length > 0);
      const frame = requests(child, method).at(-1);
      child.stdout.emitData(JSON.stringify({ id: frame.id, result }) + "\n");
      return frame.params;
    };
    try {
      await writeFile(configPath, JSON.stringify({ model: "gpt-6.1-sol", effort: "xhigh" }));
      // Explicitly attach to a stored native thread before changing Bot settings.
      const attached = adapter.validateExternalSession("stored-thread");
      await respond(original.child, "initialize", {});
      await respond(original.child, "thread/resume", { thread: { id: "stored-thread" } });
      await attached;
      expect(requests(original.child, "turn/start")).toHaveLength(0);

      await writeFile(configPath, JSON.stringify({ model, effort }));
      const turn = adapter.sendUserMessage("stored-thread", { text: "Next synthetic input", files: [] });
      void turn.catch(() => undefined);
      await respond(replacement.child, "initialize", {});
      const settings = await respond(replacement.child, "thread/resume", { thread: { id: "stored-thread" } });
      expect(settings.threadId).toBe("stored-thread");
      expect(settings.model).toBe(model);
      expect(settings.config).toEqual(effort ? { model_reasoning_effort: effort } : undefined);
      const start = await respond(replacement.child, "turn/start", { turn: { id: "new-turn" } });
      expect(start).toMatchObject({ threadId: "stored-thread", input: [{ type: "text", text: "Next synthetic input" }] });
      replacement.child.stdout.emitData(JSON.stringify({ method: "turn/completed", params: {
        threadId: "stored-thread", turn: { id: "new-turn", status: "completed", items: [{ type: "agentMessage", text: "OK" }] },
      } }) + "\n");
      await expect(turn).resolves.toMatchObject({ text: "OK", sessionId: undefined });
      expect(requests(replacement.child, "thread/start")).toHaveLength(0);
      expect(requests(replacement.child, "turn/start")).toHaveLength(1);
    } finally {
      await adapter.destroy();
      await removeTempRoot(root);
    }
  });

  it("keeps custom max on its own turn and rejects a changed live catalog before sending", async () => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "codex-local-model-"));
    const configPath = path.join(root, "config.json"), model = "custom-test";
    await writeFile(configPath, JSON.stringify({ model, effort: "max" }));
    await writeFile(path.join(root, "config.toml"), 'model_catalog_json = "models.json"');
    await writeFile(path.join(root, "models.json"), JSON.stringify({ models: [
      { slug: model, visibility: "list", supported_reasoning_levels: [{ effort: "max" }] },
    ] }));
    const adapter = new CodexAppServerAdapter("codex", root, { CODEX_HOME: root, TAROBOT_MODEL_DISCOVERY: "1" }, spawnFn, undefined, root, configPath);
    const sent = (method: string) => child.stdin.lines.map(line => JSON.parse(line)).filter(line => line.method === method);
    const write = child.stdin.write.bind(child.stdin);
    let list = ["high", "max"];
    child.stdin.write = (text, cb) => {
      const request = JSON.parse(text);
      if (request.method !== "model/list") return write(text, cb);
      const result = { data: [{ model, supportedReasoningEfforts: list }] };
      queueMicrotask(() => child.stdout.emitData(JSON.stringify({ id: request.id, result }) + "\n"));
      cb?.(null);
      return true;
    };
    const reply = (method: string, result: unknown) => child.stdout.emitData(JSON.stringify({ id: sent(method).at(-1).id, result }) + "\n");
    const send = (id: string, high = false) => adapter.sendUserMessage(id, {
      text: "test", files: [], ...(high ? { engineOverride: { effort: "high" as const } } : {}),
    });
    try {
      for (const [index, effort] of ["max", "high"].entries()) {
        const threadId = "thread-" + index;
        const pending = send("telegram-" + index, index === 1);
        if (!index) {
          await waitFor(() => sent("initialize").length === 1);
          reply("initialize", { platformOs: "macos" });
        }
        await waitFor(() => sent("thread/start").length > index);
        reply("thread/start", { thread: { id: threadId } });
        await waitFor(() => sent("turn/start").length > index);
        expect(sent("turn/start").at(-1).params.effort).toBe(effort);
        child.stdout.emitData(JSON.stringify({ method: "item/completed", params: { threadId, item: { type: "agentMessage", text: "ok" } } }) + "\n");
        child.stdout.emitData(JSON.stringify({ method: "turn/completed", params: { threadId, turn: { id: "turn-" + index, items: [], status: "completed" } } }) + "\n");
        await pending;
      }
      expect(calls).toHaveLength(1);
      expect(calls[0]?.args).not.toContain('model_reasoning_effort="max"');
      list = ["high"];
      await expect(send("thread-0")).rejects.toThrow('has no "max" effort');
      expect(sent("turn/start")).toHaveLength(2);
    } finally {
      await adapter.destroy();
      await removeTempRoot(root);
    }
  });

  it("sends a ticket model/effort on turn/start without restarting the shared app-server", async () => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "tarobot-app-server-override-"));
    const configPath = path.join(root, "config.json"), config = JSON.stringify({ approvalMode: "bypass", model: "gpt-5.6-luna", effort: "max" }) + "\n";
    await writeFile(configPath, config, "utf8");
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, undefined, configPath);
    const sent = (method: string) => child.stdin.lines.map(line => JSON.parse(line)).filter(line => line.method === method);
    let initialized = false;
    const run = async (sessionId: string, threadId: string, engineOverride?: { model?: string; effort?: "ultra" }) => {
      const before = sent("turn/start").length;
      const promise = adapter.sendUserMessage(sessionId, { text: "Hello", files: [], ...(engineOverride ? { engineOverride } : {}) });
      if (!initialized) {
        await waitFor(() => child.stdin.lines.length >= 1);
        child.stdout.emitData(`{"id":${JSON.parse(child.stdin.lines[0]!).id},"result":{"platformOs":"macos"}}\n`);
        initialized = true;
      }
      await waitFor(() => sent("thread/start").length > before);
      child.stdout.emitData(`{"id":${sent("thread/start").at(-1).id},"result":{"thread":{"id":"${threadId}"}}}\n`);
      await waitFor(() => sent("turn/start").length > before);
      child.stdout.emitData(`{"method":"item/completed","params":{"threadId":"${threadId}","item":{"type":"agentMessage","text":"ok"}}}\n`);
      child.stdout.emitData(`{"method":"turn/completed","params":{"threadId":"${threadId}","turn":{"id":"turn-${threadId}","items":[],"status":"completed","error":null}}}\n`);
      await expect(promise).resolves.toMatchObject({ text: "ok" });
      return sent("turn/start").at(-1).params;
    };
    try {
      expect(await run("telegram-1", "thread-ticket", { model: "gpt-6-sol", effort: "ultra" })).toMatchObject({ threadId: "thread-ticket", model: "gpt-6-sol", effort: "ultra" });
      const ordinary = await run("telegram-2", "thread-plain");
      expect(ordinary).not.toHaveProperty("model");
      expect(ordinary).not.toHaveProperty("effort");
      expect(calls).toHaveLength(1);
      expect(calls[0]?.args).toEqual(["app-server", "-c", 'sandbox_mode="danger-full-access"', "-c", 'model_reasoning_effort="max"', "-c", 'model="gpt-5.6-luna"']);
      // turn/start cannot clear the child's max for one thread, so gpt-5.5 fails as engine-settings.
      const lines = child.stdin.lines.length;
      const rejected = adapter.sendUserMessage("telegram-3", { text: "Hello", files: [], engineOverride: { model: "gpt-5.5" } });
      await expect(rejected).rejects.toThrow('Invalid model selection: gpt-5.5 has no "max" effort');
      await expect(rejected.catch(error => classifyFailure(error))).resolves.toBe("engine-settings");
      expect(child.stdin.lines).toHaveLength(lines);
      expect(await readFile(configPath, "utf8")).toBe(config);
    } finally {
      await adapter.destroy();
      await removeTempRoot(root);
    }
  });

  it("explicitly restores Bot/CLI default effort on the same loaded Codex thread after clearing a conversation override (#343)", async () => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "tarobot-app-server-conv-effort-"));
    const configPath = path.join(root, "config.json");
    await writeFile(configPath, JSON.stringify({ approvalMode: "bypass", model: "gpt-5.4", effort: "medium" }) + "\n", "utf8");
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, undefined, configPath);
    const sent = (method: string) => child.stdin.lines.map(line => JSON.parse(line)).filter(line => line.method === method);
    let initialized = false;
    const knownThreads = new Set<string>();
    const runTurn = async (sessionId: string, threadId: string, engineOverride?: { effort?: "high" | "low" }) => {
      const beforeStarts = sent("thread/start").length;
      const beforeTurns = sent("turn/start").length;
      const promise = adapter.sendUserMessage(sessionId, { text: "Hello", files: [], ...(engineOverride ? { engineOverride } : {}) });
      if (!initialized) {
        await waitFor(() => child.stdin.lines.length >= 1);
        child.stdout.emitData(`{"id":${JSON.parse(child.stdin.lines[0]!).id},"result":{"platformOs":"macos"}}\n`);
        initialized = true;
      }
      if (!knownThreads.has(threadId)) {
        await waitFor(() => sent("thread/start").length > beforeStarts);
        child.stdout.emitData(`{"id":${sent("thread/start").at(-1).id},"result":{"thread":{"id":"${threadId}"},"reasoningEffort":"medium"}}\n`);
        knownThreads.add(threadId);
      }
      await waitFor(() => sent("turn/start").length > beforeTurns);
      const params = sent("turn/start").at(-1).params;
      const reqId = sent("turn/start").at(-1).id;
      child.stdout.emitData(`{"id":${reqId},"result":{"turn":{"id":"turn-${beforeTurns + 1}"}}}\n`);
      child.stdout.emitData(`{"method":"item/completed","params":{"threadId":"${threadId}","item":{"type":"agentMessage","text":"ok"}}}\n`);
      child.stdout.emitData(`{"method":"turn/completed","params":{"threadId":"${threadId}","turn":{"id":"turn-${beforeTurns + 1}","items":[],"status":"completed","error":null}}}\n`);
      await expect(promise).resolves.toMatchObject({ text: "ok" });
      return params;
    };
    try {
      // Turn 1 on A (ordinary) -> omits effort & model.
      const a1 = await runTurn("telegram-a", "thread-a");
      expect(a1).not.toHaveProperty("effort");
      expect(a1).not.toHaveProperty("model");
      // Turn 2 on A (override high) -> sends effort: "high", keeps model omitted.
      const a2 = await runTurn("thread-a", "thread-a", { effort: "high" });
      expect(a2).toMatchObject({ threadId: "thread-a", effort: "high" });
      expect(a2).not.toHaveProperty("model");
      // Turn 3 on B (ordinary) -> unaffected, omits effort.
      const b1 = await runTurn("telegram-b", "thread-b");
      expect(b1).toMatchObject({ threadId: "thread-b" });
      expect(b1).not.toHaveProperty("effort");
      // Turn 4 on A (override cleared) -> explicitly restores Bot default "medium" on the SAME loaded thread without model change or thread/resume.
      const a3 = await runTurn("thread-a", "thread-a");
      expect(a3).toMatchObject({ threadId: "thread-a", effort: "medium" });
      expect(a3).not.toHaveProperty("model");
      expect(sent("thread/resume")).toHaveLength(0);
      expect(calls).toHaveLength(1);
      // Turn 5 on A (still cleared) -> once restored, subsequent turns omit effort again.
      const a4 = await runTurn("thread-a", "thread-a");
      expect(a4).not.toHaveProperty("effort");
    } finally {
      await adapter.destroy();
      await removeTempRoot(root);
    }
  });

  it.each([
    { model: "gpt-5.4", expected: "medium" },
    { model: "native-unlisted", expected: "max" },
  ])("restores the CLI baseline for $model when Bot effort is unset (#343, #556)", async ({ model, expected }) => {
    const { child, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "tarobot-app-server-cli-baseline-"));
    const configPath = path.join(root, "config.json");
    await writeFile(configPath, JSON.stringify({ approvalMode: "bypass", model }) + "\n", "utf8");
    const adapter = new CodexAppServerAdapter("codex", root, { CODEX_HOME: root }, spawnFn, undefined, root, configPath);
    if (model === "native-unlisted") {
      // New CLI-native models may default to max without a user catalog.
      const write = child.stdin.write.bind(child.stdin);
      child.stdin.write = (text, cb) => {
        const request = JSON.parse(text);
        if (request.method !== "model/list") return write(text, cb);
        const result = { data: [{ id: model, defaultReasoningEffort: "max" }] };
        queueMicrotask(() => child.stdout.emitData(JSON.stringify({ id: request.id, result }) + "\n"));
        cb?.(null);
        return true;
      };
    }
    const sent = (method: string) => child.stdin.lines.map(line => JSON.parse(line)).filter(line => line.method === method);
    let initialized = false;
    let started = false;
    const runTurn = async (sessionId: string, engineOverride?: { effort?: "high" }) => {
      const beforeTurns = sent("turn/start").length;
      const promise = adapter.sendUserMessage(sessionId, { text: "Hello", files: [], ...(engineOverride ? { engineOverride } : {}) });
      if (!initialized) {
        await waitFor(() => child.stdin.lines.length >= 1);
        child.stdout.emitData(`{"id":${JSON.parse(child.stdin.lines[0]!).id},"result":{"platformOs":"macos"}}\n`);
        initialized = true;
      }
      if (!started) {
        await waitFor(() => sent("thread/start").length >= 1);
        child.stdout.emitData(`{"id":${sent("thread/start").at(-1).id},"result":{"thread":{"id":"thread-cli"},"reasoningEffort":"medium"}}\n`);
        started = true;
      }
      await waitFor(() => sent("turn/start").length > beforeTurns);
      const req = sent("turn/start").at(-1);
      child.stdout.emitData(`{"id":${req.id},"result":{"turn":{"id":"turn-${beforeTurns + 1}"}}}\n`);
      child.stdout.emitData(`{"method":"item/completed","params":{"threadId":"thread-cli","item":{"type":"agentMessage","text":"ok"}}}\n`);
      child.stdout.emitData(`{"method":"turn/completed","params":{"threadId":"thread-cli","turn":{"id":"turn-${beforeTurns + 1}","items":[],"status":"completed","error":null}}}\n`);
      await expect(promise).resolves.toMatchObject({ text: "ok" });
      return req.params;
    };
    try {
      const t1 = await runTurn("telegram-cli", { effort: "high" });
      expect(t1).toMatchObject({ threadId: "thread-cli", effort: "high" });
      const t2 = await runTurn("thread-cli");
      expect(t2).toMatchObject({ threadId: "thread-cli", effort: expected });
      expect(t2).not.toHaveProperty("model");
    } finally {
      await adapter.destroy();
      await removeTempRoot(root);
    }
  });

  it("applies a newly committed Bot default effort when clearing a conversation override while another thread keeps the app-server busy (#343)", async () => {
    const { child, calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "tarobot-app-server-busy-default-"));
    const configPath = path.join(root, "config.json");
    await writeFile(configPath, JSON.stringify({ approvalMode: "bypass", model: "gpt-5.4", effort: "medium" }) + "\n", "utf8");
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn, undefined, undefined, configPath);
    const sent = (method: string) => child.stdin.lines.map(line => JSON.parse(line)).filter(line => line.method === method);
    let initialized = false;
    const knownThreads = new Set<string>();
    const startTurnOnly = async (sessionId: string, threadId: string, engineOverride?: { effort?: "high" | "low" }) => {
      const beforeStarts = sent("thread/start").length;
      const beforeTurns = sent("turn/start").length;
      const promise = adapter.sendUserMessage(sessionId, { text: "Hello", files: [], ...(engineOverride ? { engineOverride } : {}) });
      if (!initialized) {
        await waitFor(() => child.stdin.lines.length >= 1);
        child.stdout.emitData(`{"id":${JSON.parse(child.stdin.lines[0]!).id},"result":{"platformOs":"macos"}}\n`);
        initialized = true;
      }
      if (!knownThreads.has(threadId)) {
        await waitFor(() => sent("thread/start").length > beforeStarts);
        child.stdout.emitData(`{"id":${sent("thread/start").at(-1).id},"result":{"thread":{"id":"${threadId}"},"reasoningEffort":"medium"}}\n`);
        knownThreads.add(threadId);
      }
      await waitFor(() => sent("turn/start").length > beforeTurns);
      const req = sent("turn/start").at(-1);
      const turnId = `turn-${beforeTurns + 1}`;
      child.stdout.emitData(`{"id":${req.id},"result":{"turn":{"id":"${turnId}"}}}\n`);
      return {
        params: req.params,
        finish: async () => {
          child.stdout.emitData(`{"method":"item/completed","params":{"threadId":"${threadId}","item":{"type":"agentMessage","text":"ok"}}}\n`);
          child.stdout.emitData(`{"method":"turn/completed","params":{"threadId":"${threadId}","turn":{"id":"${turnId}","items":[],"status":"completed","error":null}}}\n`);
          await expect(promise).resolves.toMatchObject({ text: "ok" });
        },
      };
    };
    try {
      // A turn 1 (default medium), then A turn 2 (override high).
      const a1 = await startTurnOnly("telegram-a", "thread-a");
      expect(a1.params).not.toHaveProperty("effort");
      await a1.finish();
      const a2 = await startTurnOnly("thread-a", "thread-a", { effort: "high" });
      expect(a2.params).toMatchObject({ threadId: "thread-a", effort: "high" });
      await a2.finish();

      // B starts and stays busy in flight (default medium).
      const b1 = await startTurnOnly("telegram-b", "thread-b");
      expect(b1.params).toMatchObject({ threadId: "thread-b" });
      expect(b1.params).not.toHaveProperty("effort");

      // While B is busy, Bot default effort changes from medium -> low, and A clears its override.
      await writeFile(configPath, JSON.stringify({ approvalMode: "bypass", model: "gpt-5.4", effort: "low" }) + "\n", "utf8");
      const a3 = await startTurnOnly("thread-a", "thread-a");
      expect(a3.params).toMatchObject({ threadId: "thread-a", effort: "low" });
      expect(a3.params).not.toHaveProperty("model");
      await a3.finish();

      // If Bot default changes back to medium while B is still busy, A restores medium too (not stuck on low).
      await writeFile(configPath, JSON.stringify({ approvalMode: "bypass", model: "gpt-5.4", effort: "medium" }) + "\n", "utf8");
      const a4 = await startTurnOnly("thread-a", "thread-a");
      expect(a4.params).toMatchObject({ threadId: "thread-a", effort: "medium" });
      expect(a4.params).not.toHaveProperty("model");
      await a4.finish();

      // If Bot default is reset to "" (Engine default) while B is STILL busy, A resolves Codex's
      // true native default from config.toml (low) instead of sticking to spawn-time medium (#343).
      const dotCodex = path.join(root, "workspace", ".codex");
      await mkdir(dotCodex, { recursive: true });
      await writeFile(path.join(dotCodex, "config.toml"), 'model = "gpt-5.4"\nmodel_reasoning_effort = "low"\n', "utf8");
      await writeFile(configPath, JSON.stringify({ approvalMode: "bypass", model: "gpt-5.4" }) + "\n", "utf8");
      const beforeTurnsReset = sent("turn/start").length;
      const a5Promise = adapter.sendUserMessage("thread-a", {
        text: "After engine default reset",
        files: [],
        workspaceOverride: path.join(root, "workspace"),
      });
      await waitFor(() => sent("turn/start").length > beforeTurnsReset);
      const a5Req = sent("turn/start").at(-1);
      expect(a5Req.params).toMatchObject({ threadId: "thread-a", effort: "low" });
      child.stdout.emitData(`{"id":${a5Req.id},"result":{"turn":{"id":"turn-a5"}}}\n`);
      child.stdout.emitData(`{"method":"item/completed","params":{"threadId":"thread-a","item":{"type":"agentMessage","text":"ok"}}}\n`);
      child.stdout.emitData(`{"method":"turn/completed","params":{"threadId":"thread-a","turn":{"id":"turn-a5","items":[],"status":"completed","error":null}}}\n`);
      await expect(a5Promise).resolves.toMatchObject({ text: "ok" });

      // Per-conversation model override & independent reset on the same loaded thread while B is busy:
      // override model=gpt-5.4-mini + effort=high, then reset ONLY model (keeping effort=high) -> sends model=gpt-5.4, effort=high.
      const beforeTurnsModel = sent("turn/start").length;
      const a6Promise = adapter.sendUserMessage("thread-a", {
        text: "Override model+effort",
        files: [],
        workspaceOverride: path.join(root, "workspace"),
        engineOverride: { model: "gpt-5.4-mini", effort: "high" },
      });
      await waitFor(() => sent("turn/start").length > beforeTurnsModel);
      const a6Req = sent("turn/start").at(-1);
      expect(a6Req.params).toMatchObject({ threadId: "thread-a", model: "gpt-5.4-mini", effort: "high" });
      child.stdout.emitData(`{"id":${a6Req.id},"result":{"turn":{"id":"turn-a6"}}}\n`);
      child.stdout.emitData(`{"method":"item/completed","params":{"threadId":"thread-a","item":{"type":"agentMessage","text":"ok"}}}\n`);
      child.stdout.emitData(`{"method":"turn/completed","params":{"threadId":"thread-a","turn":{"id":"turn-a6","items":[],"status":"completed","error":null}}}\n`);
      await expect(a6Promise).resolves.toMatchObject({ text: "ok" });

      const beforeTurnsModelReset = sent("turn/start").length;
      const a7Promise = adapter.sendUserMessage("thread-a", {
        text: "Reset model only",
        files: [],
        workspaceOverride: path.join(root, "workspace"),
        engineOverride: { effort: "high" },
      });
      await waitFor(() => sent("turn/start").length > beforeTurnsModelReset);
      const a7Req = sent("turn/start").at(-1);
      expect(a7Req.params).toMatchObject({ threadId: "thread-a", model: "gpt-5.4", effort: "high" });
      child.stdout.emitData(`{"id":${a7Req.id},"result":{"turn":{"id":"turn-a7"}}}\n`);
      child.stdout.emitData(`{"method":"item/completed","params":{"threadId":"thread-a","item":{"type":"agentMessage","text":"ok"}}}\n`);
      child.stdout.emitData(`{"method":"turn/completed","params":{"threadId":"thread-a","turn":{"id":"turn-a7","items":[],"status":"completed","error":null}}}\n`);
      await expect(a7Promise).resolves.toMatchObject({ text: "ok" });

      // B finishes cleanly on the same child process (zero premature reload).
      await b1.finish();
      expect(calls).toHaveLength(1);
    } finally {
      await adapter.destroy();
      await removeTempRoot(root);
    }
  });

  it("blocks malformed config rather than launching with unsafe defaults", async () => {
    const { calls, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const configPath = path.join(root, "config.json");
    const adapter = new CodexAppServerAdapter("codex", root, undefined, spawnFn, undefined, undefined, configPath);
    try {
      await writeFile(configPath, "{not-json\n", "utf8");
      await expect(adapter.sendUserMessage("telegram-12345", { text: "Hello", files: [] })).rejects.toThrow("execution blocked");
      expect(calls).toHaveLength(0);
    } finally {
      await adapter.destroy();
      await removeTempRoot(root);
    }
  });

  it("merges bridge instructions with instance agent instructions", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const instructionsPath = path.join(root, "agent.md");

    try {
      await writeFile(instructionsPath, "You are isolated.", "utf8");
      const adapter = new CodexAppServerAdapter(
        "codex",
        process.cwd(),
        undefined,
        spawnFn,
        instructionsPath,
      );

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
        instructions: "[Telegram Bridge Capabilities]\nUse file blocks.",
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await waitFor(() => child.stdin.lines.length >= 2);
      child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
      await waitFor(() => child.stdin.lines.length >= 3);

      const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
      expect(turnStart.params.input[0].text).toContain("You are isolated.");
      expect(turnStart.params.input[0].text).toContain("[Telegram Bridge Capabilities]");

      child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
      await promise;
    } finally {
      await removeTempRoot(root);
    }
  });

  it("truncates oversized instructions and degrades safely on read failure", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const root = await mkdtemp(path.join(os.tmpdir(), "cc-telegram-bridge-"));
    const instructionsPath = path.join(root, "agent.md");

    try {
      await writeFile(instructionsPath, "x".repeat(20_000), "utf8");
      const adapter = new CodexAppServerAdapter(
        "codex",
        process.cwd(),
        undefined,
        spawnFn,
        instructionsPath,
      );

      const promise = adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
      });

      await waitFor(() => child.stdin.lines.length >= 1);
      child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await waitFor(() => child.stdin.lines.length >= 2);
      child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
      await waitFor(() => child.stdin.lines.length >= 3);

      const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
      expect(turnStart.params.input[0].text).toContain("[Instructions truncated at 16000 characters]");
      expect(turnStart.params.input[0].text.length).toBeLessThan(17_000);

      child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
      await promise;

      const secondHarness = createSpawnHarness();
      const second = new CodexAppServerAdapter(
        "codex",
        process.cwd(),
        undefined,
        secondHarness.spawnFn,
        path.join(root, "missing.md"),
      );
      const secondPromise = second.sendUserMessage("telegram-67890", {
        text: "Hello again",
        files: [],
      });
      await waitFor(() => secondHarness.child.stdin.lines.length >= 1);
      secondHarness.child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
      await waitFor(() => secondHarness.child.stdin.lines.length >= 2);
      secondHarness.child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-456"}}}\n');
      await waitFor(() => secondHarness.child.stdin.lines.length >= 3);
      const secondTurnStart = JSON.parse(secondHarness.child.stdin.lines[2] ?? "{}");
      expect(secondTurnStart.params.input[0].text).toBe("Hello again");
      secondHarness.child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-456","item":{"type":"agentMessage","text":"ok"}}}\n');
      secondHarness.child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-456","turn":{"id":"turn-2","items":[],"status":"completed","error":null}}}\n');
      await secondPromise;
    } finally {
      await removeTempRoot(root);
    }
  });

  it("reuses an existing thread without starting a new one", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("thread-abc", {
      text: "Next",
      files: [],
      instructions: "Be concise.",
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');

    await waitFor(() => child.stdin.lines.length >= 2);
    const resume = JSON.parse(child.stdin.lines[1] ?? "{}");
    expect(resume.method).toBe("thread/resume");
    expect(resume.params.threadId).toBe("thread-abc");
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-abc"}}}\n');

    await waitFor(() => child.stdin.lines.length >= 3);
    const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
    expect(turnStart.method).toBe("turn/start");
    expect(turnStart.params.threadId).toBe("thread-abc");
    expect(turnStart.params.input[0].text).toBe("[System Instructions]\nBe concise.\n[End Instructions]\nNext");

    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-abc","item":{"type":"agentMessage","text":"done"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-abc","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');

    await expect(promise).resolves.toEqual({
      text: "done",
    });
  });

  it("does not resume a thread twice once it is loaded", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const first = adapter.sendUserMessage("thread-abc", {
      text: "First",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-abc"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);
    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-abc","item":{"type":"agentMessage","text":"done-1"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-abc","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
    await first;

    const second = adapter.sendUserMessage("thread-abc", {
      text: "Second",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 4);
    const nextRequest = JSON.parse(child.stdin.lines[3] ?? "{}");
    expect(nextRequest.method).toBe("turn/start");
    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-abc","item":{"type":"agentMessage","text":"done-2"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-abc","turn":{"id":"turn-2","items":[],"status":"completed","error":null}}}\n');

    await expect(second).resolves.toEqual({
      text: "done-2",
    });
  });

  it("falls back to thread/read when turn completion arrives before agent text events", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
    await waitFor(() => child.stdin.lines.length >= 4);
    const threadRead = JSON.parse(child.stdin.lines[3] ?? "{}");
    expect(threadRead.method).toBe("thread/read");
    child.stdout.emitData(JSON.stringify({ id: JSON.parse(child.stdin.lines[3]!).id, result: {"thread":{"turns":[{"id":"turn-1","usage":{"inputTokens":9,"outputTokens":4,"cachedTokens":1},"items":[{"type":"agentMessage","text":"READY via thread read"}]}]}} }) + "\n");

    await expect(promise).resolves.toEqual({
      text: "READY via thread read",
      sessionId: "thread-123",
      usage: {
        inputTokens: 9,
        outputTokens: 4,
        cachedTokens: 1,
      },
    });
  });

  it("uses turn/completed summary items without issuing a redundant thread/read", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const imagePath = "/tmp/codex-generated/summary.png";

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData(JSON.stringify({
      method: "turn/completed",
      params: {
        threadId: "thread-123",
        turn: {
          id: "turn-1",
          status: "completed",
          error: null,
          usage: { inputTokens: 5, outputTokens: 2, cachedTokens: 1 },
          itemsView: "summary",
          items: [
            { type: "agentMessage", text: "READY from completion summary" },
            { type: "imageGenerationCall", result: { saved_path: imagePath } },
          ],
        },
      },
    }) + "\n");

    await expect(promise).resolves.toEqual({
      text: `READY from completion summary\n[send-image:${imagePath}]`,
      sessionId: "thread-123",
      usage: {
        inputTokens: 5,
        outputTokens: 2,
        cachedTokens: 1,
      },
    });
    expect(child.stdin.lines).toHaveLength(3);
  });

  it("emits generated image items as send-image stream output", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const engineEvents: unknown[] = [];
    const imagePath = "/tmp/codex-generated/photo.png";

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "make image fun",
      files: [],
      onEngineEvent: (event) => {
        engineEvents.push(event);
      },
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData(JSON.stringify({
      method: "item/completed",
      params: {
        threadId: "thread-123",
        item: {
          type: "imageGenerationCall",
          result: {
            saved_path: imagePath,
          },
        },
      },
    }) + "\n");
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');

    await expect(promise).resolves.toEqual({
      text: `[send-image:${imagePath}]`,
      sessionId: "thread-123",
    });
    expect(engineEvents).toEqual([
      // The thread is announced before the turn starts so the bridge binds it
      // even if the turn is aborted (see engine-audit3-fixes).
      {
        type: "session",
        sessionId: "thread-123",
      },
      {
        type: "assistant_text",
        text: `[send-image:${imagePath}]`,
        sessionId: "thread-123",
      },
    ]);
  });

  it("emits Codex async user-input questions without replacing the final answer", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const engineEvents: unknown[] = [];

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "prepare the post",
      files: [],
      onEngineEvent: (event) => {
        engineEvents.push(event);
      },
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData(JSON.stringify({
      method: "item/completed",
      params: {
        threadId: "thread-123",
        item: {
          id: "question-1",
          type: "agentMessage",
          text: "Which style should I use?\n- Hand-drawn\n- Watercolor",
          delivery: "async",
          questions: [{
            title: "Which style should I use?",
            options: ["Hand-drawn", "Watercolor"],
          }],
        },
      },
    }) + "\n");
    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"Draft preparation continues."}}}\n');
    child.stdout.emitData(JSON.stringify({
      method: "turn/completed",
      params: {
        threadId: "thread-123",
        turn: {
          id: "turn-1",
          items: [
            { type: "agentMessage", text: "Draft preparation continues." },
            {
              id: "question-1",
              type: "agentMessage",
              text: "Which style should I use?",
              delivery: "async",
              questions: [{ title: "Which style should I use?", options: ["Hand-drawn", "Watercolor"] }],
            },
          ],
          status: "completed",
          error: null,
        },
      },
    }) + "\n");

    await expect(promise).resolves.toMatchObject({
      text: "Draft preparation continues.",
      sessionId: "thread-123",
    });
    expect(engineEvents).toContainEqual({
      type: "user_input_request",
      toolName: "request_user_input_async",
      toolInput: {
        questions: [{
          title: "Which style should I use?",
          options: ["Hand-drawn", "Watercolor"],
        }],
      },
      requestId: "question-1",
      sessionId: "thread-123",
    });
  });

  it("recovers generated image paths from thread/read without resending input attachments", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const sourcePath = "/tmp/telegram-input/original.jpg";
    const generatedPath = "/tmp/codex-generated/fun.png";

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "make image fun",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
    await waitFor(() => child.stdin.lines.length >= 4);
    const threadRead = JSON.parse(child.stdin.lines[3] ?? "{}");
    expect(threadRead.method).toBe("thread/read");
    child.stdout.emitData(JSON.stringify({
      id: JSON.parse(child.stdin.lines[3]!).id,
      result: {
        thread: {
          turns: [
            {
              id: "turn-1",
              items: [
                {
                  type: "userMessage",
                  content: [{ type: "input_image", path: sourcePath }],
                },
                {
                  type: "imageGenerationCall",
                  result: { saved_path: generatedPath },
                },
              ],
            },
          ],
        },
      },
    }) + "\n");

    await expect(promise).resolves.toEqual({
      text: `[send-image:${generatedPath}]`,
      sessionId: "thread-123",
    });
  });

  it("does not duplicate generated image tags recovered from thread/read", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const generatedPath = "/tmp/codex-generated/fun.png";

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "make image fun",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
    await waitFor(() => child.stdin.lines.length >= 4);
    child.stdout.emitData(JSON.stringify({
      id: JSON.parse(child.stdin.lines[3]!).id,
      result: {
        thread: {
          turns: [
            {
              id: "turn-1",
              items: [
                {
                  type: "agentMessage",
                  text: `Done.\n[send-image:${generatedPath}]`,
                },
                {
                  type: "imageGenerationCall",
                  result: { saved_path: generatedPath },
                },
              ],
            },
          ],
        },
      },
    }) + "\n");

    await expect(promise).resolves.toEqual({
      text: `Done.\n[send-image:${generatedPath}]`,
      sessionId: "thread-123",
    });
  });

  it("keeps each pending turn's usage and the original error on process failure", async () => {
    const { spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const internals = adapter as unknown as {
      request(method: string, params: { threadId: string }): Promise<unknown>;
      startTurn(thread: string, text: string, onProgress?: undefined, onEvent?: undefined, mode?: string): Promise<unknown>;
      pendingTurns: Map<string, { usage?: { inputTokens: number; outputTokens: number } }>;
      failAllPending(error: Error): void;
    };
    vi.spyOn(internals, "request").mockImplementation(async (_, params) => ({ turn: { id: `turn-${params.threadId}` } }));
    const turns = ["one", "two", "three"].map(id =>
      internals.startTurn(id, "test", undefined, undefined, "normal").then(() => { throw Error("unexpected success"); }, (error: Error) => error));
    internals.pendingTurns.get("one")!.usage = { inputTokens: 12, outputTokens: 1 };
    internals.pendingTurns.get("two")!.usage = { inputTokens: 33, outputTokens: 1 };
    const cause = new Error("pipe closed");
    const original = Object.assign(new TypeError("fixture exit", { cause }), { code: "EPIPE" });
    internals.failAllPending(original);
    const results = await Promise.all(turns);
    expect(results.map(error => failedTurnUsage(error)?.inputTokens)).toEqual([12, 33, undefined]);
    for (const error of results) {
      expect(error).toBeInstanceOf(TypeError);
      expect(error).toMatchObject({ message: original.message, code: "EPIPE" });
      expect(error.cause).toBe(cause);
      expect(error.stack).toBe(original.stack);
    }
    expect(failedTurnUsage(original)).toBeUndefined();
    await adapter.destroy();
  });

  it.each(["terminal", "readback", "foreign"] as const)("keeps only the failed Codex turn's native usage in the %s case", async mode => {
    const f = await foregroundFixture();
    const stateDir = await mkdtemp(path.join(os.tmpdir(), "codex-failed-usage-"));
    const usage = { inputTokens: 42, outputTokens: 3, cachedTokens: 11 };
    const failure = { message: "Synthetic provider failure" };
    try {
      f.emit("thread/tokenUsage/updated", { turnId: "other-turn", tokenUsage: { last: { inputTokens: 999 } } });
      const error = f.turn.catch(cause => cause);
      if (mode === "readback") {
        f.emit("turn/completed", { turn: { id: f.turnId, status: "completed", items: [] } });
        await waitFor(() => f.frames().some(frame => frame.method === "thread/read"));
        const read = f.frames().find(frame => frame.method === "thread/read");
        f.child.stdout.emitData(JSON.stringify({ id: read.id, result: { thread: { turns: [
          { id: "other-turn", usage: { inputTokens: 999 } },
          { id: f.turnId, status: "failed", error: failure, usage },
        ] } } }) + "\n");
      } else {
        if (mode === "terminal") f.emit("thread/tokenUsage/updated", { turnId: f.turnId, tokenUsage: { last: usage } });
        f.emit("turn/completed", { turn: { id: f.turnId, status: "failed", error: failure, items: [] } });
      }
      const cause = await error;
      expect(cause).toMatchObject(failure);
      expect(failedTurnUsage(cause)).toEqual(mode === "foreign" ? undefined : usage);
      expect(await recordFailedTurnUsage(stateDir, cause)).toBe(mode !== "foreign");
      expect(await new UsageStore(stateDir).load()).toMatchObject(mode === "foreign"
        ? { totalInputTokens: 0, requestCount: 0 }
        : { totalInputTokens: 42, totalOutputTokens: 3, totalCachedTokens: 11, requestCount: 1 });
    } finally {
      await f.adapter.destroy();
      await removeTempRoot(stateDir);
    }
  });

  it("rejects with the turn error instead of resolving a fake completion message", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"error","params":{"error":{"message":"unexpected status 401 Unauthorized","additionalDetails":null},"willRetry":false,"threadId":"thread-123","turnId":"turn-1"}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"failed","error":{"message":"unexpected status 401 Unauthorized","additionalDetails":null}}}}\n');

    await expect(promise).rejects.toThrow("unexpected status 401 Unauthorized");
  });

  it("preserves the structured Codex error code on failed turns", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"failed","error":{"message":"Quota exceeded.","codexErrorInfo":"usageLimitExceeded","additionalDetails":null}}}}\n');

    await expect(promise).rejects.toThrow("Quota exceeded.\nCodex error code: usageLimitExceeded");
  });

  it("does not let a recovered transport error override a completed turn", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Download the video",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"error","params":{"error":{"message":"Reconnecting... waiting for network"},"willRetry":true,"threadId":"thread-123","turnId":"turn-1"}}\n');
    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","turnId":"turn-1","item":{"type":"agentMessage","text":"Downloaded and verified."}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');

    await expect(promise).resolves.toEqual({
      text: "Downloaded and verified.",
      sessionId: "thread-123",
    });
  });

  it("uses the preceding error notification when a failed turn has no error detail", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"error","params":{"error":{"message":"upstream connection failed"},"willRetry":false,"threadId":"thread-123","turnId":"turn-1"}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"failed","error":null}}}\n');

    await expect(promise).rejects.toThrow("upstream connection failed");
  });

  it("aborts an in-flight turn when the caller aborts the request", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const controller = new AbortController();

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
      abortSignal: controller.signal,
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    controller.abort();

    await expect(promise).rejects.toThrow("Codex app-server turn aborted");
    expect(child.killCalls).toBe(0);
  });

  it.each(["interrupted", "completed"])("waits for the exact Codex terminal receipt after Teamwork Stop (%s)", async status => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const controller = new AbortController();
    const result = adapter.sendUserMessage("telegram-12345", { text: "Held fixture", files: [], abortSignal: controller.signal });
    const settled = vi.fn();
    void result.then(settled, settled);
    const emit = (frame: object) => child.stdout.emitData(JSON.stringify(frame) + "\n");
    await waitFor(() => child.stdin.lines.length >= 1);
    emit({ id: 1, result: { platformOs: "windows" } });
    await waitFor(() => child.stdin.lines.length >= 2);
    emit({ id: 2, result: { thread: { id: "thread-123" } } });
    await waitFor(() => child.stdin.lines.length >= 3);
    const start = JSON.parse(child.stdin.lines[2]!);
    controller.abort(TEAMWORK_STOP_REASON);
    expect(settled).not.toHaveBeenCalled();
    emit({ id: start.id, result: { turn: { id: "owned-turn" } } });
    await waitFor(() => child.stdin.lines.some(line => JSON.parse(line).method === "turn/interrupt"));
    const stop = child.stdin.lines.map(line => JSON.parse(line)).find(frame => frame.method === "turn/interrupt");
    expect(stop.params).toEqual({ threadId: "thread-123", turnId: "owned-turn" });
    emit({ id: stop.id, result: {} });
    emit({ method: "turn/completed", params: { threadId: "thread-123", turn: { id: "different-turn", status: "interrupted" } } });
    expect(settled).not.toHaveBeenCalled();
    emit({ method: "turn/completed", params: { threadId: "thread-123", turn: { id: "owned-turn", status } } });
    await expect(result).rejects.toMatchObject({ name: status === "interrupted" ? "EngineTurnCancelledError" : "EngineStopTooLateError" });
    expect(child.killCalls).toBe(0);
  });

  it("interrupts a turn aborted before its turn id arrived (writer-leak fix)", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const controller = new AbortController();

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
      abortSignal: controller.signal,
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);
    const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
    expect(turnStart.method).toBe("turn/start");

    // Abort BEFORE the turn/start response delivers the turn id: the interrupt
    // has no addressable turn yet.
    controller.abort();
    await expect(promise).rejects.toThrow("Codex app-server turn aborted");

    // The app-server started the turn anyway. Its late response must trigger
    // the deferred interrupt, or the server-side turn keeps the thread's
    // writer and every later turn fails with "already has an active writer".
    child.stdout.emitData(`{"id":${turnStart.id},"result":{"turn":{"id":"turn-late"}}}\n`);
    await waitFor(() => child.stdin.lines.some((line) => {
      const parsed = JSON.parse(line || "{}") as { method?: string; params?: { turnId?: string } };
      return parsed.method === "turn/interrupt" && parsed.params?.turnId === "turn-late";
    }));
    expect(child.killCalls).toBe(0);
  });

  it("does not overwrite an in-flight turn when the same thread is entered twice", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const internals = adapter as unknown as {
      threadContextUsage: Map<string, { totalTokens: number; modelContextWindow: number }>;
    };

    const first = adapter.sendUserMessage("telegram-overlap", {
      text: "first",
      files: [],
    });
    await waitFor(() => child.stdin.lines.length >= 1);
    const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
    child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);
    await waitFor(() => child.stdin.lines.length >= 2);
    const threadStart = JSON.parse(child.stdin.lines[1] ?? "{}");
    child.stdout.emitData(`{"id":${threadStart.id},"result":{"thread":{"id":"thread-overlap"}}}\n`);
    await waitFor(() => child.stdin.lines.length >= 3);
    const firstTurnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
    child.stdout.emitData(`{"id":${firstTurnStart.id},"result":{"turn":{"id":"turn-first"}}}\n`);

    // A saturated context must not trigger compaction underneath the live turn.
    internals.threadContextUsage.set("thread-overlap", {
      totalTokens: 90,
      modelContextWindow: 100,
    });
    const controller = new AbortController();
    controller.abort();
    const second = adapter.sendUserMessage("thread-overlap", {
      text: "second",
      files: [],
      abortSignal: controller.signal,
    });
    await expect(Promise.race([
      second,
      new Promise<never>((_resolve, reject) => {
        setTimeout(() => reject(new Error("second turn did not reject promptly")), 100);
      }),
    ])).rejects.toThrow("already has an in-flight turn");
    expect(child.stdin.lines.map((line) => JSON.parse(line).method).filter(Boolean)).toEqual([
      "initialize",
      "thread/start",
      "turn/start",
    ]);

    child.stdout.emitData('{"method":"item/agentMessage/delta","params":{"threadId":"thread-overlap","turnId":"turn-first","delta":"first answer"}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-overlap","turn":{"id":"turn-first","items":[],"status":"completed","error":null}}}\n');
    await expect(first).resolves.toMatchObject({ text: "first answer" });
  });

  it("does not compact a thread while its first turn is still in asynchronous preparation", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const internals = adapter as unknown as {
      threadContextUsage: Map<string, { totalTokens: number; modelContextWindow: number }>;
      isIdle(): boolean;
    };
    let releaseSessionEvent!: () => void;
    const sessionEventGate = new Promise<void>((resolve) => {
      releaseSessionEvent = resolve;
    });
    let sessionEventStarted = false;

    const first = adapter.sendUserMessage("thread-preparing", {
      text: "first",
      files: [],
      onEngineEvent: async (event) => {
        if (event.type === "session") {
          sessionEventStarted = true;
          await sessionEventGate;
        }
      },
    });
    void first.catch(() => undefined);

    try {
      await waitFor(() => child.stdin.lines.length >= 1);
      const initialize = JSON.parse(child.stdin.lines[0] ?? "{}");
      child.stdout.emitData(`{"id":${initialize.id},"result":{"platformOs":"macos"}}\n`);
      await waitFor(() => child.stdin.lines.length >= 2);
      const resume = JSON.parse(child.stdin.lines[1] ?? "{}");
      child.stdout.emitData(`{"id":${resume.id},"result":{"thread":{"id":"thread-preparing"}}}\n`);
      await waitFor(() => sessionEventStarted);
      expect(internals.isIdle()).toBe(false);
      expect(child.stdin.lines.map((line) => JSON.parse(line).method).filter(Boolean)).toEqual([
        "initialize",
        "thread/resume",
      ]);

      internals.threadContextUsage.set("thread-preparing", {
        totalTokens: 90,
        modelContextWindow: 100,
      });
      const second = adapter.sendUserMessage("thread-preparing", {
        text: "second",
        files: [],
      });
      await expect(Promise.race([
        second,
        new Promise<never>((_resolve, reject) => {
          setTimeout(() => reject(new Error("second turn did not reject promptly")), 100);
        }),
      ])).rejects.toThrow("already has an in-flight turn");
      expect(child.stdin.lines.map((line) => JSON.parse(line).method).filter(Boolean)).toEqual([
        "initialize",
        "thread/resume",
      ]);

      releaseSessionEvent();
      await waitFor(() => child.stdin.lines.length >= 3);
      const firstTurnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
      expect(firstTurnStart.method).toBe("turn/start");
      child.stdout.emitData(`{"id":${firstTurnStart.id},"result":{"turn":{"id":"turn-first"}}}\n`);
      child.stdout.emitData('{"method":"item/agentMessage/delta","params":{"threadId":"thread-preparing","turnId":"turn-first","delta":"first answer"}}\n');
      child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-preparing","turn":{"id":"turn-first","items":[],"status":"completed","error":null}}}\n');
      await expect(first).resolves.toMatchObject({ text: "first answer" });
      expect(internals.isIdle()).toBe(true);
    } finally {
      releaseSessionEvent();
      await adapter.destroy();
    }
  });

  it("does not send an invalid turn/interrupt when another process owns the writer", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = createAdapterWithWriterLockProbe(spawnFn, async () => ({
      pid: 4242,
      command: "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT",
      isOwnChild: false,
      appLabel: "ChatGPT desktop app",
    }));

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);
    const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");

    child.stdout.emitData(`{"id":${turnStart.id},"error":{"code":-32603,"message":"thread thread-123 already has an active writer"}}\n`);
    await expect(promise).rejects.toThrow("ChatGPT desktop app");

    expect(child.stdin.lines.map((line) => JSON.parse(line).method).filter(Boolean)).toEqual([
      "initialize",
      "thread/start",
      "turn/start",
    ]);
    expect(child.killCalls).toBe(0);
  });

  it("restarts an idle app-server and retries once when its own child leaked the writer", async () => {
    const childA = new FakeChildProcess();
    const childB = new FakeChildProcess();
    const children = [childA, childB];
    const spawnFn = () => {
      const child = children.shift();
      if (!child) {
        throw new Error("no more fake children");
      }
      return child;
    };
    const adapter = createAdapterWithWriterLockProbe(spawnFn, async () => ({
      pid: 31337,
      command: "codex app-server",
      isOwnChild: true,
      appLabel: "this bot app-server",
    }));

    const promise = adapter.sendUserMessage("thread-owned-writer", {
      text: "recover me",
      files: [],
    });
    void promise.catch(() => undefined);

    await waitFor(() => childA.stdin.lines.length >= 1);
    const initializeA = JSON.parse(childA.stdin.lines[0] ?? "{}");
    childA.stdout.emitData(`{"id":${initializeA.id},"result":{"platformOs":"macos"}}\n`);
    await waitFor(() => childA.stdin.lines.length >= 2);
    const resumeA = JSON.parse(childA.stdin.lines[1] ?? "{}");
    expect(resumeA.method).toBe("thread/resume");
    childA.stdout.emitData(`{"id":${resumeA.id},"error":{"code":-32600,"message":"thread thread-owned-writer already has an active writer"}}\n`);

    await waitFor(() => childA.killCalls === 1 && childB.stdin.lines.length >= 1);
    expect(childA.stdin.lines.map((line) => JSON.parse(line).method).filter(Boolean)).toEqual([
      "initialize",
      "thread/resume",
    ]);

    const initializeB = JSON.parse(childB.stdin.lines[0] ?? "{}");
    childB.stdout.emitData(`{"id":${initializeB.id},"result":{"platformOs":"macos"}}\n`);
    await waitFor(() => childB.stdin.lines.length >= 2);
    const resumeB = JSON.parse(childB.stdin.lines[1] ?? "{}");
    expect(resumeB.method).toBe("thread/resume");
    childB.stdout.emitData(`{"id":${resumeB.id},"result":{"thread":{"id":"thread-owned-writer"}}}\n`);
    await waitFor(() => childB.stdin.lines.length >= 3);
    const turnStart = JSON.parse(childB.stdin.lines[2] ?? "{}");
    expect(turnStart.method).toBe("turn/start");
    childB.stdout.emitData(`{"id":${turnStart.id},"result":{"turn":{"id":"turn-recovered"}}}\n`);
    childB.stdout.emitData('{"method":"item/agentMessage/delta","params":{"threadId":"thread-owned-writer","turnId":"turn-recovered","delta":"recovered"}}\n');
    childB.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-owned-writer","turn":{"id":"turn-recovered","items":[],"status":"completed","error":null}}}\n');

    await expect(promise).resolves.toEqual({ text: "recovered" });
  });

  it("defers recycling its own writer leak until other turns have completed", async () => {
    const childA = new FakeChildProcess();
    const childB = new FakeChildProcess();
    const children = [childA, childB];
    const spawnFn = () => {
      const child = children.shift();
      if (!child) {
        throw new Error("no more fake children");
      }
      return child;
    };
    const adapter = createAdapterWithWriterLockProbe(spawnFn, async () => ({
      pid: 31337,
      command: "codex app-server",
      isOwnChild: true,
      appLabel: "this bot app-server",
    }));

    const liveTurn = adapter.sendUserMessage("telegram-live", {
      text: "keep running",
      files: [],
    });
    await waitFor(() => childA.stdin.lines.length >= 1);
    childA.stdout.emitData('{"id":1,"result":{"platformOs":"macos"}}\n');
    await waitFor(() => childA.stdin.lines.length >= 2);
    childA.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-live"}}}\n');
    await waitFor(() => childA.stdin.lines.length >= 3);
    const liveTurnStart = JSON.parse(childA.stdin.lines[2] ?? "{}");
    childA.stdout.emitData(`{"id":${liveTurnStart.id},"result":{"turn":{"id":"turn-live"}}}\n`);

    const conflictedTurn = adapter.sendUserMessage("thread-own-lock-busy", {
      text: "conflict",
      files: [],
    });
    await waitFor(() => childA.stdin.lines.length >= 4);
    const resume = JSON.parse(childA.stdin.lines[3] ?? "{}");
    expect(resume.method).toBe("thread/resume");
    childA.stdout.emitData(`{"id":${resume.id},"error":{"code":-32600,"message":"thread thread-own-lock-busy already has an active writer"}}\n`);

    await expect(conflictedTurn).rejects.toThrow("本 bot 自己的引擎进程");
    expect(childA.killCalls).toBe(0);

    childA.stdout.emitData('{"method":"item/agentMessage/delta","params":{"threadId":"thread-live","turnId":"turn-live","delta":"live answer"}}\n');
    childA.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-live","turn":{"id":"turn-live","items":[],"status":"completed","error":null}}}\n');
    await expect(liveTurn).resolves.toMatchObject({ text: "live answer" });
    await waitFor(() => childA.killCalls === 1);
    expect(childB.stdin.lines).toHaveLength(0);
  });

  it("emits current Codex reasoning summary and raw-text deltas as thinking", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);
    const engineEvents: Array<{ type: string; text?: string }> = [];

    const promise = adapter.sendUserMessage("telegram-reasoning", {
      text: "think",
      files: [],
      onEngineEvent: (event) => {
        engineEvents.push(event);
      },
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"macos"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-reasoning"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);
    const turnStart = JSON.parse(child.stdin.lines[2] ?? "{}");
    child.stdout.emitData(`{"id":${turnStart.id},"result":{"turn":{"id":"turn-reasoning"}}}\n`);
    child.stdout.emitData('{"method":"item/reasoning/summaryTextDelta","params":{"threadId":"thread-reasoning","turnId":"turn-reasoning","itemId":"reasoning-1","summaryIndex":0,"delta":"Readable summary"}}\n');
    child.stdout.emitData('{"method":"item/reasoning/textDelta","params":{"threadId":"thread-reasoning","turnId":"turn-reasoning","itemId":"reasoning-2","contentIndex":0,"delta":"Raw reasoning"}}\n');
    child.stdout.emitData('{"method":"item/agentMessage/delta","params":{"threadId":"thread-reasoning","turnId":"turn-reasoning","delta":"answer"}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-reasoning","turn":{"id":"turn-reasoning","items":[],"status":"completed","error":null}}}\n');

    await expect(promise).resolves.toMatchObject({ text: "answer" });
    expect(engineEvents.filter((event) => event.type === "thinking")).toEqual([
      { type: "thinking", text: "Readable summary", sessionId: "thread-reasoning" },
      { type: "thinking", text: "Raw reasoning", sessionId: "thread-reasoning" },
    ]);
  });

  it("rejects when thread/read shows the completed turn actually failed", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
    await waitFor(() => child.stdin.lines.length >= 4);
    const threadRead = JSON.parse(child.stdin.lines[3] ?? "{}");
    expect(threadRead.method).toBe("thread/read");
    child.stdout.emitData(JSON.stringify({ id: JSON.parse(child.stdin.lines[3]!).id, result: {"thread":{"turns":[{"id":"turn-1","items":[{"type":"userMessage","content":[{"type":"text","text":"Hello"}]}],"status":"failed","error":{"message":"unexpected status 401 Unauthorized","additionalDetails":null}}]}} }) + "\n");

    await expect(promise).rejects.toThrow("unexpected status 401 Unauthorized");
  });

  it("times out an in-flight turn that never completes without killing the shared child", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter(
      "codex",
      process.cwd(),
      undefined,
      spawnFn,
      undefined,
      undefined,
      undefined,
      1,
    );

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    await expect(promise).rejects.toThrow("Codex app-server turn timed out");
    // Thread-scoped (H4): the timed-out turn rejects, but the SHARED child is not
    // killed so other concurrent conversations keep running. A genuinely wedged
    // child is still caught by the next thread/resume|read request timeout.
    expect(child.killCalls).toBe(0);
  });

  it("aborts an idle app-server turn at the inactivity interval so queues can continue", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter(
      "codex",
      process.cwd(),
      undefined,
      spawnFn,
      undefined,
      undefined,
      undefined,
      25,
      1,
    );

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    await expect(promise).rejects.toThrow("Codex app-server turn became inactive after 1 minutes");
    // Thread-scoped (H4): rejecting the inactive turn lets this conversation's
    // queue continue without killing the shared child / other live turns.
    expect(child.killCalls).toBe(0);
  });

  it("uses a dedicated thread/read timeout after turn/completed instead of the inactivity watchdog", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter(
      "codex",
      process.cwd(),
      undefined,
      spawnFn,
      undefined,
      undefined,
      undefined,
      60 * 60_000,
      1,
      5,
    );

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
    await waitFor(() => child.stdin.lines.length >= 4);
    const threadRead = JSON.parse(child.stdin.lines[3] ?? "{}");
    expect(threadRead.method).toBe("thread/read");

    await expect(promise).rejects.toThrow("Codex app-server thread/read timed out");
    expect(child.killCalls).toBe(1);
  });

  it("does not drive completingTurns negative when a completing turn is destroyed mid-read", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');
    await waitFor(() => child.stdin.lines.length >= 4);

    (adapter as unknown as { destroy(): void }).destroy();
    await expect(promise).rejects.toThrow("Adapter destroyed");
    await new Promise((resolve) => setTimeout(resolve, 0));

    const internal = adapter as unknown as {
      completingTurns: number;
      waitForIdle(): Promise<void>;
    };
    expect(internal.completingTurns).toBe(0);
    await expect(internal.waitForIdle()).resolves.toBeUndefined();
  });

  it("does not destroy the shared child when aborting one chat turn", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn);
    const firstAbort = new AbortController();

    const firstPromise = adapter.sendUserMessage("telegram-100", {
      text: "First",
      files: [],
      abortSignal: firstAbort.signal,
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-a"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    const secondPromise = adapter.sendUserMessage("telegram-200", {
      text: "Second",
      files: [],
    });
    await waitFor(() => child.stdin.lines.length >= 4);
    const secondThreadStart = JSON.parse(child.stdin.lines[3] ?? "{}");
    expect(secondThreadStart.method).toBe("thread/start");
    child.stdout.emitData(`{"id":${secondThreadStart.id},"result":{"thread":{"id":"thread-b"}}}\n`);
    await waitFor(() => child.stdin.lines.length >= 5);

    firstAbort.abort();
    await expect(firstPromise).rejects.toThrow("Codex app-server turn aborted");
    expect(child.killCalls).toBe(0);

    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-a","turn":{"id":"turn-a","items":[],"status":"completed","error":null}}}\n');
    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-b","item":{"type":"agentMessage","text":"second ok"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-b","turn":{"id":"turn-b","items":[],"status":"completed","error":null}}}\n');

    await expect(secondPromise).resolves.toEqual({
      text: "second ok",
      sessionId: "thread-b",
    });
    expect(child.killCalls).toBe(0);
  });

  it("clears transport buffers and diagnostic tails on destroy", () => {
    const adapter = new CodexAppServerAdapter("codex", process.cwd()) as unknown as {
      handleStdout(chunk: string): void;
      stdoutLines: { pendingLength: number };
      stderrTail: string;
      stdoutDiagnosticTail: string;
      destroy(): void;
    };
    adapter.handleStdout('{"partial":true');
    adapter.stderrTail = "trustd noise";
    adapter.stdoutDiagnosticTail = "non-json";

    adapter.destroy();

    expect(adapter.stdoutLines.pendingLength).toBe(0);
    expect(adapter.stderrTail).toBe("");
    expect(adapter.stdoutDiagnosticTail).toBe("");
  });

  it("includes stderr and non-JSON stdout diagnostics in hard timeout failures after idle intervals", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter(
      "codex",
      process.cwd(),
      undefined,
      spawnFn,
      undefined,
      undefined,
      undefined,
      5,
      1,
    );

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stderr.emitData("trustd: ocsp responder failed\n");
    child.stdout.emitData("non-json diagnostic line\n");

    await expect(promise).rejects.toThrow(/trustd: ocsp responder failed/);
    await expect(promise).rejects.toThrow(/non-json diagnostic line/);
    // Thread-scoped (H4): the rejection still carries diagnostics, but the shared
    // child is not killed on a per-turn timeout.
    expect(child.killCalls).toBe(0);
  });

  it("includes app-server protocol state in hard timeout failures after idle intervals", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter(
      "codex",
      process.cwd(),
      undefined,
      spawnFn,
      undefined,
      undefined,
      undefined,
      5,
      1,
    );

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    await expect(promise).rejects.toThrow(/\[app-server state\]/);
    await expect(promise).rejects.toThrow(/pending turn: threadId=thread-123/);
    await expect(promise).rejects.toThrow(/last request: .* id=3 method=turn\/start threadId=thread-123/);
    await expect(promise).rejects.toThrow(/last response: .* id=2 method=thread\/start threadId=thread-123/);
    await expect(promise).rejects.toThrow(/last notification: none/);
    await expect(promise).rejects.toThrow(/last turn activity: none/);
    await expect(promise).rejects.toThrow(/pending requests: id=3 method=turn\/start threadId=thread-123/);
    // Thread-scoped (H4): per-turn timeout rejects with full protocol state but
    // does not kill the shared child.
    expect(child.killCalls).toBe(0);
  });

  it("drops oversized non-JSON stdout diagnostics without killing the app-server turn", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"timestamp":"2026-04-29T10:18:00Z","level":"WARN","fields":{"message":"<html>' + "x".repeat(1024 * 1024 + 1));
    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');

    await expect(promise).resolves.toEqual({
      text: "ok",
      sessionId: "thread-123",
    });
    expect(child.killCalls).toBe(0);
  });

  it("does not treat oversized log records with nested json-rpc words as protocol output", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("telegram-12345", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    child.stdout.emitData('{"id":2,"result":{"thread":{"id":"thread-123"}}}\n');
    await waitFor(() => child.stdin.lines.length >= 3);

    child.stdout.emitData('{"fields":{"error":"Cloudflare challenge","id":"ray","method":"challenge","message":"' + "x".repeat(1024 * 1024 + 1));
    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-123","item":{"type":"agentMessage","text":"ok"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-123","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');

    await expect(promise).resolves.toEqual({
      text: "ok",
      sessionId: "thread-123",
    });
    expect(child.killCalls).toBe(0);
  });

  it("accepts fragmented oversized JSON-RPC responses from large resumed threads", async () => {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    const promise = adapter.sendUserMessage("thread-large", {
      text: "Hello",
      files: [],
    });

    await waitFor(() => child.stdin.lines.length >= 1);
    child.stdout.emitData('{"id":1,"result":{"platformOs":"windows"}}\n');
    await waitFor(() => child.stdin.lines.length >= 2);
    expect(JSON.parse(child.stdin.lines[1] ?? "{}").method).toBe("thread/resume");

    const response = Buffer.from(JSON.stringify({
      id: 2,
      result: { thread: { id: "thread-large", turns: [{ items: [{ type: "agentMessage", text: "🙂".repeat(620_000) }] }] } },
    }) + "\r\n");
    for (let offset = 0; offset < response.length - 1; offset += 4093) {
      child.stdout.emitData(response.subarray(offset, Math.min(offset + 4093, response.length - 1)));
    }
    child.stdout.emitData(response.subarray(response.length - 1));
    await waitFor(() => child.stdin.lines.length >= 3);
    expect(JSON.parse(child.stdin.lines[2] ?? "{}").method).toBe("turn/start");

    child.stdout.emitData('{"method":"item/completed","params":{"threadId":"thread-large","item":{"type":"agentMessage","text":"ok"}}}\n');
    child.stdout.emitData('{"method":"turn/completed","params":{"threadId":"thread-large","turn":{"id":"turn-1","items":[],"status":"completed","error":null}}}\n');

    await expect(promise).resolves.toEqual({
      text: "ok",
      sessionId: undefined,
    });
    expect(child.killCalls).toBe(0);
  });

  it("rejects when app-server stdin write fails", async () => {
    const { child, spawnFn } = createSpawnHarness();
    child.stdin.nextError = new Error("pipe broken");
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), spawnFn);

    await expect(
      adapter.sendUserMessage("telegram-12345", {
        text: "Hello",
        files: [],
      }),
    ).rejects.toThrow("pipe broken");
  });
});

describe("Codex native App platform tools", () => {
  async function boot(existing = false, registered = false, callback?: AppPlatformTools["call"], holdStart = false, resolveTools?: (tools: AppPlatformTools) => AppPlatformTools["forSession"], executionInstructions?: string) {
    const { child, spawnFn } = createSpawnHarness();
    const adapter = new CodexAppServerAdapter("codex", process.cwd(), undefined, spawnFn);
    const controller = new AbortController(), onEngineEvent = vi.fn();
    const tools: AppPlatformTools = {
      definitions: [{ name: "app_send_file", description: "Deliver", inputSchema: { type: "object" } }],
      instructions: "Native App contract", turnInstructions: "Native capability guidance",
      isRegistered: vi.fn(async () => registered), register: vi.fn(async () => { registered = true; }),
      call: vi.fn(callback ?? (async () => ({ text: '{"delivered":true,"messageId":"file-receipt"}' }))),
    };
    if (executionInstructions) Object.assign(tools, { executionInstructions });
    if (resolveTools) tools.forSession = resolveTools(tools);
    const turn = adapter.sendUserMessage(existing ? "existing-thread" : "telegram-new-app", {
      text: "请给我报告", files: [], instructions: "Fallback [send-file:/path]", turnInstructions: "Compatibility details",
      appPlatformTools: tools, onEngineEvent, abortSignal: controller.signal,
    });
    void turn.catch(() => undefined);
    for (const [index, result] of [{}, { thread: { id: "app-thread" } }, { turn: { id: "app-turn" } }].entries()) {
      await waitFor(() => child.stdin.lines.length > index);
      if (holdStart && index === 2) break;
      child.stdout.emitData(JSON.stringify({ id: JSON.parse(child.stdin.lines[index]!).id, result }) + "\n");
    }
    await new Promise((resolve) => setImmediate(resolve));
    const request = (id = "rpc-1", override: Record<string, unknown> = {}) => child.stdout.emitData(JSON.stringify({ id, method: "item/tool/call", params: { threadId: "app-thread", turnId: "app-turn", callId: "call-1", namespace: null, tool: "app_send_file", arguments: { path: "/report" }, ...override } }) + "\n");
    const responses = () => child.stdin.lines.map((s) => JSON.parse(s)).filter((s) => typeof s.id === "string" && s.id.startsWith("rpc-"));
    const finish = () => child.stdout.emitData(JSON.stringify({ method: "turn/completed", params: { threadId: "app-thread", turn: { id: "app-turn", status: "completed", items: [{ type: "agentMessage", text: "Done" }] } } }) + "\n");
    return { adapter, child, tools, turn, controller, onEngineEvent, request, responses, finish };
  }
  it("registers tools on a new thread and keeps platform instructions out of user text", async () => {
    const h = await boot();
    try {
      const start = JSON.parse(h.child.stdin.lines[1]!); expect(start.method).toBe("thread/start");
      expect(start.params.dynamicTools).toEqual([{ type: "function", ...h.tools.definitions[0] }]);
      const turn = JSON.parse(h.child.stdin.lines[2]!);
      expect(turn.params.input[0].text).toBe("请给我报告");
      expect(turn.params.additionalContext["tarocub.app"]).toEqual({ kind: "application", value: "Native App contract\n\nNative capability guidance" });
      h.request(); h.request("rpc-2"); await waitFor(() => h.responses().length === 2);
      expect(h.tools.call).toHaveBeenCalledTimes(1);
      expect(h.responses()[0].result).toEqual({ success: true, contentItems: [{ type: "inputText", text: '{"delivered":true,"messageId":"file-receipt"}' }] });
      expect(h.onEngineEvent).toHaveBeenCalledWith(expect.objectContaining({ type: "tool_result", toolName: "app_send_file" }));
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); }
  });
  it.each([false, true])("keeps current execution context separate from long App guidance on resume (registered=%s)", async registered => {
    const context = "Ticket writes: --context-message msg_this_turn. Never bypass tickets by launching an engine CLI directly.";
    const h = await boot(true, registered, undefined, false, tools => {
      tools.instructions = "Long persona and App guidance ".repeat(1000);
      return async () => registered ? { ...tools } : undefined;
    }, context);
    try {
      const turn = JSON.parse(h.child.stdin.lines[2]!);
      expect(turn.params.additionalContext["tarobot.execution"]).toEqual({ kind: "application", value: context });
      expect(turn.params.input[0].text).toBe("请给我报告");
      expect(JSON.parse(h.child.stdin.lines[1]!).params).not.toHaveProperty("additionalContext");
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); }
  });
  it.each([false, true])("resumes without creating another session (native registration=%s)", async (registered) => {
    const h = await boot(true, registered);
    try {
      expect(JSON.parse(h.child.stdin.lines[1]!).method).toBe("thread/resume"); expect(h.tools.register).not.toHaveBeenCalled();
      const turn = JSON.parse(h.child.stdin.lines[2]!);
      expect(turn.params.input[0].text).toBe("请给我报告");
      expect(turn.params.additionalContext["tarocub.app"].value).toContain(registered ? "Native App contract" : "Fallback [send-file:");
      h.request(); await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result.success).toBe(registered);
      expect(h.tools.call).toHaveBeenCalledTimes(registered ? 1 : 0);
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); }
  });
  it("uses a resumed thread's persisted tool version for instructions and request authorization", async () => {
    const oldCall = vi.fn(async () => ({ text: "old-tool-receipt" }));
    const h = await boot(true, true, undefined, false, (tools) => {
      const old = { ...tools, definitions: [...tools.definitions], instructions: "v1 file contract", turnInstructions: "v1 file procedures", call: oldCall };
      tools.definitions.push({ name: "app_send_batch", description: "new gallery tool", inputSchema: { type: "object" } });
      return vi.fn(async () => old);
    });
    try {
      expect(JSON.parse(h.child.stdin.lines[1]!).method).toBe("thread/resume");
      expect(JSON.parse(h.child.stdin.lines[2]!).params.additionalContext["tarocub.app"].value).toBe("v1 file contract\n\nv1 file procedures");
      h.request("rpc-batch", { tool: "app_send_batch" }); await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result.success).toBe(false);
      h.request("rpc-file"); await waitFor(() => h.responses().length === 2);
      expect(oldCall).toHaveBeenCalledTimes(1); expect(h.tools.call).not.toHaveBeenCalled();
      expect(h.tools.register).not.toHaveBeenCalled(); h.finish(); await h.turn;
    } finally { h.adapter.destroy(); }
  });
  it.each([{ turnId: "other-turn" }, { threadId: "other-thread" }, { namespace: "other" }, { tool: "unknown" }])("refuses a foreign tool request: %j", async (override) => {
    const h = await boot();
    try {
      h.request("rpc-foreign", override); await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result.success).toBe(false); expect(h.tools.call).not.toHaveBeenCalled();
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); }
  });
  it("holds early tool calls until the start response proves which turn owns them", async () => {
    const h = await boot(false, false, undefined, true);
    try {
      h.request("rpc-stale", { turnId: "stopped-turn", callId: "stale-file" });
      h.request("rpc-current");
      await new Promise((resolve) => setImmediate(resolve));
      expect(h.tools.call).not.toHaveBeenCalled();
      expect(h.responses()).toHaveLength(0);
      const start = JSON.parse(h.child.stdin.lines[2]!);
      h.child.stdout.emitData(JSON.stringify({ id: start.id, result: { turn: { id: "app-turn" } } }) + "\n");
      await waitFor(() => h.responses().length === 2);
      expect(h.responses().find((response) => response.id === "rpc-stale").result.success).toBe(false);
      expect(h.responses().find((response) => response.id === "rpc-current").result.success).toBe(true);
      expect(h.tools.call).toHaveBeenCalledTimes(1);
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); }
  });
  it("settles buffered native calls without execution when stopped before the start response", async () => {
    const h = await boot(false, false, undefined, true);
    try {
      h.request("rpc-early"); h.controller.abort();
      await expect(h.turn).rejects.toThrow("aborted");
      await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result.success).toBe(false); expect(h.tools.call).not.toHaveBeenCalled();
    } finally { h.adapter.destroy(); }
  });
  it("does not turn a confirmed delivery into failure when progress rendering throws", async () => {
    const h = await boot();
    try {
      h.onEngineEvent.mockImplementation((event) => { if (event.type === "tool_result") throw new Error("progress rendering failed"); });
      h.request(); await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result.success).toBe(true);
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); }
  });
  it("does not promise background delivery after its authorized turn ends", async () => {
    const h = await boot();
    try {
      h.finish(); await h.turn; h.request("rpc-background");
      await waitFor(() => h.responses().length === 1);
      const result = h.responses()[0].result;
      expect(result.success).toBe(false); expect(result.contentItems[0].text).toContain("This call did not deliver a file");
      expect(result.contentItems[0].text).not.toContain("[send-file:");
      expect(h.tools.call).not.toHaveBeenCalled();
    } finally { h.adapter.destroy(); }
  });
  function artifactFixture() {
    const stop = new AbortController();
    const call = vi.fn<AppPlatformTools["call"]>(async () => ({ text: "original message receipt" }));
    const configure = (tools: AppPlatformTools) => {
      tools.definitions.push({ name: "app_send_batch", description: "Batch", inputSchema: {} });
      tools.codexBackgroundArtifacts = { signal: stop.signal, call };
      return async () => tools;
    };
    return { stop, call, configure };
  }

  async function bootArtifactOwner() {
    const fixture = artifactFixture();
    const h = await boot(false, false, undefined, false, fixture.configure);
    const threadId = "app-thread";
    const frame = (method: string, params: object) => h.child.stdout.emitData(JSON.stringify({ method, params }) + "\n");
    frame("item/started", { threadId, turnId: "app-turn", item: {
      type: "subAgentActivity", id: "spawn", kind: "started", agentThreadId: "worker", agentPath: "/worker",
    } });
    h.finish();
    await h.turn;
    const wake = () => frame("turn/started", { threadId, turn: { id: "wake", rootTurnId: "app-turn" } });
    const file = { kind: "file", path: "/report.pdf" };
    return { ...h, fixture, threadId, frame, wake, file };
  }

  it("revokes a background publisher before a wake exists without claiming its native work stopped", async () => {
    const h = await bootArtifactOwner();
    const state = h.adapter as unknown as { isIdle(): boolean };
    try {
      expect(state.isIdle()).toBe(false);
      await expect(h.adapter.stopBackgroundWork("other-thread")).resolves.toEqual({ stopped: false });
      await expect(h.adapter.stopBackgroundWork(h.threadId, { scope: "swarm" })).resolves.toEqual({ stopped: false });
      expect(state.isIdle()).toBe(false);
      await expect(h.adapter.stopBackgroundWork(h.threadId, { scope: "conversation" })).resolves.toMatchObject({
        stopped: false, summary: expect.stringContaining("Cancelled further Codex background attachment delivery"),
      });
      expect(state.isIdle()).toBe(true);
      h.wake();
      h.request("rpc-stopped-wake", { turnId: "wake", arguments: h.file });
      h.request("rpc-stopped-root", { arguments: h.file });
      await waitFor(() => h.responses().length === 2);
      expect(h.responses().every(response => response.result.success === false)).toBe(true);
      expect(h.fixture.call).not.toHaveBeenCalled();
    } finally { await h.adapter.destroy(); }
  });

  it("holds the native worker for attributed child work, and releases it on the original child terminal", async () => {
    const h = await bootArtifactOwner();
    const state = h.adapter as unknown as { isIdle(): boolean };
    const finishChild = (turnId: string, agentThreadId: string) => h.frame("item/completed", {
      threadId: h.threadId, turnId,
      item: { type: "subAgentActivity", id: "terminated", kind: "completed", agentThreadId, agentPath: "/worker" },
    });
    try {
      expect(state.isIdle()).toBe(false);
      const started = { threadId: "worker", turn: { id: "worker-turn", rootTurnId: "app-turn" } };
      h.frame("turn/started", started);
      finishChild("other-root", "worker");
      finishChild("app-turn", "other-worker");
      expect(state.isIdle()).toBe(false);
      finishChild("app-turn", "worker");
      expect(state.isIdle()).toBe(true);
      h.frame("turn/started", started);
      expect(state.isIdle()).toBe(true);
      h.wake();
      h.request("rpc-on-original-wake", { turnId: "wake", arguments: h.file });
      await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result.success).toBe(true);
    } finally { await h.adapter.destroy(); }
  });

  it.each(["interrupted", "completed"])("reports only a confirmed interruption as stopped (native status %s)", async status => {
    const h = await bootArtifactOwner();
    try {
      h.wake();
      const stop = h.adapter.stopBackgroundWork(h.threadId, { scope: "conversation" });
      const interrupt = JSON.parse(h.child.stdin.lines.at(-1)!);
      expect(interrupt).toMatchObject({ method: "turn/interrupt", params: { threadId: h.threadId, turnId: "wake" } });
      const observed = vi.fn();
      void stop.then(observed);
      h.child.stdout.emitData(JSON.stringify({ id: interrupt.id, result: {} }) + "\n");
      await new Promise(resolve => setImmediate(resolve));
      expect(observed).not.toHaveBeenCalled();
      h.frame("turn/completed", { threadId: h.threadId, turn: { id: "wake", status } });
      await expect(stop).resolves.toMatchObject({ stopped: status === "interrupted" });
      h.request("rpc-after-stop", { arguments: h.file });
      await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result.success).toBe(false);
      expect(h.fixture.call).not.toHaveBeenCalled();
    } finally { await h.adapter.destroy(); }
  });

  it.each(["thread/closed", "thread/archived", "thread/deleted", "thread/reverted"])("revokes an in-flight publisher on %s and waits for its receipt to settle before declaring idle", async method => {
    const h = await bootArtifactOwner();
    let settleUpload!: (result: { text: string }) => void;
    const upload = new Promise<{ text: string }>(resolve => { settleUpload = resolve; });
    const state = h.adapter as unknown as { isIdle(): boolean; historyBlock(threadId: string): "busy" | "goal_active" | undefined };
    h.fixture.call.mockImplementationOnce(() => upload);
    try {
      h.frame("item/completed", { threadId: h.threadId, turnId: "app-turn", item: { type: "subAgentActivity", id: "completed",
        kind: "completed", agentThreadId: "worker", agentPath: "/worker" } });
      expect(state.isIdle()).toBe(true);
      h.wake();
      expect(state.isIdle()).toBe(false);
      expect(state.historyBlock(h.threadId)).toBe("busy");
      expect(state.historyBlock("another-thread")).toBeUndefined();
      h.request("rpc-uploading", { turnId: "wake", arguments: h.file });
      await waitFor(() => h.fixture.call.mock.calls.length === 1);
      const signal = h.fixture.call.mock.calls[0]![0].abortSignal;
      h.frame(method, { threadId: "another-thread" });
      expect(signal.aborted).toBe(false);
      h.frame(method, { threadId: h.threadId });
      expect(signal.aborted).toBe(true);
      await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result.success).toBe(false);
      expect(state.isIdle()).toBe(false);
      settleUpload({ text: "late receipt" });
      await waitFor(() => state.isIdle());
      h.request("rpc-after-revocation", { arguments: h.file });
      await waitFor(() => h.responses().length === 2);
      expect(h.responses()[1].result.success).toBe(false);
      expect(h.fixture.call).toHaveBeenCalledTimes(1);
    } finally {
      settleUpload({ text: "settled at test cleanup" });
      await h.adapter.destroy();
    }
  });

  it("publishes a late file and a delegated parent wake's ordered batch to the originating input", async () => {
    const fixture = artifactFixture();
    const h = await boot(false, false, undefined, false, fixture.configure);
    const frame = (method: string, params: object) => h.child.stdout.emitData(JSON.stringify({ method, params }) + "\n");
    const threadId = "app-thread";
    const file = { kind: "file", path: "/report.pdf" };
    const batch = { artifacts: [file, { kind: "image", path: "/chart.png", caption: "Chart" }] };
    try {
      expect(JSON.parse(h.child.stdin.lines[1]!).params.config["features.wake_on_agent_messages"]).toBe(true);
      frame("item/started", { threadId, turnId: "app-turn", item: { type: "subAgentActivity",
        id: "spawn", kind: "started", agentThreadId: "worker", agentPath: "/worker" } });
      h.finish(); await h.turn;
      h.request("rpc-file", { arguments: file });
      await waitFor(() => h.responses().length === 1);
      expect(h.responses()[0].result).toMatchObject({ success: true, contentItems: [{ text: "original message receipt" }] });

      frame("turn/started", { threadId, turn: { id: "wake", rootTurnId: "app-turn" } });
      const request = { tool: "app_send_batch", turnId: "wake", callId: "batch", arguments: batch };
      h.request("rpc-batch", request); h.request("rpc-replay", request);
      await waitFor(() => h.responses().length === 3);
      expect(h.responses().every(r => r.result.success)).toBe(true);
      expect(fixture.call).toHaveBeenCalledTimes(2);
      expect(fixture.call).toHaveBeenLastCalledWith(expect.objectContaining({ name: "app_send_batch",
        arguments: batch, sessionId: threadId }));
      expect(h.tools.call).not.toHaveBeenCalled();

      h.request("rpc-collision", { ...request, arguments: { artifacts: [file] } });
      frame("turn/completed", { threadId, turn: { id: "wake", status: "completed" } });
      h.request("rpc-old-wake", { ...request, callId: "late" });
      fixture.stop.abort();
      h.request("rpc-stopped", { arguments: file, callId: "late-file" });
      await waitFor(() => h.responses().length === 6);
      expect(h.responses().slice(3).every(r => !r.result.success)).toBe(true);
      expect(fixture.call).toHaveBeenCalledTimes(2);
    } finally { h.adapter.destroy(); }
  });

  it("rejects foreign, unrelated and unregistered background tool calls and recipient overrides", async () => {
    const fixture = artifactFixture();
    const h = await boot(true, true, undefined, false, fixture.configure);
    const start = (threadId: string, id: string, rootTurnId: string) => h.child.stdout.emitData(JSON.stringify({
      method: "turn/started", params: { threadId, turn: { id, rootTurnId } },
    }) + "\n");
    try {
      expect(JSON.parse(h.child.stdin.lines[1]!).params.config["features.wake_on_agent_messages"]).toBe(true);
      h.finish(); await h.turn;
      start("worker", "child", "app-turn");
      start("app-thread", "unrelated", "other-root");
      start("app-thread", "no-delegation", "app-turn");
      const args = { kind: "file", path: "/report.pdf" };
      for (const [i, overrides] of [
        { threadId: "worker", turnId: "child" }, { threadId: "other", turnId: "app-turn" },
        { turnId: "unrelated" }, { turnId: "no-delegation" }, { tool: "app_workbench" },
        { arguments: { ...args, conversationId: "other" } }, { namespace: "foreign" },
      ].entries()) h.request("rpc-denied-" + i, { arguments: args, ...overrides });
      await waitFor(() => h.responses().length === 7);
      expect(h.responses().every(r => !r.result.success)).toBe(true);
      expect(fixture.call).not.toHaveBeenCalled();
    } finally { h.adapter.destroy(); }
  });
  it.each([
    ["completed", "The worker found 42.", { text: "The worker found 42.", status: "completed" }],
    ["completed", " ", undefined],
    ["failed", "Half a sentence", { text: "", status: "failed", reason: "no_result", note: "review_failed" }],
    ["interrupted", "Half a sentence", undefined],
  ])("hands the words of a parent woken by a late subagent to the original request (%s, %j)", async (status, text, delivered) => {
    const h = await bootArtifactOwner();
    try {
      h.wake();
      h.frame("item/agentMessage/delta", { threadId: h.threadId, turnId: "wake", itemId: "answer", delta: text });
      h.frame("turn/completed", { threadId: h.threadId, turn: { id: "wake", status, items: [{ type: "agentMessage", text }] } });
      const notices = () => h.onEngineEvent.mock.calls.map(([event]) => event).filter(event => event.type === "task_notification");
      expect(notices()).toEqual(delivered ? [{ type: "task_notification", sessionId: h.threadId, origin: "bound", ...delivered }] : []);
      // A stopped request gets no follow-up any more.
      h.fixture.stop.abort();
      h.frame("turn/started", { threadId: h.threadId, turn: { id: "wake-2", rootTurnId: "app-turn" } });
      h.frame("turn/completed", { threadId: h.threadId, turn: { id: "wake-2", status: "completed", items: [{ type: "agentMessage", text: "Late" }] } });
      expect(notices()).toHaveLength(delivered ? 1 : 0);
    } finally { await h.adapter.destroy(); }
  });

  it("shows a late subagent's own words where Codex does not wake the parent", async () => {
    const h = await boot();
    const threadId = "app-thread", frame = (method: string, params: object) => h.child.stdout.emitData(JSON.stringify({ method, params }) + "\n");
    const activity = (kind: string, agentThreadId: string) => frame("item/completed", { threadId, turnId: "app-turn", item: { type: "subAgentActivity", id: `${kind}-${agentThreadId}`, kind, agentThreadId, agentPath: "/worker" } });
    const ends = (child: string, text: string, status = "completed") => frame("turn/completed", { threadId: child, turn: { id: `${child}-turn`, rootTurnId: "app-turn", status, items: [{ type: "agentMessage", text }] } });
    try {
      expect(JSON.parse(h.child.stdin.lines[1]!).params.config?.["features.wake_on_agent_messages"]).toBeUndefined();
      for (const child of ["early", "late", "broken"]) activity("started", child);
      activity("completed", "early"); ends("early", "The parent has read this.");
      h.finish(); await h.turn;
      const notices = () => h.onEngineEvent.mock.calls.map(([event]) => event).filter(event => event.type === "task_notification");
      expect(notices()).toEqual([]);
      activity("completed", "late"); ends("late", "Found 42."); ends("late", "Another task."); ends("broken", "", "failed"); ends("grandchild", "Not for the person.");
      expect(notices()).toEqual([
        { type: "task_notification", sessionId: threadId, origin: "bound", text: "Found 42.", status: "completed" },
        { type: "task_notification", sessionId: threadId, origin: "bound", text: "", status: "failed", reason: "no_result" },
      ]);
    } finally { await h.adapter.destroy(); }
  });

  it("waits for a known artifact wake before starting another user turn on the same thread", async () => {
    const h = await bootArtifactOwner();
    try {
      h.wake();
      const turn = h.adapter.sendUserMessage(h.threadId, { text: "Second user input", files: [], appPlatformTools: h.tools });
      const starts = () => h.child.stdin.lines.map(line => JSON.parse(line)).filter(r => r.method === "turn/start");
      await new Promise(resolve => setImmediate(resolve));
      expect(starts()).toHaveLength(1);
      h.frame("turn/completed", { threadId: h.threadId, turn: { id: "wake", status: "completed" } });
      await waitFor(() => starts().length === 2);
      h.child.stdout.emitData(JSON.stringify({ id: starts()[1].id, result: { turn: { id: "second" } } }) + "\n");
      h.wake(); // a replayed start of the completed review must not re-open it
      h.request("rpc-replay-wake", { turnId: "wake", arguments: h.file });
      h.frame("turn/completed", { threadId: h.threadId, turn: { id: "second", status: "completed",
        items: [{ type: "agentMessage", text: "Second answer" }] } });
      await expect(turn).resolves.toMatchObject({ text: "Second answer" });
      expect(h.responses()[0].result.success).toBe(false);
      expect(h.fixture.call).not.toHaveBeenCalled();
    } finally { h.adapter.destroy(); }
  });

  it("settles a new input if the native server steered it into a racing wake, without granting ambiguous tools", async () => {
    const h = await bootArtifactOwner();
    try {
      const next = h.adapter.sendUserMessage(h.threadId, { text: "Second user input", files: [], appPlatformTools: h.tools });
      await waitFor(() => h.child.stdin.lines.filter(line => JSON.parse(line).method === "turn/start").length === 2);
      const start = JSON.parse(h.child.stdin.lines.at(-1)!);
      h.wake();
      h.request("rpc-mixed", { turnId: "wake", arguments: h.file });
      h.child.stdout.emitData(JSON.stringify({ id: start.id, result: { turn: { id: "wake", rootTurnId: "app-turn" } } }) + "\n");
      h.frame("turn/completed", { threadId: h.threadId, turn: { id: "wake", status: "completed",
        items: [{ type: "agentMessage", text: "Input accepted" }] } });
      await expect(next).resolves.toMatchObject({ text: "Input accepted" });
      expect(h.responses()[0].result).toMatchObject({ success: false, contentItems: [{ text: expect.stringContaining("joined a background review") }] });
      expect(h.fixture.call).not.toHaveBeenCalled();
      expect(h.tools.call).not.toHaveBeenCalled();
    } finally { h.adapter.destroy(); }
  });

  it("rejects changed arguments under a repeated call ID", async () => {
    const h = await boot();
    try {
      h.request(); await waitFor(() => h.responses().length === 1);
      h.request("rpc-2", { arguments: { path: "/other" } }); await waitFor(() => h.responses().length === 2);
      expect(h.responses()[1].result.success).toBe(false); expect(h.tools.call).toHaveBeenCalledTimes(1);
      h.finish(); await h.turn;
    } finally { h.adapter.destroy(); }
  });
  it("cancels a pending native call when stopped and ignores its late completion", async () => {
    let finishCall!: (value: { text: string }) => void;
    let signal: AbortSignal | undefined;
    const h = await boot(false, false, async (input) => { signal = input.abortSignal; return new Promise((resolve) => { finishCall = resolve; }); });
    try {
      h.request(); await waitFor(() => !!signal); h.controller.abort();
      await waitFor(() => h.responses().length === 1); expect(signal!.aborted).toBe(true);
      expect(h.responses()[0].result.success).toBe(false);
      finishCall({ text: "late" }); await new Promise((resolve) => setImmediate(resolve));
      expect(h.responses()).toHaveLength(1);
      await expect(h.turn).rejects.toThrow("aborted");
    } finally { h.adapter.destroy(); }
  });
});


describe("Codex native web citation delivery", () => {
  const marker = "citeturn2search5";
  const search = { type: "webSearch", id: "search", query: "example", results: [
    { type: "text_result", ref_id: "turn2search5", url: "https://example.com/source", title: "Example" },
  ] };
  const message = { type: "agentMessage", text: `Evidence ${marker}` };
  const expected = "Evidence [example.com](<https://example.com/source>)";

  it("maps completed search items into final replies while preserving delta events", async () => {
    const f = await foregroundFixture();
    try {
      f.emit("item/completed", { turnId: f.turnId, item: search });
      for (const delta of ["Evidence ", "ci", "teturn2search5"]) f.emit("item/agentMessage/delta", { turnId: f.turnId, delta });
      f.emit("turn/completed", { turn: { id: f.turnId, status: "completed", items: [] } });
      expect((await f.turn).text).toBe(expected);
      expect(f.events.filter(event => event.type === "assistant_text").map(event => event.text).join("")).toBe(message.text);
      expect(f.events.find(event => event.type === "tool_result" && event.toolName === "WebSearch"))
        .toMatchObject({ sources: [{ refId: "turn2search5", url: "https://example.com/source", title: "Example" }] });
    } finally { f.adapter.destroy(); }
  });

  it("recovers source metadata from the final item summary without extra RPCs", async () => {
    const f = await foregroundFixture();
    try {
      f.emit("turn/completed", { turn: { id: f.turnId, status: "completed", items: [search, message] } });
      expect((await f.turn).text).toBe(expected);
      expect(f.frames().some(frame => frame.method === "thread/read")).toBe(false);
    } finally { f.adapter.destroy(); }
  });

  it("uses only the requested turn's sources during thread/read recovery", async () => {
    const f = await foregroundFixture();
    try {
      f.emit("turn/completed", { turn: { id: f.turnId, status: "completed", items: [] } });
      await waitFor(() => f.frames().some(frame => frame.method === "thread/read"));
      const read = f.frames().find(frame => frame.method === "thread/read")!;
      f.child.stdout.emitData(JSON.stringify({ id: read.id, result: { thread: { turns: [
        { id: "previous", items: [{ ...search, results: [{ ...search.results[0], url: "https://wrong.example/" }] }, message] },
        { id: f.turnId, status: "completed", items: [search, message] },
      ] } } }) + "\n");
      expect((await f.turn).text).toBe(expected);
    } finally { f.adapter.destroy(); }
  });

  it("does not attach another turn's search source to this reply", async () => {
    const f = await foregroundFixture();
    try {
      f.emit("item/completed", { turnId: "unrelated-turn", item: search });
      f.emit("turn/completed", { turn: { id: f.turnId, status: "completed", items: [message] } });
      expect((await f.turn).text).toBe(message.text);
    } finally { f.adapter.destroy(); }
  });

  it("keeps recovered final source links consistent with the streamed answer", async () => {
    const f = await foregroundFixture();
    const body = "A sufficiently detailed answer that should appear exactly once in the reply. ";
    try {
      f.emit("item/agentMessage/delta", { turnId: f.turnId, delta: `${body}${marker}\n\nFinal paragraph.` });
      f.emit("turn/completed", { turn: { id: f.turnId, status: "completed", items: [search, { ...message, text: `${body}${marker}\n\nFinal paragraph.` }] } });
      const result = await f.turn;
      let state = initialCoreRunState("citation-recovery");
      for (const event of f.events) state = applyCoreEngineEvent(state, event);
      state = applyCoreEngineEvent(state, { type: "result", text: result.text });
      const card = withChannelProfile("gateway", () => renderCoreRunCard(state, "en")) as any;
      const answerText = JSON.stringify(card.body);
      expect(answerText.split(body)).toHaveLength(2);
      expect(answerText).not.toContain("Source link unavailable");
      expect(answerText).toContain("https://example.com/source");
    } finally { f.adapter.destroy(); }
  });

  it("does not choose between conflicting streamed and recovered source IDs", async () => {
    const f = await foregroundFixture();
    try {
      f.emit("item/completed", { turnId: f.turnId, item: search });
      f.emit("turn/completed", { turn: { id: f.turnId, status: "completed", items: [
        { ...search, results: [{ ...search.results[0], url: "https://conflicting.example/" }] }, message,
      ] } });
      const result = await f.turn;
      expect(result.text).toBe(message.text);
      let state = initialCoreRunState("citation-conflict");
      for (const event of f.events) state = applyCoreEngineEvent(state, event);
      state = applyCoreEngineEvent(state, { type: "result", text: result.text });
      const card = JSON.stringify(renderCoreRunCard(state, "en"));
      expect(card).toContain("Source link unavailable");
      expect(card).not.toContain("https://conflicting.example/");
    } finally { f.adapter.destroy(); }
  });


  it("resolves a goal watcher's sources when its final summary contains only the answer", async () => {
    const f = await goalFixture();
    try {
      f.emit("turn/started", { turn: { id: "search-goal" } });
      f.emit("item/completed", { turnId: "search-goal", item: search });
      f.emit("turn/completed", { turn: { id: "search-goal", status: "completed", items: [message] } });
      f.emit("thread/goal/updated", { goal: { ...f.goal, status: "complete" } });
      await f.respond("thread/goal/get", { goal: { ...f.goal, status: "complete" } });
      await f.watch;
      expect(f.events).toContainEqual({ type: "result", text: expected, sessionId: f.goal.threadId });
    } finally { f.abort.abort(); f.adapter.destroy(); }
  });

});
