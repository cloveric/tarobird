import { answerFakeCodexModelList } from "./helpers/codex-fake-catalog.js";
import { EventEmitter } from "node:events";
import { describe, expect, it, vi } from "vitest";
import type { EngineSideSession } from "../src/codex/adapter.js";
import { CodexAppServerAdapter } from "../src/codex/app-server-adapter.js";

/**
 * A Codex conversation title: one question on a thread that the app-server
 * started with no tools at all, and said so. A server that does not confirm
 * is refused before anything is written to the thread.
 */

class FakeStream extends EventEmitter {
  emitData(chunk: string) { this.emit("data", chunk); }
}
class FakeWritable {
  lines: string[] = [];
  constructor(private readonly emit: (chunk: string) => void) {}
  write(chunk: string, callback?: (error?: Error | null) => void): boolean {
    const text = chunk.toString().trim();
    if (text && !answerFakeCodexModelList(text, this.emit)) this.lines.push(text);
    callback?.(null);
    return true;
  }
}
class FakeChild extends EventEmitter {
  stdout = new FakeStream();
  stdin = new FakeWritable(data => this.stdout.emitData(data)); stderr = new FakeStream();
  kill() { return true; }
  close(code: number | null) { this.emit("close", code); }
}

async function waitFor(condition: () => boolean): Promise<void> {
  for (let attempt = 0; attempt < 100; attempt++) {
    if (condition()) return;
    await new Promise(resolve => setTimeout(resolve, 0));
  }
  throw new Error("Condition was not met in time");
}

function harness() {
  const children: FakeChild[] = [];
  const spawnFn = () => { const child = new FakeChild(); children.push(child); return child; };
  const adapter = new CodexAppServerAdapter("codex", "/tmp/title-fixture", spawnFn as never);
  const child = () => children.at(-1)!;
  const frames = () => (children.at(-1)?.stdin.lines ?? []).map(line => JSON.parse(line) as { id?: number | string; method?: string; params?: Record<string, unknown>; result?: unknown });
  const requests = (method: string) => frames().filter(frame => frame.method === method);
  const respond = async (method: string, result: unknown, nth = 1) => {
    await waitFor(() => requests(method).length >= nth);
    child().stdout.emitData(JSON.stringify({ id: requests(method)[nth - 1]!.id, result }) + "\n");
  };
  const emit = (method: string, params: Record<string, unknown>) => child().stdout.emitData(JSON.stringify({ method, params }) + "\n");
  const serverRequest = (id: string, method: string, params: Record<string, unknown>) => child().stdout.emitData(JSON.stringify({ id, method, params }) + "\n");
  const responsesTo = (id: string) => frames().filter(frame => frame.id === id && frame.method === undefined);
  /** The app-server as a conversation leaves it: running and initialized. */
  const boot = async () => {
    const internals = adapter as unknown as { loadRuntimeOptions(): Promise<unknown>; ensureInitialized(options: unknown): Promise<void> };
    const ready = internals.ensureInitialized(await internals.loadRuntimeOptions());
    await respond("initialize", {});
    await ready;
  };
  return { adapter, children, child, frames, requests, respond, emit, serverRequest, responsesTo, boot };
}

const CONFIG = { config: { mcp_servers: { fs_tools: { command: "fs-mcp" } } } };
const ISOLATED = { model: "gpt-6.2-sol", modelProvider: "openai", serviceTier: null, isolatedDynamicTools: true, thread: { id: "title-thread", ephemeral: true } };
const never = () => new AbortController().signal;

/** Opens a title thread on a booted server; `started` is the server's reply to thread/start. */
async function openTitle(h: ReturnType<typeof harness>, started: Record<string, unknown> = ISOLATED, nth = 1): Promise<EngineSideSession> {
  const opened = h.adapter.openTitleSession({ sourceSessionId: "parent-thread", workspaceOverride: "/tmp/title-fixture/project" });
  opened.catch(() => {});
  await h.respond("config/read", CONFIG, nth);
  await h.respond("thread/start", started, nth);
  return opened;
}

describe("Codex conversation titles", () => {
  it("asks one question on a thread the server confirmed has no tools, and drops the thread", async () => {
    const h = harness();
    try {
      expect(h.adapter.titleCapability()).toBe(true);
      await h.boot();
      const title = await openTitle(h);
      expect(title.nativeId).toBe("title-thread");
      const start = h.requests("thread/start")[0]!.params!;
      expect(start).toEqual({
        cwd: "/tmp/title-fixture/project", ephemeral: true, isolatedDynamicTools: true, dynamicTools: [], environments: [],
        baseInstructions: expect.stringContaining("title"), developerInstructions: expect.stringContaining("You have no tools"),
        sandbox: "read-only", approvalPolicy: "never",
        // Only matters to a server that ignores the request: nothing of the owner's starts before the thread is dropped.
        config: {
          "mcp_servers.fs_tools.enabled": false,
          features: { apps: false, plugins: false, computer_use: false, browser_use: false, browser_use_external: false, multi_agent: false, multi_agent_v2: false, code_mode_host: false, skill_mcp_dependency_install: false },
          web_search: "disabled",
        },
      });
      // The conversation's own thread is not forked, resumed, read or written.
      for (const method of ["thread/fork", "thread/resume", "thread/read", "thread/inject_items", "turn/start"]) expect(h.requests(method)).toEqual([]);

      const prompt = 'Write a title.\n{"userRequest":"a","botReply":"b"}';
      const answer = title.send({ text: prompt, onEngineEvent: () => {}, abortSignal: never() });
      await h.respond("turn/start", { turn: { id: "title-turn" } });
      // Only the text: no Bot instructions, App context, model or effort override, and a read-only policy with no approvals.
      expect(h.requests("turn/start")[0]!.params).toEqual({
        threadId: "title-thread", approvalPolicy: "never", sandboxPolicy: { type: "readOnly", networkAccess: false },
        input: [{ type: "text", text: prompt, text_elements: [] }],
      });
      h.emit("thread/tokenUsage/updated", { threadId: "title-thread", turnId: "title-turn", tokenUsage: { last: { inputTokens: 120, cachedInputTokens: 0, outputTokens: 9, reasoningOutputTokens: 0, totalTokens: 129 }, total: { inputTokens: 120, cachedInputTokens: 0, outputTokens: 9, reasoningOutputTokens: 0, totalTokens: 129 } } });
      h.emit("turn/completed", { threadId: "title-thread", turn: { id: "title-turn", status: "completed", items: [{ type: "agentMessage", text: '{"title":"Backup volume offline"}' }] } });
      await expect(answer).resolves.toMatchObject({ text: '{"title":"Backup volume offline"}', usage: { inputTokens: 120, outputTokens: 9, estimatedCostUsd: 0.00033 } });

      // One question only.
      await expect(title.send({ text: "again", onEngineEvent: () => {}, abortSignal: never() })).rejects.toThrow("expired");
      expect(h.requests("turn/start")).toHaveLength(1);
      await title.dispose(); await title.dispose();
      expect(h.requests("thread/unsubscribe").map(frame => frame.params)).toEqual([{ threadId: "title-thread" }]);
      expect(h.requests("thread/delete")).toEqual([]);
      expect(h.children).toHaveLength(1);
    } finally { h.adapter.destroy(); }
  });

  it("never starts the shared app-server for a title", async () => {
    const h = harness();
    try {
      await expect(h.adapter.openTitleSession({ sourceSessionId: "parent-thread" })).rejects.toThrow("Codex app-server is not running");
      expect(h.children).toEqual([]);
      // Not the engine's limit: a Bot that has not run a turn yet can write titles once it has.
      expect(h.adapter.titleCapability()).toBe(true);
    } finally { h.adapter.destroy(); }
  });

  it("refuses a server that started an ordinary thread, before anything is written to it, and does not ask that server again", async () => {
    const h = harness();
    try {
      await h.boot();
      // Codex before 0.179.0 ignores the request: the reply has no confirmation and the thread has tools.
      await expect(openTitle(h, { thread: { id: "plain-thread", ephemeral: true } })).rejects.toThrow("unsupported");
      expect(h.requests("turn/start")).toEqual([]);
      expect(h.requests("thread/inject_items")).toEqual([]);
      await waitFor(() => h.requests("thread/unsubscribe").length === 1);
      expect(h.requests("thread/unsubscribe")[0]!.params).toEqual({ threadId: "plain-thread" });
      expect(h.adapter.titleCapability()).toBe(false);

      await expect(h.adapter.openTitleSession({ sourceSessionId: "parent-thread" })).rejects.toThrow("unsupported");
      expect(h.requests("thread/start")).toHaveLength(1);
      expect(h.requests("config/read")).toHaveLength(1);

      // A replaced server, for example after a CLI update, is asked afresh.
      h.child().close(1);
      expect(h.adapter.titleCapability()).toBe(true);
      await h.boot();
      const title = await openTitle(h);
      expect(title.nativeId).toBe("title-thread");
      await title.dispose();
    } finally { h.adapter.destroy(); }
  });

  it.each([
    ["confirms the isolation but stored the thread", { isolatedDynamicTools: true, thread: { id: "stored-thread", ephemeral: false } }],
    ["ignored both the isolation and the temporary thread", { thread: { id: "stored-thread" } }],
  ])("deletes exactly the generated thread when the server %s", async (_name, started) => {
    const h = harness();
    try {
      await h.boot();
      await expect(openTitle(h, started)).rejects.toThrow("unsupported");
      await waitFor(() => h.requests("thread/delete").length === 1);
      expect(h.requests("thread/delete")[0]!.params).toEqual({ threadId: "stored-thread" });
      expect(h.requests("thread/unsubscribe")).toEqual([]);
      expect(h.requests("turn/start")).toEqual([]);
    } finally { h.adapter.destroy(); }
  });

  it.each([
    ["returns the conversation's own thread", { isolatedDynamicTools: true, thread: { id: "parent-thread", ephemeral: true } }],
    ["returns no thread", { isolatedDynamicTools: true }],
  ])("touches no thread when the server %s", async (_name, started) => {
    const h = harness();
    try {
      await h.boot();
      await expect(openTitle(h, started)).rejects.toThrow("distinct title thread id");
      await new Promise(resolve => setTimeout(resolve, 5));
      for (const method of ["thread/delete", "thread/unsubscribe", "turn/start", "turn/interrupt"]) expect(h.requests(method)).toEqual([]);
    } finally { h.adapter.destroy(); }
  });

  it("fails closed before starting a thread when the owner's MCP servers cannot be switched off by name", async () => {
    const h = harness();
    try {
      await h.boot();
      const opened = h.adapter.openTitleSession({ sourceSessionId: "parent-thread" });
      opened.catch(() => {});
      await h.respond("config/read", { config: { mcp_servers: { "bad name": { command: "x" } } } });
      await expect(opened).rejects.toThrow("unsupported");
      expect(h.requests("thread/start")).toEqual([]);
    } finally { h.adapter.destroy(); }
  });

  it("declines every approval, question and tool call on a title thread and reports a tool to the caller", async () => {
    const h = harness();
    try {
      await h.boot();
      const title = await openTitle(h);
      const onEngineEvent = vi.fn();
      const answer = title.send({ text: "Write a title.", onEngineEvent, abortSignal: never() });
      await h.respond("turn/start", { turn: { id: "title-turn" } });
      const scope = { threadId: "title-thread", turnId: "title-turn" };
      h.serverRequest("approval", "item/commandExecution/requestApproval", { ...scope, itemId: "cmd", command: "id" });
      h.serverRequest("question", "item/tool/requestUserInput", { ...scope, itemId: "q", isBlocking: true, questions: [{ id: "a", header: "A", question: "Pick", options: [{ label: "x", description: "x" }] }] });
      h.serverRequest("tool", "item/tool/call", { ...scope, callId: "call", tool: "app_send_file", arguments: { path: "/tmp/x" } });
      await waitFor(() => ["approval", "question", "tool"].every(id => h.responsesTo(id).length === 1));
      expect(h.responsesTo("approval")[0]!.result).toEqual({ decision: "decline" });
      expect(h.responsesTo("question")[0]!.result).toEqual({ answers: {} });
      expect(h.responsesTo("tool")[0]!.result).toMatchObject({ success: false });
      // The Gateway ends a title at the first tool event; the adapter has to pass it on.
      h.emit("item/started", { ...scope, item: { type: "commandExecution", id: "cmd", command: "id", cwd: "/tmp", status: "inProgress", commandActions: [] } });
      await waitFor(() => onEngineEvent.mock.calls.some(([event]) => event.type === "tool_use"));
      h.emit("turn/completed", { threadId: "title-thread", turn: { id: "title-turn", status: "completed", items: [{ type: "agentMessage", text: "x" }] } });
      await answer;
      await title.dispose();
    } finally { h.adapter.destroy(); }
  });

  it("interrupts only the title turn when the request is withdrawn, and on dispose", async () => {
    const h = harness();
    try {
      await h.boot();
      const title = await openTitle(h);
      const controller = new AbortController();
      const answer = title.send({ text: "Write a title.", onEngineEvent: () => {}, abortSignal: controller.signal });
      await h.respond("turn/start", { turn: { id: "title-turn" } });
      controller.abort();
      await expect(answer).rejects.toThrow(/aborted/);
      expect(h.requests("turn/interrupt").map(frame => frame.params)).toEqual([{ threadId: "title-thread", turnId: "title-turn" }]);
      await title.dispose();
      expect(h.requests("thread/unsubscribe").map(frame => frame.params)).toEqual([{ threadId: "title-thread" }]);

      const second = await openTitle(h, { isolatedDynamicTools: true, thread: { id: "title-thread-2", ephemeral: true } }, 2);
      const running = second.send({ text: "Write a title.", onEngineEvent: () => {}, abortSignal: never() });
      running.catch(() => {});
      await h.respond("turn/start", { turn: { id: "title-turn-2" } }, 2);
      await second.dispose();
      await expect(running).rejects.toThrow();
      expect(h.requests("turn/interrupt").map(frame => frame.params).at(-1)).toEqual({ threadId: "title-thread-2", turnId: "title-turn-2" });
    } finally { h.adapter.destroy(); }
  });

  it("expires with the app-server it was opened on", async () => {
    const h = harness();
    try {
      await h.boot();
      const title = await openTitle(h);
      h.child().close(1);
      await expect(title.send({ text: "Write a title.", onEngineEvent: () => {}, abortSignal: never() })).rejects.toThrow("expired");
      await title.dispose();
      expect(h.requests("thread/unsubscribe")).toHaveLength(0);
      // The replacement is not started for a title either.
      await expect(h.adapter.openTitleSession({ sourceSessionId: "parent-thread" })).rejects.toThrow("Codex app-server is not running");
      expect(h.children).toHaveLength(1);
    } finally { h.adapter.destroy(); }
  });

  it("leaves the side conversation's report as it was: read-only tools, so no title through it", () => {
    const { adapter } = harness();
    expect(adapter.sideCapability()).toMatchObject({ readOnly: "enforced", residue: "none" });
    adapter.destroy();
  });
});
