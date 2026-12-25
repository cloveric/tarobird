// Reminder tools and the small modules beside the cards, as the real worker
// answers, for crates/cards/tests/tools.rs and src/tools/date.rs.
// Run: npx tsx bot-worker/vectors/cards-tools.ts
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

process.env.TZ = "America/New_York";
const { CronStore } = await import("../../src/state/cron-store.js");
const { formatInCronTimezone } = await import("../../src/state/cron-timezone.js");
const { executeCoreTool } = await import("../../src/tools/tool-executor.js");
const { executeCronAddTool, renderCronAddInvalidPayloadMessage } = await import("../../src/tools/cron-add-tool.js");
const { normalizeAsyncUserInput } = await import("../../src/core/async-user-input.js");
const { asyncAnswerFeedback, questionFeedback } = await import("../../src/core/question-feedback.js");
const { classifyCoreTurnTermination } = await import("../../src/core/turn-termination.js");
const { handleCoreRestart } = await import("../../src/core/restart-command.js");
const { CoreGroupModeStore } = await import("../../src/core/group-mode-store.js");
const { CoreKnownChatStore } = await import("../../src/core/known-chats.js");
const { verifyCoreNumericIds } = await import("../../src/core/id-map.js");
const { withChannelProfile } = await import("../../src/core/channel-profile.js");
const errors = await import("../../src/codex/adapter.js");
const { EngineRecoveryTimeoutError } = await import("../../src/runtime/engine-recovery.js");
import type { Locale } from "../../src/runtime/locale.js";
import { clean, digest, int, pick, random, sorted, whole, type Next } from "./cards-lib.js";

const cases = Number(process.env.CARDS_CASES ?? 0), seed = Number(process.env.CARDS_SEED ?? 1);
const locales: Locale[] = ["zh", "en", "ja"];
const temporary = () => mkdtempSync(path.join(os.tmpdir(), "cards-tools-"));

// ---- dates as `new Date(text)` reads them ----
function dateText(next: Next): string {
  const two = (n: number) => String(n).padStart(next() < 0.85 ? 2 : 1, "0");
  const year = pick(next, ["2030", "2027", "1999", "0099", "99", "49", "50", "27", "+002030", "-002030", "-000000", "12030", "1", "99999", "+275761"]), month = two(int(next, 0, 13)), day = two(int(next, 0, 32));
  const names = ["Jan", "january", "FEB", "Mar", "April", "may", "June", "Juli", "Aug", "Sept", "Sep", "October", "Nov", "Dec", "Decx", "Monday", "Tue", "foo", "一月", "T", "Z", "at"];
  const clock = pick(next, ["", `${two(int(next, 0, 25))}:${two(int(next, 0, 61))}`, `${two(int(next, 0, 24))}:${two(int(next, 0, 60))}:${two(int(next, 0, 61))}`, `${two(int(next, 0, 23))}:30:15.${"1234567890123".slice(0, int(next, 0, 13))}`, "24:00", "24:00:00.000", "24:00:01", "9", `${int(next, 0, 13)}:15`, ":30", "12:", "9::3", "12:30:15:20", "13.30", "1230"]);
  const half = pick(next, ["", "", "", " AM", " pm", "PM", " a.m.", " AMx"]);
  const zone = pick(next, ["", "", "Z", "z", " UTC", " GMT", "UT", "+08:00", "-05:30", "+0800", "+8", "+08", " +08:00", " GMT+8", " GMT+0800", " UTC-3:30", "GMT+08:00", " EST", " PDT", "MDT", "+24:00", "-23:59", "+08:60", " (CST)", " +", "-", " GMT+8 (中国标准时间)", " CET", "+080000"]);
  const gap = pick(next, ["T", " ", "t", "  ", ", ", " at ", "\u00a0", ""]);
  const date = pick(next, [
    `${year}-${month}-${day}`, `${year}-${month}-${day}`, `${year}-${month}-${day}`, `${year}/${month}/${day}`, `${month}/${day}/${year}`, `${year}-${month}`, year, `${pick(next, names)} ${day}, ${year}`, `${day} ${pick(next, names)} ${year}`, `${pick(next, names)} ${pick(next, names)} ${day} ${year}`, `${pick(next, names)} ${day}`,
    `${day}-${pick(next, names)}-${year}`, `${year}${month}${day}`, `${year}.${month}.${day}`, `${day}.${month}.${year}`, `${year}年${month}月${day}日`, "", `${year}-${month}-${day}-${day}`, `${month}-${day}-${year}`, `${month}-${day}`, `${pick(next, names)}${day} ${year}`,
  ]);
  const core = next() < 0.12 ? `${clock}${half}${zone}${gap}${date}` : clock ? `${date}${gap}${clock}${half}${zone}` : `${date}${half}${zone}`;
  const dressed = pick(next, [core, core, core, core, core, core, ` ${core} `, `(note) ${core}`, `${core} (a(b)c)`, `${core} (open`, `${core}, `, `${core} x`, core.toLowerCase(), core.toUpperCase(), `${core})`, `-${core}`, `${core}+1`]);
  if (next() < 0.06) { const at = int(next, 0, dressed.length); return dressed.slice(0, at) + pick(next, ["", " ", "-", "0", "x", ".", ":", "\t", "é", "(", ")", "+", "/", "\n", "99999999999"]) + dressed.slice(at + int(next, 0, 1)); }
  return dressed;
}
const dates = (() => { const next = random(seed * 7 + 1); return [...new Set(["2027/05/27 13:30", "May 27, 2027 1:30 PM GMT+8", "5", "May 1", "13:30", "2027-02-31", "1/2/3", ...Array.from({ length: cases || 2600 }, () => dateText(next))])].map((one) => [whole(one), new Date(whole(one)).getTime()] as const).map(([one, ms]) => [one, Number.isNaN(ms) ? null : ms]); })();

// ---- the tools on a real store ----
const HISTORY = [{ ranAt: "2026-03-01T01:00:00.000Z", success: true }, { ranAt: "2026-03-02T01:00:00.000Z", success: false, error: "engine 中断" }, { ranAt: "2026-03-03T01:00:00.000Z", success: false }];
function storedJobs(next: Next) {
  const prompts = ["检查邮件", "check email", "Check the 天气 in “北京”", "write report", "喝水 提醒", "daily stand-up notes", "a.b,c"];
  return Array.from({ length: int(next, 0, 6) }, (_, i) => {
    const once = next() < 0.4;
    return {
      id: `${i}abcdef${i}`, channel: "lark", chatId: next() < 0.85 ? 100 : 200, userId: 7, chatType: "private", locale: "zh", cronExpr: pick(next, ["0 9 * * *", "*/5 * * * 1-5"]), prompt: pick(next, prompts), enabled: next() < 0.75, runOnce: once, sessionMode: "new_per_run", deliveryMode: pick(next, ["agent", "notify"]),
      createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", failureCount: int(next, 0, 2), maxFailures: 3, runHistory: HISTORY.slice(0, int(next, 0, 3)),
      ...(once ? { targetAt: "2031-05-06T07:08:00.000Z" } : {}), ...pick(next, [{}, {}, { messageThreadId: 5 }]), ...pick(next, [{}, { timezone: "Asia/Tokyo" }]), ...pick(next, [{}, { description: "晨会 Morning" }]), ...pick(next, [{}, { lastRunAt: "2026-03-03T01:00:00.000Z" }, { lastRunAt: "2026-03-03T01:00:00.000Z", lastError: "timeout" }]),
    };
  });
}
const NAMES = ["cron.add", "cron.add", "cron.add", "cron.add", "cron.list", "cron.remove", "cron.remove", "cron.toggle", "cron.run", "cron.remove", "missing.tool"];
function addPayload(next: Next): Record<string, unknown> {
  const when: Record<string, unknown>[] = [
    { in: pick(next, ["10m", " 2h ", "1D", "30s", "366d", "367d", "0m", "1.5h", "1000000s", "m", "10 m", 10, null, ""]) }, { in: "15m" }, { cron: pick(next, ["0 9 * * *", "*/15 8-18 * * mon-fri", "bad", "61 * * * *", "* * * * * *", " ", "@daily", "0 0 31 2 *", "0 9 * * 7", "x".repeat(130), 5, ""]) }, { cron: "30 7 1 * *" },
    { at: pick(next, ["2031-01-15T09:00:00", "2031-6-3 9:05", "2031-07-04", "2031-03-09 02:30", "2031-11-02T01:30:00.5", "2031-02-30T09:00:00", "2031-13-01T09:00:00", "2031-01-01T24:00:00", "2031-05-27T13:30:00+08:00", "May 27, 2031 1:30 PM", "2001-01-01T00:00:00Z", "afternoon", "明天", " ", 5, "2031-01-01T09:00:00Z"]) }, { at: dateText(next) }, { in: "10m", at: "2031-01-15T09:00:00" }, {}, { in: "", cron: "0 9 * * *" }, { in: null, at: "2031-01-15T09:00:00" },
  ];
  const payload: Record<string, unknown> = { ...(next() < 0.92 ? { prompt: pick(next, ["check email", " 看一下 ", "x".repeat(4000), "x".repeat(4001), "😀 ok", "", "   ", 5, null, "line\nbreak"].slice(0, next() < 0.7 ? 2 : 10)) } : {}), ...pick(next, when) };
  const extra = (key: string, chance: number, values: unknown[]) => { if (next() < chance) payload[key] = pick(next, values); };
  extra("timezone", 0.35, ["Asia/Shanghai", "Asia/Tokyo", "europe/london", "UTC", "Nowhere/City", "", " ", null, 5, "America/New_York", "+08:00"]);
  // The shared cron parser (tb_media::croner) knows only the exact names of the zone list yet.
  if (payload.cron && ["+08:00", "europe/london"].includes(payload.timezone as string)) payload.timezone = "Asia/Tokyo";
  extra("description", 0.25, ["morning", " ", "", "d".repeat(201), 5, null, "d".repeat(200)]);
  extra("sessionMode", 0.2, ["reuse", "new_per_run", "other", "", null, 5]);
  extra("deliveryMode", 0.25, ["agent", "notify", "card", "", null, true]);
  extra("maxFailures", 0.2, [1, 100, 0, 101, 2.5, "3", null, "", 5]);
  extra("chatId", 0.08, [999]); extra("extra", 0.05, [{ a: 1 }]);
  return next() < 0.3 ? Object.fromEntries(Object.entries(payload).reverse()) : payload;
}
function toolPayload(next: Next, name: string): unknown {
  const selector = (): Record<string, unknown> => pick(next, [{ id: `${int(next, 0, 6)}abcdef${int(next, 0, 6)}` }, ...[0, 1, 2, 3].map((i) => ({ id: `${i}abcdef${i}` })), { query: pick(next, ["邮件", "帮我取消检查邮件的提醒", "check EMAIL", "email check", "请把喝水提醒任务", "stop daily cron job", "天气", "北京", "tokyo", "nothing here", "q".repeat(201), "晨会", "a b", "定时任务", "0 9"]) }, { id: "ABCDEF12" }, { id: "1abcdef1", query: "x" }, {}, { id: 5 }, { query: null }, { id: " 1abcdef1 " }, { foo: 1 }]);
  const value = name === "cron.add" ? addPayload(next) : name === "cron.list" && next() < 0.7 ? {} : selector();
  const roll = next();
  if (roll < 0.72) return value;
  if (roll < 0.86) return JSON.stringify(value);
  if (roll < 0.93) { const json = JSON.stringify(value), at = int(next, 0, json.length); return whole(json.slice(0, at) + pick(next, ["", ",", "}", "\"", "'", "x", "\n"]) + json.slice(at + int(next, 0, 2))); }
  return pick<unknown>(next, [null, "", [], [value], 5, true, "text", "null", "[]", "5", "\"{}\""]);
}

const lines = (file: string) => { try { return readFileSync(file, "utf8").trim().split("\n").map((line) => { const { timestamp: _, ...event } = JSON.parse(line); return event; }); } catch { return []; } };
async function tools() {
  const next = random(seed * 11 + 3), results: unknown[] = [];
  for (let index = 0; index < (cases || 420); index++) {
    const stateDir = temporary(), jobs = storedJobs(next), config = pick(next, [undefined, undefined, { timezone: "Asia/Shanghai" }, { timezone: "Europe/Paris" }]);
    writeFileSync(path.join(stateDir, "cron-jobs.json"), JSON.stringify({ schemaVersion: 2, jobs }));
    if (config) writeFileSync(path.join(stateDir, "config.json"), JSON.stringify(config));
    const store = new CronStore(stateDir, { defaultTimezone: config?.timezone }), calls: string[] = [], locale = pick(next, locales), name = pick(next, NAMES), direct = name === "cron.add" && next() < 0.6, payload = toolPayload(next, name);
    const context = {
      channel: "lark" as const, stateDir, chatId: 100, userId: 9, locale, ...pick(next, [{}, { chatType: "group" }]), ...pick(next, [{}, {}, { messageThreadId: 5 }]), ...pick(next, [{}, { conversationKey: "lark:chat-a", larkChatId: "chat-a", larkMessageId: "m1" }, { conversationKey: "lark:chat-a:t", larkChatId: "chat-a", larkThreadId: "t" }]), ...pick(next, [{}, { instanceName: "tester", updateId: 12 }]),
    };
    const running = next() < 0.96;
    const cronRuntime = running ? { store, scheduler: { refresh: async () => { calls.push("refresh"); }, runJobNow: async (id: string) => { calls.push(`run ${id}`); } } } : null;
    const started = Date.now();
    const result = direct ? await executeCronAddTool(payload, { cronRuntime, ...context }) : await executeCoreTool({ name, payload, context: { cronRuntime, ...context } });
    const after = await store.list(), added = after.find((job) => !jobs.some((old) => old.id === job.id));
    // The random id and the current time are replaced, and with them what a delay from now becomes.
    let shown = JSON.stringify(clean({ result, calls, jobs: after.map((job) => job.id + job.enabled), added: sorted(added), events: lines(path.join(stateDir, "timeline.log.jsonl")) }));
    if (added) {
      shown = shown.replaceAll(added.id, "<id>").replaceAll(added.createdAt, "<now>").replaceAll(added.updatedAt, "<now>");
      const at = added.targetAt && Date.parse(added.targetAt);
      if (at && at < started + 367 * 86_400_000) shown = shown.replaceAll(JSON.stringify(formatInCronTimezone(added.targetAt!, added.timezone)).slice(1, -1), "<when>").replaceAll(added.targetAt!, `<+${Math.round((at - started) / 1000)}s>`).replaceAll(added.cronExpr, "<expr>");
    } else shown = shown.replace(/"updatedAt":"[^"]*"/g, '"updatedAt":"<now>"');
    results.push({ name, direct, payload: clean(payload) ?? null, context: { ...context, stateDir: undefined, channel: undefined }, running, config, jobs, shown: digest(shown) });
    rmSync(stateDir, { recursive: true });
  }
  return results;
}

// ---- small texts ----
const phases = ["queued", "sent", "processing", "finished", "interrupted", "failed", "skipped", "blocked"] as const;
const feedback = locales.map((locale) => ({
  locale, answers: phases.map((phase) => asyncAnswerFeedback(phase, locale)), none: questionFeedback(undefined, locale),
  progress: [...["sent", "thinking", "replying", "finished", "interrupted", "unknown", "waiting_input"].map((phase) => ({ phase })), ...["Read", "Edit", "Grep", "Bash", "TodoWrite", "Agent", "Odd", ""].map((toolName) => ({ phase: "working", toolName })), { phase: "working" }].map((progress) => [progress, questionFeedback(progress as never, locale)]),
  invalid: ["at must be a valid date-time", "invalid at timestamp: \"x\"", "in must match pattern ^", "in must be a duration like 10m, 2h, or 1d", "other"].map((detail) => [detail, renderCronAddInvalidPayloadMessage(detail, locale)]),
}));
const failures: [string, string, Error][] = [
  ...["Codex was inactive after 12 minutes", "inactive after 0.4 minute", "Inactive after 7.5minutes of silence", "turn timed out after 30 minutes", "swarm timed out after 1.5 minutes", "return timed out after 3 minutes", "waiting for office_render; turn timed out after 3 minutes", "Stopped by user", "the task was stopped", "unstopped by users", "The operation was aborted", "", "inactive after x minutes", "turn timed out after\n 45 MINUTES"].map((message): [string, string, Error] => ["", message, new Error(message)]),
  ["cancelled", "turn timed out after 5 minutes", new errors.EngineTurnCancelledError("turn timed out after 5 minutes")], ["unconfirmed", "", new errors.EngineCancellationUnconfirmedError()], ["late", "", new errors.EngineStopTooLateError()], ["recovery", "", new EngineRecoveryTimeoutError(60_000)],
];
const aborted = new AbortController(); aborted.abort();
const terminations = failures.flatMap(([kind, message, error]) => [undefined, new AbortController().signal, aborted.signal].map((signal) => [kind, message, signal?.aborted ?? null, classifyCoreTurnTermination(error, signal)]));

const question = (next: Next) => pick<unknown>(next, [
  { question: pick(next, ["Same?", " Same? ", "Go?", "去吗？"]), options: pick<unknown>(next, [["a", " b "], [{ label: "A", description: "d", preview: "p", more: 1 }], [], null, [""], [{ description: "x" }], Array(101).fill("x")]) }, { title: "Same?" }, { title: "T", question: "Q", header: "H", multi_select: true }, { question: "Same?", multiSelect: false, multi_select: true, required: false }, { question: "Same? (2)" }, { header: "only" }, { question: "" }, { question: "x", required: "yes" }, "text", null, { question: "Same?", required: true },
]);
function asyncInputs() {
  const next = random(seed * 13 + 5);
  return Array.from({ length: cases || 200 }, () => {
    const raw = pick<unknown>(next, [null, {}, { questions: [] }, { questions: "x" }, ...Array.from({ length: 20 }, () => ({ questions: Array.from({ length: int(next, 1, 5) }, () => { let one = question(next); if (next() < 0.7) while (!one || typeof one !== "object" || (one as { question?: unknown }).question === "" || (one as { header?: unknown }).header === "only") one = question(next); return one; }) }))]);
    const locale = pick(next, locales);
    let out: string;
    try { out = JSON.stringify(normalizeAsyncUserInput(raw, locale)); } catch (error) { out = `! ${(error as Error).message}`; }
    return [locale, raw, out];
  });
}

async function restarts() {
  const outcomes = ["closed", "not_running", "no_session", "unsupported", "binding_changed", "shared_session", "busy", "cancelled", "exit_unconfirmed"], results: unknown[] = [], stateDir = temporary();
  const message = { chatId: "c", bridgeChatId: 1, bridgeUserId: 1, conversationKey: "k", messageId: "m", bridgeChatType: "private" };
  const reply = async (locale: Locale, bridge: object) => { let sent = ""; await handleCoreRestart({ channel: { send: async (_: string, card: { text: string }) => { sent = card.text; return { messageId: "r" }; } }, bridge, runtime: { chatQueue: { pause: () => ({ signal: new AbortController().signal, release() {} }) }, activeRuns: new Map(), pendingBatches: new Map() }, stateDir } as never, message as never, locale); return sent; };
  for (const locale of locales) {
    for (const outcome of outcomes) results.push([locale, outcome, await reply(locale, { restartConversationSession: async () => outcome })]);
    results.push([locale, "failed", await reply(locale, { restartConversationSession: async () => { throw new Error("x"); } })]);
  }
  // The question before background tasks are stopped, from the card that asks it.
  const next = random(seed * 19 + 9);
  for (let index = 0; index < 30; index++) {
    const locale = pick(next, locales), tasks = Array.from({ length: int(next, 1, 13) }, () => ({ label: pick(next, ["build", " tests\n--all ", "`code` *a* _b_ [c](d) <e> \\", "长".repeat(130), "a\u0000b\u007f", ""]) }));
    let asked = "";
    const channel = { profile: "gateway", supportsScopedRunPresentation: () => true, send: async (_: string, sent: unknown) => { asked ||= find(sent) ?? ""; return { messageId: "r" }; }, updateCard: async () => {} };
    const find = (value: unknown): string | undefined => (value && typeof value === "object" ? typeof (value as { question?: unknown }).question === "string" ? (value as { question: string }).question : Object.values(value).map(find).find(Boolean) : undefined);
    const stop = new AbortController();
    await handleCoreRestart({ channel, bridge: { restartConversationSession: async ({ confirm }: { confirm: (tasks: unknown) => Promise<boolean> }) => { const wait = confirm(tasks); await new Promise((resolve) => setTimeout(resolve, 20)); stop.abort(); await wait; return "cancelled"; } }, runtime: { chatQueue: { pause: () => ({ signal: stop.signal, release() {} }) }, activeRuns: new Map(), pendingBatches: new Map(), pendingApprovals: new Map() }, stateDir } as never, message as never, locale);
    results.push([locale, tasks.map((task) => task.label), asked]);
  }
  rmSync(stateDir, { recursive: true });
  return results;
}

// ---- stores ----
const known = (next: Next, i: number) => clean({
  chatId: `chat-${i}`, conversationKey: pick(next, [`lark:chat-${i}`, `lark:chat-${i}:t1`, `user-${i}`]), bridgeChatId: i, bridgeAccessChatId: i, chatType: pick(next, ["group", "private", "group", "topic"]), label: pick(next, [`chat-${i} / t1`, "旧名字", `chat-${i}`]), lastSeenAt: `2026-01-0${int(next, 1, 9)}T00:00:00.000Z`,
  ...pick(next, [{}, { threadId: "t1" }, { threadId: "" }]), ...pick(next, [{}, { chatName: " 一组 " }, { chatName: "" }]), ...pick(next, [{}, { chatMode: "topic" }, { chatMode: "odd" }]), ...pick(next, [{}, { senderName: "Tester" }]), ...pick(next, [{}, {}, {}, { label: 5 }, { extra: 1 }]),
}) as object;
function message(next: Next) {
  const chat = `chat-${int(next, 0, 5)}`, thread = pick(next, [undefined, "t1", "t2"]), scoped = Boolean(thread) && next() < 0.7, group = next() < 0.6, key = group ? `lark:${chat}` : `user:${chat}`;
  return JSON.parse(JSON.stringify({ chatId: chat, conversationKey: scoped ? `${key}:${thread}` : key, accessConversationKey: key, bridgeChatId: int(next, 1, 9), bridgeAccessChatId: int(next, 1, 9), bridgeUserId: int(next, 1, 5), senderId: `sender-${int(next, 1, 3)}`, bridgeChatType: group ? "group" : "private", threadId: thread, chatMode: pick(next, [undefined, "p2p", "group", "topic"]), chatName: pick(next, [undefined, " 一组 ", "Team", "  "]), senderName: pick(next, [undefined, "Tester", " "]), messageId: "m", text: "hi", attachments: [] }));
}
async function stores() {
  const next = random(seed * 17 + 7), results: unknown[] = [], names = ["group-mode.json", "lark-group-mode.json", "known-chats.json", "chat-id-map.json", "lark-user-id-map.json"];
  for (let index = 0; index < (cases || 60); index++) {
    const stateDir = temporary(), ops: unknown[] = [], before: Record<string, string> = {};
    for (const name of names) if (next() < 0.5) {
      before[name] = pick(next, ["", "{broken", "[]", "{}", "null", ...[0, 1, 2, 3, 4].map(() => JSON.stringify(name.includes("mode") ? { listenAllChatIds: pick<unknown>(next, [["chat-1", "chat-2", "chat-1", " ", 5], ["chat-0"], "x"]) } : name === "known-chats.json" ? { chats: Array.from({ length: int(next, 0, 7) }, (_, i) => (next() < 0.1 ? null : known(next, i))) } : { 3: "lark:chat-3", 12: "x", 1: "sender-1", bad: "y", 4: 5 }))]);
      writeFileSync(path.join(stateDir, name), before[name]!);
    }
    const modes = new CoreGroupModeStore(stateDir), chats = new CoreKnownChatStore(stateDir);
    for (let step = 0, count = int(next, 1, 9); step < count; step++) {
      const chat = `chat-${int(next, 0, 4)}`, kind = pick(next, ["set", "unset", "clear", "record", "record", "list", "is", "ids", "ids", "get"]), sent = message(next);
      const run = (): Promise<unknown> => {
        switch (kind) {
          case "set": case "unset": return modes.setListenAll(chat, kind === "set");
          case "clear": return modes.clearListenAll();
          case "is": return Promise.all([modes.isListenAll(chat), modes.countListenAll()]);
          case "record": return chats.record(sent, new Date(Date.UTC(2026, 0, 1 + (step * 5) % 9)));
          case "ids": return verifyCoreNumericIds(stateDir, sent);
          case "get": return chats.get(sent.conversationKey);
          default: return chats.list(step);
        }
      };
      let out: string;
      try { out = JSON.stringify(clean(await run())) ?? "undefined"; } catch (error) { out = error instanceof SyntaxError ? "! SyntaxError" : `! ${(error as Error).message}`; }
      ops.push([kind, chat, sent, step, out]);
    }
    const files = readdirSync(stateDir).sort().filter((name) => !name.includes(".corrupt") && !name.endsWith(".lock"));
    results.push({ before, ops, files: Object.fromEntries(files.map((name) => [name, readFileSync(path.join(stateDir, name), "utf8")])), corrupt: readdirSync(stateDir).filter((name) => name.includes("corrupt")).length });
    rmSync(stateDir, { recursive: true });
  }
  return results;
}

const only = process.env.CARDS_ONLY?.split(","), make = async (name: string, value: () => unknown) => (!only || only.includes(name) ? { [name]: await value() } : {});
const output = { ...await make("dates", () => dates), ...await make("tools", () => withChannelProfile("gateway", tools)), ...await make("feedback", () => feedback), ...await make("terminations", () => terminations), ...await make("asyncInputs", asyncInputs), ...await make("restarts", () => withChannelProfile("gateway", restarts)), ...await make("stores", () => withChannelProfile("gateway", stores)) };
const short = (json: string) => json.replaceAll("x".repeat(4001), "@4001").replaceAll("x".repeat(4000), "@4000").replaceAll("d".repeat(200), "@200");
const file = process.env.CARDS_OUT ?? path.join(import.meta.dirname, "cards-tools.json");
writeFileSync(file, `{\n${Object.entries(output).map(([key, value]) => `${JSON.stringify(key)}: ${Array.isArray(value) ? `[\n${value.map((one) => short(JSON.stringify(one))).join(",\n")}\n]` : JSON.stringify(value)}`).join(",\n")}\n}\n`);
console.log(Object.entries(output).map(([key, value]) => `${key} ${(value as unknown[]).length}`).join(", "));
