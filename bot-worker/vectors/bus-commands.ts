// Runs the team commands of src/core/shared for the App (channel "gateway") and
// records everything they say, start and write, for crates/bus/tests/commands.rs.
// Run: npx tsx bot-worker/vectors/bus-commands.ts
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { BusProtocolError } from "../../src/bus/bus-protocol.js";
import type { BusCrewConfig } from "../../src/bus/bus-config.js";
import { renderCoreBoardTaskCard } from "../../src/core/board-card.js";
import { handleBoardCoreCommand } from "../../src/core/shared/board-commands.js";
import { handleCrewCoreWorkflow } from "../../src/core/shared/crew-workflow.js";
import { handleDelegationCoreCommand } from "../../src/core/shared/delegation-commands.js";
import { handleMiniBusCoreCommand } from "../../src/core/shared/mini-bus-commands.js";
import { ChatQueue } from "../../src/runtime/chat-queue.js";
import type { Locale } from "../../src/runtime/locale.js";
import type { BoardTaskRecord } from "../../src/state/board-store.js";

const root = mkdtempSync(path.join(tmpdir(), "tb-bus-commands-"));

/** The first unused answer whose conditions hold; `always` ones stay. */
interface Answer { has?: string; to?: string; always?: true; text?: string; usage?: { inputTokens: number; outputTokens: number; cachedTokens?: number; costUsd?: number }; error?: { message: string; code?: string; retryable?: boolean } }
interface Step {
  run: "delegation" | "mini" | "crew" | "board"; text: string; locale?: Locale; chatType?: string; chatId?: number; thread?: number; instance?: string;
  cfg?: { budgetUsd?: number; disableRuntimeTimeout?: true; resume?: string }; answers?: Answer[]; members?: string[]; agentBus?: true; crew?: BusCrewConfig; aborted?: true;
}
interface Scenario { name: string; bus?: unknown; steps: Step[] }

const usage = { inputTokens: 10, outputTokens: 20 };
const paid = { inputTokens: 1200, outputTokens: 340, cachedTokens: 5, costUsd: 0.75 };
const roles = { researcher: "r", analyst: "a", writer: "w", reviewer: "v" };
const crew = { enabled: true, workflow: "research-report" as const, coordinator: "owner", roles, maxResearchQuestions: 4, maxRevisionRounds: 1 };
const bus = { peers: ["peer", "writer", "slow"], secret: "s", parallel: ["owner", "peer", "slow"], chain: ["peer", "writer"], verifier: "peer" };
const long = "```text\n" + "完整的一行，不应该因 Telegram 字数限制拆开。😀\n".repeat(40) + "```";
const locales: Locale[] = ["zh", "en", "ja"];
const failures: Answer["error"][] = [
  { code: "timeout", message: "raw deadline", retryable: false }, { code: "connection_lost", message: "raw socket", retryable: false }, { code: "server_busy", message: "busy", retryable: true },
  { code: "peer_not_allowed", message: "no" }, { code: "instance_not_found", message: "gone" }, { code: "cancelled", message: "raw cancel" }, { message: "Error: 普通 failure  \n second line" }, { message: "" },
];
const scenarios: Scenario[] = [];

// --- /btw, /ask, /fan, /chain, /verify --------------------------------------
const incomplete = ["/ask", "/ask peer", "/ask peer \u200b", "/fan", "/CHAIN  ", "/verify\n", "/fan@bot \u200b", "/fan --bots=peer", "/chain --bots=peer --", "/VERIFY@bot --bots=peer -- \n", "/fan --bots=one,two --", "/chain --bots=peer -- \u200d", "/verify --bots=peer -- \u2060", "/btw", "/btw \u200b",
  "/fan --bots= -- x", "/fan --bots=peer,peer -- x", "/fan --bots=stranger -- x", "/verify --bots=peer,writer -- x", "/chain --bots=owner -- x", "/fan --bots=peer x"];
const ordinary = ["/fantastic", "请解释 /fan", "/asker", "", "   ", "/ask@", "/board", "/fan\u2003x"];
for (const locale of locales) scenarios.push({ name: `incomplete ${locale}`, bus, steps: [...incomplete, ...ordinary].map(text => ({ run: "delegation", text, locale, answers: [{ always: true, text: "ok" }] })) });
const answers = (text: string): Answer[] => [{ to: "owner", text: `own ${text}`, usage }, { to: "peer", text: `peer ${text}` }, { to: "slow", text: `slow ${text}` }, { to: "writer", text: `writer ${text}` }];
for (const locale of locales) scenarios.push({ name: `delegation ${locale}`, bus, steps: [
  ...["/btw hello", "/ask peer  please\nlook ", "/ask owner hello", "/ask stranger hello", "/fan compare", "/chain improve", "/verify check", "/fan --bots=peer,writer -- both", "/chain --bots=writer,peer -- both", "/verify --bots=writer -- both", "/FAN@some_bot --bots=peer --\nlines\nhere"]
    .map((text): Step => ({ run: "delegation", text, locale, answers: answers("answer") })),
  ...["/btw empty", "/ask peer empty", "/fan empty", "/chain empty", "/verify empty"].map((text): Step => ({ run: "delegation", text, locale, answers: [{ always: true, text: "  \n" }] })),
  ...failures.flatMap(error => ["/btw x", "/ask peer x", "/fan x", "/chain x", "/verify x"].map((text): Step => ({ run: "delegation", text, locale, answers: [{ always: true, error }] }))),
  ...failures.slice(0, 2).flatMap(error => ["/fan x", "/chain x", "/verify x"].map((text): Step => ({ run: "delegation", text, locale, answers: [{ to: "peer", text: "first" }, { to: "owner", text: "mine", usage: paid }, { always: true, error }] }))),
  ...["/btw x", "/ask peer x", "/fan x", "/chain x", "/verify x", "/fan", "hello"].map((text): Step => ({ run: "delegation", text, locale, aborted: true, answers: [{ always: true, text: "late" }] })),
] });
scenarios.push({ name: "delegation without a bus", steps: ["/ask peer x", "/fan x", "/chain x", "/verify x", "/fan --bots=peer -- x"].flatMap((text): Step[] => [{ run: "delegation", text, answers: answers("a") }, { run: "delegation", text, locale: "en", answers: answers("a") }]) });
scenarios.push({ name: "only itself", bus: { ...bus, parallel: ["owner"], chain: ["peer", "owner"], verifier: "owner" }, steps: ["/fan x", "/chain x", "/verify x", "/fan --bots=owner -- x", "/verify --bots=owner -- x"].map((text): Step => ({ run: "delegation", text, locale: "en", answers: answers("a") })) });
scenarios.push({ name: "everybody", bus: { peers: "*", secret: "s" }, steps: ["/fan --bots=x,y -- 任务", "/fan x"].map((text): Step => ({ run: "delegation", text, answers: [{ always: true, text: "ok" }] })) });
scenarios.push({ name: "budget and options", bus, steps: [
  { run: "delegation", text: "/btw one", locale: "en", cfg: { budgetUsd: 1, disableRuntimeTimeout: true, resume: "/tmp/workspace" }, thread: 7, answers: [{ always: true, text: long, usage: paid }] },
  { run: "delegation", text: "/fan two", locale: "en", cfg: { budgetUsd: 1 }, thread: 7, chatType: "group", answers: [{ always: true, text: "x", usage: paid }] },
  ...["/btw x", "/ask peer x", "/fan x", "/chain x", "/verify x"].flatMap((text): Step[] => [{ run: "delegation", text, cfg: { budgetUsd: 1 }, answers: answers("a") }, { run: "delegation", text, locale: "en", cfg: { budgetUsd: 1.005 }, answers: answers("a") }]),
  { run: "mini", text: "/mini status", chatType: "supergroup", cfg: { budgetUsd: 1 } },
  { run: "board", text: "/board add x", cfg: { budgetUsd: 1 } },
] });
for (const members of [["peer", "slow"], ["peer"], ["owner", "peer"], ["stranger"], []]) scenarios.push({ name: `agent bus ${members.join()}`, bus, steps: ["fan", "chain", "verify"].flatMap((mode): Step[] => [
  { run: "delegation", text: `/${mode} --bots=${members.join()} -- together`, members, answers: answers("shared") },
  { run: "delegation", text: `/${mode} --bots=${members.join()} -- together`, members: ["peer"], locale: "en", answers: [{ to: "peer", error: failures[0] }, { always: true, text: "rest" }] },
]) });

// --- crew -------------------------------------------------------------------
const findings: Answer[] = [{ to: "r", has: "One", text: "Finding one" }, { to: "r", has: "Two", text: "Finding two" }];
const pass = "VERDICT: PASS\nISSUES:\n- none";
const split = (text: string): Answer => ({ to: "owner", text, usage });
const wholeCrew = (review: string[], drafts = ["Draft", "Second", "Third"]): Answer[] => [split("1. One?\n2) Two?"), ...findings, { to: "a", text: "Analysis" }, ...drafts.map(text => ({ to: "w", text })), ...review.map(text => ({ to: "v", text }))];
const crewStep = (text: string, answers: Answer[], more: Partial<Step> = {}): Step => ({ run: "crew", text, locale: "en", answers, ...more });
const revise = "verdict: revise\nissues:\n- Add numbers.";
const crewBus = { peers: "*", secret: "s", crew };
for (const locale of locales) scenarios.push({ name: `crew ${locale}`, bus: crewBus, steps: [
  crewStep("Analyze this.", wholeCrew([pass]), { locale, cfg: { disableRuntimeTimeout: true, resume: "/tmp/workspace" }, thread: 5 }),
  crewStep("Analyze this.", wholeCrew([revise, pass]), { locale }),
  crewStep("Analyze this.", wholeCrew([revise, revise]), { locale }),
  crewStep("Analyze this.", wholeCrew(["no verdict at all"]), { locale }),
  crewStep("Analyze this.", [split("1. One?\n2. Two?"), findings[0]!, { to: "r", error: { message: "research timeout" } }, ...wholeCrew([pass]).slice(3)], { locale }),
  crewStep("Analyze this.", [split("1. One?\n2. Two?"), { to: "r", always: true, error: failures[0] }, ...wholeCrew([pass]).slice(3)], { locale }),
  ...["a", "w", "v"].flatMap(to => (to === "a" && locale === "zh" ? failures : failures.slice(5, 7)).map(error => crewStep("Analyze this.", [split("1. One?\n2. Two?"), ...findings, { to, error }, ...wholeCrew([pass]).slice(3)], { locale }))),
  crewStep("Analyze this.", [{ to: "owner", error: { message: "engine failed" } }], { locale }),
  crewStep("Analyze this.", [split("  ")], { locale }),
  crewStep("Analyze this.", [split("- One?\n* Two?\n• One?\n\n3. Two?\r\n4) five\n5. six\n6. seven\n7. eight"), { to: "r", always: true, text: "f" }, ...wholeCrew([pass]).slice(3)], { locale }),
  crewStep("Analyze this.", wholeCrew([pass]), { locale, cfg: { budgetUsd: 0.0001 } }),
  crewStep("Analyze this.", wholeCrew([pass]), { locale, aborted: true }),
  crewStep("Analyze this.", wholeCrew([pass]), { locale, instance: "somebody" }),
  crewStep("  ", wholeCrew([pass]), { locale }),
  crewStep("/status", wholeCrew([pass]), { locale }),
] });
scenarios.push({ name: "crew off", bus, steps: [crewStep("Analyze", [])] });
scenarios.push({ name: "crew without limits", bus: { ...crewBus, crew: { ...crew, maxResearchQuestions: 1, maxRevisionRounds: 0 } }, steps: [crewStep("Analyze", wholeCrew([revise])), crewStep("Analyze", wholeCrew([pass]))] });
const task = { ...crew, coordinator: "owner", roles: { researcher: "peer", analyst: "owner", writer: "writer", reviewer: "peer" }, maxResearchQuestions: 2, maxRevisionRounds: 0 };
const taskAnswers: Answer[] = [split("1. One?\n2. Two?"), { to: "peer", has: "One", text: "Finding one" }, { to: "peer", has: "Two", text: "Finding two" }, { to: "owner", text: "Analysis" }, { to: "writer", text: "Draft" }, { to: "peer", text: pass }];
for (const locale of locales) scenarios.push({ name: `crew of the agent bus ${locale}`, bus, steps: [
  crewStep("研究这个问题", taskAnswers, { locale, crew: task, agentBus: true }),
  crewStep("研究这个问题", taskAnswers, { locale, crew: { ...task, roles: { ...task.roles, writer: "stranger" } }, agentBus: true }),
  crewStep("研究这个问题", taskAnswers, { locale, crew: { ...task, roles: { ...task.roles, writer: "stranger" } } }),
] }, { name: `crew of the agent bus, off ${locale}`, steps: [crewStep("研究这个问题", taskAnswers, { locale, crew: task, agentBus: true }), crewStep("x", taskAnswers, { locale, crew: { ...task, roles: { researcher: "owner", analyst: "owner", writer: "owner", reviewer: "owner" } }, agentBus: true })] });

// --- /mini ------------------------------------------------------------------
const group = { chatType: "supergroup", chatId: -100123 };
const topic = (text: string, thread: number, locale: Locale, answers: Answer[] = [], more: Partial<Step> = {}): Step => ({ run: "mini", text, locale, thread, answers, ...group, ...more });
const many = Array.from({ length: 60 }, (_, index) => `missing_peer_${index}`).join(" ");
for (const locale of locales) scenarios.push({ name: `mini ${locale}`, steps: [
  ...["/mini", "/mini help", "/mini status", "/mini list", "/mini nonsense", "/mini here", "/mini here bad name", "/mini here 名字", "/mini here UPPER", "/mini rm nobody", "/mini rm", "/mini order", "/mini chain-order", `/mini order ${many}`, "/mini verifier", "/mini verifier nobody", "/mini role", "/mini role boss x", "/mini role writer", "/mini role writer nobody", "/mini ask", "/mini ask writer", "/mini ask writer x", "/mini fan", "/mini fan x", "/mini chain x", "/mini verify x", "/mini crew", "/mini crew other x", "/mini crew research-report", "/mini crew research-report x", "/minimal", "mini", "/mini@bot status", "/MINI Status"].map(text => topic(text, 99, locale)),
  ...["/mini here planner", "/mini status", "/mini ask planner x"].map(text => topic(text, 99, locale, [], { chatType: "private", chatId: 123 })),
  topic("/mini here general", 0, locale, [], { thread: undefined }), topic("/mini rm general", 0, locale, [], { thread: undefined }),
  topic("/mini here planner", 21, locale), topic("/mini here writer", 31, locale), topic("/mini here scribe", 31, locale), topic("/mini here writer", 31, locale), topic("/mini here reviewer", 41, locale), topic("/mini status", 99, locale), topic("/mini rm scribe", 99, locale),
  topic("/mini ask writer draft  this\nplease", 22, locale, [{ text: "writer answer", usage }], { cfg: { disableRuntimeTimeout: true, resume: "/tmp/workspace" } }),
  topic("/mini ask writer myself", 31, locale, [{ text: "self" }]), topic("/mini ask WRITER x", 22, locale, [{ text: "upper" }]), topic("/mini ask writer empty", 22, locale, [{ text: " " }]), topic("/mini ask writer long", 22, locale, [{ text: long }]),
  topic("/mini fan compare options", 99, locale, [{ to: "21", text: "plan" }, { to: "31", text: "write", usage: paid }, { to: "41", text: "" }]), topic("/mini fan compare", 21, locale, [{ to: "31", error: { message: "engine failed" } }, { to: "41", text: "ok" }]), topic("/mini fan compare", 21, locale, [{ always: true, error: failures[0] }]),
  ...["/mini parallel", "/mini parallel reviewer nobody", "/mini parallel reviewer planner reviewer", "/mini fan-order reviewer planner", "/mini status"].map(text => topic(text, 99, locale)), topic("/mini fan compare", 99, locale, [{ to: "21", text: "plan" }, { to: "41", text: "fine" }]), topic("/mini fan compare", 21, locale, [{ to: "41", text: "fine" }]), topic("/mini parallel planner", 99, locale), topic("/mini fan compare", 21, locale, []),
  topic("/mini chain launch", 99, locale, [{ to: "21", text: "plan" }, { to: "31", text: "draft" }, { to: "41", text: "fine" }]),
  topic("/mini order writer planner", 99, locale), topic("/mini order writer writer", 99, locale), topic("/mini chain launch", 99, locale, [{ to: "31", text: "draft" }, { to: "21", text: "plan" }]), topic("/mini chain launch", 31, locale, [{ to: "21", text: "plan" }]), topic("/mini chain launch", 99, locale, [{ to: "31", text: "draft" }, { error: { message: "engine failed" } }]),
  topic("/mini verify solve", 99, locale, [{ text: "current" }, { text: "good" }]), topic("/mini verifier reviewer", 99, locale), topic("/mini status", 99, locale), topic("/mini verify solve this", 99, locale, [{ to: "99", text: "current answer", usage }, { to: "41", text: "looks good", usage }]), topic("/mini verify writer solve this", 99, locale, [{ to: "99", text: "current answer" }, { to: "31", text: "looks good" }]),
  topic("/mini verify solve", 41, locale, [{ text: "current" }, { text: "good" }]), topic("/mini verify writer", 99, locale, [{ text: "current" }, { text: "good" }]), topic("/mini verify solve", 99, locale, [{ to: "99", text: "current" }, { error: failures[1] }]), topic("/mini verify solve", 99, locale, [{ to: "99", error: { message: "engine failed" } }]),
  topic("/mini verifier OFF", 99, locale), topic("/mini verify solve", 99, locale, []),
  topic("/mini role researcher planner", 99, locale), topic("/mini crew research-report x", 99, locale), topic("/mini role analyst planner", 99, locale), topic("/mini role writer writer", 99, locale), topic("/mini role reviewer reviewer", 99, locale), topic("/mini status", 99, locale), topic("/mini crew research-report x", 99, locale),
  topic("/mini here analyst", 51, locale), topic("/mini role ANALYST analyst", 99, locale), topic("/mini crew limits", 99, locale), topic("/mini crew research-report Analyze the  market.", 99, locale, [{ has: "One", to: "21", text: "Finding one" }, { has: "Two", to: "21", text: "Finding two" }, { to: "51", text: "Analysis", usage }, { to: "31", text: "Draft" }, { to: "41", text: revise }, { to: "31", text: "Better" }, { to: "41", text: pass }, { text: "1. One?\n2. Two?" }]),
  topic("/mini crew research-report again", 21, locale, [{ always: true, text: "x" }]), topic("/mini crew research-report again", 99, locale, [{ to: "51", error: { message: "engine failed" } }, { always: true, text: "1. x" }]), topic("/mini role writer off", 99, locale), topic("/mini rm writer", 99, locale), topic("/mini status", 99, locale), topic("/mini list", 99, locale, [], { chatId: -5 }),
  ...["/mini ask planner x", "/mini fan x", "/mini chain x", "/mini verify planner x", "/mini crew research-report x"].flatMap(text => [topic(text, 99, locale, [{ always: true, text: "ok" }], { cfg: { budgetUsd: 0.1 } }), topic(text, 99, locale, [{ always: true, text: "late" }], { aborted: true })]),
] });

// --- /board -----------------------------------------------------------------
const board = (text: string, answers: Answer[] = [], more: Partial<Step> = {}): Step => ({ run: "board", text, answers, chatType: "group", chatId: 5, ...more });
const plan = JSON.stringify({ tasks: [{ key: "design", title: "Design auth schema", assignee: "planner", acceptanceCriteria: ["schema reviewed"] }, { key: "build", title: "Build auth API", assignee: "backend", dependencies: ["design"], labels: ["code"], priority: "high" }] });
for (const locale of locales) scenarios.push({ name: `board ${locale}`, bus, steps: [
  ...["/board", "/kanban", "/board help", "/board list", "/board list todo", "/board list triage", "/board list nonsense", "/board nonsense", "/board add", "/board show", "/board show B9", "/board show x", "/board ready B9", "/board run B9", "/board runs B9", "/board done B9", "/board limits", "/board recover", "/boardgame", "board", "/board@bot list"].map(text => board(text)),
  board("/board add Draft  launch\nplan", [], { thread: 21 }), board("/kanban create Second"), board("/BOARD New third"), board("/board list"), board("/board show B1"), board("/board view b2"),
  ...["/board desc B1 Document the workflow", "/board desc B1", "/board accept B1 README updated", "/board accept B1 second", "/board priority B1 high", "/board priority B1 loud", "/board priority B1", "/board labels B1 docs board docs", "/board labels B1", "/board check B1 add Update README", "/board check B1 add Another", "/board check B1 done C1", "/board check B1 undo C1", "/board check B1 done C9", "/board check B1 C2", "/board check B1", "/board check B1 nope C1", "/board show B1",
    "/board assign B1 peer", "/board assign B1", "/board dep B2 B1", "/board dep B1 B2", "/board dep B2 B9", "/board dep B2", "/board after B3 B2", "/board limits global 2", "/board limits global 0", "/board limits global x", "/board limits assignee 1", "/board limits conversation 3", "/board limits planet 3", "/board limits global off", "/board limits",
    "/board worktree B1 /tmp/tarocub-board/B1 board/B1", "/board worktree B1", "/board worktree B1 relative x", "/board workspace B1 dir /tmp/with spaces/x", "/board workspace B1 dir relative/project", "/board workspace B1 none", "/board workspace B1 scratch", "/board workspace B1 bogus /x", "/board workspace B1", "/board show B1",
    "/board review B2 on reviewer", "/board review B2 maybe", "/board review B2", "/board review B3 off", "/board show B2", "/board ready B2", "/board ready B1", "/board list ready", "/board start B3", "/board start B1", "/board start B1", "/board heartbeat B1 still  alive", "/board ping B1", "/board heartbeat B3", "/board show B1", "/board runs B1", "/board fail B1 tests failed", "/board fail B1", "/board runs B1", "/board unblock B1", "/board unblock B1", "/board block B1 waiting", "/board block B1", "/board unblock B1", "/board start B1", "/board recover x", "/board recover 100", "/board done B1 design accepted", "/board done B1", "/board show B1", "/board list",
    "/board start B2", "/board done B2 implementation ready", "/board show B2", "/board approve B3", "/board reject B2 more tests", "/board reject B2", "/board start B2", "/board finish B2", "/board approve B2", "/board approve B2", "/board list done"].map(text => board(text)),
  board("/board run B3", [{ always: true, text: "x" }]), board("/board assign B3 stranger"), board("/board run B3", [{ always: true, text: "x" }]), board("/board assign B3 peer"), board("/board run B3", [{ to: "peer", text: "Agent Bus result." }]), board("/board show B3"),
  board("/board add fourth"), board("/board assign B4 writer"), board("/board ready B4"), board("/board run B4", [{ to: "writer", error: failures[0] }]), board("/board show B4"), board("/board runs B4"), board("/board unblock B4"), board("/board run B4", [{ to: "writer", text: " " }]),
  board("/board add fifth"), board("/board assign B5 mini1"), { run: "mini", text: "/mini here mini1", locale, chatType: "group", chatId: 5, thread: 22 }, board("/board desc B5 Write concise copy"), board("/board accept B5 ready"), board("/board check B5 add Write draft"), board("/board ready B5"),
  board("/board run B5", [{ to: "22", text: "Draft is complete.", usage }], { cfg: { resume: "/tmp/workspace", disableRuntimeTimeout: true }, thread: 21 }), board("/board show B5"), board("/board runs B5"),
  board("/board add sixth"), board("/board assign B6 mini1"), board("/board ready B6"), board("/board run B6", [{ to: "22", error: { message: "engine failed" } }]), board("/board show B6"), board("/board unblock B6"), board("/board run B6", [{ always: true, text: "x" }], { cfg: { budgetUsd: 0.00001 } }), board("/board run B6", [{ always: true, text: "x" }], { aborted: true }),
  board("/board plan"), board("/board plan Ship auth", [{ text: "```json\n" + plan + "\n```", usage }], { cfg: { disableRuntimeTimeout: true } }), board("/board decompose Ship auth", [{ text: "not json" }]), board("/board plan x", [{ text: "{\"tasks\":[]}" }]), board("/board plan x", [{ error: { message: "engine failed" } }]), board("/board plan x", [{ text: plan }], { aborted: true }), board("/board list"), board("/board show B8"),
].map(step => ({ ...step, locale })) });

// --- running them -----------------------------------------------------------
const mask = (text: string) => text
  .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<uuid>")
  .replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z/g, "<time>")
  .replace(/("durationMs":\s*)\d+/g, "$10")
  .replace(/-(?:90071\d{11}|2\d{9})\b/g, "0");
const read = (dir: string, name: string) => existsSync(path.join(dir, name)) ? mask(readFileSync(path.join(dir, name), "utf8").replaceAll(dir, "<dir>")) : "";

async function play(scenario: Scenario): Promise<object> {
  const dir = mkdtempSync(path.join(root, "bot-"));
  if (scenario.bus) writeFileSync(path.join(dir, "config.json"), JSON.stringify({ bus: scenario.bus }));
  const chatQueue = new ChatQueue();
  const steps = [];
  for (const step of scenario.steps) {
    const log: unknown[] = [], left = [...step.answers ?? []];
    const instanceName = step.instance ?? "owner", controller = new AbortController();
    if (step.aborted) controller.abort();
    const answer = (to: string, prompt: string) => {
      const index = left.findIndex(rule => (rule.to === undefined || rule.to === to) && (rule.has === undefined || prompt.includes(rule.has)));
      const rule = left[index];
      if (!rule) throw new Error(`no answer for ${to}`);
      if (!rule.always) left.splice(index, 1);
      if (rule.error?.code) throw new BusProtocolError({ code: rule.error.code as "timeout", message: rule.error.message, retryable: rule.error.retryable ?? false });
      if (rule.error) throw new Error(rule.error.message);
      return { text: rule.text!, ...(rule.usage ? { usage: rule.usage } : {}) };
    };
    const chatId = step.chatId ?? 123, thread = step.thread, conversationKey = `conversation:${chatId}${thread === undefined ? "" : `:${thread}`}`;
    const normalized = { chatId, userId: 456, chatType: step.chatType ?? "private", ...(thread === undefined ? {} : { messageThreadId: thread }), conversationKey, text: step.text, attachments: [] };
    const cfg = { budgetUsd: step.cfg?.budgetUsd, disableRuntimeTimeout: step.cfg?.disableRuntimeTimeout === true, resume: step.cfg?.resume ? { sessionId: "s", dirName: "d", workspacePath: step.cfg.resume } : undefined };
    const bridge = { handleAuthorizedMessage: async (turn: Record<string, any>) => {
      log.push(["turn", { chatId: turn.chatId, userId: turn.userId, chatType: turn.chatType, messageThreadId: turn.messageThreadId ?? null, conversationKey: turn.conversationKey ?? null, locale: turn.locale, text: turn.text, files: turn.files ?? [], workspaceOverride: turn.workspaceOverride ?? null,
        disableRuntimeTimeout: turn.disableRuntimeTimeout === true, sessionIdOverride: turn.sessionIdOverride ?? null, abortSignal: Boolean(turn.abortSignal), onApprovalRequest: Boolean(turn.onApprovalRequest), onEngineEvent: Boolean(turn.onEngineEvent) }]);
      return answer(step.run === "mini" || step.run === "board" ? String(turn.messageThreadId ?? "owner") : "owner", turn.text);
    } };
    const delegateToInstance = async (input: Record<string, any>) => {
      log.push(["delegate", { fromInstance: input.fromInstance, targetInstance: input.targetInstance, prompt: input.prompt, depth: input.depth, stateDir: input.stateDir, timeoutMs: input.timeoutMs ?? null, agentBusMemberIndex: input.agentBusMemberIndex ?? null, abortSignal: Boolean(input.abortSignal) }]);
      const reply = answer(input.targetInstance, input.prompt);
      return { success: true, fromInstance: input.targetInstance, text: reply.text };
    };
    const shared = {
      api: { sendMessage: async (id: number, text: string) => { if (id !== chatId) throw new Error("another chat"); log.push(["say", text]); } },
      channel: "gateway" as const, instanceName, abortSignal: controller.signal, onApprovalRequest: async () => ({ behavior: "deny" as const }), onEngineEvent: () => {},
      onHandleOutcome: (outcome: string, detail?: string) => { log.push(["outcome", outcome, detail ?? null]); },
      runQueuedBridgeTurn: async <T>(key: string, job: () => Promise<T>) => { log.push(["queue", key]); return await chatQueue.enqueue(key, job) as T; },
    };
    const input = { stateDir: dir, startedAt: Date.now(), locale: step.locale ?? "zh", cfg, normalized } as const;
    let out: unknown;
    try {
      if (step.run === "delegation") out = await handleDelegationCoreCommand({ ...input, context: { ...shared, onApprovalRequest: undefined } as never, bridge: bridge as never, delegateToInstance: delegateToInstance as never, ...(step.members ? { agentBusMembers: step.members } : {}) });
      else if (step.run === "mini") out = await handleMiniBusCoreCommand({ ...input, context: shared as never, bridge: bridge as never });
      else if (step.run === "crew") out = await handleCrewCoreWorkflow({ ...input, context: { ...shared, bridge } as never, delegateToInstance: delegateToInstance as never, ...(step.crew ? { crewConfig: step.crew } : {}), ...(step.agentBus ? { agentBus: true } : {}) });
      else out = await handleBoardCoreCommand({ ...input, context: { ...shared, cfg, bridge, delegateToInstance } as never });
    } catch (error) { out = { error: (error as Error).message }; }
    steps.push({ ...step, out, log: JSON.parse(mask(JSON.stringify(log).replaceAll(dir, "<dir>"))) });
  }
  const runs = path.join(dir, "crew-runs");
  const crewRuns = existsSync(runs) ? readdirSync(runs).map(name => read(runs, name)).sort() : [];
  return { name: scenario.name, bus: scenario.bus ?? null, steps, audit: read(dir, "audit.log.jsonl"), timeline: read(dir, "timeline.log.jsonl"), files: readdirSync(dir).filter(name => !/^(audit|timeline|config|board|kanban)/.test(name)).sort(), crewRuns };
}

const results = [];
for (const scenario of scenarios) results.push(await play(scenario));

const card = (["triage", "todo", "scheduled", "ready", "running", "blocked", "review", "done", "archived"] as const).flatMap(status => locales.flatMap(locale => [false, true].map(replyInThread => {
  const input = { markdown: `**B1** ${status}`, locale, conversationKey: "c", bridgeChatType: replyInThread ? "group" as const : "private" as const, bridgeChatId: 7, replyInThread };
  return { status, ...input, out: JSON.stringify(renderCoreBoardTaskCard({ ...input, task: { id: "B1", status } as BoardTaskRecord })) };
})));

const file = new URL("bus-commands.json", import.meta.url).pathname;
writeFileSync(file, `{"scenarios":[\n${results.map(result => JSON.stringify(result)).join(",\n")}\n],"card":[\n${card.map(entry => JSON.stringify(entry)).join(",\n")}\n]}\n`);
rmSync(root, { recursive: true, force: true });
console.log(`${results.length} scenarios, ${results.reduce((sum, result) => sum + (result as { steps: unknown[] }).steps.length, 0)} steps, ${card.length} cards`);
