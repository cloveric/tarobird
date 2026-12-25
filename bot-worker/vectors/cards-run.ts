// Run records and run cards of the real TypeScript after every event, for
// crates/cards/tests/run_cards.rs. Run: npx tsx bot-worker/vectors/cards-run.ts
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";

import type { EngineStreamEvent } from "../../src/codex/adapter.js";
import {
  applyCoreEngineEvent, cleanCardText, initialCoreRunState, markStreamTextBoundary, normalizeCoreMarkdown, renderCoreRunCard, renderCoreRunCardCompact, renderCoreRunCardMinimal,
  resolveCoreFinalAnswerText, retainedStreamProgress, streamTextCount, type CoreRunState,
} from "../../src/core/card-renderer.js";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { createRunRecord, recordRunEvent } from "../../src/core/run-record.js";
import type { Locale } from "../../src/runtime/locale.js";
import { clean, digest, event, int, pick, random, sorted, styles, text, whole, type Session, type Style } from "./cards-lib.js";

const NOW = 1_800_000_000_000;
Date.now = () => NOW;
process.env.HOME = "/home/tester";

/** What the tests of the original hand to the renderer: every event sequence and text of `tests/*.test.ts`. */
type TestRun = { locale: Locale; chatType?: "private" | "group" | null; groupDiscussion?: boolean | null; events: EngineStreamEvent[]; end: { status: CoreRunState["status"]; resultText?: string; errorText?: string; goalTurnEnded?: boolean; finalAnswerBlockStart?: number; idleTimeoutMinutes?: number; runtimeLimitMinutes?: number; goalObjective?: string } };
const cases = JSON.parse(readFileSync(path.join(import.meta.dirname, "cards-cases.json"), "utf8")) as { runs: TestRun[]; texts: string[] };

type Step = { event?: EngineStreamEvent; mark?: Locale; now?: number };
const statuses = ["done", "done", "done", "delivering", "partial", "error", "delivery_error", "interrupted", "interrupted", "idle_timeout", "runtime_limit"] as const;
function snapshot(state: CoreRunState, card: Record<string, unknown>): string {
  const { appRun, ...body } = card;
  // A steer mark can fall inside an emoji when a citation before it changes its length. JavaScript shows two
  // halves; the port keeps the emoji whole in front of the mark.
  if (/"\\ud[c-f]/.test(JSON.stringify(body))) return "split";
  return digest(`${JSON.stringify(clean(body))}\n${JSON.stringify(sorted(clean(appRun)))}`);
}

type Options = { chatType?: "private" | "group"; groupDiscussion: boolean; goal?: string; model?: string; effort?: string };
type End = { resultEvent?: string; status: CoreRunState["status"]; resultText?: string; start?: number; goalTurnEnded: boolean; errorText: string; idleMinutes?: number; limitMinutes?: number };
function sequence(seed: number, style: Style, length: number, native: boolean) {
  const next = random(seed), locale = pick<Locale>(next, ["zh", "en", "ja"]);
  const options = { chatType: pick(next, [undefined, "private", "group"] as const), groupDiscussion: next() < 0.2, goal: next() < 0.15 ? pick(next, ["  Ship it  ", "目标".repeat(90), " "]) : undefined, model: pick(next, [undefined, "model-a"]), effort: pick(next, [undefined, "high"]) };
  const s: Session = { style, calls: [], scopes: [], count: 0 };
  return play(style.engine, locale, native, options, (add) => {
    for (let index = 0; index < length; index++) {
      if (next() < 0.06) add({ mark: next() < 0.9 ? locale : "en" });
      // Plain data only, as it would arrive in JSON: no property is `undefined`.
      add({ event: JSON.parse(JSON.stringify(event(next, s))) as EngineStreamEvent, now: NOW - 100_000 + index * 40 });
    }
  }, (state): End => {
    const status = pick(next, statuses), last = next();
    return {
      resultEvent: next() < 0.6 ? pick(next, ["在跑了。", "", text(next, 5), state.blocks.flatMap((block) => (block.kind === "text" ? [block.content] : [])).at(-1) ?? "Done.", state.blocks.flatMap((block) => (block.kind === "text" ? [block.content] : [])).join("\n\n"), "正在处理 [send-file:/tmp/a.txt]"]) : undefined,
      status, resultText: last < 0.4 ? undefined : last < 0.6 ? "" : text(next, 4), start: next() < 0.8 ? undefined : int(next, 0, state.blocks.length), goalTurnEnded: next() < 0.15,
      errorText: next() < 0.8 ? pick(next, ["  engine failed: exit 1 ", "错误".repeat(3000), text(next, 2)]) : "", idleMinutes: pick(next, [undefined, 0, 15, 0.4]), limitMinutes: pick(next, [undefined, 0, 45, 90.5]),
    };
  });
}

function play(engine: string, locale: Locale, native: boolean, options: Options, events: (add: (step: Step) => void) => void, finish: (state: CoreRunState) => End) {
  let state = initialCoreRunState("lark:chat-1", options.chatType, options.groupDiscussion);
  if (native) state.nativeRun = { ...createRunRecord(options.model, options.effort), id: "run-1" };
  if (options.goal !== undefined) state = { ...state, goalObjective: options.goal };
  const steps: (Step & { card: string; bytes?: number })[] = [];
  const add = (step: Step) => {
    if (step.mark) state = markStreamTextBoundary(state, step.mark);
    if (step.event) { if (state.nativeRun) recordRunEvent(state.nativeRun, step.event, step.now); state = applyCoreEngineEvent(state, step.event); }
    steps.push({ ...step, ...(state.nativeRun ? { bytes: state.nativeRun.bytes } : {}), card: snapshot(state, renderCoreRunCard(state, locale)) });
  };
  events(add);
  const end = { ...finish(state), evicted: 0, count: 0 };
  if (end.resultEvent !== undefined) add({ event: { type: "result", text: end.resultEvent }, now: NOW - 10 });
  end.evicted = state.evictedStreamTextCount ?? 0; end.count = streamTextCount(state, locale);
  state = { ...state, status: end.status, footer: null, goalTurnEnded: end.goalTurnEnded, errorText: end.errorText, ...(end.resultText === undefined ? {} : { resultText: end.resultText }), ...(end.start === undefined ? {} : { finalAnswerBlockStart: end.start }), ...(end.idleMinutes === undefined ? {} : { idleTimeoutMinutes: end.idleMinutes }), ...(end.limitMinutes === undefined ? {} : { runtimeLimitMinutes: end.limitMinutes }) };
  const cards = [renderCoreRunCard(state, locale), renderCoreRunCardCompact(state, locale), renderCoreRunCardMinimal(state, locale)].map((card) => snapshot(state, card));
  const live = { ...state, status: "running" as const };
  const progress = JSON.stringify((retainedStreamProgress(state, locale) ?? null)?.map(({ id, text }) => ({ id, text })) ?? null);
  return {
    engine, locale, native, options, steps, end, cards, compactLive: snapshot(live, renderCoreRunCardCompact(live, locale)),
    progress: /"\\ud[c-f]/.test(progress) ? "split" : digest(JSON.stringify(clean(JSON.parse(progress)))),
    answer: digest(whole(resolveCoreFinalAnswerText(state, end.resultText ?? state.resultText, end.start ?? 0))),
  };
}

const testRuns = () => cases.runs.map(({ locale, chatType, groupDiscussion, events, end }, index) => play("test", locale, index % 4 !== 3, { groupDiscussion: groupDiscussion === true, ...(chatType ? { chatType } : {}), ...(end.goalObjective === undefined ? {} : { goal: end.goalObjective }) },
  (add) => events.forEach((one, at) => add({ event: one, now: NOW - 50_000 + at * 40 })),
  () => ({ status: end.status, goalTurnEnded: end.goalTurnEnded === true, errorText: end.errorText ?? "", ...(end.resultText === undefined ? {} : { resultText: end.resultText }), ...(end.finalAnswerBlockStart === undefined ? {} : { start: end.finalAnswerBlockStart }), ...(end.idleTimeoutMinutes === undefined ? {} : { idleMinutes: end.idleTimeoutMinutes }), ...(end.runtimeLimitMinutes === undefined ? {} : { limitMinutes: end.runtimeLimitMinutes }) })));

const total = Number(process.env.CARDS_CASES ?? 4), seedBase = Number(process.env.CARDS_SEED ?? 1);
const only = process.env.CARDS_ONLY === undefined ? undefined : Number(process.env.CARDS_ONLY);
const next = random(77 + seedBase);
const out = withChannelProfile("gateway", () => ({
  now: NOW,
  runs: [...(process.env.CARDS_CASES ? [] : testRuns()), ...Array.from({ length: total }, (_, round) => styles.map((style, index) => {
    const length = round % 4 === 3 ? 260 : int(next, 5, 45);
    return only !== undefined && only !== round * styles.length + index ? [] : [sequence(seedBase * 1000 + round * 100 + index, style, length, round % 4 !== 2 || index % 2 === 0)];
  })).flat(2)],
  texts: [...cases.texts, ...Array.from({ length: total * 60 }, () => text(next, 8))].map((value) => { const locale = pick<Locale>(next, ["zh", "en", "ja"]); return { text: value, locale, clean: digest(whole(cleanCardText(value, locale))), live: digest(whole(cleanCardText(value, locale, { streaming: true }))), plain: digest(whole(normalizeCoreMarkdown(value))) }; }),
}));
writeFileSync(process.env.CARDS_OUT ?? path.join(import.meta.dirname, "cards-run.json"), `${JSON.stringify(out)}\n`);
