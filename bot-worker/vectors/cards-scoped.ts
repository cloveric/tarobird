// Cards for the work of sub-agents and background reviews, as the real
// presenter sends them, for crates/cards/tests/scoped_runs.rs.
// Run: npx tsx bot-worker/vectors/cards-scoped.ts
import { writeFileSync } from "node:fs";
import path from "node:path";

import type { EngineStreamEvent } from "../../src/codex/adapter.js";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { createScopedRunPresentation, finishScopedRunPresentation } from "../../src/core/scoped-run-presentation.js";
import type { CoreChannelLike } from "../../src/core/types.js";
import type { Locale } from "../../src/runtime/locale.js";
import { clean, digest, foreground, int, pick, random, sorted, styles, text, type Session } from "./cards-lib.js";

const NOW = 1_800_000_000_000;
Date.now = () => NOW;
process.env.HOME = "/home/tester";
// Timers run when the sequence says so, whatever the load of the machine.
type Pending = { at: number; run: () => void; unref(): Pending };
let clock = 0, pending: Pending[] = [];
globalThis.setTimeout = ((run: () => void, ms = 0) => { const timer: Pending = { at: clock + ms, run, unref: () => timer }; pending.push(timer); return timer; }) as unknown as typeof setTimeout;
globalThis.clearTimeout = ((timer?: Pending) => { pending = pending.filter((one) => one !== timer); }) as unknown as typeof clearTimeout;
const settled = () => new Promise<void>((resolve) => { setImmediate(resolve); });
async function advance(ms: number) {
  await settled();
  clock += ms;
  for (;;) {
    const due = pending.filter((one) => one.at <= clock).sort((a, b) => a.at - b.at)[0];
    if (!due) return;
    pending.splice(pending.indexOf(due), 1);
    due.run();
    await settled();
  }
}
type Notification = Extract<EngineStreamEvent, { type: "task_notification" }>;
type Op =
  | { op: "event"; presenter: number; event: EngineStreamEvent; foreground?: boolean; active?: boolean; finished?: boolean }
  | { op: "finish"; presenter: number; event: Notification; confirmed: boolean }
  | { op: "ended"; presenter: number } | { op: "fail"; on: boolean };

async function sequence(seed: number, length: number, supports = true) {
  const next = random(seed), locale = pick<Locale>(next, ["zh", "en", "ja"]), s: Session = { style: pick(next, styles), calls: [], scopes: [], count: 0 };
  const scopes = Array.from({ length: next() < 0.15 ? 40 : int(next, 1, 4) }, (_, i) => ({ id: `scope-${i}`, kind: pick(next, ["subagent", "background"] as const), ...pick(next, [{}, { label: ` Review ${i} ` }, { label: "长".repeat(600) }, { label: "  " }]) }));
  const origins = scopes.map(() => pick(next, ["bound", "bound", "unattributed"] as const));
  const presenters = [{ replyTo: "request-a", replyInThread: next() < 0.3 }, { replyTo: undefined, replyInThread: true }];
  const batches: Op[][] = [];
  for (let index = 0; index < length; index++) batches.push(Array.from({ length: int(next, 1, 5) }, (): Op => {
    const at = int(next, 0, scopes.length - 1), presenter = next() < 0.9 ? 0 : 1, roll = next();
    if (roll < 0.03) return { op: "ended", presenter };
    if (roll < 0.06) return { op: "fail", on: next() < 0.5 };
    if (roll < 0.16) return { op: "finish", presenter, confirmed: next() < 0.8, event: { type: "task_notification", scopeId: scopes[at]!.id, text: pick(next, ["", "Final report", text(next, 3), "```file:a.md\nbody\n```"]), ...pick(next, [{}, { origin: origins[at]! }, { origin: origins[at]! }, { origin: origins[at]! }]),
      ...pick(next, [{}, { status: "completed" }, { status: " Failed " }, { status: "killed" }, { status: "odd" }]), ...pick(next, [{}, {}, { reason: "no_result", summary: " Name " }, { reason: "engine_exit" }]), ...pick(next, [{}, {}, {}, { note: "review_timeout" }, { note: "review_interrupted" }, { note: "artifact_delivery_unconfirmed" }]),
      ...pick(next, [{}, {}, {}, { settlesCurrentTurn: true }, { suppressUserDelivery: true }]), ...pick(next, [{}, {}, { contentKind: "command_output" }]) } as Notification };
    const nested = next() < 0.2 ? { id: `child-${int(next, 0, 2)}`, kind: "subagent" as const, parentId: scopes[at]!.id } : undefined;
    const inner = next() < 0.7 ? foreground(next, s) : pick<Record<string, unknown>>(next, [{ type: "scope_status", status: pick(next, ["running", "done", "error", "stopped", "unknown"]), ...(next() < 0.4 ? { text: text(next, 2) } : {}) }, { type: "result", text: pick(next, ["", "child result", "长".repeat(13_000)]) }]);
    const event = JSON.parse(JSON.stringify({ type: "scoped", scope: nested ?? scopes[at]!, ...(nested ? { rootScope: scopes[at]! } : {}), origin: origins[at]!, event: inner, ...(next() < 0.2 ? { detached: true } : {}), ...(next() < 0.1 ? { conversationWork: true } : {}) })) as EngineStreamEvent;
    return { op: "event", presenter, event, ...pick(next, [{}, { foreground: true }, { foreground: true }, { foreground: true, active: false }, { foreground: true, finished: true }]) };
  }));

  const calls: unknown[] = [], groups: string[] = [], runs: string[] = [];
  let failing = false, sent = 0;
  const index = (list: string[], id: string) => { if (!list.includes(id)) list.push(id); return `#${list.indexOf(id)}`; };
  const show = (card: any) => {
    const { appRun, ...body } = structuredClone(card);
    if (body.appScopedGroup) body.appScopedGroup.groupId = index(groups, body.appScopedGroup.groupId);
    if (appRun) appRun.summary.id = index(runs, appRun.summary.id);
    return digest(`${JSON.stringify(clean(body))}\n${JSON.stringify(sorted(clean(appRun)))}`);
  };
  const channel = {
    profile: "gateway",
    supportsScopedRunPresentation: () => supports,
    async send(to: string, raw: { card: object }, options: unknown) { calls.push(["send", to, options, show(raw.card), failing]); if (failing) throw new Error("offline"); return { messageId: `m${sent++}` }; },
    async updateCard(id: string, card: object) { calls.push(["update", id, show(card), failing]); if (failing) throw new Error("offline"); },
  } as unknown as CoreChannelLike;
  const made = presenters.map((extra) => createScopedRunPresentation({ channel, chatId: "chat-a", conversationKey: "lark:chat-a", locale, ...extra }));
  const results: unknown[][] = [];
  for (const batch of batches) {
    results.push(await Promise.all(batch.map((op) => {
      if (op.op === "ended") { made[op.presenter]!.markForegroundEnded(); return "ended"; }
      if (op.op === "fail") { failing = op.on; return "fail"; }
      if (op.op === "finish") return finishScopedRunPresentation({ channel, conversationKey: "lark:chat-a", replyTo: presenters[op.presenter]!.replyTo }, op.event, op.confirmed);
      const card = { async apply(event: EngineStreamEvent) { calls.push(["foreground", (event as { scope: { id: string } }).scope.id]); }, isFinished: () => op.finished === true };
      return made[op.presenter]!.apply(op.event, { ...(op.foreground ? { foreground: card } : {}), ...(op.active === undefined ? {} : { foregroundActive: op.active }) });
    })));
    await advance(130);
    calls.push("—");
  }
  return { locale, ...(supports ? {} : { oldHub: true }), presenters, batches, calls, results };
}

const total = Number(process.env.CARDS_CASES ?? 40), base = Number(process.env.CARDS_SEED ?? 1);
const runs: unknown[] = [];
for (let index = 0; index < total; index++) runs.push(await withChannelProfile("gateway", () => sequence(base * 5000 + index, 4 + (index % 14))));
for (let index = 0; index < total / 5; index++) runs.push(await withChannelProfile("gateway", () => sequence(base * 7000 + index, 4 + index, false)));
writeFileSync(process.env.CARDS_OUT ?? path.join(import.meta.dirname, "cards-scoped.json"), `${JSON.stringify({ now: NOW, runs }).replaceAll("长".repeat(13_000), "@long")}\n`);
