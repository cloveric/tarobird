/**
 * Conversations with a made-up Codex whose messages have all kinds of shapes,
 * for what the original tests do not cover. Seeded, synthetic data only.
 */
import { EventEmitter } from "node:events";
import { describe, it } from "vitest";
import { CodexAppServerAdapter } from "./app-server-adapter.js";
import { ProcessCodexAdapter } from "./process-adapter.js";

/** `TB_SEEDS=5000` looks further than what is kept. */
const seeds = process.env.TB_SEEDS ? Number(process.env.TB_SEEDS) : undefined;

class Stream extends EventEmitter { setEncoding(): void {} emitData(text: string | Buffer): void { this.emit("data", text); } }
class Child extends EventEmitter {
  readonly stdout = new Stream();
  readonly stderr = new Stream();
  readonly lines: string[] = [];
  onLine: (line: string) => void = () => {};
  input = "";
  readonly stdin = Object.assign(new EventEmitter(), {
    write: (text: string) => { this.lines.push(text); this.onLine(text); return true; },
    end: (text?: string) => { this.input = text ?? ""; },
  });
  kill(): boolean { return true; }
}

class Random {
  constructor(private state: number) {}
  next(): number { this.state = (this.state * 1103515245 + 12345) & 0x7fffffff; return this.state / 0x80000000; }
  pick<T>(from: readonly T[]): T { return from[Math.floor(this.next() * from.length)]!; }
  chance(share: number): boolean { return this.next() < share; }
  count(most: number): number { return Math.floor(this.next() * (most + 1)); }
  /** Each field is there with a chance of `share`. */
  some(fields: Record<string, readonly unknown[]>, share = 0.6): Record<string, unknown> {
    return Object.fromEntries(Object.entries(fields).filter(() => this.chance(share)).map(([key, values]) => [key, this.pick(values)]));
  }
}
/** Files that the adapter reads are read before anything else happens. */
async function turnOfLoop(): Promise<void> {
  do await new Promise<void>(resolve => setImmediate(resolve)); while (process.getActiveResourcesInfo().some(name => name.startsWith("FSReq")));
}

const texts = ["Done.", "", "  ", "Line one\nLine two\n", "文字 🌱", "See [[1]] and 【turn0search1】", "cite \ue200cite\ue202turn0search0\ue201 end", "[send-file:/tmp/a.txt]", 5, null];
const errors = ["badRequest", "serverOverloaded", "rateLimitExceeded", "internalServerError", "usageLimitExceeded", "contextWindowExceeded", "unauthorized", "modelNotFound", "other", " spaced ", null, 7, [], ["x"], {},
  { httpConnectionFailed: { httpStatusCode: null } }, { httpConnectionFailed: {} }, { responseStreamDisconnected: { httpStatusCode: 429 } }, { responseStreamConnectionFailed: { httpStatusCode: 529 } }, { responseTooManyFailedAttempts: { httpStatusCode: 503 } }, { responseTooManyFailedAttempts: { httpStatusCode: 404 } }, { responseStreamDisconnected: { httpStatusCode: "500" } }, { responseStreamDisconnected: null }, { httpConnectionFailed: { httpStatusCode: 500 }, second: {} }, { activeTurnNotSteerable: { turnKind: "review" } }];
const failures = ["stream disconnected", "", "  ", "unexpected status 401 Unauthorized", "The model `x` does not exist", "You've hit your usage limit.", "Selected model is at capacity. Please try a different model.", "HTTP 500 from provider", undefined, 5];

const patches = [{ path: "/w/a.txt", kind: { type: "add" }, diff: "one\ntwo\n" }, { path: "/w/b.txt", kind: { type: "add" }, diff: "no newline" }, { path: "/w/c.txt", kind: "add", diff: "" }, { path: "/w/d.txt", kind: { type: "delete" }, diff: "gone\n" }, { path: "/w/e.txt", kind: { type: "delete" }, diff: "" },
  { path: "/w/f.txt", kind: { type: "update", move_path: null }, diff: "@@ -1 +1 @@\n-a\n+b\n" }, { path: "/w/g.txt" }, { diff: "x" }, null, "x", { path: "", kind: "add", diff: "\n\n" }, { path: "/w/中 文.txt", kind: "add", diff: "行\r\n二" }, { path: "/w/h.txt", kind: null, diff: "plain" }];
const sources = [{ url: "https://example.org/a", title: "A", ref_id: "turn0search0" }, { url: "https://example.org/b" }, { url: "ftp://x", title: 5 }, { title: "none" }, null, { type: "text_result", url: "https://example.org/c", title: "C", ref_id: "turn0search1" }, { type: "image_result", url: "https://example.org/d" }];
const list = (random: Random, from: readonly unknown[], most = 4) => Array.from({ length: random.count(most) }, () => random.pick(from));

function toolItem(random: Random, id: string): Record<string, unknown> {
  const common = { ...random.some({ status: ["inProgress", "completed", "failed", "declined", "cancelled", "error", " ", 3] }, 0.7), ...random.some({ isError: [true, false], error: [null, { message: "broken" }, "text error", ""] }, 0.15) };
  const type = random.pick(["commandExecution", "commandExecution", "command_execution", "fileChange", "file_change", "mcpToolCall", "mcp_tool_call", "webSearch", "web_search", "plan", "update_plan", "collabAgentToolCall", "reasoning", "imageGeneration", "dynamicToolCall", "contextCompaction", "subAgentActivity", "userMessage", "somethingNew"]);
  const more = ({
    commandExecution: () => random.some({ command: ["ls -la", "", "  ", ["ls"], "echo '🌱'"], cwd: ["/w"], commandActions: [[{ type: "read", path: "/w/a" }], [], null], aggregatedOutput: ["out\n", "", null, "x".repeat(300)], exitCode: [0, 1, null, 127, "1"], durationMs: [12, 1.5, null], stdout: ["std"] }),
    command_execution: () => random.some({ command: ["pwd"], cmd: ["cmd only"], aggregated_output: ["agg"], output: ["plain"], exit_code: [0, 2], duration_ms: [7] }),
    fileChange: () => ({ changes: list(random, patches), ...random.some({ summary: ["sum"], output: ["out"], path: ["/w/own.txt", ""] }, 0.3) }),
    file_change: () => random.some({ file_path: ["/w/fp.txt"], changes: [list(random, patches), {}, null], summary: ["s", 1] }),
    mcpToolCall: () => random.some({ server: ["docs", "", 5], tool: ["search", " "], name: ["named"], arguments: [{ q: "x", n: 1.5 }, null, "raw"], input: [{ a: 1 }], result: [{ content: [{ type: "text", text: "hit" }], isError: false }, { isError: true }, "text", "", null], output: ["o", " "] }),
    mcp_tool_call: () => random.some({ server: ["s"], tool: ["t"], result: [{ content: [] }, 12, true] }),
    webSearch: () => ({ ...random.some({ query: ["weather", ""], action: [{ type: "search", queries: ["a"] }, null, "", 0], result: ["r"] }), ...(random.chance(0.6) ? { sources: list(random, sources) } : {}), ...(random.chance(0.5) ? { results: list(random, sources) } : {}) }),
    web_search: () => random.some({ query: ["q2"], sources: [list(random, sources), "x"], results: [list(random, sources), null] }),
    plan: () => random.some({ plan: [null, [{ step: "One", status: "completed" }, { step: " Two " }, { text: "" }, null], { steps: [{ content: "Nested", status: "in_progress" }] }], steps: [[{ text: "T" }], []], items: [[{ step: "I", status: 5 }]] }),
    update_plan: () => random.some({ plan: [[{ step: "Only", status: "inProgress" }], "x"] }),
    collabAgentToolCall: () => random.some({ tool: ["spawnAgent", "sendInput", "wait", "closeAgent", "", "future"], receiverThreadIds: [[], ["child-1"], ["child-1", "child-2", 5], null], prompt: ["Do it", ""], model: ["m"], reasoningEffort: ["high", " "], agentsStates: [null, {}, { "child-1": { status: "completed", message: "ok" } }, { "child-1": { status: "running", message: null } }, { "child-1": { status: "errored" } }, []], senderThreadId: ["thread-1"] }),
    imageGeneration: () => random.some({ savedPath: ["/tmp/gen.png", "relative.png", null], result: ["/tmp/other.webp", "base64"], path: ["/tmp/p.png"] }),
    dynamicToolCall: () => random.some({ tool: ["app_send_file", "other"], arguments: [{ path: "/a" }], success: [true, false], contentItems: [[{ type: "inputText", text: "x" }], null] }),
    reasoning: () => random.some({ summary: [["thought"], []], content: [["raw"]], text: ["t"] }),
    subAgentActivity: () => random.some({ kind: ["started", "completed", "interrupted", "invented"], agentThreadId: ["child-1", ""], agentPath: ["/root/a"], model: ["m"], reasoningEffort: ["low"] }, 0.9),
    userMessage: () => ({ content: [{ type: "text", text: "hello" }] }),
  } as Record<string, () => object>)[type]?.() ?? {};
  return { type, ...(random.chance(0.95) ? { id } : random.some({ id: ["", 5] })), ...common, ...more };
}

function message(random: Random, id: string): Record<string, unknown> {
  return { type: "agentMessage", id, text: random.pick(texts), ...random.some({ phase: ["commentary", "final_answer", null], delivery: ["async", "sync"], questions: [[{ id: "q", question: "Which?" }], [], null] }, 0.12) };
}

const usage = (random: Random) => random.some({ inputTokens: [10, 0, "7", null], input_tokens: [11], outputTokens: [5], output_tokens: [6, null], cachedInputTokens: [3], cached_tokens: [2], costUsd: [0.25], promptTokens: [4] }, 0.5);

describe("app-server with odd messages", () => {
  for (let seed = 1; seed <= (seeds ?? 400); seed++) {
    it(`turn ${seed}`, async () => {
      const random = new Random(seed * 7919), children: Child[] = [];
      const adapter = new CodexAppServerAdapter("codex", "/tmp/scenario-workspace", (() => {
        const child = new Child();
        children.push(child);
        child.onLine = line => {
          const { id, method } = JSON.parse(line) as { id: number; method?: string };
          if (!method) return;
          const result = method === "thread/start" ? { thread: { id: "thread-1" }, model: "m", ...random.some({ reasoningEffort: ["high", null] }) } : method === "turn/start" ? { turn: { id: "turn-1", status: "inProgress", items: [] } }
            : method === "thread/read" ? { thread: { id: "thread-1", turns: [{ id: "turn-1", status: "completed", items: [message(random, "read-message")] }] } } : {};
          if (method === "turn/start" && refusesStart) { setImmediate(() => child.stdout.emitData(`${JSON.stringify({ id, error: { code: -32603, message: random.pick(["thread not found", "Server overloaded", "bad"]) } })}\n`)); return; }
          setImmediate(() => child.stdout.emitData(`${JSON.stringify({ id, result })}\n`));
        };
        return child;
      }) as never);
      const refusesStart = random.chance(0.04), abort = new AbortController();
      const turn = adapter.sendUserMessage("telegram-scenario", { text: "Go", files: [], onEngineEvent: () => {}, ...(random.chance(0.5) ? { onProgress: () => {} } : {}), abortSignal: abort.signal,
        ...(random.chance(0.4) ? { onApprovalRequest: async () => random.pick([{ behavior: "allow" as const }, { behavior: "allow" as const, scope: "session" as const }, { behavior: "deny" as const }]) } : {}) } as never);
      const ended = turn.then(() => true, () => true);
      let isOver = false;
      void ended.then(() => { isOver = true; });
      while (!isOver && !children[0]?.lines.some(line => line.includes('"turn/start"'))) await turnOfLoop();
      await turnOfLoop(); await turnOfLoop();
      const child = children[0]!;
      const emit = (method: string, params: Record<string, unknown>, id?: unknown) => child.stdout.emitData(`${JSON.stringify({ ...(id === undefined ? {} : { id }), method, params })}\n`);
      const owner = () => ({ threadId: random.chance(0.93) ? "thread-1" : random.pick(["child-1", "thread-x", ""]), ...(random.chance(0.8) ? { turnId: random.chance(0.94) ? "turn-1" : "turn-other" } : {}) });
      let items = 0;
      const open: Record<string, unknown>[] = [];
      for (let step = 3 + random.count(14); step > 0 && !isOver; step--) {
        const kind = random.pick(["tool", "tool", "tool", "tool", "message", "message", "delta", "delta", "output", "reasoning", "plan", "usage", "error", "request", "noise", "stderr", "turn", "thread"]);
        if (kind === "tool" || kind === "message") {
          const item = kind === "tool" ? toolItem(random, `item-${++items}`) : message(random, `item-${++items}`);
          if (random.chance(0.7)) { emit("item/started", { ...owner(), item: { ...item, ...(random.chance(0.5) ? { status: "inProgress" } : {}) } }); open.push(item); }
          if (random.chance(0.75)) emit("item/completed", { ...owner(), item });
        } else if (kind === "delta") emit("item/agentMessage/delta", { ...owner(), itemId: random.pick(["item-1", undefined]), delta: random.pick(texts) });
        else if (kind === "output") emit("item/commandExecution/outputDelta", { ...owner(), itemId: random.pick([open.at(-1)?.id ?? "item-1", "", undefined]), delta: random.pick(["chunk\n", "", "🌱", null]) });
        else if (kind === "reasoning") emit(random.pick(["item/reasoning/delta", "item/reasoning/summaryTextDelta", "item/reasoning/textDelta", "item/reasoning/summaryPartAdded"]), { ...owner(), delta: random.pick(["thinking", "", 5]) });
        else if (kind === "plan") emit("turn/plan/updated", { ...owner(), plan: random.pick([[{ step: "A", status: "inProgress" }, { step: "B", status: "pending" }], [], null, { steps: [{ step: "C" }] }]) });
        else if (kind === "usage") emit("thread/tokenUsage/updated", { ...owner(), tokenUsage: { ...random.some({ last: [{ inputTokens: 9, outputTokens: 3, cachedInputTokens: 1, totalTokens: 12 }, null], total: [{ totalTokens: 50 }], modelContextWindow: [1000, null, "x"] }, 0.8) } });
        else if (kind === "error") emit("error", { ...owner(), error: { message: random.pick(failures), codexErrorInfo: random.pick(errors) }, willRetry: random.pick([true, true, true, false, undefined]) });
        else if (kind === "request") emit(random.pick(["item/commandExecution/requestApproval", "item/fileChange/requestApproval", "item/tool/requestUserInput", "item/permissions/requestApproval", "mcpServer/elicitation/request", "item/tool/call", "future/request"]),
          { ...owner(), itemId: "item-1", ...random.some({ command: ["rm x", null], cwd: ["/w"], reason: ["because", null], tool: ["app_send_file"], callId: ["call-1"], questions: [[{ id: "q", header: "H", question: "Q?", options: null }]], permissions: [{ network: { enabled: true } }], mode: ["form"], serverName: ["s"], message: ["m"], requestedSchema: [{ type: "object", properties: {} }] }, 0.7) }, random.pick([100 + step, `request-${step}`]));
        else if (kind === "noise") child.stdout.emitData(random.pick(["plain text\n", "{\"broken\n", "\n\n", "[1]\n", "{\"id\":999,\"result\":{}}\n", "{\"method\":5}\n", "{\"method\":\"future/notice\",\"params\":{\"threadId\":\"thread-1\"}}\n"]));
        else if (kind === "stderr") child.stderr.emitData(random.pick(["warning: slow\n", "ERROR something\n", "  \n"]));
        else if (kind === "turn") emit("turn/started", { ...owner(), turn: { id: "turn-1", status: "inProgress", items: [] } });
        else emit(random.pick(["thread/status/changed", "thread/name/updated", "serverRequest/resolved"]), { threadId: "thread-1", requestId: random.pick([100, "request-3"]) });
        if (random.chance(0.6)) await turnOfLoop();
      }
      if (!isOver) {
        const end = random.pick(["completed", "completed", "completed", "completed", "failed", "failed", "failed", "interrupted", "close", "abort", "closed", "odd"]);
        const last = { id: "turn-1", items: Array.from({ length: random.count(3) }, () => random.chance(0.5) ? message(random, "last") : toolItem(random, "last-tool")), ...(random.chance(0.5) ? { usage: usage(random) } : usage(random)), ...random.some({ durationMs: [5] }) };
        if (end === "completed") emit("turn/completed", { threadId: "thread-1", turn: { ...last, status: "completed", error: null } });
        else if (end === "failed") emit("turn/completed", { threadId: "thread-1", turn: { ...last, status: "failed", ...random.some({ error: [{ message: random.pick(failures), codexErrorInfo: random.pick(errors), additionalDetails: null }, null, "text"] }, 0.9) } });
        else if (end === "interrupted") emit("turn/completed", { threadId: "thread-1", turn: { ...last, status: "interrupted" } });
        else if (end === "close") child.emit("close", random.pick([0, 1, null]), null);
        else if (end === "abort") abort.abort();
        else if (end === "closed") emit(random.pick(["thread/closed", "thread/archived", "thread/deleted"]), { threadId: "thread-1" });
        else emit("turn/completed", { threadId: "thread-1", turn: { ...last, status: random.pick(["future", undefined, 5]) } });
        await turnOfLoop(); await turnOfLoop(); await turnOfLoop();
      }
      if (!isOver) emit("turn/completed", { threadId: "thread-1", turn: { id: "turn-1", items: [], status: "completed" } });
      for (let wait = 0; wait < 20 && !isOver; wait++) await turnOfLoop();
      await adapter.destroy();
      await ended;
    });
  }
});

describe("app-server with several conversations at once", () => {
  for (let seed = 1; seed <= (seeds ?? 400); seed++) {
    it(`conversation ${seed}`, async () => {
      const random = new Random(seed * 15485863), children: Child[] = [];
      let turns = 0, threads = 0, isStarting = false;
      const goal = (threadId: string, status: string) => ({ threadId, objective: "Finish", status, tokensUsed: 11, timeUsedSeconds: 3, tokenBudget: null, createdAt: 1, updatedAt: 3 });
      /** The server starts a turn of its own: for a goal, or after a sub-agent has ended. */
      const wake = (threadId: string) => {
        const turnId = `turn-${++turns}`;
        running.set(threadId, turnId);
        past.set(threadId, [...past.get(threadId) ?? [], turnId]);
        emit("turn/started", { threadId, turn: { id: turnId, status: "inProgress", items: [] } });
      };
      const goals = new Set<string>(), sides: any[] = [], running = new Map<string, string>(), past = new Map<string, string[]>();
      const slowness = random.pick([0, 0, 1, 3]), failing = random.pick([0, 0, 0, 0.1]);
      const adapter = new CodexAppServerAdapter("codex", "/tmp/scenario-workspace", (() => {
        const child = new Child();
        children.push(child);
        running.clear();
        goals.clear();
        const say = (frame: object) => child.stdout.emitData(`${JSON.stringify(frame)}\n`);
        child.kill = () => { setImmediate(() => child.emit("close", null, "SIGTERM")); return true; };
        child.onLine = line => {
          const { id, method, params } = JSON.parse(line) as { id: number; method?: string; params?: Record<string, any> };
          if (!method || id === undefined) return;
          const threadId = String(params?.threadId ?? "");
          let then = () => {};
          if (method === "initialize") { isStarting = true; then = () => { isStarting = false; }; }
          const result = (() => {
            if (method === "thread/start") return { thread: { id: `thread-${++threads}` }, model: "m" };
            if (method === "thread/resume") return { thread: { id: threadId }, model: "m" };
            if (method === "thread/fork") {
              const fork = `thread-${++threads}`, before = past.get(threadId) ?? [];
              past.set(fork, params?.lastTurnId ? before.slice(0, before.indexOf(params.lastTurnId) + 1) : [...before]);
              return { thread: { id: fork, turns: [], ephemeral: params?.ephemeral === true || random.chance(0.1) }, model: "m" };
            }
            if (method === "thread/revert") {
              const before = past.get(threadId) ?? [];
              if (random.chance(0.9)) past.set(threadId, before.slice(0, Math.max(0, before.indexOf(params?.beforeTurnId))));
              return { thread: { id: threadId } };
            }
            if (method === "thread/goal/set" && params?.status === "active" && !running.has(threadId) && random.chance(0.7)) {
              then = () => { goals.add(threadId); wake(threadId); };
              return { goal: goal(threadId, "active") };
            }
            if (method === "turn/start") {
              const turnId = `turn-${++turns}`;
              running.set(threadId, turnId);
              past.set(threadId, [...past.get(threadId) ?? [], turnId]);
              if (random.chance(0.6)) then = () => say({ method: "turn/started", params: { threadId, turn: { id: turnId, status: "inProgress", items: [] } } });
              return { turn: { id: turnId, status: "inProgress", items: [] } };
            }
            if (method === "turn/steer") return { turnId: running.get(threadId) ?? "gone" };
            if (method === "turn/interrupt") {
              const turnId = running.get(threadId);
              if (turnId && random.chance(0.8)) then = () => { running.delete(threadId); say({ method: "turn/completed", params: { threadId, turn: { id: turnId, status: "interrupted", items: [] } } }); };
              return {};
            }
            if (method === "thread/read" || method === "thread/turns/list") {
              const list = (past.get(threadId) ?? []).map(id => ({ id, status: running.get(threadId) === id ? "inProgress" : "completed", items: [{ type: "userMessage", id: `${id}-in`, content: [{ type: "text", text: "Go" }] }, { type: "agentMessage", id: `${id}-out`, text: `Read ${id}` }] }));
              return method === "thread/read" ? { thread: { id: threadId, turns: list, status: { type: running.has(threadId) ? "active" : "idle" } } } : { data: list, nextCursor: null };
            }
            if (method.startsWith("thread/goal/")) return method.endsWith("clear") ? { cleared: true } : { goal: random.pick([null, { threadId, objective: "Finish", status: random.pick(["active", "paused", "complete", "budgetLimited"]), tokensUsed: 10, timeUsedSeconds: 2, tokenBudget: null, createdAt: 1, updatedAt: 2 }]) };
            return {};
          })();
          const refused = method !== "initialize" && random.chance(failing);
          void (async () => {
            for (let wait = random.count(slowness); wait >= 0; wait--) await turnOfLoop();
            const early = random.chance(0.3);
            if (early && !refused) then();
            say(refused ? { id, error: { code: random.pick([-32600, -32603]), message: random.pick(["thread not found", "Server overloaded", "no active turn"]) } } : { id, result });
            if (!early && !refused) then();
          })();
        };
        return child;
      }) as never);
      const sessions = ["telegram-1", "telegram-2"], works: Promise<unknown>[] = [], aborts = new Map<string, AbortController>();
      const watch = (work: Promise<unknown>) => { works.push(work.catch(() => {})); };
      const session = () => random.pick(sessions);
      const begin = () => {
        const at = random.count(1), sessionId = sessions[at]!, abort = new AbortController();
        aborts.set(sessionId, abort);
        watch(adapter.sendUserMessage(sessionId, { text: random.pick(["Go", "Next"]), files: [], onEngineEvent: () => {}, onEngineInputCommitted: () => {}, ...(random.chance(0.3) ? { onProgress: () => {} } : {}), ...(random.chance(0.3) ? { onApprovalRequest: async () => ({ behavior: "allow" as const }) } : {}), abortSignal: abort.signal } as never)
          .then(response => { sessions[at] = (response as { sessionId?: string }).sessionId ?? sessionId; }));
      };
      const emit = (method: string, params: Record<string, unknown>, id?: unknown) => { children.at(-1)?.stdout.emitData(`${JSON.stringify({ ...(id === undefined ? {} : { id }), method, params })}\n`); };
      const complete = (threadId: string, turnId: string) => {
        if (running.get(threadId) === turnId) running.delete(threadId);
        if (goals.has(threadId) && random.chance(0.6)) {
          goals.delete(threadId);
          emit("thread/goal/updated", { threadId, turnId, goal: goal(threadId, random.pick(["complete", "complete", "blocked", "usageLimited"])) });
        }
        emit("turn/completed", { threadId, turn: { id: turnId, status: random.pick(["completed", "completed", "completed", "failed", "interrupted"]), items: random.chance(0.5) ? [message(random, `${turnId}-last`)] : [], ...(random.chance(0.3) ? { usage: usage(random) } : {}) } });
        if (goals.has(threadId) && random.chance(0.7)) wake(threadId);
      };
      begin();
      let items = 0;
      for (let step = 10 + random.count(25); step > 0; step--) {
        const threadId = random.pick([...past.keys(), "thread-1"]), older = past.get(threadId) ?? ["turn-1"];
        const turnId = random.chance(0.85) ? running.get(threadId) ?? older.at(-1)! : random.pick(older);
        const op = random.pick(["begin", "begin", "item", "item", "item", "message", "message", "delta", "complete", "complete", "complete", "steer", "abort", "child", "child", "goal", "goalNotice", "ask", "ask", "stop", "compact", "request", "status", "crash", "wait", "wait", "wait", "wake", "activity", "side", "side", "history"]);
        if (["begin", "steer", "abort", "goal", "ask", "stop", "crash", "side", "history"].includes(op)) await turnOfLoop();
        // Which of several calls goes on first after a start depends on how many promises each has.
        if (["goal", "ask", "side", "history"].includes(op)) { while (isStarting) await turnOfLoop(); await turnOfLoop(); }
        if (op === "begin") begin();
        else if (op === "item" || op === "message") {
          const item = op === "item" ? toolItem(random, `item-${++items}`) : message(random, `item-${++items}`);
          if (random.chance(0.6)) emit("item/started", { threadId, turnId, item });
          if (random.chance(0.8)) emit("item/completed", { threadId, turnId, item });
        } else if (op === "delta") emit("item/agentMessage/delta", { threadId, turnId, itemId: "m", delta: "part " });
        else if (op === "complete") complete(threadId, turnId);
        else if (op === "steer") watch(adapter.steerActiveTurn(session(), { text: "also", ...(random.chance(0.5) ? { throwOnError: true } : {}) }));
        else if (op === "abort") { if (random.chance(0.5)) aborts.get(session())?.abort(); }
        else if (op === "child") {
          const childThread = random.pick(["child-1", "child-2"]);
          const what = random.pick(["spawn", "thread", "item", "turn", "end", "closed"]);
          if (what === "spawn") emit("item/completed", { threadId, turnId, item: { type: "collabAgentToolCall", id: `item-${++items}`, tool: random.pick(["spawnAgent", "wait", "closeAgent"]), status: "completed", senderThreadId: threadId, receiverThreadIds: [childThread], prompt: "Do it", agentsStates: { [childThread]: { status: random.pick(["running", "completed", "pendingInit", "shutdown"]), message: null } } } });
          else if (what === "thread") emit("thread/started", { thread: { id: childThread, source: { subAgent: { thread_spawn: { parent_thread_id: threadId, depth: 1 } } }, status: { type: "active" } } });
          else if (what === "item") emit("item/completed", { threadId: childThread, turnId: `${childThread}-turn`, item: random.chance(0.5) ? toolItem(random, `item-${++items}`) : message(random, `item-${++items}`) });
          else if (what === "turn") emit("turn/started", { threadId: childThread, turn: { id: `${childThread}-turn`, status: "inProgress", items: [] } });
          else if (what === "end") emit("turn/completed", { threadId: childThread, turn: { id: `${childThread}-turn`, status: "completed", items: [] } });
          else emit("thread/closed", { threadId: childThread });
        } else if (op === "goal") {
          const what = random.pick(["set", "get", "clear", "pause", "watch"]), id = session();
          if (what === "set") watch(adapter.setThreadGoal(id, { objective: "Finish" } as never));
          else if (what === "get") watch(adapter.getThreadGoal(id));
          else if (what === "clear") watch(adapter.clearThreadGoal(id));
          else if (what === "pause") watch(adapter.updateThreadGoal(id, { status: random.pick(["paused", "active"]) } as never));
          else { const abort = new AbortController(); aborts.set(id, abort); watch(adapter.watchThreadGoal(id, { objective: "Finish", ...random.some({ mode: ["replace", "resume", "observe"] }, 0.5), onEngineEvent: () => {}, onProgress: () => {}, abortSignal: abort.signal } as never)); }
        } else if (op === "goalNotice") emit(random.pick(["thread/goal/updated", "thread/goal/updated", "thread/goal/cleared"]), { threadId, turnId: random.pick([turnId, null]), goal: { threadId, objective: "Finish", status: random.pick(["active", "complete", "paused", "blocked"]), tokensUsed: 11, timeUsedSeconds: 3, tokenBudget: null, createdAt: 1, updatedAt: 3 } });
        else if (op === "ask") {
          const what = random.pick(["idle", "steerable", "usage", "history", "preview", "speed", "validate", "fork", "side"]), id = session();
          if (what === "idle") (adapter as any).isIdle();
          else if (what === "steerable") adapter.supportsSessionSteering(id);
          else if (what === "usage") watch(adapter.getContextUsage(id));
          else if (what === "history") watch(adapter.getHistoryState(id));
          else if (what === "preview") adapter.getHistoryPreview(id);
          else if (what === "speed") watch(adapter.getSpeedState(id));
          else if (what === "validate") watch(adapter.validateExternalSession(id));
          else if (what === "fork") watch(adapter.forkHistory(id, {} as never));
          else watch(adapter.openSideSession({ sourceSessionId: id }).then(async side => { await turnOfLoop(); await (side as any).dispose(); }));
        } else if (op === "wake") { if (!running.has(threadId)) wake(threadId); }
        else if (op === "activity") emit("item/completed", { threadId, turnId, item: { type: "subAgentActivity", id: `item-${++items}`, kind: random.pick(["started", "interacted", "interrupted"]), agentThreadId: random.pick(["child-1", "child-2"]), agentPath: "/root/a" } });
        else if (op === "side") {
          const side = random.pick([...sides, undefined]);
          if (!side) watch(adapter.openSideSession({ sourceSessionId: session() }).then(opened => { sides.push(opened); }));
          else if (random.chance(0.3)) watch(side.dispose());
          else { const abort = new AbortController(); aborts.set("side", abort); watch(side.send({ text: "Aside", onEngineEvent: () => {}, abortSignal: abort.signal })); }
        } else if (op === "history") {
          const id = random.pick([threadId, session()]), before = past.get(id) ?? [], inputId = random.pick([...before, "turn-gone"]);
          const anchor = { sessionId: id, inputId, rewind: random.chance(0.9), fork: random.chance(0.9), forkBoundary: "after-turn" };
          const expected = random.pick([{}, { expectedHead: before.at(-1) ?? "empty" }, { expectedHead: before.at(-1) ?? "empty" }, { expectedHead: "turn-gone" }]);
          watch(random.chance(0.5) ? adapter.rewindHistory(id, { anchor, ...expected } as never) : adapter.forkHistory(id, { ...(random.chance(0.6) ? { anchor } : {}), ...expected } as never));
        } else if (op === "stop") { if (random.chance(0.5)) watch(adapter.stopBackgroundWork(session())); }
        else if (op === "compact") emit(random.pick(["item/started", "item/completed"]), { threadId, turnId, item: { type: "contextCompaction", id: "compaction" } });
        else if (op === "request") emit(random.pick(["item/commandExecution/requestApproval", "item/fileChange/requestApproval"]), { threadId, turnId, itemId: "item-1", command: "rm x", reason: null }, 1000 + step);
        else if (op === "status") emit(random.pick(["thread/status/changed", "thread/tokenUsage/updated", "thread/closed", "error"]), { threadId, turnId, status: { type: random.pick(["idle", "active", "notLoaded"]) }, tokenUsage: { last: { inputTokens: 9, outputTokens: 3, cachedInputTokens: 1, totalTokens: 12 }, modelContextWindow: 100 }, error: { message: "stream disconnected", codexErrorInfo: random.pick(errors) }, willRetry: true });
        else if (op === "crash") { if (random.chance(0.15)) children.at(-1)?.emit("close", 1, null); }
        else for (let wait = random.count(5); wait >= 0; wait--) await turnOfLoop();
        // Two calls, or a call and an answer, never share one turn of the loop.
        if (["begin", "steer", "abort", "goal", "ask", "stop", "crash", "side", "history"].includes(op) || random.chance(0.7)) await turnOfLoop();
      }
      for (let wait = 0; wait < 10; wait++) await turnOfLoop();
      goals.clear();
      for (const [threadId, turnId] of [...running]) complete(threadId, turnId);
      for (let wait = 0; wait < 10; wait++) await turnOfLoop();
      await adapter.destroy();
      await Promise.all(works);
    });
  }
});

describe("codex exec with odd events", () => {
  for (let seed = 1; seed <= (seeds ?? 250); seed++) {
    it(`run ${seed}`, async () => {
      const random = new Random(seed * 104729);
      let child!: Child;
      const adapter = new ProcessCodexAdapter("codex", undefined, (() => (child = new Child())) as never);
      const abort = new AbortController();
      const turn = adapter.sendUserMessage(random.pick(["telegram-1", "0190-thread"]), { text: random.pick(["Go", "多行\n文本"]), files: random.pick([[], ["/tmp/a.txt"], ["/tmp/a.png", "/tmp/b.pdf"]]), onEngineEvent: () => {}, abortSignal: abort.signal, ...random.some({ instructions: ["Be brief."], turnInstructions: ["This turn only."] }, 0.3) } as never);
      let isOver = false;
      const ended = turn.then(() => { isOver = true; }, () => { isOver = true; });
      while (!child && !isOver) await turnOfLoop();
      await turnOfLoop();
      const emit = (event: unknown) => child.stdout.emitData(`${JSON.stringify(event)}\n`);
      if (random.chance(0.9)) emit({ type: "thread.started", ...random.some({ thread_id: ["0190-thread", "0190-other", ""], session_id: ["s"] }, 0.9) });
      if (random.chance(0.7)) emit({ type: "turn.started" });
      let items = 0;
      for (let step = random.count(10); step > 0 && !isOver; step--) {
        const kind = random.pick(["tool", "tool", "tool", "message", "message", "error", "noise", "stderr", "usage"]);
        if (kind === "tool" || kind === "message") {
          const item = kind === "tool" ? toolItem(random, `item_${++items}`) : random.pick<object>([{ type: "agent_message", id: `item_${++items}`, text: random.pick(texts) }, { type: "agentMessage", id: `item_${++items}`, text: random.pick(texts) }, { type: "assistant_message", text: random.pick(texts) }, { type: "agent_message", content: [{ type: "text", text: "nested" }] }]);
          if (random.chance(0.6)) emit({ type: "item.started", item });
          if (random.chance(0.2)) emit({ type: "item.updated", item });
          if (random.chance(0.8)) emit({ type: "item.completed", item });
        } else if (kind === "error") emit({ type: random.pick(["error", "turn.failed"]), ...random.some({ message: ["Reconnecting... 1/5", "stream error", ""], error: [{ message: "broken" }, { message: "", codexErrorInfo: "other" }, "text", null] }, 0.8) });
        else if (kind === "noise") child.stdout.emitData(random.pick(["plain\n", "{\"type\":5}\n", "{\"broken\n", "[]\n", "\n", "{\"type\":\"future.event\",\"x\":1}\n", "{}\n"]));
        else if (kind === "stderr") child.stderr.emitData(random.pick(["warning\n", "ERROR codex_core: unexpected status 401 Unauthorized\n", "2026-01-01 WARN codex_core_plugins::manifest: ignoring x\n", "after_agent hook failed; continuing\n", "failed to record rollout items: thread x not found\n", " "]));
        else emit({ type: "turn.completed", ...(random.chance(0.8) ? { usage: usage(random) } : {}) });
        if (random.chance(0.5)) await turnOfLoop();
      }
      if (random.chance(0.6)) emit({ type: "turn.completed", usage: { input_tokens: 5, cached_input_tokens: 1, output_tokens: 2 } });
      if (random.chance(0.2)) child.stdout.emitData('{"type":"item.completed","item":{"type":"agent_message","text":"no newline at the end"}}');
      const end = random.pick(["zero", "zero", "zero", "zero", "one", "null", "error", "abort", "stdin"]);
      if (end === "error") child.emit("error", new Error("spawn codex ENOENT"));
      else if (end === "abort") abort.abort();
      else if (end === "stdin") child.stdin.emit("error", new Error("EPIPE"));
      if (end !== "error") child.emit("close", end === "zero" ? 0 : end === "one" ? 1 : null, null);
      for (let wait = 0; wait < 20 && !isOver; wait++) await turnOfLoop();
      await ended;
      await adapter.destroy();
    });
  }
});
