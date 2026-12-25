// Notices, approval, queue, command, settings, account and board cards as the
// real worker renders them, for crates/cards/tests/other_cards.rs.
// Run: npx tsx bot-worker/vectors/cards-cards.ts
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

const NOW = 1_800_000_000_000;
const codexHome = mkdtempSync(path.join(os.tmpdir(), "cards-codex-"));
process.env.HOME = codexHome; process.env.CODEX_HOME = codexHome; process.env.PATH = "";
const { withChannelProfile } = await import("../../src/core/channel-profile.js");
const { withPlatformPolicy } = await import("../../src/core/platform-policy.js");
const R = await import("../../src/core/card-renderer.js");
const C = await import("../../src/core/command-cards.js");
const S = await import("../../src/core/config-card.js");
const A = await import("../../src/core/account-card.js");
const { renderCoreBoardTaskCard } = await import("../../src/core/board-card.js");
const N = await import("../../src/core/background-task-notice.js");
const P = await import("../../src/core/approval-scopes.js");
import type { Locale } from "../../src/runtime/locale.js";
import { clean, digest, int, pick, random, text, whole, type Next } from "./cards-lib.js";

const cases = Number(process.env.CARDS_CASES ?? 0), seed = Number(process.env.CARDS_SEED ?? 1);
const locales: Locale[] = ["zh", "en", "ja"], scopes = [undefined, undefined, {}, { once: "once" }, { once: "turn", session: "turn" }, { once: "once", session: "session" }, { once: "once", session: "always" }, { session: "always" }] as const;
const shown = (card: unknown) => digest(JSON.stringify(clean(card)) ?? "undefined");
const long = (next: Next) => pick(next, [() => text(next, 6), () => text(next, 6), () => text(next, 6), () => "", () => "  \n", () => "长".repeat(int(next, 4990, 5010)), () => "| a | b |\n|---|---|\n| 1 | 2 |\n\n".repeat(7), () => "🙂".repeat(3000)])();
const chat = (next: Next) => ({ conversationKey: pick(next, ["lark:chat-a", "user:\"b\"", ""]), bridgeChatType: pick(next, ["private", "group"] as const), larkChatId: pick(next, ["chat-a", "chat-all"]), bridgeChatId: pick(next, [1, 4_294_967_295]), ...pick(next, [{}, { replyInThread: true }, { replyInThread: false }]) });

// Each case: the renderer, its input and the card's digest.
const makers: Record<string, (next: Next) => [unknown, unknown]> = {
  notification: (next) => {
    const input = { header: pick(next, ["后台任务完成", "Done **x**", ""]), body: long(next), locale: pick(next, locales), background: pick(next, [undefined, { origin: "bound", context: "ctx" }, { origin: pick(next, ["bound", "unattributed"]), context: text(next, 1), status: pick(next, ["completed", " Failed ", "killed", "error", "running", "", "odd", "stopped", "success"]), ...pick(next, [{}, { contentKind: "command_output" }]), ...pick(next, [{}, { conversationWork: true }]) }]) };
    return [input, R.renderCoreNotificationCard(input.header, input.body, input.locale, input.background as never)];
  },
  reminder: (next) => { const input = { body: long(next), locale: pick(next, locales) }; return [input, R.renderCoreReminderCard(input.body, input.locale)]; },
  approval: (next) => {
    const input = { profile: "gateway" as const, requestId: "r-1", toolName: pick(next, ["Bash", "mcp__a__b", "`x`"]), locale: pick(next, locales), approvalScopes: pick(next, scopes), ...pick(next, [{}, { workerName: " helper " }, { workerName: " " }]), ...pick(next, [{}, { replyInThread: true }]), ...pick(next, [{}, {}, { decidedStatus: "✅ 已允许" }, { decidedStatus: "" }]),
      ...pick<Record<string, unknown>>(next, [{}, { toolInput: null }, { toolInput: { command: "ls `a` ```b``` ````", "10": 1, "2": [1.5, 1e21, null] } }, { toolInput: "text" }, { toolInput: { command: text(next, 5), nested: { a: [], b: {}, c: [{ d: "长".repeat(int(next, 1, 3000)) }] } } }, { toolInput: [] }, { toolInput: 5 }]) };
    return [input, R.renderCoreApprovalCard(input as never)];
  },
  queueWait: (next) => { const { larkChatId: _, bridgeChatId: __, ...where } = chat(next); const input = { profile: "gateway" as const, ...where, locale: pick(next, locales), ...pick(next, [{}, { taskId: "task-1" }]) }; if (next() < 0.3) delete (input as { bridgeChatType?: string }).bridgeChatType; return [input, R.renderCoreQueueWaitCard(input)]; },
  queueLifecycle: (next) => { const input = { taskId: pick(next, ["task-1", undefined, ""]), conversationKey: "k", state: pick(next, ["started", "skipped"] as const), text: text(next, 1) }; return [input, R.renderCoreQueueLifecycleCard({ profile: "gateway", taskId: input.taskId, conversationKey: input.conversationKey }, input.state, input.text)]; },
  queueCancelled: (next) => { const input = { locale: pick(next, locales), task: pick(next, [undefined, "task-1"]) }; return [input, R.renderCoreQueueCancelledCard(input.locale, input.task ? { profile: "gateway", taskId: input.task, conversationKey: "k" } : undefined)]; },
  commandResult: (next) => { const input = { command: pick(next, ["/help", "/status · x"]), content: long(next) }; return [input, C.renderCommandResultCard(input.command, input.content)]; },
  usage: (next) => {
    const count = () => pick(next, [0, 7, 1234, 1234567, 98765432101, 1e15]);
    const usage = { totalInputTokens: count(), totalOutputTokens: count(), totalCachedTokens: count(), totalCostUsd: pick(next, [0, 0.00005, 0.00015, 12.34565, 1234.5, 0.1 + 0.2]), requestCount: pick(next, [0, 1, 1200]), ...pick(next, [{}, { unmeteredRequestCount: 0 }, { unmeteredRequestCount: 1501 }]), ...pick(next, [{}, { reportedCostRequestCount: 1 }, { reportedCostRequestCount: 1200 }]), ...pick(next, [{}, { estimatedCostUsd: 0.00129, estimatedRequestCount: 1, estimateRatesDate: "2026-12-24" }, { estimatedCostUsd: 1234.5, estimatedRequestCount: 1100 }]), ...pick(next, [{}, { unpricedRequestCount: 0 }, { unpricedRequestCount: 1100 }]), lastUpdatedAt: pick(next, ["", "2026-05-06T07:08:09.123Z", "bad", "2026-05-06T07:08:09+08:00"]) };
    const input = { usage, locale: pick(next, locales), note: pick(next, ["", "note"]) };
    return [input, C.renderCommandUsageCard(usage, input.locale, input.note)];
  },
  status: (next) => { const input = { ...chat(next), locale: pick(next, locales), markdown: long(next) }; return [input, C.renderCoreStatusCard(input)]; },
  resumeScan: (next) => {
    const { larkChatId: _, bridgeChatId: __, ...where } = chat(next);
    const sessions = Array.from({ length: pick(next, [0, 1, 3, 28]) }, (_, i) => ({ sessionId: `s-\`${i}\``, dirName: `-work-${i}`, displayName: pick(next, ["demo", "项目 **x**"]), workspacePath: pick(next, ["/srv/`a`", undefined, ""]), minutesAgo: pick(next, [-5, 0, 1, 59, 60, 125, 5000]) }));
    const input = { ...where, kind: pick(next, ["claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode"] as const), locale: pick(next, locales), sessions };
    return [input, C.renderCoreResumeScanCard({ ...input, sessions: sessions.map(({ minutesAgo, ...one }) => ({ ...one, modifiedAt: new Date(NOW - minutesAgo * 60_000) })) as never })];
  },
  account: (next) => { const input = { stateDir: pick(next, ["/srv/state/bot-1", "/srv/state/bot-1/", "rel"]), locale: pick(next, locales), ...pick(next, [{}, { instanceName: "tester" }]) }; return [input, A.renderLarkAccountCard(input)]; },
  board: (next) => { const { larkChatId: _, ...where } = chat(next); const input = { ...where, locale: pick(next, locales), markdown: text(next, 2), task: { id: `t${int(next, 1, 9)}`, status: pick(next, ["triage", "todo", "ready", "running", "blocked", "review", "done", "archived", "scheduled"]) } }; return [input, renderCoreBoardTaskCard(input as never)]; },
  backgroundNotice: (next) => {
    const event = { type: "task_notification", text: pick(next, ["", "body", text(next, 2)]), ...pick(next, [{}, { origin: "bound" }, { origin: "unattributed" }]), ...pick(next, [{}, {}, { reason: "no_result" }, { reason: "engine_exit" }]), ...pick(next, [{}, { summary: " Build " }, { summary: " " }]), ...pick(next, [{}, { note: "review_timeout" }, { note: "review_failed" }, { note: "review_interrupted" }, { note: "artifact_delivery_unconfirmed" }]) } as never;
    const input = { event, locale: pick(next, locales), replyTo: pick(next, [undefined, "m1"]) };
    return [input, [N.backgroundTaskBody(event, input.locale), N.backgroundTaskReplyTo(event, input.replyTo) ?? null, N.backgroundTaskContext(event, input.locale) ?? null]];
  },
  scope: (next) => { const input = { scopes: pick(next, scopes), choice: pick(next, ["once", "session", "deny"] as const), locale: pick(next, locales), completed: next() < 0.5 }; return [input, [P.approvalScope(input.scopes, input.choice) ?? null, P.approvalScopeLabel(input.scopes, input.choice, input.locale, input.completed), P.unsupportedApprovalScope(input.locale)]]; },
};
function cards() {
  const next = random(seed * 23 + 1);
  Date.now = () => NOW;
  return Object.entries(makers).flatMap(([name, make]) => Array.from({ length: cases || 60 }, () => { const [input, card] = make(next); return [name, clean(input), shown(card)]; }));
}
const commands = ["/config", " /config x", "/configs", "/CONFIG\n", "config", "/account", "/account@bot x", "/Account ", "/accounts", "/account@", "/account@机器"].map((one) => [one, S.isCoreConfigCommand(one), A.isLarkAccountCommand(one)]);
const actionValues = [{ cctb_lark: "config", conversationKey: "k", action: "engine" }, { cctb_lark: "config", conversationKey: "", action: "submit" }, { cctb_lark: "config", conversationKey: 1, action: "engine" }, { cctb_lark: "config", conversationKey: "k", action: "other" }, { cctb_lark: "board", conversationKey: "k", action: "engine" }, {}].map((one) => [one, S.isCoreConfigCardActionValue(one)]);

// The settings card after every action, and the settings the actions leave.
const ENGINES = ["codex", "claude", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode"];
function settings(next: Next) {
  const engine = pick(next, ENGINES);
  return JSON.parse(JSON.stringify({ engine, ...pick(next, [{}, { model: "model-x" }]), ...pick(next, [{}, { effort: pick(next, ["low", "high", "max"]) }]), ...pick(next, [{}, { codexServiceTier: pick(next, ["fast", "flex", "ultrafast", "default", "priority"]) }]), ...pick(next, [{}, { claudeFastMode: true }]), ...pick(next, [{}, { approvalMode: pick(next, ["normal", "full-auto", "bypass", "odd"]) }]), ...pick(next, [{}, { kimiAutoNeverAskAcknowledged: true }]), ...pick(next, [{}, {}, {}, engine === "pi" || engine === "omp" ? {} : { role: "dispatcher" }]), ...pick(next, [{}, { locale: "en" }]), ...pick(next, [{}, { workspacePath: "/srv/work" }]), ...pick(next, [{}, { budgetUsd: 5, future: { a: 1 } }]) }));
}
async function configs() {
  const next = random(seed * 29 + 5), results: unknown[] = [];
  for (let index = 0; index < (cases || 120); index++) {
    const stateDir = mkdtempSync(path.join(os.tmpdir(), "cards-config-")), steps: unknown[] = [], file = (name: string) => { try { return readFileSync(path.join(stateDir, name), "utf8"); } catch { return null; } };
    const config = pick(next, [undefined, "{broken", ...Array.from({ length: 9 }, () => settings(next))]), codex = pick(next, ["", "service_tier = \"fast\"\nmodel = \"m-default\"\nmodel_reasoning_effort = \"high\"\n", "service_tier = \"flex\"\n"]);
    writeFileSync(path.join(codexHome, "config.toml"), codex);
    if (config !== undefined) writeFileSync(path.join(stateDir, "config.json"), typeof config === "string" ? config : JSON.stringify(config));
    const sessions = next() < 0.6 ? { chats: [{ telegramChatId: 1, codexSessionId: "s-1", status: "idle", updatedAt: "2026-01-01T00:00:00.000Z" }] } : undefined, known = next() < 0.4 ? { chats: [{ chatId: "chat-a", conversationKey: "lark:chat-a", bridgeChatId: 1, bridgeAccessChatId: 1, chatType: "group", label: "一组", lastSeenAt: "2026-01-01T00:00:00.000Z" }] } : undefined;
    if (sessions) writeFileSync(path.join(stateDir, "session.json"), JSON.stringify(sessions));
    if (known) writeFileSync(path.join(stateDir, "known-chats.json"), JSON.stringify(known));
    const where = { ...chat(next), locale: pick(next, locales), ...pick(next, [{}, { requireMentionInGroup: false }, { requireMentionInGroup: true }]) };
    const render = async (notice?: string) => { try { return digest((JSON.stringify(clean(await S.renderCoreConfigCard({ stateDir, ...where, ...(notice === undefined ? {} : { notice }) })))).replaceAll(stateDir, "<dir>")); } catch (error) { return `! ${(error as Error).message}`; } };
    const first = await render();
    for (let step = 0, count = int(next, 1, 4); step < count; step++) {
      const claude = () => (file("config.json") ?? "").includes('"engine": "claude"') || typeof config === "object" && config.engine === "claude";
      const fields = { engine: () => pick(next, [...ENGINES, "bad", undefined]), fast: () => pick(next, ["on", "off", "off", "x", undefined]), yolo: () => pick(next, ["on", "off", "unsafe", "x"]), locale: () => pick(next, ["zh", "en", "ja", "fr"]), group: () => pick(next, ["all", "at", "status", undefined]), refresh: () => "now", submit: () => pick(next, ["fast_keep_v1", undefined]) };
      const action = pick(next, ["engine", "engine", "fast", "yolo", "locale", "group", "refresh", "submit", "submit", "submit"] as const);
      let value = { cctb_lark: "config", action, value: fields[action](), conversationKey: where.conversationKey, bridgeChatType: where.bridgeChatType, larkChatId: where.larkChatId };
      let form: Record<string, unknown> | undefined = action === "submit" ? pick(next, [undefined, {}, ...Array.from({ length: 8 }, () => ({ ...pick(next, [{}, { engine: pick(next, ENGINES) }, { engine: { value: "kimi" } }]), ...pick(next, [{}, { fast: pick(next, ["keep", "on", "off"]) }]), ...pick(next, [{}, { yolo: pick(next, ["on", "off", "unsafe"]) }]), ...pick(next, [{}, { locale: pick(next, ["zh", "en", "ja", "fr"]) }]), ...pick(next, [{}, { group: pick(next, ["keep", "all", "at"]) }]), ...pick(next, [{}, { odd: 5, yolo: 5 }]) }))]) : undefined;
      // Turning Claude's Fast Mode on asks the installed CLI; that is checked apart from this.
      if (value.value === "on" && action === "fast" && claude()) value = { ...value, value: "off" };
      if (form?.fast === "on" && (claude() || form.engine === "claude")) form = { ...form, fast: "off" };
      value = JSON.parse(JSON.stringify(value));
      let answer: string;
      try { answer = await S.applyCoreConfigCardAction(stateDir, value as never, where.locale, form); } catch (error) { answer = `! ${error instanceof SyntaxError ? "SyntaxError" : (error as Error).message}`; }
      steps.push([value, form ?? null, whole(answer).replaceAll(stateDir, "<dir>"), await render(answer)]);
    }
    const written = file("config.json"), left = file("session.json");
    results.push({ config, codex, sessions, known, where, first, steps, written: written && digest(written), left: left && digest(left) });
    rmSync(stateDir, { recursive: true });
  }
  return results;
}
const policy = { requiresMention: async (_: string, chatId: string, standard?: boolean) => chatId !== "chat-all" && standard !== false, groupMode: async (_: string, chatId: string | undefined, group: boolean, action: string, locale: Locale) => `[${chatId} ${group} ${action} ${locale}]` };

const only = process.env.CARDS_ONLY?.split(","), inApp = <T>(work: () => T) => withChannelProfile("gateway", () => withPlatformPolicy(policy, work));
const make = async (name: string, value: () => unknown) => (!only || only.includes(name) ? { [name]: await inApp(value) } : {});
mkdirSync(codexHome, { recursive: true });
const output = { commands, actionValues, ...await make("configs", configs), ...await make("cards", cards) };
const short = (json: string) => json.replaceAll("长".repeat(4990), "@long").replaceAll("🙂".repeat(3000), "@smile");
writeFileSync(process.env.CARDS_OUT ?? path.join(import.meta.dirname, "cards-cards.json"), `{\n${Object.entries(output).map(([key, value]) => `${JSON.stringify(key)}: [\n${(value as unknown[]).map((one) => short(JSON.stringify(one))).join(",\n")}\n]`).join(",\n")}\n}\n`);
rmSync(codexHome, { recursive: true });
console.log(Object.entries(output).map(([key, value]) => `${key} ${(value as unknown[]).length}`).join(", "));
