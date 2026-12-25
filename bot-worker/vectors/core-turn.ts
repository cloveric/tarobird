// What the original does with one message, for crates/core/src/turn/tests/replay.rs.
// Run: npx tsx bot-worker/vectors/core-turn.ts
//
// Every scenario is one turn of runNormalizedCoreMessage in the App's profile,
// with a scripted engine and channel and the real run card. Recorded are the
// calls in their order, the last content of every card, the timeline, what is
// left for a recovery, the usage and the result. Times and ids are replaced.
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { registerHooks } from "node:module";
import { tmpdir } from "node:os";
import path from "node:path";

import { random, scenarios, type Scenario, type Step } from "./core-turn-cases.js";

// The function is private to its module.
registerHooks({
  load(url, context, next) {
    const loaded = next(url, context);
    if (url.includes("/src/core/message-handler.ts")) loaded.source = `${loaded.source}\nexport { runNormalizedCoreMessage };\n`;
    return loaded;
  },
});
const { runNormalizedCoreMessage } = await import("../../src/core/message-handler.js") as any;
const { EngineCancellationUnconfirmedError, EngineIncompleteResponseError, EngineNativeInputUnsentError, EngineTurnCancelledError, withFailedTurnUsage } = await import("../../src/codex/adapter.js");
const { normalizeCoreMessage } = await import("../../src/core/message-normalizer.js");
const { createCoreServiceRuntime } = await import("../../src/core/runtime.js");
const { withChannelProfile } = await import("../../src/gateway/platform-profile.js");
const { readDeliveryObligations } = await import("../../src/state/delivery-obligation-store.js");
const { UsageStore } = await import("../../src/state/usage-store.js");

const root = realpathSync(mkdtempSync(path.join(tmpdir(), "tb-core-turn-")));
/** Texts with paths are as long as here in the replay too. */
const ROOT_CHARS = 120;

function failure({ message, kind, usage }: NonNullable<Scenario["turns"][number]["error"]>): Error {
  const error = kind === "cancelled" ? new EngineTurnCancelledError(message)
    : kind === "unconfirmed" ? new EngineCancellationUnconfirmedError()
      : kind === "incomplete" ? new EngineIncompleteResponseError(message)
        : kind === "not_admitted" || kind === "withdrawn" ? new EngineNativeInputUnsentError(kind as never)
          : new Error(message);
  return usage ? withFailedTurnUsage(error, usage as never) as Error : error;
}

const KINDS = ["image", "file", "video", "audio"] as const;
function sent(input: any): unknown {
  const kind = KINDS.find((kind) => input[kind]);
  if (!kind) return input;
  const { source, fileName, ...rest } = input[kind];
  return { media: kind, name: fileName ?? null, content: Buffer.from(source).toString("utf8"), ...(input.caption ? { caption: input.caption } : {}), ...rest };
}

async function play(scenario: Scenario, index: number): Promise<unknown> {
  const stateDir = path.join(root, `s${index}-`.padEnd(ROOT_CHARS - root.length - 1, "0"));
  mkdirSync(path.join(stateDir, "workspace"), { recursive: true });
  const real = <T>(value: T): T => JSON.parse(JSON.stringify(value).replaceAll("$ROOT", stateDir)) as T;
  const write = (name: string, content: string) => { const file = path.join(stateDir, name); mkdirSync(path.dirname(file), { recursive: true }); writeFileSync(file, content); };
  write("config.json", JSON.stringify(real(scenario.config ?? { engine: "codex" })));
  for (const [name, content] of Object.entries(scenario.files ?? {})) write(name, content);
  if (scenario.spent) await new UsageStore(stateDir).record({ inputTokens: 1, outputTokens: 1, costUsd: scenario.spent });

  const calls: unknown[] = [], cards = new Map<string, unknown>();
  let serial = 0, sends = 0, updates = 0, turns = 0;
  const channel = {
    profile: "gateway" as const,
    supportsScopedRunPresentation: () => true,
    send: async (to: string, input: any, options: any = {}) => {
      const what = sent(input) as any;
      const kind = what.media ? "media" : Object.keys(input)[0]!;
      const failed = scenario.refuse?.includes(kind) || scenario.refuseSends?.includes(++sends) || false;
      const id = failed ? null : `m${++serial}`;
      if (kind === "card" && !failed) cards.set(id!, structuredClone(input.card)); // the original goes on changing its entries
      calls.push({ send: to, input: kind === "card" ? "card" : what, options: { replyTo: options.replyTo ?? null, replyInThread: options.replyInThread ?? false }, id });
      if (failed) throw new Error("fixture send failure");
      return { messageId: id! };
    },
    updateCard: async (id: string, card: unknown) => {
      if (scenario.failUpdates && ++updates >= scenario.failUpdates) throw new Error("fixture update failure");
      cards.set(id, structuredClone(card));
    },
    recallMessage: async (id: string) => { calls.push({ recall: id }); },
    recordTurnOutcome: (outcome: unknown) => { calls.push({ outcome }); },
    groupWorkspaces: async () => real(scenario.groupWorkspaces ?? []),
    stream: async () => { throw new Error("unexpected_stream"); },
    downloadResource: async (key: string) => { if (scenario.downloadFails) throw new Error(scenario.downloadFails); return Buffer.from(`content of ${key}`); },
  };
  const runtime = createCoreServiceRuntime(scenario.transcript === undefined ? {} : { transcribeMedia: async () => scenario.transcript! } as never);
  const bridge = {
    checkAccess: async (input: unknown) => { calls.push({ checkAccess: input }); return (scenario.denied ? { kind: "reply", ...scenario.denied } : { kind: "allow" }) as never; },
    clearThreadGoal: async () => { calls.push({ clearGoal: true }); return true; },
    getThreadGoal: async () => { throw new Error("unsupported goal API"); },
    updateThreadGoal: async () => { throw new Error("unsupported goal API"); },
    handleAuthorizedMessage: async (input: any) => {
      const { instructions, ...rest } = JSON.parse(JSON.stringify(input));
      if (!rest.allowPreEngineDefer) delete rest.allowPreEngineDefer;
      // The App connection provides their text; it has records of its own.
      calls.push({ turn: { ...rest, extraEnv: Object.keys(rest.extraEnv ?? {}) }, instructions: typeof instructions === "string" });
      const script = real(scenario.turns[Math.min(turns++, scenario.turns.length - 1)]!);
      for (const step of (script.steps ?? []) as Step[]) {
        if ("event" in step) await input.onEngineEvent(step.event);
        else if ("stream" in step) await input.onEngineEvent({ type: "assistant_text", text: step.stream, delta: true });
        else if ("write" in step) write(step.write[0], step.write[1]);
        else if ("delivered" in step) input.onAppDelivery?.({ path: step.delivered[0], messageId: step.delivered[1], sha256: createHash("sha256").update(readFileSync(step.delivered[0])).digest("hex") });
        else if ("stop" in step) runtime.activeRuns.get(input.conversationKey)!.abortController.abort(new Error("stopped by user"));
      }
      if (script.error) throw failure(script.error);
      return { text: script.text ?? "", ...(script.usage ? { usage: script.usage } : {}) };
    },
  };

  const { text, group, resources = [], thread, extra } = scenario.message;
  const message = {
    messageId: "om_1", chatId: "oc_chat", chatType: group ? "group" : "p2p", senderId: "ou_user", content: text, rawContentType: "text", mentions: [], mentionAll: false, mentionedBot: Boolean(group),
    resources: resources.map(([type, fileKey, fileName, recording]) => ({ type, fileKey, ...(fileName ? { fileName } : {}), ...(recording ? { recording } : {}) })), ...(thread ? { threadId: thread } : {}),
  };
  const normalized = { ...normalizeCoreMessage(message as never, {}), ...extra };
  let result: unknown;
  try { result = { returned: await runNormalizedCoreMessage({ channel, bridge, runtime, stateDir }, normalized) }; }
  catch (error) { result = { thrown: String((error as Error).message) }; }
  for (let before = -1; before !== calls.length;) { before = calls.length; await new Promise((resolve) => setTimeout(resolve, 5)); }

  let timeline: unknown[] = [];
  try { timeline = readFileSync(path.join(stateDir, "timeline.log.jsonl"), "utf8").split("\n").filter(Boolean).map((line) => { const { timestamp: _time, ...event } = JSON.parse(line); return event; }); } catch { /* nothing logged */ }
  const usage = (await new UsageStore(stateDir).load() as any);
  const left = (await readDeliveryObligations(stateDir) as any[]).map(({ state, content, replyTo, replyInThread }) => ({ state, content, replyTo, replyInThread: replyInThread ?? false }));
  const { totalInputTokens, totalOutputTokens, totalCachedTokens, totalCostUsd, requestCount } = usage;
  const record = { result, calls, cards: Object.fromEntries(cards), timeline, left, usage: { totalInputTokens, totalOutputTokens, totalCachedTokens, totalCostUsd, requestCount }, active: runtime.activeRuns.size };
  // A summary may end in the middle of the path.
  const ends = Array.from({ length: stateDir.length - 8 }, (_, index) => `${stateDir.slice(0, stateDir.length - 1 - index)}"`);
  return JSON.parse(ends.reduce((text, end) => text.replaceAll(end, () => '$ROOT"'), JSON.stringify(record).replaceAll(stateDir, () => "$ROOT"))
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<uuid>")
    .replace(/\b20\d\d-\d\d-\d\dT[\d:.]+Z/g, "<iso>").replace(/\b1[7-9]\d{11}\b/g, "0"));
}

const all = [...scenarios, ...random(180)];
const records: unknown[] = [];
const logs = [console.warn, console.error];
console.warn = console.error = () => {};
await withChannelProfile("gateway", async () => {
  for (const [index, scenario] of all.entries()) records.push({ ...scenario, expected: await play(scenario, index) });
});
[console.warn, console.error] = logs as any;
rmSync(root, { recursive: true, force: true });
writeFileSync(process.argv[2] ?? new URL("./core-turn.json", import.meta.url), `[\n${records.map((record) => JSON.stringify(record)).join(",\n")}\n]\n`);
const outcomes: Record<string, number> = {};
for (const record of records as any[]) for (const event of record.expected.timeline) if (event.type === "turn.completed") outcomes[event.outcome] = (outcomes[event.outcome] ?? 0) + 1;
console.log({ scenarios: records.length, turns: (records as any[]).reduce((sum, record) => sum + record.expected.calls.filter((call: any) => call.turn).length, 0), outcomes });
process.exit(0);
