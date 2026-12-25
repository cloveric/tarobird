// Records `/restart` and `/bg`: what they answer, log and ask, with a scripted
// Bridge and process group. Run with
// `npx tsx bot-worker/vectors/commands-process.ts`; replayed by
// crates/core/src/restart_command/tests.rs and commands/tests/bg.rs.
import { existsSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { loadCommands, pick, random } from "./commands-lib.js";

type Json = any;
/** What the Bridge does before it answers. */
type Step = { bound: true } | { ask: number } | { stop: true } | { cancel: true };
type Restart = { message?: Json; locale: "zh" | "en" | "ja"; engine: string; supported: boolean; busy?: true; bound?: boolean | null; running?: true;
  tasks?: Json[]; decision?: Json; stopped?: Json; steps: Step[]; result: Json };

const stubs: Json = (globalThis as Json).stubs = {};
const { commands: restart } = await loadCommands({ "core/card-actions": ["requestCoreApproval"] }, "restart-command");
const { commands } = await loadCommands({ "runtime/background-processes": ["listInstanceProcessGroup", "killInstanceGroupProcess", "killInstanceGroupOrphans"] });
const { createCoreServiceRuntime } = await import("../../src/core/runtime.js");
const { withChannelProfile } = await import("../../src/core/channel-profile.js");
const plain = (value: unknown): Json => value === undefined ? null : JSON.parse(JSON.stringify(value, (_, inner) => typeof inner === "function" ? "<function>" : inner instanceof AbortSignal ? "<signal>" : inner));

async function runRestart(scenario: Restart) {
  const state = realpathSync(mkdtempSync(join(tmpdir(), "commands-restart-")));
  writeFileSync(join(state, "config.json"), JSON.stringify({ engine: scenario.engine }));
  const log: Json[] = [];
  const note = (...entry: unknown[]) => { log.push(entry.map(plain)); };
  const message: Json = { messageId: "msg-1", chatId: "conv-1", senderId: "user-1", bridgeChatId: 1001, bridgeAccessChatId: 1001, bridgeUserId: 2001, bridgeChatType: "private",
    conversationKey: "gateway:conv-1", accessConversationKey: "gateway:conv-1", text: "/restart", mentions: [], attachments: [], ...scenario.message };
  const key = message.conversationKey;
  const runtime = createCoreServiceRuntime();
  const turn = { abortController: new AbortController() };
  if (scenario.running) runtime.activeRuns.set(key, turn as Json);
  if (scenario.busy) runtime.chatQueue.pause(key);
  stubs.requestCoreApproval = async ({ channel: _, bridge: __, runtime: ___, stateDir: ____, bridgeChatType, request, ...rest }: Json) => {
    note("ask", { group: bridgeChatType === "group", request, ...rest });
    const question = request.toolInput.questions[0];
    const decision = scenario.decision;
    if (decision.throw) throw new Error(decision.throw);
    return decision.option === undefined ? decision : { behavior: "allow", updatedInput: { answers: { [question.question]: question.options[decision.option]?.label ?? "odd" } } };
  };
  const bridge = {
    ...(scenario.supported ? {} : { supportsConversationRestart: () => false }),
    stopBackgroundWork: async (input: Json) => { note("stop work", input); if (scenario.stopped?.throw) throw new Error(scenario.stopped.throw); return scenario.stopped; },
    restartConversationSession: async (input: Json) => {
      note("restart", input, Boolean(runtime.chatQueue.pausedUntil(key)));
      for (const step of scenario.steps) {
        if ("bound" in step) note("bound", await input.isCurrentBinding());
        else if ("ask" in step) note("answer", await input.confirm((scenario.tasks ?? []).slice(0, step.ask)));
        else if ("stop" in step) { const stopping = input.onStopping(); note("stopping", turn.abortController.signal.aborted); await stopping; note("stopped"); }
        else { runtime.chatQueue.abortPauses(chat => chat === key); note("cancelled", input.signal.aborted); }
      }
      if (scenario.result.throw) throw new Error(scenario.result.throw);
      return scenario.result;
    },
  };
  const channel = {
    profile: "gateway",
    ...(scenario.bound === null ? {} : { canSteerConversation: async () => scenario.bound ?? true }),
    releaseMessageAdmission: () => note("release"),
    send: async (to: string, body: Json, options: Json) => { note("send", to, body, options.replyTo, options.replyInThread, Boolean(runtime.chatQueue.pausedUntil(key))); return { messageId: "sent" }; },
  };
  await withChannelProfile("gateway", () => restart.handleCoreRestart!({ channel, bridge, runtime, stateDir: state }, message, scenario.locale));
  const paused = Boolean(runtime.chatQueue.pausedUntil(key));
  const timeline = join(state, "timeline.log.jsonl");
  const events = existsSync(timeline) ? readFileSync(timeline, "utf8").split("\n").filter(Boolean).map(line => { const { timestamp: _, ...event } = JSON.parse(line); return event; }) : [];
  rmSync(state, { recursive: true, force: true });
  return { ...scenario, log, events, paused };
}

const group = { chatId: "room-1", bridgeChatId: 3001, bridgeAccessChatId: 3002, bridgeChatType: "group", conversationKey: "gateway:room-1", threadId: "thread-1" };
const results = ["closed", "not_running", "exit_unconfirmed", "busy", "unsupported", "no_session", "binding_changed", "shared_session", "cancelled", "failed"];
const labels = ["整理资料", "  line\none\ttwo  ", "a*b_c`d[e]<f>\\g", "长".repeat(150), "😀".repeat(70), "", "x".repeat(119) + "😀", "plain", "nine", "ten", "eleven", "twelve"];
const tasks = labels.map((label, index) => ({ id: `task-${index}`, label, kind: "shell", mode: "background", status: "running", canStop: true, updatedAt: 1 }));
const decisions = [{ option: 0 }, { option: 1 }, { option: 5 }, { behavior: "deny" }, { behavior: "allow" }, { behavior: "allow", updatedInput: { answers: "odd" } }, { behavior: "allow", updatedInput: "odd" }, { throw: "card broke" }];
const restarts: Restart[] = [];
for (const locale of ["zh", "en", "ja"] as const) {
  const usual = (more: Partial<Restart>): Restart => ({ locale, engine: pick(["claude", "codex", "deepseek", "kimi"]), supported: true, steps: [], result: "closed", ...(random(3) ? {} : { message: group }), ...more });
  for (const result of [...results, { throw: "engine broke" }]) for (const steps of [[], [{ stop: true }], [{ cancel: true }], [{ stop: true }, { cancel: true }]] as Step[][]) restarts.push(usual({ result, steps, stopped: pick([{ stopped: true }, { stopped: false, summary: "still running" }, { throw: "stop broke" }]), ...(random(2) ? { running: true } : {}) }));
  for (const decision of decisions) for (const count of [1, 3, 10, 12]) restarts.push(usual({ decision, tasks: random(2) ? tasks : [...tasks].reverse(), steps: [{ bound: true }, { ask: count }] }));
  for (const bound of [true, false, null]) restarts.push(usual({ bound, steps: [{ bound: true }] }));
  restarts.push(usual({ supported: false }), usual({ busy: true }), usual({ supported: false, busy: true }));
}

const process = (pid: number, more: Json = {}) => ({ pid, ppid: 1, rssMb: 100, etime: "01:02:03", command: "/usr/bin/engine --stdio", role: "engine", ...more });
const groups = [null, [], [process(69560, { role: "orphan", rssMb: 2846, command: "bun test " + "很长的参数 ".repeat(12) }), process(66606), process(7, { role: "child", etime: "3-04:05:06", command: "x".repeat(70) }), process(8, { command: "x".repeat(66) + "😀😀😀" })], Array.from({ length: 17 }, (_, index) => process(1000 + index, { role: pick(["engine", "child", "orphan"]) }))];
const texts = ["/bg", "/BG list", "/bg ls", "/bg kill 69560", "/bg kill 0069560", "/bg kill 99999999999", "/bg kill 1e3", "/bg kill", "/bg kill x", "/bg killall", "/bg kill all", "/bg whatever", "/bg list now", "/bgx", " /bg", "/bg@bot", "hello"];
const bg = [];
// What the three functions answer, by the number of the group.
const outcomes = ["killed", "not-in-group", "is-service", "unsupported"], orphans = [null, [], [69560], [69560, 7]];
for (const locale of ["zh", "en", "ja"]) for (const text of texts) for (const [index, list] of groups.entries()) {
  const calls: Json[] = [];
  Object.assign(stubs, {
    listInstanceProcessGroup: async () => { calls.push(["list"]); return list; },
    killInstanceGroupProcess: async (pid: number) => {
      // No process has such a number; Rust does not even ask.
      if (pid > 0xffffffff) return { killed: false, reason: "not-in-group" };
      calls.push(["kill", pid]); return { killed: index === 0, reason: index === 0 ? "ok" : outcomes[index] };
    },
    killInstanceGroupOrphans: async () => { calls.push(["orphans"]); return orphans[index] ? { killedPids: orphans[index] } : { killedPids: [], unsupported: true }; },
  });
  bg.push({ locale, text, group: index, answer: await commands.handleCoreBgCommandText!(text, locale) ?? null, calls });
}

/** Rust drops half of a pair that a cut left behind. */
const whole = (value: Json) => JSON.stringify(value).replace(/\\ud[89a-f][0-9a-f]{2}/g, "");
const recorded = [];
for (const scenario of restarts) recorded.push(await runRestart(scenario));
writeFileSync(new URL("./commands-process.json", import.meta.url), `{"restart":[\n${recorded.map(whole).join(",\n")}\n],"groups":${JSON.stringify(groups.map((list, index) => ({ list, outcome: outcomes[index], orphans: orphans[index] })))},"bg":[\n${bg.map(whole).join(",\n")}\n]}\n`);
console.log(`${recorded.length} restarts, ${bg.length} /bg texts`);
