// Records the pursuit of a goal beside the ordinary turns of its
// conversation: every call to the Bridge, the run card and the approvals in
// their order, and what the slot of the conversation holds in the end. Run with
// `npx tsx bot-worker/vectors/commands-goal.ts`; replayed by
// crates/core/src/commands/tests/goal_vectors.rs.
import { existsSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { loadCommands, pick, random } from "./commands-lib.js";

type Json = any;
/** What the engine does while it pursues a goal, one step after the other. */
type Step =
  | { event: Json } | { approval: string; signal?: boolean }
  /** `/stop`: aborts what holds the slot. */
  | { stop: true }
  /** A second command; the engine goes on when it has a card (`card`) or has answered. */
  | { command: string; until: "card" | "answer" };
type Watch = { steps: Step[]; untilAborted?: boolean; result: Json };
type Scenario = {
  config: Json; session?: Json; message?: Json; command: string;
  /** Before the queue of the conversation; the values of `canSteerConversation`. */
  steer?: boolean[];
  goals: Json[]; updated?: Json; cleared?: Json; approved?: Json;
  /** What holds the slot before: an ordinary turn, a stopped one, or a pursuit with one. */
  slot?: "turn" | "stopped" | "goal" | "goal+turn";
  card?: { none?: true; resolve?: string; interrupt?: string; finish?: string }; ask?: string;
  watches: Watch[];
};

const home = realpathSync(mkdtempSync(join(tmpdir(), "commands-home-")));
for (const name of ["HOME", "USERPROFILE", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "KIMI_CODE_HOME"]) process.env[name] = home;
for (const name of Object.keys(process.env)) if (/^(?:CCTB_|TAROBOT_|LARK_)/.test(name)) delete process.env[name];

const { commands } = await loadCommands({ "core/delivery": ["deliverCoreUserInputRequest"] });
const { CoreGoalRunController } = await import("../../src/core/bus.js");
const { normalizeAsyncUserInput } = await import("../../src/core/async-user-input.js");
const { createCoreServiceRuntime } = await import("../../src/core/runtime.js");
const { withChannelProfile } = await import("../../src/core/channel-profile.js");

const plain = (value: unknown): Json => value === undefined ? null : JSON.parse(JSON.stringify(value, (_, inner) => typeof inner === "function" ? "<function>" : inner instanceof AbortSignal ? "<signal>" : inner));
const pause = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms));

async function run(scenario: Scenario) {
  const state = realpathSync(mkdtempSync(join(tmpdir(), "commands-goal-")));
  writeFileSync(join(state, "config.json"), JSON.stringify(scenario.config));
  if (scenario.session) writeFileSync(join(state, "session.json"), JSON.stringify(scenario.session));
  const log: Json[] = [];
  const note = (...entry: unknown[]) => { log.push(entry.map(plain)); };
  const has = async (name: string, count: number) => { for (let i = 0; log.filter(entry => entry[0] === name).length < count; i += 1) { if (i > 2000) throw new Error(`no ${name} ${count} in ${JSON.stringify(scenario)}: ${JSON.stringify(log)}`); await pause(1); } };
  const fail = (value: Json) => { if (value?.throw) throw new Error(value.throw); return value; };

  (globalThis as Json).stubs = { deliverCoreUserInputRequest: async ({ channel: _, runtime: __, bridgeChatType, ...rest }: Json) => { note("ask", { group: bridgeChatType === "group", ...rest, toolInput: normalizeAsyncUserInput(rest.toolInput, rest.locale) }); if (scenario.ask) throw new Error(scenario.ask); } };
  const runtime = createCoreServiceRuntime();
  const message: Json = { messageId: "msg-1", chatId: "conv-1", senderId: "user-1", bridgeChatId: 1001, bridgeAccessChatId: 1001, bridgeUserId: 2001, bridgeChatType: "private",
    conversationKey: "gateway:conv-1", accessConversationKey: "gateway:conv-1", mentions: [], attachments: [], ...scenario.message };
  const key = message.conversationKey;
  const turn: Json = { abortController: new AbortController() }, before: Json = { abortController: new CoreGoalRunController(), goalWatch: true };
  if (scenario.slot === "stopped") turn.abortController.abort();
  if (scenario.slot === "goal+turn") before.abortController.attachConcurrentTurn(turn);
  if (scenario.slot) runtime.activeRuns.set(key, scenario.slot.startsWith("goal") ? before : turn);
  const pursuits: Json[] = [];
  const holder = () => { const active = runtime.activeRuns.get(key); return !active ? null : active === turn ? "turn" : active === before ? "before" : `pursuit ${pursuits.indexOf(active.abortController.signal)}`; };

  let goals = 0, watches = 0, cards = 0, running = 0;
  const steers = [...(scenario.steer ?? [])];
  const answer = async (text: string) => {
    const normalized: Json = { ...message, text };
    running += 1;
    try {
      const handled = await withChannelProfile("gateway", () => scenario.steer ? commands.tryHandleCoreGoalControlBeforeQueue!(input, normalized, text) : commands.handleCoreSimpleCommand!(input, normalized, text));
      note("answered", text, handled);
    } catch (error) { note("failed", text, (error as Error).message); }
    finally { running -= 1; }
  };
  const bridge = {
    getThreadGoal: async (scope: Json) => { note("get", scope); const goal = scenario.goals[Math.min(goals, scenario.goals.length - 1)]; goals += 1; return { goal: fail(goal) }; },
    setThreadGoal: async (scope: Json) => { note("set", scope); return { goal: scenario.updated ?? null }; },
    updateThreadGoal: async (scope: Json) => { note("update", scope); return { goal: fail(scenario.updated) ?? null }; },
    clearThreadGoal: async (scope: Json) => { note("clear", scope); return { cleared: Boolean(fail(scenario.cleared)) }; },
    watchThreadGoal: async (request: Json) => {
      const { onEngineEvent, onApprovalRequest, abortSignal, ...asked } = request;
      const number = watches; watches += 1;
      note("watch", number, asked);
      const watch = scenario.watches[Math.min(number, scenario.watches.length - 1)]!;
      for (const step of watch.steps) {
        await pause(2);
        if ("event" in step) void onEngineEvent(step.event);
        else if ("approval" in step) {
          const decision = await onApprovalRequest({ engine: "codex", toolName: step.approval, toolInput: {}, ...(step.signal ? { abortSignal: new AbortController().signal } : {}) }).catch((error: Error) => ({ error: error.message }));
          note("decided", decision);
        } else if ("stop" in step) { note("stop"); runtime.activeRuns.get(key)?.abortController.abort(); }
        else if (step.until === "card") { const shown = cards; void answer(step.command); await has("card", shown + 1); }
        else await answer(step.command);
      }
      await pause(2);
      if (watch.untilAborted && !abortSignal.aborted) await new Promise(resolve => abortSignal.addEventListener("abort", resolve, { once: true }));
      note("watched", number, abortSignal.aborted);
      return fail(watch.result);
    },
  };
  const card = (number: number) => {
    const fails = new Set<string>();
    const shown = (name: "interrupt" | "finish") => { const error = scenario.card?.[name]; if (error && !fails.has(name)) { fails.add(name); throw new Error(error); } };
    return {
      apply: async (event: Json) => { note("apply", number, event); },
      setPhase: (phase: string) => note("phase", number, phase),
      setGoalObjective: (objective: string) => note("objective", number, objective),
      resolveFinalText: (text: string) => { note("resolve", number, text); return scenario.card?.resolve ?? ""; },
      interrupt: async (text?: string) => { note("interrupt", number, text, holder()); shown("interrupt"); },
      finish: async (text: string) => { note("finish", number, text, holder()); shown("finish"); return { shown: true, reason: "fit" }; },
      fail: async (text: string) => { note("fail", number, text, holder()); return "error"; },
    };
  };
  const input: Json = {
    stateDir: state, runtime, bridge,
    channel: { profile: "gateway", send: async (_: string, body: Json, options: Json) => { note("send", body, options?.replyTo, options?.replyInThread ?? false); return { messageId: "sent" }; }, updateCard: async () => {}, recallMessage: async () => {}, recordTurnOutcome: (outcome: Json) => { note("outcome", outcome); }, canSteerConversation: async () => { const value = steers.length > 1 ? steers.shift()! : steers[0] ?? true; note("steer", value); return value; }, groupWorkspaces: async () => [] },
    requestApproval: async ({ channel: _, runtime: __, bridgeChatType, request, ...rest }: Json) => { note("approval", { group: bridgeChatType === "group", toolName: request.toolName, own: rest.abortSignal === request.abortSignal, ...rest }); return fail(scenario.approved ?? { behavior: "allow", scope: "once" }); },
    createRunCard: async ({ channel: _, bridgeChatType, abortSignal, ...rest }: Json) => {
      note("card", { group: bridgeChatType === "group", ...rest }); cards += 1;
      if (scenario.card?.none) return undefined;
      pursuits.push(abortSignal); return card(pursuits.length - 1);
    },
  };

  await answer(scenario.command);
  // Everything has ended when nothing runs and nothing happens for a while.
  for (let seen = -1, quiet = 0; quiet < 12; quiet = seen === log.length && !running && log.filter(entry => entry[0] === "watched").length === watches ? quiet + 1 : 0) { seen = log.length; await pause(2); }
  const timeline = join(state, "timeline.log.jsonl");
  const events = existsSync(timeline) ? readFileSync(timeline, "utf8").split("\n").filter(Boolean).map(line => { const { timestamp: _, ...event } = JSON.parse(line); if (event.metadata) { delete event.metadata.durationMs; if (event.metadata.error) event.metadata.error = event.metadata.error.split("\n")[0]; } return event; }) : [];
  const end = {
    slot: holder(), concurrent: runtime.concurrentRuns.get(key)?.size ?? 0, turnStopped: turn.abortController.signal.aborted, beforeStopped: before.abortController.signal.aborted,
    pursuitsStopped: pursuits.map(signal => signal.aborted),
  };
  rmSync(state, { recursive: true, force: true });
  return { ...scenario, log, events, end };
}

const goal = (status: string, more: Json = {}) => ({ threadId: "native-1", objective: "Saved objective", status, tokenBudget: 1000, tokensUsed: 42, timeUsedSeconds: 3, createdAt: 1, updatedAt: 2, ...more });
const session = { event: { type: "session", sessionId: "native-1" } }, silent = { event: { type: "session" } };
const text = (text: string) => ({ event: { type: "result", text } });
const question = { event: { type: "user_input_request", toolName: "AskUserQuestion", toolInput: { questions: [{ question: "Which one?" }] }, requestId: "ask-1", sessionId: "native-1" } };
const engines = ["codex", "omp", "deepseek", "custom-acp"];
const results = ["paused", "blocked", "usageLimited", "budgetLimited", "complete", "active"].map(status => ({ goal: goal(status) }));
const group = { chatId: "room-1", bridgeChatId: 3001, bridgeAccessChatId: 3002, bridgeChatType: "group", conversationKey: "gateway:room-1", threadId: "thread-1" };

const scenarios: Scenario[] = [];
const commandsOf = ["/goal New task", "/goal --budget 20k New task", "/goal resume"];
for (const engine of engines) for (const command of commandsOf) {
  const usual = (more: Partial<Scenario>): Scenario => ({ config: { engine, locale: pick(["zh", "en", "ja"]), ...(random(3) ? {} : { elementStream: false }), ...(random(3) ? {} : { workspacePath: "/work/project" }) }, command, goals: [goal(pick(["paused", "active", "blocked"]))], watches: [{ steps: [session], result: { goal: goal("complete") } }], ...(random(3) ? {} : { message: group }), ...more });
  // How it ends, with and without an answer.
  for (const result of [...results, { goal: null }, { goal: null, sessionId: "native-2" }, { throw: "engine broke" }]) for (const [steps, resolve] of [[[session], ""], [[session, text("  The answer ")], "narration"], [[silent, text(" ")], " narration "], [[], ""]] as const) {
    scenarios.push(usual({ watches: [{ steps: [...steps], result }], card: { resolve } }));
  }
  // Who held the slot, and `/stop` during the pursuit.
  for (const slot of [undefined, "turn", "stopped", "goal", "goal+turn"] as const) for (const steps of [[session], [session, { stop: true }], [{ stop: true }], [session, { stop: true }, { stop: true }]] as Step[][]) for (const result of [{ goal: goal("active") }, { throw: "aborted" }, { goal: goal("complete"), sessionId: "native-3" }]) {
    scenarios.push(usual({ slot, watches: [{ steps, result }], ...(random(4) ? {} : { cleared: { throw: "clear broke" } }) }));
  }
  // Questions and approvals.
  for (const steps of [[session, question], [question, session], [session, { approval: "Bash" }, text("ok")], [session, { approval: "AskUserQuestion", signal: true }]] as Step[][]) {
    scenarios.push(usual({ watches: [{ steps, result: { goal: goal("complete") } }] }), usual({ watches: [{ steps, result: { goal: goal("complete") } }], ask: "form broke", approved: { throw: "approval broke" } }));
  }
  // The card itself fails, or there is none.
  for (const card of [{ interrupt: "card broke" }, { finish: "card broke" }]) for (const steps of [[session], [session, { stop: true }]] as Step[][]) for (const status of ["complete", "paused"]) scenarios.push(usual({ card, watches: [{ steps, result: { goal: goal(status) } }] }));
  for (const updated of [goal("active"), null]) scenarios.push(usual({ card: { none: true }, updated }), usual({ card: { none: true }, updated, slot: "goal+turn" }));
  // A second command while the first pursuit works.
  // Only Codex and OMP know pause, resume and edit; elsewhere they are new objectives, which wait for the pursuit to end.
  const known = engine === "codex" || engine === "omp" ? "answer" : "card";
  for (const second of [{ command: "/goal Second task", until: "card" }, { command: "/goal clear", until: "answer" }, { command: "/goal pause", until: known }, { command: "/goal resume", until: known }, { command: "/goal edit Other words", until: known }, { command: "/goal", until: "answer" }] as const) for (const slot of [undefined, "turn"] as const) for (const untilAborted of second.command === "/goal Second task" ? [false, true] : [false]) {
    scenarios.push(usual({ slot, cleared: true, updated: goal("active", { objective: "Shown objective" }), watches: [{ steps: [session, second], untilAborted, result: { goal: goal(pick(["paused", "complete"])) } }, { steps: [session, text("second answer")], result: { goal: goal("complete") } }] }));
  }
}
// Controls before the queue of the conversation.
const saved = (resume: Json) => ({ schemaVersion: 1, chats: [{ telegramChatId: 1001, conversationKey: "gateway:conv-1", codexSessionId: "native-1", status: "idle", updatedAt: "2024-05-01T10:00:00.000Z", ...resume }] });
for (const engine of ["codex", "omp", "claude", "deepseek", "kimi"]) for (const command of ["/goal", "/goal status", "/goal pause", "/goal resume", "/goal clear", "/goal edit", "/goal edit New words", "/goal edit --budget 5k", "/goal pause extra", "/goal New task", "/model", "ordinary text"]) for (const steer of [[true], [false], [true, false], [true, true, false]]) {
  if (engine !== "codex" && engine !== "omp" && steer.length > 1) continue;
  scenarios.push({ config: { engine, locale: pick(["zh", "en", "ja"]), ...(random(2) ? {} : { workspacePath: "/work/project" }), ...(random(3) ? {} : { resume: { sessionId: "old", dirName: "-old", workspacePath: "/work/old" } }) }, ...(random(2) ? { session: saved(random(2) ? { resume: { sessionId: "native-1", dirName: "-new", workspacePath: "/work/new" } } : {}) } : {}),
    command, steer, goals: [random(5) ? goal("active") : null], updated: goal("paused"), cleared: true, watches: [{ steps: [session], result: { goal: goal("complete") } }], ...(random(2) ? { slot: "turn" } : {}) });
}

const recorded = [];
for (const scenario of scenarios) recorded.push(await run(scenario));
rmSync(home, { recursive: true, force: true });
writeFileSync(new URL("./commands-goal.json", import.meta.url), `[\n${recorded.map(one => JSON.stringify(one)).join(",\n")}\n]\n`);
console.log(`${recorded.length} scenarios, ${recorded.reduce((sum, one) => sum + one.log.length, 0)} log lines, ${recorded.filter(one => one.log.some((entry: Json) => entry[0] === "failed")).length} failures`);
