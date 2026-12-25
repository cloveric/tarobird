// What the live card of a run sends to its channel, and when, from the real
// TypeScript controller: random runs with splits, steers, stops, slow and
// failing channels and every way a run can end. For
// crates/core/tests/run_card_vectors.rs. Run: npx tsx bot-worker/vectors/run-card.ts
import { writeFileSync } from "node:fs";
import path from "node:path";

import { cardText, clean, clock, digest, int, pick, random, resetClock, runClock, sleep, splitsCharacter, WALL, type Next } from "./run-card-lib.js";
import type { EngineStreamEvent } from "../../src/codex/adapter.js";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { createCoreRunCardController, type CoreRunCardController } from "../../src/core/message-handler.js";
import type { CoreChannelLike } from "../../src/core/types.js";

type Step = { op: string; wait: number; wait_done?: boolean } & Record<string, unknown>;
type Options = {
  group: boolean; groupDiscussion: boolean; teamworkInput: boolean; replyTo?: string; replyInThread: boolean; locale: "zh" | "en" | "ja"; goalObjective?: string;
  existing?: "managed" | "inline"; settledByDeliveryAck: boolean; abortFirst: boolean;
};
type Answer = { ms: number; error?: string };
/** Texts go out beside the chain of card updates, so they have answers of their own. */
type Script = { options: Options; answers: Answer[]; textAnswers: Answer[]; steps: Step[] };

const sentences = [
  "I read the configuration first.", "The tests are green now.", "先看一下配置文件，然后修改。", "結果を確認しました。", "Two files changed", " and one was added.", "\n\n", "\n", "## Summary\n\n- done\n", "Ready 🎉", "`npm test` passes.",
  "ok", "在跑了", "[send-file:/tmp/report.pdf]", "[send-file:", "```file:notes.md\n# Notes\n```", "\ue200cite\ue202turn0search1\ue201", "\ue200cite\ue202turn9", " ", "word ".repeat(40), "长文本。".repeat(30), "<!-- GOAL_COMPLETE -->",
];
const anchor = (next: Next) => pick(next, [undefined, undefined, { afterMessageId: "msg-u1" }, { afterActionId: `act-${int(next, 1, 3)}` }, { afterClientMsg: { userId: "u1", requestId: `r${int(next, 1, 4)}` } }, {}]);

function event(next: Next, said: string[][]): EngineStreamEvent {
  const roll = next(), id = `call-${int(next, 1, 6)}`;
  if (roll < 0.5) { const text = pick(next, sentences); said.at(-1)!.push(text); return { type: "assistant_text", text, ...(next() < 0.85 ? { delta: true } : {}) } as EngineStreamEvent; }
  if (roll < 0.6) return { type: "thinking", text: pick(next, sentences), delta: next() < 0.8 } as EngineStreamEvent;
  if (roll < 0.7) return { type: "tool_use", toolName: pick(next, ["Bash", "Read", "AskUserQuestion", "request_user_input_async"]), toolInput: { command: "npm test" }, toolUseId: id } as EngineStreamEvent;
  if (roll < 0.8) return { type: "tool_result", toolUseId: id, output: pick(next, sentences), ...(next() < 0.3 ? { sources: [{ url: "https://example.com/a", title: "A page", refId: "turn0search1" }] } : {}) } as EngineStreamEvent;
  return pick(next, [
    { type: "plan_update", todos: [{ content: "Step", status: pick(next, ["pending", "completed"]) }], ...(next() < 0.5 ? { continuation: true } : {}) }, { type: "tool_progress", toolUseId: id, text: "line\n", delta: true },
    { type: "scoped", scope: { id: "agent-1", kind: "subagent" }, origin: "bound", event: { type: "assistant_text", text: "child", delta: true } }, { type: "engine_retry", status: "waiting", attempt: 1, reason: "capacity", delayMs: 1500 },
    { type: "context_compaction", id: "c1", status: pick(next, ["started", "completed"]) }, { type: "background_task_started", taskId: "t1", description: "Long build" }, { type: "session", sessionId: "s-1" }, { type: "permission_request", toolName: "Bash", toolInput: { command: "ls" } },
    { type: "permission_request", toolName: "AskUserQuestion", toolInput: { questions: [] }, ...(next() < 0.7 ? { toolUseId: id } : {}) },
  ]) as EngineStreamEvent;
}

/** What engines give as their final text: the whole turn, the last part, or something else. */
function finalText(next: Next, said: string[][]): string {
  const segments = said.map((texts) => texts.join("")), last = segments.at(-1)!;
  return pick(next, [segments.join(""), segments.join("\n\n"), segments.join("\n"), last, `${segments.join("\n\n")} More.`, `${segments.slice(0, -1).join("\n")}\nA new end.`, "在跑了。", "", "A different answer.", "Done [send-file:/tmp/a.txt]", said.at(-1)!.at(-1) ?? "Fine."]);
}

function script(seed: number): Script {
  const next = random(seed), troubled = next() < 0.45, slow = next() < 0.4;
  const options: Options = {
    group: next() < 0.4, groupDiscussion: next() < 0.2, teamworkInput: next() < 0.3, ...(next() < 0.6 ? { replyTo: "msg-1" } : {}), replyInThread: next() < 0.3, locale: pick(next, ["zh", "en", "ja"]), ...(next() < 0.2 ? { goalObjective: pick(next, [" Ship it ", " "]) } : {}),
    ...(next() < 0.3 ? { existing: pick(next, ["managed", "inline"] as const) } : {}), settledByDeliveryAck: next() < 0.4, abortFirst: next() < 0.03,
  };
  const failing = next() < 0.3 ? int(next, 0, 25) : -1;
  const answersFor = (count: number): Answer[] => Array.from({ length: count }, (_, index) => ({
    ms: next() < 0.1 ? 0 : slow ? int(next, 1, 400) : int(next, 1, 30),
    ...((troubled && next() < 0.35) || (failing >= 0 && index >= failing && index < failing + 14) ? { error: next() < 0.04 ? "gateway_stopped" : "busy" } : {}),
  }));
  const answers = answersFor(60), textAnswers = answersFor(4);
  const steps: Step[] = [], said: string[][] = [[]], splits = next() < 0.6;
  const wait = () => (next() < 0.35 ? 0 : next() < 0.8 ? int(next, 1, 40) : int(next, 40, 700));
  const add = (op: string, more: Record<string, unknown> = {}) => steps.push({ op, wait: steps.at(-1)?.wait_done ? wait() + 1 : wait(), ...more });
  const running = (count: number) => {
    for (let index = 0; index < count; index++) {
      const roll = next();
      if (roll < 0.82) add("apply", { event: event(next, said) });
      else if (roll < 0.86) add("phase", { phase: pick(next, ["waiting_approval", "waiting_answer", "working"]) });
      else if (roll < 0.9) add("steer", { input: { requestId: `r${int(next, 1, 4)}`, userId: "u1", targetId: "msg-1" } });
      else if (roll < 0.91) add("attempt");
      else if (roll < 0.92) add("goal", { objective: pick(next, ["New goal", ""]) });
      else if (roll < 0.93) add("abort");
      else if (splits) {
        add("split", { anchor: anchor(next), wait_done: next() < 0.4 }); said.push([]);
        if (next() < 0.2) add("settle", { wait_done: next() < 0.5 });
      }
    }
  };
  running(pick(next, [2, 6, 15, 40]));
  const files = () => (next() < 0.3 ? { fileMessageIds: ["file-1", "file-2"] } : {});
  const ends: (() => void)[] = [
    () => { if (next() < 0.7) add("apply", { event: { type: "result", text: finalText(next, said) } }); if (next() < 0.7) add("settle", { wait_done: true }); add("resolve", { text: finalText(next, said), scope: pick(next, [undefined, undefined, "turn", "segment"]), into: true }); add("delivery", { wait_done: next() < 0.7 }); if (next() < 0.2) add("abort"); add("finish", { goalTurnEnded: next() < 0.2, ...files(), wait_done: true }); },
    () => { add("resolve", { text: finalText(next, said), scope: pick(next, [undefined, "turn", "segment"]), into: next() < 0.7 }); add("finish", { text: finalText(next, said), ...files(), wait_done: true }); },
    () => add("finish", { text: finalText(next, said), ...files() }), () => { add("delivery", { text: finalText(next, said), wait_done: true }); add("failDelivery", { text: finalText(next, said), error: "The file could not be sent." }); },
    () => add("finishPartial", { text: finalText(next, said), error: "The engine stopped early." }), () => add("fail", { text: pick(next, ["engine failed: exit 1", "", "长错误".repeat(200)]) }), () => add("interrupt", { text: pick(next, [undefined, "已停止当前任务。", ""]) }), () => { add("abort"); add("interrupt"); },
    () => add("discard", { reason: pick(next, ["withdrawn", "not_admitted"]) }), () => add("idle", { minutes: pick(next, [15, 0.5]) }), () => add("limit", { minutes: pick(next, [90, 0.5]) }),
  ];
  pick(next, ends)();
  // Late events and further ends must not revive the card.
  if (next() < 0.5) running(int(next, 1, 4));
  if (next() < 0.2) { const plan = () => add("apply", { event: { type: "plan_update", todos: [{ content: "Step", status: pick(next, ["pending", "completed"]) }], continuation: true } }); plan(); if (next() < 0.5) plan(); }
  if (next() < 0.15) pick(next, ends)();
  return { options, answers, textAnswers, steps };
}

async function play({ options, answers, textAnswers, steps }: Script) {
  const calls: unknown[][] = [], ends: unknown[][] = [], abort = new AbortController();
  let messages = 0, tainted = false;
  const used = { card: 0, text: 0 };
  const answer = async (entry: unknown[]) => {
    const { ms, error } = (entry[2] === "markdown" ? textAnswers[used.text++] : answers[used.card++]) ?? { ms: 5 };
    calls.push([clock.now, ...entry]);
    if (ms) await sleep(ms);
    if (error) throw new Error(error);
  };
  // The original changes journal entries in place. A card sent again after the run ended meanwhile has the old
  // summary with the new entries; the port sends what was rendered. Such runs are left out.
  const journals = new WeakMap<object, string>();
  const shown = (card: Record<string, unknown>) => {
    const text = cardText(card), journal = text.slice(text.indexOf("\n")), run = card.appRun as object;
    tainted ||= splitsCharacter(card) || (journals.get(run) ?? journal) !== journal;
    journals.set(run, journal);
    return digest(text);
  };
  const channel = {
    profile: "gateway",
    async send(to: string, input: Record<string, unknown>, more?: { replyTo?: string; replyInThread?: boolean }) {
      const id = `sent-${++messages}`, [kind, value] = Object.entries(input)[0]!;
      await answer(["send", `${to} ${more?.replyTo ?? "-"} ${more?.replyInThread ? "thread" : "-"}`, kind, kind === "card" ? shown(value as Record<string, unknown>) : clean(value)]);
      return { messageId: id };
    },
    async updateCard(id: string, card: Record<string, unknown>, more?: { runPlanRefresh?: boolean }) { await answer(["update", id, more?.runPlanRefresh ? "plan" : "-", shown(card)]); },
    async recallMessage(id: string) { await answer(["recall", id]); },
  } as unknown as CoreChannelLike;
  if (options.abortFirst) abort.abort();
  let controller: CoreRunCardController | undefined, rejected: string | undefined;
  const handle = { messageId: "queued-1", cardId: "queued-1", sequence: 0, native: true };
  const { existing, group, abortFirst: _, ...rest } = options;
  const created = (async () => {
    try {
      controller = await createCoreRunCardController({
        ...rest, channel, chatId: "chat-1", conversationKey: "lark:chat-1", bridgeChatType: group ? "group" : "private", abortSignal: abort.signal,
        ...(existing ? { existingCard: { messageId: "queued-1", ...(existing === "managed" ? { handle } : {}) } } : {}),
      } as Parameters<typeof createCoreRunCardController>[0]);
    } catch (error) { rejected = (error as Error).message; }
  })();
  await runClock();
  await created;
  const start = clock.now;
  if (controller) {
    const card = controller;
    let resolved = "";
    const start: Record<string, (step: Step) => unknown> = {
      apply: (s) => card.apply(s.event as EngineStreamEvent), phase: (s) => card.setPhase!(s.phase as "working"), steer: (s) => card.markSteer!(s.input as never), attempt: () => card.beginAnswerAttempt(), goal: (s) => card.setGoalObjective!(s.objective as string), abort: () => abort.abort(),
      split: (s) => card.splitContinuation!(s.anchor as never), settle: () => card.settlePendingSplits!(), resolve: (s) => { const text = card.resolveFinalText(s.text as string, s.scope as "turn"); if (s.into) resolved = text; return text; },
      delivery: (s) => card.beginDelivery((s.text as string) ?? resolved), finish: (s) => card.finish((s.text as string) ?? resolved, { ...(s.goalTurnEnded ? { goalTurnEnded: true } : {}), ...(s.fileMessageIds ? { fileMessageIds: s.fileMessageIds as string[] } : {}) }),
      failDelivery: (s) => card.failDelivery(s.text as string, s.error as string), finishPartial: (s) => card.finishPartial(s.text as string, s.error as string), fail: (s) => card.fail(s.text as string), interrupt: (s) => card.interrupt(s.text as string | undefined),
      discard: (s) => card.discard!(s.reason as "withdrawn"), idle: (s) => card.idleTimeout(s.minutes as number), limit: (s) => card.runtimeLimit(s.minutes as number),
    };
    void (async () => {
      for (const [index, step] of steps.entries()) {
        if (step.wait) await sleep(step.wait);
        const work = Promise.resolve(start[step.op]!(step)).then((value) => value ?? null, (error: Error) => ({ rejected: error.message })).then((value) => { if (step.op !== "apply" || value) ends.push([index, clock.now, clean(value)]); });
        if (step.wait_done) await work;
      }
      ends.push([steps.length, clock.now, card.isFinished!()]);
    })();
    await runClock();
  }
  answers.length = Math.min(answers.length, used.card); textAnswers.length = Math.min(textAnswers.length, used.text);
  return { valid: !clock.tie && !tainted, start, calls, ends: ends.sort((a, b) => (a[0] as number) - (b[0] as number)), created: controller ? "card" : rejected ?? "none" };
}

const total = Number(process.env.RUN_CARD_CASES ?? 400), base = Number(process.env.RUN_CARD_SEED ?? 1), only = process.env.RUN_CARD_ONLY;
const runs: unknown[] = [];
let skipped = 0;
await withChannelProfile("gateway", async () => {
  for (let seed = base * 1_000_000; runs.length < total; seed++) {
    if (only && Number(only) !== seed) { if (seed > Number(only)) break; continue; }
    resetClock();
    // Plain data only, as it would arrive in JSON.
    const input = JSON.parse(JSON.stringify(script(seed))) as Script, { valid, ...result } = await play(input);
    if (!valid) { skipped++; continue; }
    runs.push({ seed, ...input, ...result });
  }
});
writeFileSync(process.env.RUN_CARD_OUT ?? path.join(import.meta.dirname, "run-card.json"), `${JSON.stringify({ wall: WALL, runs })}\n`);
console.log(`${runs.length} runs, ${skipped} skipped, ${runs.reduce<number>((sum, run) => sum + (run as { calls: unknown[] }).calls.length, 0)} calls`);
