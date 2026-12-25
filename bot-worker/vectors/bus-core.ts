// Runs the handlers of src/core/bus.ts against a recording App channel and a
// scripted Bot, for crates/bus/tests/core_bus.rs.
// Run: npx tsx bot-worker/vectors/bus-core.ts
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { BusProtocolError } from "../../src/bus/bus-protocol.js";
import type { EngineStreamEvent } from "../../src/codex/adapter.js";
import { handleCoreAgentBusRun, handleCoreBoardCommand, handleCoreCrewWorkflow, handleCoreDelegationCommand, handleCoreMiniBusCommand, isCoreRunActive } from "../../src/core/bus.js";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { withPlatformPolicy } from "../../src/core/platform-policy.js";
import { normalizeCoreMessage } from "../../src/core/message-normalizer.js";
import { createCoreServiceRuntime } from "../../src/core/runtime.js";

const root = mkdtempSync(path.join(tmpdir(), "tb-bus-core-"));
interface Answer { to?: string; has?: string; text?: string; error?: { message: string; code?: string }; events?: EngineStreamEvent[]; approve?: true; stop?: true; stopRun?: true }
interface Step { run: "board" | "mini" | "delegation" | "crew" | "agent-bus"; text: string; group?: true; thread?: string; attachments?: true; answers?: Answer[]; agentBus?: object; instance?: string | null; observed?: true; aborted?: true; busy?: true; unbound?: true }
interface Scenario { name: string; config: object; steps: Step[]; refuse?: string }

const roles = { researcher: "r", analyst: "a", writer: "w", reviewer: "v" };
const bus = { peers: "*", secret: "s", parallel: ["peer"], chain: ["peer", "writer"], verifier: "peer" };
const crewBus = { ...bus, crew: { enabled: true, workflow: "research-report", coordinator: "owner", roles, maxResearchQuestions: 1, maxRevisionRounds: 0 } };
const ok: Answer = { text: "ok" };
const text = (value: string): EngineStreamEvent => ({ type: "assistant_text", text: value } as EngineStreamEvent);
const crewAnswers: Answer[] = [{ to: "owner", text: "1. One?" }, { to: "r", text: "Finding" }, { to: "a", text: "Analysis" }, { to: "w", text: "Draft" }, { to: "v", text: "VERDICT: PASS\nISSUES:\n- none" }];
const run = (mode: string, members: string[], more: object = {}) => ({ runId: "abr_1", workspaceId: "ab_1", mode, members, maxResearchQuestions: 1, maxRevisionRounds: 0, ...more });

const scenarios: Scenario[] = [];
for (const locale of ["zh", "en", "ja"]) scenarios.push({ name: `commands ${locale}`, config: { locale, bus: crewBus, timezone: "Asia/Shanghai" }, steps: [
  ...(["board", "mini", "delegation"] as const).flatMap(name => ["/status", "hello", ""].map((text): Step => ({ run: name, text }))),
  { run: "board", text: "/board add Draft plan" }, { run: "board", text: "/board show B1", group: true, thread: "th_1" }, { run: "board", text: "/board view b1" }, { run: "board", text: "/board show B9" }, { run: "board", text: "/board show" }, { run: "board", text: "/board plan x", answers: [{ text: "[]", approve: true }] },
  { run: "board", text: "/board assign B1 peer" }, { run: "board", text: "/board ready B1" }, { run: "board", text: "/KANBAN show B1 now" },
  { run: "mini", text: "/mini status" }, { run: "mini", text: "/mini here one", group: true, thread: "th_1" }, { run: "mini", text: "/mini here two", group: true, thread: "th_2" }, { run: "mini", text: "/mini status", group: true }, { run: "mini", text: "/mini fan together", group: true, answers: [{ text: "first" }, { text: "second" }] }, { run: "mini", text: "/mini verify two check", group: true, thread: "th_1", answers: [{ text: "first", approve: true }, { text: "second", approve: true }] },
  { run: "delegation", text: "/btw aside", answers: [{ text: "side", approve: true }] }, { run: "delegation", text: "/ask peer look", group: true, answers: [ok] }, { run: "delegation", text: "/fan look", thread: "th_1", group: true, answers: [{ to: "owner", text: "mine" }, { to: "peer", error: { message: "no", code: "timeout" } }] }, { run: "delegation", text: "/fan" }, { run: "delegation", text: "/verify look", instance: null, answers: [ok, ok] },
  { run: "crew", text: "Research it", answers: crewAnswers }, { run: "crew", text: "Research it", attachments: true, answers: crewAnswers }, { run: "crew", text: "Research it", instance: "other", answers: crewAnswers }, { run: "crew", text: "Research it", aborted: true, answers: crewAnswers },
] });
scenarios.push({ name: "stopped", config: { locale: "en", bus: crewBus }, steps: [
  { run: "delegation", text: "/btw aside", answers: [{ text: "late", stop: true }] }, { run: "delegation", text: "/fan look", answers: [{ to: "owner", text: "mine", stop: true }, { to: "peer", text: "theirs" }] }, { run: "delegation", text: "/chain look", answers: [{ to: "peer", text: "one", stop: true }, { to: "writer", text: "two" }] },
  { run: "mini", text: "/mini here one", group: true, thread: "th_1" }, { run: "mini", text: "/mini ask one x", group: true, answers: [{ text: "late", stop: true }] }, { run: "board", text: "/board plan x", answers: [{ text: "[]", stop: true }] },
  { run: "delegation", text: "/btw aside", busy: true, answers: [ok] }, { run: "delegation", text: "/btw aside", busy: true, answers: [{ text: "late", stop: true }] },
] });
scenarios.push({ name: "agent bus", config: { locale: "zh", bus }, steps: [
  { run: "agent-bus", text: "没有任务" },
  ...["fan", "chain", "verify", "ask"].flatMap((mode): Step[] => [{ run: "agent-bus", text: "  /研究\n$5 问题 ", agentBus: run(mode, ["peer"]), observed: true, answers: [{ to: "owner", text: "own" }, { to: "peer", text: "theirs" }] }, { run: "agent-bus", text: "x", agentBus: run(mode, ["peer"]), observed: true, answers: [{ to: "owner", text: "own" }, { to: "peer", error: { message: "gone", code: "connection_lost" } }] }]),
  { run: "agent-bus", text: "x", agentBus: run("ask", ["peer"]), answers: [ok] }, { run: "agent-bus", text: "x", agentBus: run("chain", ["peer", "writer"]), observed: true, answers: [{ to: "peer", text: "one", stopRun: true }, { to: "writer", text: "two" }] },
  { run: "agent-bus", text: "x", agentBus: run("fan", ["peer"]), observed: true, aborted: true, answers: [ok] }, { run: "agent-bus", text: "x", agentBus: run("ask", []), observed: true, answers: [ok] },
  { run: "agent-bus", text: " 研究 ", agentBus: run("crew", ["r", "a", "w", "v"]), observed: true, attachments: true, answers: crewAnswers }, { run: "agent-bus", text: "研究", agentBus: run("crew", ["r", "owner", "w", "r"]), group: true, thread: "th_1", answers: [{ to: "owner", has: "decompose", text: "1. One?", approve: true }, { to: "r", text: "VERDICT: PASS" }, { to: "owner", text: "mine" }, { to: "w", text: "Draft" }, { to: "r", text: "VERDICT: PASS" }] },
  { run: "agent-bus", text: "研究", agentBus: run("crew", ["r", "a", "w"]), observed: true, answers: crewAnswers }, { run: "agent-bus", text: "研究", agentBus: run("crew", ["r", "a", "", "v"]), observed: true, answers: crewAnswers }, { run: "agent-bus", text: "研究", agentBus: run("crew", ["r", "a", "w", "v"]), observed: true, answers: [{ to: "owner", text: "1. One?", stopRun: true }, ...crewAnswers.slice(1)] },
] });
scenarios.push({ name: "agent bus without a bus", config: { locale: "en" }, steps: [{ run: "agent-bus", text: "x", agentBus: run("ask", ["peer"]), observed: true, answers: [ok] }, { run: "agent-bus", text: "x", agentBus: run("crew", ["r", "a", "w", "v"]), observed: true, answers: crewAnswers }] });
scenarios.push({ name: "full, refused cards", config: { locale: "en", bus }, refuse: "card", steps: [{ run: "board", text: "/board add x" }, { run: "board", text: "/board show B1" }] });
for (const engine of ["omp", "codex"]) scenarios.push({ name: `side questions ${engine}`, config: { locale: "zh", engine, workspacePath: "/synthetic/ws" }, steps: [
  { run: "delegation", text: "/btw 我刚才说了什么？", answers: [{ text: "你说了蓝色。", events: [{ type: "assistant_text", text: "你说了", delta: true } as EngineStreamEvent] }] },
  { run: "delegation", text: "/btw first", unbound: true, group: true, thread: "th_1", answers: [ok] },
  { run: "delegation", text: "/btw fails", answers: [{ error: { message: "omp exited before answering btw" } }] }, { run: "delegation", text: "/btw stopped", answers: [{ text: "late", stop: true }] }, { run: "delegation", text: "/btw empty", answers: [{ text: " " }] },
] });
// What the crates tb-delivery, tb-cards and tb-runtime add.
const notice = (more: object) => ({ type: "task_notification", text: "Task result", status: "completed", taskId: "t1", ...more }) as EngineStreamEvent;
const eventsOf = (events: EngineStreamEvent[]): Answer[] => [{ text: "done", events }];
for (const locale of ["zh", "en"]) scenarios.push({ name: `full ${locale}`, config: { locale, bus }, steps: [
  { run: "board", text: "/board plan x", answers: eventsOf([text("thinking aloud")]) }, { run: "delegation", text: "/btw aside", answers: eventsOf([text("a"), { type: "assistant_text", text: "b", delta: true } as EngineStreamEvent, { type: "thinking", text: "c" } as EngineStreamEvent]) },
  { run: "delegation", text: "/btw file", answers: [{ text: "Here\n[send-file:/nowhere/missing.txt]" }] },
  { run: "delegation", text: "/btw 转写这段录音", answers: [ok] }, { run: "mini", text: "/mini here media", group: true, thread: "th_9" }, { run: "mini", text: "/mini ask media transcribe https://youtu.be/x", group: true, answers: [ok] },
  { run: "agent-bus", text: "x", agentBus: run("ask", ["peer"]), observed: true, answers: [{ text: "[send-file:/nowhere/missing.txt]" }] },
  { run: "agent-bus", text: "x", agentBus: run("ask", ["peer"]), observed: true, answers: [{ text: "# Title\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n<b>x</b>" }] },
  ...([{}, { origin: "bound" }, { origin: "unattributed" }, { status: "failed", origin: "bound", summary: "why" }, { text: "", reason: "no_result" }, { text: "", reason: "engine_exit", origin: "bound" }, { settlesCurrentTurn: true }, { suppressUserDelivery: true }, { origin: "bound", text: "[send-file:/nowhere/missing.txt]" }, { note: "review_timeout", status: undefined }].flatMap((more): Step[] => [
    { run: "delegation", text: "/btw x", group: true, thread: "th_1", answers: eventsOf([notice(more)]) }, { run: "board", text: "/board plan x", answers: [{ text: "[]", events: [notice(more)] }] }])),
  { run: "mini", text: "/mini here one", group: true, thread: "th_1" }, { run: "mini", text: "/mini ask one x", group: true, answers: eventsOf([{ type: "tool_use", toolName: "Bash", toolInput: { command: "ls" }, sessionId: "s1" } as EngineStreamEvent, { type: "session", sessionId: "s1" } as EngineStreamEvent, { type: "engine_retry", status: "waiting", attempt: 1, reason: "capacity", delayMs: 5 } as EngineStreamEvent, notice({ origin: "bound" })]) },
] });

const mask = (value: string) => value
  .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<uuid>")
  .replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z/g, "<time>")
  .replace(/("durationMs":\s*)\d+/g, "$10")
  .replace(/-(?:90071\d{11}|2\d{9})\b/g, "0");

async function play(scenario: Scenario): Promise<object> {
  const dir = path.join(mkdtempSync(path.join(root, "bot-")), "bot");
  mkdirSync(dir);
  writeFileSync(path.join(dir, "config.json"), JSON.stringify(scenario.config));
  const steps = [];
  for (const [index, step] of scenario.steps.entries()) {
    const log: unknown[] = [], left = [...step.answers ?? []], stopRun = new AbortController();
    if (step.aborted) stopRun.abort();
    let sent = 0;
    const channel = {
      profile: "gateway",
      send: async (to: string, content: Record<string, unknown>, options?: { replyTo?: string; replyInThread?: boolean }) => {
        if (scenario.refuse && scenario.refuse in content) { log.push(["refused", Object.keys(content)]); throw new Error("refused"); }
        log.push(["send", to, content, { ...(options?.replyTo ? { replyTo: options.replyTo } : {}), ...(options?.replyInThread ? { replyInThread: true } : {}) }]);
        return { messageId: `om_${++sent}` };
      },
      updateCard: async (id: string, card: unknown) => { log.push(["update", id, card]); },
    };
    const normalized = normalizeCoreMessage({ messageId: `om_in_${index}`, chatId: "chat_1", chatType: step.group ? "group" : "p2p", senderId: "ou_1", content: step.text, mentionedBot: true, ...(step.thread ? { threadId: step.thread } : {}), ...(step.agentBus ? { agentBus: step.agentBus } : {}),
      resources: step.attachments ? [{ type: "file", fileKey: "f1", fileName: "a.txt" }] : [], mentions: [], rawContentType: "text", createTime: 0 } as never, { requireMentionInGroup: false } as never)!;
    normalized.text = step.text;
    const answer = async (to: string, prompt: string, turn?: any) => {
      const found = left.findIndex(rule => (rule.to === undefined || rule.to === to) && (rule.has === undefined || prompt.includes(rule.has)));
      const rule = left[found];
      if (!rule) throw new Error(`no answer for ${to}`);
      left.splice(found, 1);
      for (const event of rule.events ?? []) await turn?.onEngineEvent?.(event);
      if (rule.approve) log.push(["approved", turn?.onApprovalRequest ? await turn.onApprovalRequest({ toolName: "Bash", toolInput: { command: "ls" } }) : null]);
      if (rule.stop) for (const active of [runtime.activeRuns.get(normalized.conversationKey), ...runtime.concurrentRuns.get(normalized.conversationKey) ?? []]) active?.abortController.abort();
      if (rule.stopRun) stopRun.abort();
      if (rule.error?.code) throw new BusProtocolError({ code: rule.error.code as "timeout", message: rule.error.message, retryable: false });
      if (rule.error) throw new Error(rule.error.message);
      return { text: rule.text! };
    };
    const runtime = createCoreServiceRuntime();
    const slot = () => { const active = runtime.activeRuns.get(normalized.conversationKey), others = [...runtime.concurrentRuns.get(normalized.conversationKey) ?? []]; return [Boolean(active), others.length, ...[active, ...others].map(item => Boolean(item && isCoreRunActive(runtime, normalized.conversationKey, item.abortController)))]; };
    runtime.busRuntime = {
      delegateToInstance: async input => { log.push(["delegate", { fromInstance: input.fromInstance, targetInstance: input.targetInstance, prompt: input.prompt, agentBusMemberIndex: input.agentBusMemberIndex ?? null, slot: slot() }]); return { success: true, fromInstance: input.targetInstance, text: (await answer(input.targetInstance, input.prompt)).text }; },
      ...(step.observed ? { agentBusRun: { signal: stopRun.signal, started: () => { log.push(["started"]); }, outcome: (outcome: string, detail?: string) => { log.push(["outcome", outcome, detail ?? null]); } } } : {}),
    } as never;
    if (step.busy) runtime.activeRuns.set(normalized.conversationKey, { abortController: new AbortController(), startedAt: 1 });
    const bridge = { handleAuthorizedMessage: async (turn: any) => {
      log.push(["turn", { chatId: turn.chatId, userId: turn.userId, chatType: turn.chatType, messageThreadId: turn.messageThreadId ?? null, conversationKey: turn.conversationKey ?? null, locale: turn.locale, text: turn.text, workspaceOverride: turn.workspaceOverride ?? null, sessionIdOverride: turn.sessionIdOverride ?? null,
        instructions: turn.instructions ?? null, turnInstructions: Boolean(turn.turnInstructions), abortSignal: Boolean(turn.abortSignal), onApprovalRequest: Boolean(turn.onApprovalRequest), onEngineEvent: Boolean(turn.onEngineEvent), slot: slot() }]);
      return await answer("owner", turn.text, turn);
    }, openSideSession: async (scope: any) => {
      log.push(["side", { chatId: scope.chatId, userId: scope.userId, chatType: scope.chatType, conversationKey: scope.conversationKey, workspaceOverride: scope.workspaceOverride ?? null, locale: scope.locale, abortSignal: Boolean(scope.abortSignal) }]);
      if (step.unbound) throw new Error("no_main_session");
      return { nativeId: "side", send: async (question: any) => { log.push(["asked", question.text]); return await answer("side", question.text, question); }, dispose: async () => { log.push(["disposed"]); } };
    } };
    const input = { channel, bridge, runtime, stateDir: dir, ...(step.instance === null ? {} : { instanceName: step.instance ?? "owner" }), requestApproval: async (approval: any) => {
      log.push(["approval", { chatId: approval.chatId, conversationKey: approval.conversationKey, bridgeChatType: approval.bridgeChatType, requesterUserId: approval.requesterUserId, replyTo: approval.replyTo, replyInThread: approval.replyInThread, locale: approval.locale, toolName: approval.request.toolName, aborted: approval.abortSignal.aborted }]);
      return { behavior: "deny" };
    } } as never;
    let out: unknown;
    try {
      if (step.run === "board") out = await handleCoreBoardCommand(input, normalized, step.text);
      else if (step.run === "mini") out = await handleCoreMiniBusCommand(input, normalized, step.text);
      else if (step.run === "delegation") out = await handleCoreDelegationCommand(input, normalized, step.text);
      else if (step.run === "crew") out = await handleCoreCrewWorkflow({ ...input as object, abortSignal: stopRun.signal } as never, normalized, step.text);
      else out = await handleCoreAgentBusRun(input, normalized, () => { log.push(["activated"]); return new AbortController(); });
    } catch (error) { out = { error: (error as Error).message }; }
    steps.push({ ...step, out, after: slot(), log: JSON.parse(mask(JSON.stringify(log).replaceAll(dir, "<dir>"))) });
  }
  const timeline = path.join(dir, "timeline.log.jsonl");
  return { ...scenario, steps, timeline: existsSync(timeline) ? mask(readFileSync(timeline, "utf8").replaceAll(dir, "<dir>")) : "" };
}

const results = [];
const policy = { instructions: (options: { engine?: string; claudeChrome?: boolean; timezone?: string; context?: string }) => `rules ${options.engine} ${options.claudeChrome} ${options.timezone} ${options.context}` };
for (const scenario of scenarios) results.push(await withChannelProfile("gateway", () => withPlatformPolicy(policy as never, () => play(scenario))));
writeFileSync(new URL("bus-core.json", import.meta.url).pathname, `[\n${results.map(result => JSON.stringify(result)).join(",\n")}\n]\n`);
rmSync(root, { recursive: true, force: true });
console.log(`${results.length} scenarios, ${results.reduce((sum, result) => sum + (result as Scenario).steps.length, 0)} steps`);
