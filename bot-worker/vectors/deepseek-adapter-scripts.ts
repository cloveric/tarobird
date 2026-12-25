// Conversations for deepseek-adapter.config.ts beyond those of the tests: a
// simulated harness and a user who do one possible thing after another, chosen
// by a seed. Nothing here checks anything; the recording is the result.
//   TB_DEEPSEEK_SEEDS=1-400  records other seeds than the kept ones.
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, it, vi } from "vitest";
import { bindTaskEventSink } from "../../src/runtime/task-input.js";
import { DeepSeekHarnessAdapter } from "../../src/codex/deepseek-harness-adapter.js";
import { DeepSeekHarnessRpcError } from "../../src/codex/deepseek-harness-protocol.js";

type Json = Record<string, any>;
const WORKSPACE = "/tmp/example-workspace";

class Dice {
  constructor(private state: number) {}
  next(): number { this.state = (this.state * 48271) % 2147483647; return this.state / 2147483647; }
  chance(share: number): boolean { return this.next() < share; }
  below(count: number): number { return Math.floor(this.next() * count); }
  pick<T>(items: readonly T[]): T { return items[this.below(items.length)]!; }
}

/** One native session: its log, its projections and what runs in it. */
class Session {
  seq = 0; turn = 0; open = false; step = 0; goal: Json | null = null; calls: { id: string; name: string }[] = [];
  readonly events: Json[] = []; readonly prompts: string[] = []; readonly values: Json = { inbox: { "next-turn": [], "next-step": [] }, goal: null };
  shown = ""; attempt = 0; modelGoal = ""; jobs: Json[] = []; children: string[] = [];
  constructor(readonly id: string) {}
}

class Harness {
  handlers: Json | undefined;
  readonly sessions = new Map<string, Session>();
  failure = 0; slow = 0; names = 0; idle = true; desktop = false; connected = false; logsJobs = false;
  constructor(private readonly dice: Dice) {}
  get holdsDesktopInstallation() { return this.desktop && this.connected; }
  desktopIsIdle = async () => this.idle;
  officeToolTimeoutMs: number | null = null;
  session(id: string): Session {
    let session = this.sessions.get(id);
    if (!session) this.sessions.set(id, session = new Session(id));
    return session;
  }
  async connect(handlers: any) { this.handlers = handlers; this.connected = true; await this.pause(); }
  async close() { this.connected = false; }
  async respond() { await this.pause(); return this.dice.chance(0.05) ? { accepted: false, reason: "not-pending" } : { accepted: true }; }
  async respondError() { return { accepted: true }; }
  async cancelPrompt(sessionId: string, id: string) {
    await this.pause();
    const session = this.session(sessionId), queued = session.prompts.indexOf(id);
    if (queued > 0 || queued === 0 && !session.open) { session.prompts.splice(queued, 1); return { outcome: "removed" }; }
    return { outcome: this.dice.pick(["cancelled", "cancelled", "cancelled", "missing", "settled", "merged", "unsupported"]) } as any;
  }
  async steerPrompt() { await this.pause(); return { outcome: this.dice.pick(["accepted", "accepted", "queued", "stale", "not_ready", "unsupported"]) } as any; }
  async pauseGoalForBudget({ sessionId, ref }: Json) {
    await this.pause();
    const session = this.session(sessionId), goal = session.goal;
    if (!goal || this.dice.chance(0.3)) return { outcome: this.dice.pick(["stale", "unsupported"]) } as any;
    session.goal = { ...goal, goal: { ...goal.goal, phase: "paused", revision: ref.revision + 1 } };
    return { outcome: "paused", ref: { id: ref.id, revision: ref.revision + 1 } } as any;
  }
  async installAppTools() { return this.dice.chance(0.7); }
  private readonly taken = new Set<number>();
  /** An answer comes over a socket: never within the job that asked, nor together with another one. */
  private pause() {
    let due = Date.now() + 1 + (this.dice.chance(this.slow) ? this.dice.below(40) : 0);
    while (this.taken.has(due)) due++;
    this.taken.add(due);
    return new Promise(resolve => setTimeout(resolve, due - Date.now()));
  }
  private readonly open = new Map<string, Promise<unknown>>();
  /** The same question at the same time gets the same answer. */
  request(method: string, payload: Json): Promise<unknown> {
    const question = method + JSON.stringify(payload);
    let read = this.open.get(question);
    if (!read) {
      this.open.set(question, read = this.answer(method, payload));
      void read.catch(() => {}).finally(() => this.open.delete(question));
    }
    return read;
  }
  private async answer(method: string, payload: Json): Promise<unknown> {
    await this.pause();
    if (this.dice.chance(this.failure)) {
      throw this.dice.chance(0.5) ? new Error("socket hang up")
        : new DeepSeekHarnessRpcError({ code: this.dice.pick(["internal", "session/writer-held", "transport/timeout", "gateway/not-found"]), message: "the harness refused", details: { sessionId: payload.sessionId } } as any, method);
    }
    const session = payload.sessionId ? this.session(payload.sessionId) : undefined;
    switch (method) {
      case "session.create": return { sessionId: payload.sessionId, agentPreset: "standard" };
      case "session.prompt":
        session!.prompts.push(payload.requestId);
        return { accepted: true };
      case "session.models": return { current: { provider: "deepseek-official", model: "deepseek-v4-flash" }, routable: true, groups: [], failures: [] };
      case "session.list": return { items: [...this.sessions.values()].map(item => ({ sessionId: item.id, updatedAt: 1_700_000_000_000 + item.seq, cwd: WORKSPACE, running: item.open, blank: item.seq === 0 })) };
      case "session.history": {
        const events = session!.events.filter(entry => payload.beforeSeq === undefined || entry.event.seq < payload.beforeSeq);
        const kept = payload.maxMessages === 1 ? events.slice(-1) : events.slice(-20);
        return { events: kept, hasMore: kept.length < events.length && payload.maxMessages !== 1, projections: { asOfSeq: session!.seq, values: { ...session!.values, goal: session!.goal } } };
      }
      case "session.fork": {
        const forked = this.session(`session-fork-${++this.names}`);
        forked.seq = payload.atSeq + 1; forked.events.push({ event: { type: "session/closed", seq: forked.seq, data: {} } });
        return { sessionId: forked.id };
      }
      case "session.cancel": return { accepted: true };
      case "job.kill": return { outcome: this.dice.pick(["requested", "requested", "already-finished", "odd"]) };
      case "goal.create": {
        const id = `goal-${++this.names}`;
        session!.goal = { goal: { id, revision: 1, objective: payload.objective, phase: "active", maxGoalRounds: 8 }, roundsStarted: 0, createdAt: 1_800_000_000_000, updatedAt: 1_800_000_000_000 };
        session!.values.tarocubGoalUsage = { goalId: id, tokensUsed: 0 };
        return { ref: { id, revision: 1 } };
      }
      case "goal.resume": return { ref: payload.ref };
      case "goal.clear": session!.goal = null; return { cleared: true };
      case "subagents.interruptByUser": return { accepted: this.dice.chance(0.8) };
      case "session.followSubagent": case "session.unfollowSubagent": return {};
      case "commands/execute": return { commandId: "command-1", result: { kind: "success", text: "ok" } };
      case "account.getBalance": return { status: "ready", value: [{ currency: "CNY", balance: "55.00" }], bonusWallets: [] };
      default: return {};
    }
  }
  frame(payload: Json, host = false): Promise<void> {
    const frame = { type: "server-request", rpcId: `rpc-${++this.names}`, method: payload.type, payload };
    return Promise.resolve(host ? this.handlers?.onHostFrame(frame) : this.handlers?.onMuxFrame(frame)).catch(() => {});
  }
  /** Adds to the session's log; `lost` events are only in the history. */
  event(session: Session, type: string, data: Json, { lost = false, seq = true } = {}): Promise<void> {
    const event = { type, data, ...(seq ? { seq: ++session.seq } : {}), time: 1_800_000_000_000 };
    if (seq) session.events.push({ event });
    return lost ? Promise.resolve() : this.frame({ type: "session/event", sessionId: session.id, event });
  }
  projection(session: Session, key: string, value: unknown): Promise<void> {
    if (key === "goal") session.goal = value as Json; else session.values[key] = value;
    return this.frame({ type: "session/projection", sessionId: session.id, key, value, seq: session.seq });
  }
}

const adapters: DeepSeekHarnessAdapter[] = [];
afterEach(async () => {
  for (const adapter of adapters.splice(0)) await adapter.destroy().catch(() => {});
  vi.useRealTimers();
});

const TEXTS = ["Reading the file. ", "好的，", "done", "\n\n", "😀 ok ", "```ts\nlet a = 1;\n```"];
const TOOLS = ["bash", "read_file", "subagent", "send_message", "office_render"];

async function play(seed: number): Promise<void> {
  vi.useFakeTimers();
  const dice = new Dice(seed * 7919 + 13), harness = new Harness(dice);
  for (let warm = 0; warm < 5; warm++) dice.next();
  harness.slow = dice.pick([0, 0, 0.2, 0.5]); harness.failure = dice.pick([0, 0, 0, 0.03, 0.1]);
  harness.desktop = dice.chance(0.2); harness.idle = dice.chance(0.7);
  harness.officeToolTimeoutMs = dice.chance(0.4) ? 5_000 : null; harness.logsJobs = dice.chance(0.6);
  const adapter = new DeepSeekHarnessAdapter({
    gateway: harness as any, workspacePath: WORKSPACE, clientTimeZone: "Asia/Shanghai",
    turnSettleDelayMs: dice.pick([1, 50]), backgroundReviewGraceMs: dice.pick([50, 1_000]), subagentRemovalFallbackMs: dice.pick([30, 1_000]),
    turnTimeoutMs: dice.pick([9_000, 600_000, 600_000, null]), inactivityTimeoutMs: dice.pick([5_000, 30_000, 300_000, null]),
  });
  adapters.push(adapter);
  const ids = ["session-a", "session-b"].slice(0, dice.pick([1, 1, 2]));
  const aborts: AbortController[] = [];
  let messages = 0;
  const faulty = dice.chance(0.04);
  const flush = () => vi.advanceTimersByTimeAsync(0);
  const wait = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms));
  const callbacks = () => ({
    onEngineEvent: bindTaskEventSink(dice.chance(0.25)
      ? async () => { if (dice.chance(0.2)) await wait(1 + dice.below(30)); if (faulty && dice.chance(0.1)) throw new Error("the receiver failed"); }
      : () => {}, `message-${messages}`),
    ...(dice.chance(0.8) ? { onApprovalRequest: async (request: any) => {
      if (dice.chance(0.5)) await wait(1 + dice.below(3_000));
      if (dice.chance(0.05)) throw new Error("no answer");
      const answers = Object.fromEntries((request.toolInput?.questions ?? []).map((question: Json) => [question.question, dice.pick(["yes", "no, 也许", ["yes", "other"]])]));
      return dice.chance(0.3) ? { behavior: "deny" as const } : { behavior: "allow" as const, scope: dice.pick(["once", "session"] as const), ...(request.toolName === "AskUserQuestion" ? { updatedInput: { answers } } : {}) };
    } } : {}),
  });
  const later = (work: Promise<unknown>) => { void work.catch(() => {}); };

  const signal = (share: number) => {
    if (!dice.chance(share)) return undefined;
    const abort = new AbortController(); aborts.push(abort);
    return abort.signal;
  };

  const user: Record<string, (id: string) => unknown> = {
    send: id => {
      const abort = new AbortController(); aborts.push(abort); messages++;
      later(adapter.sendUserMessage(id, { text: `message ${messages}`, files: [], abortSignal: abort.signal, ...(dice.chance(0.3) ? { onProgress: () => {} } : {}), ...(dice.chance(0.1) ? { disableRuntimeTimeout: true } : {}), ...callbacks() }));
    },
    stop: () => { if (aborts.length) aborts[dice.below(aborts.length)]!.abort(); },
    steer: id => later(adapter.steerActiveTurn(id, { text: "and also this", throwOnError: dice.chance(0.5) } as any)),
    tasks: async id => {
      const { tasks } = await adapter.listTasks(id);
      const running = tasks.filter(task => task.canStop);
      if (running.length && dice.chance(0.4)) later(adapter.stopTask(id, { taskId: dice.pick(running).id, ...(dice.chance(0.3) ? { sourceInputId: `message-${messages}` } : {}) }));
    },
    stopBackground: id => later(adapter.stopBackgroundWork(id, dice.pick([undefined, { scope: "all" as const }, { scope: "swarm" as const }]))),
    preview: id => { adapter.getHistoryPreview(id); },
    history: id => later(adapter.getHistoryState(id, { signal: signal(0.5) })),
    fork: id => later(adapter.forkHistory(id, { signal: signal(0.5) })),
    usage: id => later(adapter.getContextUsage(id, { passive: dice.chance(0.5) })),
    goal: id => later(adapter.getThreadGoal(id)),
    setGoal: id => later(adapter.setThreadGoal(id, { objective: "finish the report", ...(dice.chance(0.5) ? { tokenBudget: 1_000 } : {}) })),
    watch: id => {
      const abort = new AbortController(); aborts.push(abort); messages++;
      later(adapter.watchThreadGoal(id, { objective: "finish the report", mode: dice.pick(["replace", "resume", "observe", undefined]) as any, ...(dice.chance(0.5) ? { tokenBudget: 1_000 } : {}), abortSignal: abort.signal, ...callbacks() }));
    },
    clearGoal: id => later(adapter.clearThreadGoal(id)),
  };

  const waited = (session: Session, job: Json) => session.calls.some(call => call.id === job.toolCall?.rootCallId);
  const native: Record<string, (session: Session) => unknown> = {
    turn: session => {
      if (session.open) return;
      session.open = true; session.turn++; session.step = 1; session.shown = "";
      const goal = session.goal?.goal?.phase === "active" && dice.chance(0.6);
      const prompt = goal ? undefined : session.prompts[0];
      const start = harness.event(session, "turn/start", { turn: session.turn });
      const source = goal ? { kind: "goal", round: 1 } : prompt ? { kind: "user", rpcId: prompt } : { kind: "steer" };
      if (dice.chance(0.95)) return Promise.all([start, harness.event(session, "user/message", { source })]);
    },
    text: session => {
      const text = dice.pick(TEXTS); session.shown += text;
      const kind = dice.pick(["text-delta", "text-delta", "reasoning-delta"]);
      return harness.event(session, "assistant/chunk", { turn: session.turn, step: session.step, chunk: { type: kind, index: 0, text } }, { seq: dice.chance(0.8) });
    },
    prefix: session => {
      if (dice.chance(0.2)) { session.attempt++; session.shown = ""; }
      session.shown += dice.pick(TEXTS);
      return harness.frame({ type: "session/assistant-stream", sessionId: session.id, prefix: { attemptId: `attempt-${session.attempt}`, turn: session.turn, step: session.step, text: session.shown, reasoning: dice.chance(0.3) ? "thinking about it" : "" } });
    },
    message: session => {
      const content: Json[] = [{ type: "text", text: session.shown || dice.pick(TEXTS) }];
      if (dice.chance(0.3)) content.unshift({ type: "reasoning", text: "thinking about it" });
      if (dice.chance(0.3)) content.push({ type: "tool-call", toolCallId: "call", toolName: "bash" });
      const done = harness.event(session, "assistant/message", { turn: session.turn, step: session.step, message: { role: "assistant", content }, ...(dice.chance(0.6) ? { usage: { inputTokens: 10 * session.step, outputTokens: 3, cacheReadTokens: 2 } } : {}) });
      session.step++; session.shown = "";
      return done;
    },
    call: session => {
      const call = { id: `call-${++harness.names}`, name: dice.pick(TOOLS) };
      session.calls.push(call);
      const input = call.name === "subagent" ? { name: "helper", description: "Look something up" } : call.name === "send_message" ? { agent: "helper", message: "go on" } : { command: "ls" };
      return harness.event(session, "tool/call", { turn: session.turn, step: session.step, callId: call.id, name: call.name, arguments: JSON.stringify(input) });
    },
    result: session => {
      const call = session.calls.splice(dice.below(session.calls.length), 1)[0];
      if (!call) return;
      const diffs = dice.chance(0.2) ? { meta: { diffs: [{ path: "a.txt", oldText: "a", newText: "b" }] } } : {};
      return harness.event(session, "tool/result", { turn: session.turn, step: session.step, message: { role: "tool", content: [{ type: "tool-result", toolCallId: call.id, content: [{ type: "text", text: "output" }], ...(dice.chance(0.2) ? { isError: true } : {}) }] }, ...diffs });
    },
    end: session => {
      if (!session.open) return;
      session.open = false;
      const kind = dice.pick(["completed", "completed", "completed", "completed", "aborted", "error", "max-steps"]);
      const error = kind === "error" ? { error: { code: dice.pick(["SERVER", "RATE_LIMIT", "QUOTA", "TRANSPORT"]), message: "Service is too busy", ...(dice.chance(0.5) ? { status: 503, providerRetryAfterMs: 1_500 } : {}) } } : {};
      session.prompts.shift();
      return harness.event(session, "turn/end", { turn: session.turn, reason: { kind, ...error } }, { lost: dice.chance(0.05) });
    },
    compact: session => {
      const id = `compaction-${++harness.names}`;
      later(harness.event(session, "compaction/start", { turn: session.turn, compactionId: id }));
      return harness.event(session, "compaction/end", { turn: session.turn, compactionId: id, ...(dice.chance(0.3) ? { error: "failed" } : {}) });
    },
    jobs: session => {
      if (harness.logsJobs) {
        const job = session.jobs.length && dice.chance(session.open ? 0.3 : 0.7) ? session.jobs.splice(dice.below(session.jobs.length), 1)[0]! : undefined;
        if (job) {
          return harness.event(session, "job/settled", { ...job, finishedAt: 1_800_000_001_000, status: dice.pick(["completed", "completed", "killed", "failed"]), ...(dice.chance(0.7) ? { detail: "exit 0" } : {}) });
        }
        if (!session.open && dice.chance(0.8)) return;
        const call = dice.chance(0.5) ? session.calls.at(-1) : undefined;
        const started = { jobId: `bash-${++harness.names}`, owner: session.id, kind: "bash", label: "npm test", startedAt: 1_800_000_000_000, ...(call ? { toolCall: { callId: call.id, rootCallId: call.id } } : {}) };
        session.jobs.push(started);
        return harness.event(session, "job/registered", started);
      }
      if (dice.chance(0.5)) session.jobs.push({ id: `job-${++harness.names}`, kind: dice.pick(["shell", "bash", "other"]), label: "npm test", status: "running", startedAt: 1_800_000_000_000 });
      else if (session.jobs.length) {
        const job = dice.pick(session.jobs);
        if (dice.chance(0.2)) session.jobs = session.jobs.filter(other => other !== job);
        else Object.assign(job, { status: dice.pick(["completed", "killed", "failed", "stopping"]), detail: "exit 0", finishedAt: 1_800_000_001_000 });
      }
      return harness.frame({ type: "session/jobs", sessionId: session.id, jobs: session.jobs.map(job => ({ ...job })) });
    },
    /** A job ends after its turn; the harness starts a turn of its own about it. */
    jobTurn: async session => {
      const job = session.jobs.find(job => !waited(session, job));
      if (!job) return;
      session.jobs = session.jobs.filter(other => other !== job);
      if (session.open) {
        session.open = false; session.prompts.shift();
        later(harness.event(session, "turn/end", { turn: session.turn, reason: { kind: "completed" } }));
      }
      if (dice.chance(0.8)) await vi.advanceTimersByTimeAsync(60);
      session.open = true; session.turn++; session.step = 1; session.shown = "";
      later(harness.event(session, "job/settled", { ...job, finishedAt: 1_800_000_001_000, status: dice.pick(["completed", "killed", "failed"]) }));
      later(harness.event(session, "turn/start", { turn: session.turn }));
      later(harness.event(session, "user/message", { source: { kind: "tool-jobs" }, content: [{ type: "text", text: `background job ${job.jobId} (bash) finished [completed]` }] }));
      if (session.prompts[0] && dice.chance(0.4)) later(harness.event(session, "user/message", { source: { kind: "user", rpcId: session.prompts[0] } }));
    },
    /** The model sets a goal in a turn; its rounds follow until it ends. */
    modelGoal: session => {
      const setting = !session.modelGoal || session.open && dice.chance(0.2);
      if (setting && !session.open) return;
      if (setting) session.modelGoal = `goal-${++harness.names}`;
      const goal = { id: session.modelGoal, revision: 1, objective: dice.pick(["count to three", "count to three", ""]), phase: setting ? "active" : dice.pick(["active", "complete", "complete", "blocked", "paused"]) };
      if (goal.phase !== "active") session.modelGoal = "";
      return harness.event(session, "goal/change", { operation: "change", goal: goal.phase === "paused" && dice.chance(0.5) ? null : goal });
    },
    goalRound: session => {
      if (!session.modelGoal) return;
      if (session.open) {
        session.open = false; session.prompts.shift();
        later(harness.event(session, "turn/end", { turn: session.turn, reason: { kind: "completed" } }));
      }
      session.open = true; session.turn++; session.step = 1; session.shown = "";
      later(harness.event(session, "turn/start", { turn: session.turn }));
      return harness.event(session, "user/message", { source: { kind: "goal", round: session.turn } });
    },
    child: session => {
      const id = `child-${++harness.names}`; session.children.push(id);
      return harness.event(session, "subagent/catalog", { childId: id, name: dice.pick(["helper", "", "other"]), label: dice.pick(["Look something up", ""]), mode: dice.pick(["continuable", "continuable", "one-shot", "external", "odd"]), ...(dice.chance(0.5) ? { childCreatedAt: 1_800_000_000_000 } : {}) });
    },
    childWork: session => {
      if (!session.children.length) return;
      const child = harness.session(dice.pick(session.children));
      if (!child.open && dice.chance(0.5)) { child.open = true; child.turn++; child.step = 1; return harness.event(child, "turn/start", { turn: child.turn }); }
      return native[dice.pick(["text", "prefix", "message", "call", "result", "end", "child"])]!(child);
    },
    childSettled: session => {
      if (!session.children.length) return;
      const id = dice.pick(session.children);
      const content = dice.pick([[{ type: "text", text: "The subagent has finished." }, { type: "text", text: "Its closing message:" }, { type: "text", text: "All found." }], [{ type: "text", text: "It left no closing message." }], undefined]);
      return harness.event(session, "user/message", { source: { kind: "subagent-settled", senderSessionId: id, stopReason: dice.pick(["completed", "completed", "aborted", "error", undefined]) }, content });
    },
    childRemoved: session => { if (session.children.length) return harness.frame({ type: "host/session-removed", sessionId: dice.pick(session.children) }, true); },
    approval: session => {
      const call = session.calls.at(-1);
      return harness.frame({ type: "approval/requested", sessionId: session.id, approvalId: `approval-${++harness.names}`, toolName: call && dice.chance(0.9) ? call.name : "bash", ...(call ? { callId: call.id } : {}) });
    },
    question: session => harness.frame({ type: "question/requested", sessionId: session.id, questions: dice.chance(0.9)
      ? [{ id: "q1", question: "Which one?", header: "Choice", options: [{ label: "yes", description: "do it" }, { label: "no" }], multiSelect: dice.chance(0.5) }, ...(dice.chance(0.3) ? [{ id: "q2", question: "Which one?" }] : [])] : [{ id: "" }] }),
    goalState: session => {
      if (!session.goal) return;
      const phase = dice.pick(["active", "active", "complete", "blocked", "paused"]);
      return harness.projection(session, "goal", { ...session.goal, goal: { ...session.goal.goal, revision: session.goal.goal.revision + 1, phase }, roundsStarted: session.goal.roundsStarted + 1 });
    },
    goalUsage: session => {
      if (!session.goal) return;
      return harness.projection(session, "tarocubGoalUsage", dice.chance(0.9) ? { goalId: session.goal.goal.id, tokensUsed: dice.pick([10, 400, 1_200]) } : { goalId: session.goal.goal.id, tokensUsed: 0, error: "unreadable" });
    },
    pressure: session => harness.projection(session, "contextPressure", { pressureTokens: 100 * session.turn, projectedTokens: 120, contextWindow: 64_000 }),
    old: session => { if (session.events.length) return harness.frame({ type: "session/event", sessionId: session.id, event: dice.pick(session.events).event }); },
    agentError: session => harness.frame({ type: "host/agent-error", sessionId: session.id, message: "the agent stopped", ...(dice.chance(0.4) ? { source: "reply-stream", status: dice.pick(["ended", "error"]), code: "SERVER" } : {}) }, true),
  };
  const rare: Record<string, (session: Session) => unknown> = {
    streamError: () => harness.frame({ type: "stream/error", error: { code: "stream-error", message: "the stream broke" } }, true),
    removed: session => { session.prompts.length = 0; session.open = false; return harness.frame({ type: "host/session-removed", sessionId: session.id }, true); },
    reconnect: async session => {
      harness.handlers?.onDisconnect?.(new Error("the socket closed"));
      if (dice.chance(0.5)) await vi.advanceTimersByTimeAsync(dice.below(500));
      if (dice.chance(0.5) && session.open) later(harness.event(session, "turn/end", { turn: session.turn, reason: { kind: "completed" } }, { lost: true }));
      const restarted = dice.chance(0.5);
      if (restarted) { session.jobs = []; }
      later(Promise.resolve(harness.handlers?.onReconnect?.({ reason: restarted ? "host-restart" : "transport" })));
      await flush();
      if (dice.chance(0.5)) later(harness.event(session, "assistant/chunk", { turn: session.turn, step: session.step, chunk: { type: "text-delta", index: 0, text: "after" } }) as Promise<void>);
    },
  };

  const likely = ["send", "send", "send", "turn", "turn", "turn", "turn", "text", "text", "text", "prefix", "prefix", "message", "message", "call", "call", "result", "result", "result", "end", "end", "end", "end", "jobs", "jobs", "jobs", "jobTurn", "jobTurn", "modelGoal", "goalRound", "goalRound", "child", "childWork", "childWork", "childWork", "childWork", "childSettled", "approval", "question", "goalState", "goalUsage"];
  const possible = [...Object.keys(user), ...Object.keys(native)];
  user.send!(ids[0]!);
  await flush();
  const steps = 25 + dice.below(60);
  for (let step = 0; step < steps; step++) {
    const id = dice.pick(ids), session = harness.session(id);
    const name = dice.chance(0.03) ? dice.pick(Object.keys(rare)) : dice.chance(0.75) ? dice.pick(likely) : dice.pick(possible);
    if (name in user || name in rare) await flush();
    const done = name in user ? user[name]!(id) : (native[name] ?? rare[name])!(session);
    later(Promise.resolve(done));
    if (name === "jobTurn") await done;
    // Frames can come together; what the user does comes alone.
    if (!(name in native) || dice.chance(0.8)) await flush();
    if (dice.chance(0.45)) await vi.advanceTimersByTimeAsync(dice.pick([1, 3, 20, 60, 260, 1_100, 5_000]));
  }
  await vi.advanceTimersByTimeAsync(dice.pick([2_000, 12_000]));
  // What still waits ends here and not in the recording of the next one.
  later(adapter.destroy());
  await vi.advanceTimersByTimeAsync(1_000);
}

describe("seeds", () => {
  const [first, last] = (process.env.TB_DEEPSEEK_SEEDS ?? "1-60").split("-").map(Number);
  for (let seed = first!; seed <= last!; seed++) it(`seed ${seed}`, () => play(seed));
});

/** Every end a balance reading can come to while it is under way. */
describe("quota", () => {
  const nextJob = setImmediate;
  const BALANCE = { status: "ready", value: [{ currency: "CNY", balance: "55.00" }], bonusWallets: [{ currency: "USD", balance: "1.5" }] };
  let root: string;
  const start = async (connect?: () => Promise<void>) => {
    vi.useFakeTimers();
    root = await mkdtemp(path.join(os.tmpdir(), "dsh-quota-script-"));
    await mkdir(path.join(root, "dsh-home"));
    const asked: { resolve(value: unknown): void; reject(error: unknown): void }[] = [];
    let handlers: any;
    const adapter = new DeepSeekHarnessAdapter({
      workspacePath: root, sharedHome: path.join(root, "dsh-home"), childEnv: { HOME: root },
      gateway: {
        connect: async (given: unknown) => { handlers = given; await connect?.(); },
        request: () => new Promise((resolve, reject) => { asked.push({ resolve, reject }); }),
        respond: async () => ({ accepted: true }), respondError: async () => ({ accepted: true }), close: async () => {},
      } as never,
    });
    adapters.push(adapter);
    const reach = async (done: () => boolean) => { for (let turn = 0; !done() && turn < 5_000; turn++) await new Promise<void>(resolve => nextJob(resolve)); };
    /** Starts a reading and returns once Harness was asked. */
    const read = async (options: Json = {}) => {
      const before = asked.length, reading = adapter.getAccountQuota({ refresh: true, ...options });
      await reach(() => asked.length > before);
      return { reading, ...asked.at(-1)! };
    };
    const ready = async () => { const { reading, resolve } = await read(); resolve(BALANCE); return reading; };
    return { adapter, read, ready, handlers: () => handlers, reach };
  };
  afterEach(() => rm(root, { recursive: true, force: true }));

  it("times out while connecting", async () => {
    const { adapter, reach } = await start(() => new Promise(() => {}));
    const reading = adapter.getAccountQuota({ refresh: true, timeoutMs: 40 });
    await reach(() => false);
    await vi.advanceTimersByTimeAsync(39);
    await vi.advanceTimersByTimeAsync(2);
    await reading;
    await adapter.getAccountQuota({ refresh: false });
  });

  it("times out, is cancelled and gets its answer too late", async () => {
    const { adapter, read, ready } = await start();
    await ready();
    const slow = await read({ timeoutMs: 40 });
    await vi.advanceTimersByTimeAsync(41);
    await slow.reading;
    slow.resolve({ ...BALANCE, value: [] });
    await adapter.getAccountQuota({ refresh: false });
    const caller = new AbortController(), stopped = await read({ signal: caller.signal });
    caller.abort();
    await stopped.reading;
    const late = new AbortController(), expired = await read({ signal: late.signal });
    late.abort(new DOMException("The operation was aborted due to timeout", "TimeoutError"));
    await expired.reading;
    await adapter.getAccountQuota({ refresh: true, signal: caller.signal });
    await adapter.getAccountQuota({ refresh: true, signal: late.signal });
    const first = await read(), second = await read();
    second.resolve({ ...BALANCE, bonusWallets: [] });
    await second.reading;
    first.resolve(BALANCE);
    await first.reading;
    await vi.advanceTimersByTimeAsync(3_600_000);
    await adapter.getAccountQuota({ refresh: false });
  });

  it("fails in every way", async () => {
    const { adapter, read, ready } = await start();
    const known = await ready();
    for (const error of [
      new Error("socket hang up"), new Error("DeepSeek Harness exited"),
      ...["transport/timeout", "gateway/method-not-found", "auth/required", "internal"].map(code => new DeepSeekHarnessRpcError({ code, message: "the harness refused" } as any, "account.getBalance")),
    ]) {
      const { reading, reject } = await read();
      reject(error);
      await reading;
    }
    for (const answer of [null, {}, { status: "failed" }, { status: "unauthenticated" }, { status: "ready" }, { status: "ready", value: [{ currency: "CNY", balance: "CORRUPT" }], bonusWallets: [] }]) {
      const { reading, resolve } = await read();
      resolve(answer);
      await reading;
    }
    await adapter.getAccountQuota({ refresh: true, expectedRevision: "another" });
    await adapter.getAccountQuota({ refresh: false, expectedRevision: known.revision });
  });

  it("notices another account and another host while it reads", async () => {
    const { adapter, read, ready, handlers } = await start();
    await ready();
    const switched = await read();
    await writeFile(path.join(root, "dsh-home", "config.yaml"), "providers:\n  deepseek-official:\n    apiKey: example-key\n");
    switched.resolve(BALANCE);
    await switched.reading;
    await ready();
    const lost = await read();
    handlers().onDisconnect(new Error("the socket closed"));
    lost.reject(new Error("the socket closed"));
    await lost.reading;
    await handlers().onReconnect({ reason: "transport" });
    await adapter.getAccountQuota({ refresh: false });
  });

  it("is destroyed while it reads", async () => {
    const { adapter, read, ready } = await start();
    await ready();
    const { reading, resolve } = await read();
    await adapter.destroy();
    resolve(BALANCE);
    await reading;
    await adapter.getAccountQuota({ refresh: true });
    await adapter.getAccountQuota({ refresh: false });
  });
});
