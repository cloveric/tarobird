// Records what whole commands do: the answers they send, the files they
// change, the events they log and what they ask of the Bridge, the settings and
// the scheduler. Everything outside the state folder is scripted. Run with
// `npx tsx bot-worker/vectors/commands-run.ts`; replayed by
// crates/core/src/commands/tests/run_vectors.rs.
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join } from "node:path";

import { loadCommands, pick, random } from "./commands-lib.js";

type Json = any;
type Scenario = {
  /** File below the state folder → text. `{{now-60}}` is a time 60 seconds ago. */
  files?: Record<string, Json>;
  message?: Record<string, Json>;
  input?: Record<string, Json>;
  env?: Record<string, string>;
  /** Method → its results in order; the last one repeats. `{ throw }` fails. */
  script?: Record<string, Json[]>;
  scheduler?: boolean;
  running?: boolean;
  before?: boolean;
  texts: string[];
};

const home = realpathSync(mkdtempSync(join(tmpdir(), "commands-home-")));
for (const name of ["HOME", "USERPROFILE", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "KIMI_CODE_HOME"]) process.env[name] = home;
for (const name of Object.keys(process.env)) if (/^(?:CCTB_|TAROBOT_|LARK_|TZ$)/.test(name)) delete process.env[name];
process.env.TZ = "Asia/Tokyo";

const { commands } = await loadCommands({
  "runtime/model-settings": ["modelSettings"], "runtime/effort-settings": ["effortSettings"], "runtime/speed-settings": ["speedSettings"],
  "runtime/model-catalog": ["modelCatalog", "modelEffortChoices"], "runtime/omp-model-discovery": ["discoverOmpModels"], "codex/custom-catalog-max": ["verifyCustomCodexMax"],
  "core/config-card": ["renderCoreConfigCard"], "core/bus": ["handleCoreBoardCommand", "handleCoreMiniBusCommand", "handleCoreDelegationCommand"],
});
const { withChannelProfile } = await import("../../src/core/channel-profile.js");
const { withPlatformPolicy } = await import("../../src/core/platform-policy.js");
const { createCoreServiceRuntime } = await import("../../src/core/runtime.js");
const { CronStore } = await import("../../src/state/cron-store.js");
const { loadInstanceConfig } = await import("../../src/state/instance-config.js");
const { resolveDefaultCronTimezone } = await import("../../src/state/cron-timezone.js");

/** The App's own help and group rules belong to the gateway; here they only say what they were given. */
const policy: Json = {
  help: (engine: string, locale: string, restart: boolean) => `help ${engine} ${locale} ${restart}`,
  groupMode: async (_: string, chatId: string, group: boolean, action: string, locale: string, mention: boolean) => `group ${chatId} ${group} ${action} ${locale} ${mention}`,
};

/** Cards and log lines repeat, so each is written once and named by its place. */
const shared: string[] = [];
const places = new Map<string, number>();
const place = (text: string) => {
  if (!places.has(text)) { places.set(text, shared.length); shared.push(text); }
  return places.get(text)!;
};

/** What a function or a signal is worth in a log: only that it is there. */
const plain = (value: unknown): Json => value === undefined ? null : JSON.parse(JSON.stringify(value, (_, inner) => typeof inner === "function" ? "<function>" : inner instanceof AbortSignal ? "<signal>" : inner));

async function run(scenario: Scenario) {
  // Every state folder has a path of 120 characters: audit lines count the characters of a reply.
  const state = join(realpathSync(tmpdir()), `commands-${randomUUID()}-`).padEnd(120, "x");
  mkdirSync(state);
  const given = JSON.stringify(scenario);
  const now = Date.now();
  const fill = <T>(value: T): T => JSON.parse(JSON.stringify(value ?? {}).replaceAll("<state>", state).replace(/\{\{now-(\d+)\}\}/g, (_, seconds) => new Date(now - Number(seconds) * 1000).toISOString()));
  const zone = given.includes('"timezone"') ? "<zone>" : resolveDefaultCronTimezone();
  const scrub = (text: string) => text.replaceAll(state, "<state>").replaceAll(basename(state), "<name>").replaceAll(zone, "<zone>")
    .replace(/\d{5,} ?(?:h|小时|時間) ?\d+/g, "<age>")
    .replace(/\d{4}-\d\d-\d\d[T ]\d\d:\d\d(?::\d\d(?:\.\d{3}Z)?)?/g, time => given.includes(time) || time < "2025" ? time : "<time>")
    .replace(/\b[a-f0-9]{8}\b/g, id => given.includes(id) ? id : "<id>");
  const files = fill(scenario.files ?? {});
  mkdirSync(join(state, "ws")); mkdirSync(join(state, "codex-home"));
  const written: Record<string, string> = {};
  for (const [name, content] of Object.entries(files)) { written[name] = typeof content === "string" ? content : JSON.stringify(content, null, 2); writeFileSync(join(state, name), written[name]!); }
  const env: Record<string, string> = { CODEX_HOME: join(state, "codex-home"), ...fill(scenario.env) };
  Object.assign(process.env, env);

  let log: Json[] = [];
  let sends: Json[] = [];
  const script = fill(scenario.script ?? {});
  const used: Record<string, number> = {};
  const answer = (name: string, ...fallback: Json[]): Json => {
    const results: Json[] = script[name] ?? fallback;
    if (results.length === 0) return undefined;
    const at = Math.min(used[name] ?? 0, results.length - 1); used[name] = at + 1;
    const result = results[at];
    if (result && typeof result === "object" && "throw" in result) throw new Error(result.throw);
    return result;
  };
  const asked = (name: string, args: unknown[], ...fallback: Json[]) => { log.push([name, ...args.map(plain)]); return answer(name, ...fallback); };
  const scanned = (name: string) => async () => (answer(name, []) as Json[]).map(session => ({ ...session, modifiedAt: new Date(session.modifiedAt) }));

  (globalThis as Json).stubs = {
    modelSettings: async (_: string, engine: string, turns: number, patch: Json) => asked("modelSettings", [engine, turns, patch], { ok: false, error: "model_catalog_unavailable" }),
    effortSettings: async (_: string, engine: string, turns: number, patch: Json) => asked("effortSettings", [engine, turns, patch], { ok: false, error: "effort_catalog_unavailable" }),
    speedSettings: async (_: string, engine: string, turns: number, options: Json) => asked("speedSettings", [engine, turns, options?.patch], { ok: false, error: "speed_unavailable" }),
    verifyCustomCodexMax: async (model: string, effort: string, _: unknown, cwd: string) => asked("verifyCustomCodexMax", [model, effort, cwd], false),
    modelCatalog: async (engine: string, _: unknown, cwd: string) => ({ engine, cwd }),
    modelEffortChoices: (_: string, model: string, catalog: Json) => asked("piEfforts", [model, catalog.cwd], []),
    discoverOmpModels: async (_: unknown, cwd: string) => asked("ompModels", [cwd], { models: [] }),
    renderCoreConfigCard: async (input: Json) => { const { stateDir: _, ...rest } = input; return { config: plain(rest) }; },
    handleCoreBoardCommand: async (_: unknown, __: unknown, text: string) => /^\/board/.test(text) ? asked("board", [text], true) : false,
    handleCoreMiniBusCommand: async (_: unknown, __: unknown, text: string) => /^\/mini/.test(text) ? asked("mini", [text], true) : false,
    handleCoreDelegationCommand: async (_: unknown, __: unknown, text: string) => /^\/ask/.test(text) ? asked("delegation", [text], true) : false,
  };
  const bridge = {
    supportsConversationRestart: () => answer("supportsConversationRestart", false),
    checkUserAuthorization: async (...args: unknown[]) => asked("checkUserAuthorization", args, { kind: "allow" }),
    handleAuthorizedMessage: async (...args: Json[]) => {
      const reply = asked("handleAuthorizedMessage", args, { text: "done" });
      for (const status of reply.compaction ?? []) args[0].onEngineEvent?.({ type: "context_compaction", id: "c-1", status });
      return reply;
    },
    getContextUsage: async (...args: unknown[]) => asked("getContextUsage", args, null),
    validateCodexThread: async (id: string, options: Json) => asked("validateCodexThread", [id, options?.workspaceOverride], null) ?? undefined,
    listExternalSessions: async (options: Json) => asked("listExternalSessions", [options?.cwd, options?.limit], []),
    releaseSession: (id: string) => { asked("releaseSession", [id]); },
    getThreadGoal: async (...args: unknown[]) => asked("getThreadGoal", args, { goal: null }),
    setThreadGoal: async (...args: unknown[]) => asked("setThreadGoal", args, { goal: null }),
    updateThreadGoal: async (...args: unknown[]) => asked("updateThreadGoal", args, { goal: null }),
    clearThreadGoal: async (...args: unknown[]) => asked("clearThreadGoal", args, { cleared: false }),
  };
  const channel = {
    profile: "gateway",
    send: async (to: string, input: Json, options: Json) => {
      sends.push([to, input.card ? { card: place(scrub(JSON.stringify(input.card))) } : JSON.parse(scrub(JSON.stringify(input))), options?.replyTo ?? null, options?.replyInThread ?? false]);
      answer("send"); return { messageId: `sent-${sends.length}` };
    },
    updateCard: async () => {}, recallMessage: async () => {},
    canSteerConversation: async () => answer("canSteerConversation", true),
    groupWorkspaces: async () => answer("groupWorkspaces", []),
  };
  const runtime = createCoreServiceRuntime({ createChat: async () => { throw new Error("gateway_native_operation_required"); }, sessionRuntime: { scanRecentSessions: scanned("recentClaude"), scanRecentAntigravitySessions: scanned("recentAntigravity") } } as Json);
  if (scenario.scheduler) {
    (runtime as Json).cronRuntime = {
      store: new CronStore(state, { defaultTimezone: (await loadInstanceConfig(state)).timezone }),
      scheduler: { refresh: async () => { asked("refresh", []); }, runJobNow: async (id: string) => asked("runJobNow", [id], true) },
    };
  }
  const message = { messageId: "msg-1", chatId: "conv-1", senderId: "user-1", bridgeChatId: 1001, bridgeAccessChatId: 1001, bridgeUserId: 2001, bridgeChatType: "private",
    conversationKey: "gateway:conv-1", accessConversationKey: "gateway:conv-1", text: "", mentions: [], attachments: [], ...fill(scenario.message ?? {}) };
  if (scenario.running) runtime.activeRuns.set(message.conversationKey, { abortController: new AbortController() } as Json);

  const read = (name: string) => { const path = join(state, name); return existsSync(path) ? readFileSync(path, "utf8") : ""; };
  const logs = { events: "timeline.log.jsonl", audit: "audit.log.jsonl" };
  const seen: Record<string, number> = {};
  const steps = [];
  for (const text of scenario.texts) {
    log = []; sends = [];
    const normalized: Json = { ...message, text };
    const input: Json = { channel, bridge, runtime, stateDir: state, requestApproval: async () => { throw new Error("no approval here"); }, ...fill(scenario.input ?? {}) };
    const step: Json = {};
    try {
      step.handled = await withChannelProfile("gateway", () => withPlatformPolicy(policy, () => scenario.before
        ? commands.handleCoreGroupCommandBeforeAccess!(input, normalized, text, (files["config.json"]?.locale ?? "zh"))
        : commands.handleCoreSimpleCommand!(input, normalized, text)));
    } catch (error) { step.error = scrub((error as Error).message); }
    await new Promise(resolve => setImmediate(resolve));
    if (sends.length) step.sends = sends;
    if (log.length) step.calls = JSON.parse(scrub(JSON.stringify(log)));
    if (normalized.text !== text) step.text = normalized.text;
    if (normalized.goalObjective !== undefined) step.objective = normalized.goalObjective;
    for (const [kind, name] of Object.entries(logs)) {
      const lines = read(name).split("\n").filter(Boolean);
      const fresh = lines.slice(seen[name] ?? 0).map(line => { const { timestamp: _, ...event } = JSON.parse(line); if (event.metadata) delete event.metadata.durationMs; return place(scrub(JSON.stringify(event))); });
      seen[name] = lines.length;
      if (fresh.length) step[kind] = fresh;
    }
    const changed: Record<string, string | null> = {};
    const names = new Set([...Object.keys(written), ...readdirSync(state, { withFileTypes: true }).filter(entry => entry.isFile()).map(entry => entry.name)]);
    for (const name of [...names].sort()) {
      if (Object.values(logs).includes(name) || name.includes("/")) continue;
      const content = existsSync(join(state, name)) ? read(name) : undefined;
      if (content !== written[name]) { changed[name.replace(/\d{13}/, "<ms>")] = content === undefined ? null : scrub(content); if (content === undefined) delete written[name]; else written[name] = content; }
    }
    if (Object.keys(changed).length) step.files = changed;
    steps.push(step);
  }
  for (const name of Object.keys(env)) delete process.env[name];
  rmSync(state, { recursive: true, force: true });
  return { ...scenario, steps };
}

const scenarios: Scenario[] = [];
/** A list of sessions to pick from outlives its scenario, so each of those talks in a conversation of its own. */
const add = (scenario: Scenario) => {
  if (!scenario.texts.some(text => text.startsWith("/resume"))) { scenarios.push(scenario); return; }
  const own = { ...scenario, message: { conversationKey: "gateway:conv-1", ...scenario.message } };
  scenarios.push(JSON.parse(JSON.stringify(own).replaceAll('"gateway:conv-1"', `"gateway:conv-${1000 + scenarios.length}"`)));
};
const locales = ["zh", "en", "ja"];
const engines = ["claude", "codex", "kimi", "deepseek", "antigravity", "pi", "omp", "opencode"];
const config = (engine: string, locale: string, more: Record<string, Json> = {}) => ({ "config.json": { engine, locale, ...more } });
const group = { chatId: "room-1", bridgeChatId: 3001, bridgeAccessChatId: 3002, bridgeChatType: "group", conversationKey: "gateway:room-1", accessConversationKey: "gateway:room-1:user-1", threadId: "thread-1" };
const session = (id: string, more: Record<string, Json> = {}, key = "gateway:conv-1") => ({ schemaVersion: 1, chats: [{ telegramChatId: 1001, conversationKey: key, codexSessionId: id, status: "idle", updatedAt: "2024-05-01T10:00:00.000Z", ...more }] });
const uuid = "0f8fad5b-d9cb-469f-a165-70867728950e";
const other = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

const models: Record<string, string[]> = {
  claude: ["opus", "sonnet", "claude-opus-4-7", "claude-haiku-4-5-20251001", "fable"], codex: ["gpt-5.6-sol", "gpt-5.6-luna", "gpt-6.3-sol", "gpt-5.3-codex", "my-model", "astra", "sol"], kimi: ["kimi-k2.5"],
  deepseek: ["deepseek/deepseek-chat", "deepseek-reasoner"], antigravity: ["Gemini 3 Pro (High)", "gemini-3-pro-high", "gemini-3-pro-low", "gemini-3-flash", "claude-opus-4-6-thinking"], pi: ["openai/gpt-5"], omp: ["anthropic/claude-opus", "bad", "a%20b/c", "%ZZ/x", "a/"], opencode: ["openai/gpt-5", "bad", "a/b/c", "/x"],
};
const efforts = ["low", "medium", "high", "xhigh", "max", "ultra", "persistent", "minimal", "off", "default", "bogus", "HIGH"];
const ordinary = ["/help", "/start now", "/model", "/model off", "/model default", "/model two words", "/effort", "/effort high", "/effort off", "/effort default", "/effort bogus", "/effort a b",
  "/fast", "/fast on", "/fast ON confirm", "/fast off", "/fast bogus", "/fast on now", "/fast on confirm x", "/fast ultrafast", "/fast ultrafast confirm", "/fast priority --confirm", "/fast flex", "/fast standard", "/fast status",
  "/stream", "/stream on", "/stream off", "/stream x", "/timeout", "/timeout off", "/timeout on", "/timeout long", "/timeout x",
  "/steer", "/steer on", "/steer off", "/steer 45", "/steer 2m", "/steer 3 分钟", "/steer 0s", "/steer unlimited", "/steer 不限", "/steer default", "/steer 90000", "/steer 1441m", "/steer x", "/steer 5 秒",
  "/engine", "/engine codex", "/engine claude", "/engine antigravity", "/engine pi", "/engine omp", "/engine Codex", "/engine custom-acp", "/engine a b", "/yolo", "/yolo status", "/yolo on", "/yolo off", "/yolo unsafe", "/yolo x", "/yolo on now",
  "/usage", "/status", "/compact", "/context", "/ultrareview", "/swarm", "/swarm board", "/automation", "/automation 每天汇总", "/goal", "/goal clear", "/goal pause", "/goal resume", "/goal edit", "/goal edit 新目标", "/goal edit --budget 5k", "/goal 写完报告", "/goal -b 20k 写完报告", "/goal --budget x", "/goal --unbounded", "/goal pause now",
  "/reset", "/resume", "/resume 1", "/resume x", "/resume thread t-1", "/resume session s-1", `/resume conversation ${uuid}`, "/resume conversation nope", "/detach", "/account", "/config", "/newgroup", "/newgroup 项目", "/newtopic 话题", "/newgroup topic", "/group", "/group allow", "/group all", "/group off", "/group x", "/invite", "/invite user", "/invite x", "/remove user", "/cron", "/cron list",
  "/board list", "/mini status", "/ask alpha hi", "/unknown", "hello", "/bg"];

for (const engine of engines) for (const [index, locale] of locales.entries()) for (const text of ordinary) if (index === 0 || random(3) === 0) add({ files: config(engine, locale), texts: [text] });
for (const engine of engines) for (const model of models[engine]!) for (const effort of [undefined, ...efforts.slice(0, 7)]) add({
  files: config(engine, pick(locales), { ...(random(3) ? { workspacePath: "<state>/ws" } : {}), ...(effort ? { effort } : {}), ...(random(2) ? { model: pick(models[engine]!) } : {}) }),
  script: { verifyCustomCodexMax: [random(2) === 0], modelSettings: [{ ok: true, settings: { revision: "r1", catalogStatus: "ready", choices: [{ id: "" }, { id: "m1" }], model: "" } }, pick([{ ok: true, settings: { revision: "r2", model } }, { ok: true, settings: { revision: "r2", model: "" } }, { ok: false, error: "model_settings_conflict" }])] },
  texts: [`/model ${model}`] });
for (const engine of engines) for (const effort of efforts) for (const model of [undefined, pick(models[engine]!), pick(models[engine]!)]) add({
  files: config(engine, pick(locales), { ...(random(3) ? { workspacePath: "<state>/ws" } : {}), ...(model ? { model } : {}), ...(random(2) ? { effort: pick(efforts.slice(0, 7)) } : {}) }),
  script: { verifyCustomCodexMax: [random(2) === 0], piEfforts: [pick([["off", "low", "high"], ["minimal", "medium", "xhigh", "max"], []])], ompModels: [pick([{ models: [{ id: model ?? "a/b", efforts: ["low"] }], defaultModel: "a/b" }, { models: [{ id: model ?? "a/b", efforts: ["off", "low"] }], defaultModel: "a/b" }, { models: [] }])],
    effortSettings: [pick([{ ok: true, settings: { revision: "r1" } }, { ok: true, settings: { revision: "r1" } }, { ok: false, error: "effort_catalog_unavailable" }]), pick([{ ok: true, settings: { revision: "r2" } }, { ok: false, error: "effort_incompatible" }, { ok: false, error: "effort_settings_conflict" }])] },
  texts: [`/effort ${effort}`] });

const tiers = [[{ id: "fast", label: "Fast", eligible: true }, { id: "ultrafast", label: "Ultrafast", eligible: true }, { id: "priority", label: "Fast", eligible: true }],
  [{ id: "fast", label: "Fast", eligible: false, reason: "model_unsupported" }, { id: "ultrafast", label: "Ultrafast", eligible: false, reason: "plan" }, { id: "priority", label: "Fast", eligible: false }], []];
const settings = [...tiers.map(list => ({ ok: true, settings: { supported: true, revision: "r1", tiers: list } })), { ok: true, settings: { supported: false, revision: "r1", tiers: tiers[0], reason: "cli_too_old" } }, { ok: false, error: "speed_unavailable" }];
for (const engine of ["claude", "codex"]) for (const text of ["/fast on", "/fast fast confirm", "/fast enable --confirm", "/fast ultrafast", "/fast ultrafast confirm", "/fast priority", "/fast priority confirm", "/fast ultrafast on"]) for (const first of settings)
  add({ files: config(engine, pick(locales)), script: { speedSettings: [first, pick([{ ok: true, settings: {} }, { ok: false, error: "speed_conflict" }, { ok: false, error: "speed_rejected", detail: "native refusal" }])] }, texts: [text] });
for (const tier of ["fast", "priority", "flex", "ultrafast", "default", "standard", "odd"]) for (const text of ["/fast", "/fast off", "/status", "/fast on"]) {
  add({ files: { ...config("codex", pick(locales)), "codex-home/config.toml": `model = "gpt-5.6-sol"\nmodel_reasoning_effort = "high"\nservice_tier = "${tier}"\n` }, texts: [text] });
  add({ files: { ...config(pick(["codex", "codex", "claude", "kimi"]), pick(locales), { codexServiceTier: tier, claudeFastMode: random(2) === 0 }) }, texts: [text] });
}
for (const value of ["off", " OFF ", "0", "false", "on", ""]) for (const text of ["/stream", "/stream on", "/stream off"]) for (const elementStream of [undefined, false]) add({ files: config("claude", pick(locales), elementStream === undefined ? {} : { elementStream }), env: { TAROBOT_ELEMENT_STREAM: value }, texts: [text] });
add({ files: config("claude", "en"), env: { CCTB_LARK_ELEMENT_STREAM: "off" }, texts: ["/stream", "/stream off", "/stream", "/stream on"] });
for (const engine of engines) for (const more of [{ steerEnabled: false }, { steerWindowSeconds: 0 }, { steerWindowSeconds: 75, disableRuntimeTimeout: true }, { steerEnabled: false, steerWindowSeconds: 5 }]) add({ files: config(engine, pick(locales), more), texts: [pick(["/steer", "/steer on", "/steer off", "/steer default", "/steer 20"]), "/steer status", pick(["/timeout", "/timeout enable", "/timeout unlimited", "/timeout default"])] });

for (const engine of engines) for (const target of engines) add({ files: { ...config(engine, pick(locales), { model: pick(models[engine]!), effort: "high", approvalMode: pick(["normal", "full-auto", "bypass"]), ...(random(3) ? {} : { role: "dispatcher" }), extra: { kept: true } }), ...(random(2) ? { "session.json": session("s-1") } : {}) }, texts: ["/engine", `/engine ${target}`] });
for (const engine of engines) for (const approvalMode of [undefined, "normal", "full-auto", "bypass", "odd"]) add({ files: config(engine, pick(locales), { ...(approvalMode ? { approvalMode } : {}), ...(random(2) ? { kimiAutoNeverAskAcknowledged: true } : {}) }), texts: ["/yolo", pick(["/yolo on", "/yolo off", "/yolo unsafe"]), "/yolo status"] });
add({ files: { "config.json": "{ broken" }, texts: ["/status", "/yolo", "/model", "/stream off", "/engine codex"] });
add({ files: {}, texts: ["/status", "/model x", "/effort high", "/group on", "/usage"] });

const bucket = (input: number, output: number, cached: number, cost: number, count: number, more: Record<string, Json> = {}) => ({ totalInputTokens: input, totalOutputTokens: output, totalCachedTokens: cached, totalCostUsd: cost, requestCount: count, lastUpdatedAt: "2024-05-01T10:00:00.000Z", ...more });
for (const engine of engines) for (const usage of [bucket(1234567, 8901, 555, 1.23456, 42), bucket(0, 0, 0, 0, 0, { lastUpdatedAt: "" }), bucket(12, 3, 1, 0.005, 1, { unmeteredRequestCount: 3, daily: { "2024-05-01": bucket(5, 2, 0, 0.1, 1) }, monthly: { "2024-05": bucket(12, 3, 1, 0.005, 1) } })])
  add({ files: { ...config(engine, pick(locales), random(2) ? { budgetUsd: pick([5, 0.5, 12.345]) } : {}), "usage.json": usage }, texts: ["/usage"] });

const agentFiles = (capabilities: Json, more: Record<string, Json> = {}) => (locale: string) => ({ ...config("custom-acp", locale, { customAgentId: "helper", ...more }),
  "custom-agents.json": { version: 1, agents: [{ id: "helper", name: "Helper", protocol: "acp-stdio", executable: "/srv/helper", args: [], verifiedAt: null, capabilities }] } });
const able = { protocolVersion: 1, loadSession: true, listSessions: false, toolApprovals: true, imagePrompt: false, audioPrompt: false, embeddedContext: false };
for (const files of [agentFiles(null), agentFiles({ ...able, modelSelection: false, models: [] }, { model: "old", approvalMode: "full-auto" }), agentFiles({ ...able, modelSelection: true, models: [{ id: "fast" }, { id: "deep" }] }, { model: "fast" }),
  (locale: string) => config("custom-acp", locale, { customAgentId: "gone" }), (locale: string) => ({ ...config("custom-acp", locale, { customAgentId: "x" }), "custom-agents.json": "{ broken" })])
  for (const locale of locales) for (const texts of [["/model", "/model deep", "/model", "/model off", "/model two words"], ["/effort", "/effort high", "/effort off"], ["/yolo", "/yolo on", "/yolo"], ["/timeout", "/timeout off", "/timeout", "/timeout on"]])
    add({ files: files(locale), env: { TAROBOT_HOST_DIR: "<state>" }, texts });

const workflow = (chatId: number, status: string, index: number) => ({ uploadId: `up-${index}`, chatId, userId: 2001, kind: "archive", status, sourceFiles: [], derivedFiles: [], summary: "", createdAt: "2024-05-01T10:00:00.000Z", updatedAt: "2024-05-01T10:00:00.000Z" });
for (const engine of engines) for (let round = 0; round < 5; round += 1) {
  const inGroup = random(2) === 0;
  const where = inGroup ? group : {};
  const key = inGroup ? group.conversationKey : "gateway:conv-1";
  add({ message: { ...where, ...(inGroup && random(2) ? { threadId: undefined } : {}) }, running: random(3) === 0, input: random(3) ? {} : { requireMentionInGroup: random(2) === 0 },
    files: { ...config(engine, pick(locales), { ...(random(2) ? { model: pick(models[engine]!) } : {}), ...(random(2) ? { effort: "max" } : {}), ...(random(2) ? { budgetUsd: 7.5 } : {}), ...(random(2) ? { verbosity: random(3) } : {}), timezone: pick(["Asia/Tokyo", "Europe/Paris", "UTC"]), approvalMode: pick(["normal", "full-auto", "bypass"]), ...(random(3) ? {} : { groupMode: { enabled: random(2) === 0, allowedChatIds: [3002], listenAllChatIds: random(2) ? [3001] : [] } }) }),
      ...(random(3) ? { "session.json": random(8) ? session("s-42", { telegramChatId: inGroup ? 3001 : 1001 }, key) : "{ broken" } : {}),
      ...(random(2) ? { "file-workflow.json": random(6) ? { schemaVersion: 1, records: [workflow(inGroup ? 3001 : 1001, "processing", 1), workflow(inGroup ? 3001 : 1001, "awaiting_continue", 2), workflow(9, "failed", 3), workflow(inGroup ? 3001 : 1001, "failed", 4), workflow(inGroup ? 3001 : 1001, "completed", 5)] } : "nope" } : {}),
      ...(random(2) ? { "known-chats.json": { chats: [{ chatId: inGroup ? "room-1" : "conv-1", conversationKey: key, bridgeChatId: 1, bridgeAccessChatId: 2, chatType: inGroup ? "group" : "private", chatName: "计划组", label: "计划组", lastSeenAt: "2024-05-01T10:00:00.000Z" }] } } : {}) },
    texts: ["/status"] });
}

const groupActions = ["status", "", "allow", "add", "deny", "remove", "rm", "on", "enable", "off", "disable", "all", "listen-all", "at", "mention", "listen-mentions", "ALL", "x"];
for (const action of groupActions) for (const inGroup of [true, true, false]) for (const before of [false, true]) add({ before, message: inGroup ? { ...group, ...(random(2) ? {} : { threadId: undefined }) } : {}, input: random(3) ? {} : { requireMentionInGroup: random(2) === 0 },
  files: { ...config(pick(engines), pick(locales), random(3) ? { groupMode: pick([{ enabled: true, allowedChatIds: [3001, 7, 7], listenAllChatIds: [3002, 8] }, { enabled: false, allowedChatIds: [3002], listenAllChatIds: [] }, { enabled: true, allowedChatIds: "x", listenAllChatIds: [1.5, 9] }, "odd"]) } : {}), ...(random(3) ? {} : { [pick(["group-mode.json", "lark-group-mode.json"])]: { listenAllChatIds: ["room-1", "room-2"] } }) },
  texts: [`/group ${action}`, pick(["/group", "/group all", "/group deny", "/group at"])] });
const mentions = [[], [{ isBot: true, id: { openId: "bot" }, name: "Bot" }, { id: { open_id: " user-9 " }, name_en: "Alice" }], [{ is_bot: true }, "x", null, { id: "plain", key: "k-1", text: " @Bob " }], [{ openId: "  ", userId: "u-3" }], [{ id: { user_id: "u-4", id: "u-5" }, nameCn: "小明", name: 5 }], [{ name: "无标识" }]];
for (const list of mentions) for (const text of ["/invite user", "/remove user @x", "/INVITE  USER @x", "/invite", "/remove", "/remove group", "/invite someone"]) add({ before: random(2) === 0, message: { ...group, mentions: list }, files: { ...config("claude", pick(locales)), "access.json": { schemaVersion: 1, multiChat: true, policy: "allowlist", pairedUsers: [{ telegramUserId: 2001, telegramChatId: 1001, pairedAt: "2024-05-01T10:00:00.000Z" }], allowlist: [2001, 5], pendingPairs: [] } }, texts: [text, "/remove user @x"] });
for (const reply of [{ kind: "deny" }, { kind: "reply", text: "使用配对码 ABC123 配对" }, { kind: "deny", text: "Pair this private chat with code abc999" }, { kind: "allow" }]) for (const text of ["/group all", "/invite user", "/remove", "/status"]) for (const locale of locales) add({ before: true, message: group, files: config("claude", locale), script: { checkUserAuthorization: [reply] }, texts: [text] });

const scan = (count: number, workspace: string | null = "<state>/ws") => Array.from({ length: count }, (_, index) => ({ sessionId: index ? `${index}`.repeat(8) + uuid.slice(8) : uuid, dirName: `-dir-${index}`, workspacePath: index === 1 ? null : workspace, modifiedAt: `{{now-${100 + index * 5000}}}`, displayName: `项目 ${index}` }));
const external = (count: number) => Array.from({ length: count }, (_, index) => ({ sessionId: `native-${index}`, cwd: index === 2 ? "<state>/none" : "<state>/ws", ...(index % 3 ? { title: `标题 ${index}` } : {}), ...(index % 4 ? { updatedAt: pick(["{{now-7300}}", "not a date"]) } : {}) }));
const legacy = { sessionId: "s-old", dirName: "-old", workspacePath: "<state>/ws" };
for (const engine of engines) for (const locale of locales) for (const before of [undefined, session("s-old"), session("s-old", { resume: legacy }), session("s-1", { resume: null, suspendedPrevious: { sessionId: "s-0", resume: legacy } }), session("s-1", { suspendedPrevious: { sessionId: null, resume: null } })])
  add({ files: { ...config(engine, locale, random(2) ? { resume: legacy } : {}), ...(before ? { "session.json": before } : {}) }, input: random(4) ? {} : { workspaceOverride: "<state>/ws", instanceName: "alpha" },
    script: { recentClaude: [scan(3)], recentAntigravity: [scan(12)], listExternalSessions: [external(4)], validateCodexThread: [pick([null, { sessionId: "native-0", cwd: "<state>/ws" }])] },
    texts: pick([["/resume", "/resume 1", "/detach"], ["/resume 1", "/resume", "/resume 2"], ["/resume", "/resume 3", "/reset"], ["/resume thread t-7", "/detach", "/detach"], [`/resume conversation ${other}`, "/detach", "/resume 1"], [`/resume ${other}`, "/reset"], ["/resume session native-9", "/detach"], ["/detach"], ["/reset", "/detach"], ["/resume", "/resume 99", "/resume 0", "/resume 1.5"]]) });
for (const message of ["thread not found: t-7", "could not resume thread t-7", "validation unsupported", "thread t-7 already has an active writer\n\n占用方：Codex 桌面端", "already has an active writer", "something else", "listing unsupported"]) for (const engine of ["codex", "omp", "kimi", "deepseek"]) add({ files: config(engine, pick(locales)), script: { validateCodexThread: [{ throw: message }] }, texts: [engine === "codex" ? "/resume thread t-7" : "/resume session t-7"] });
add({ files: { ...config("codex", "zh"), "session.json": "{ broken" }, texts: ["/reset", "/detach", "/status"] });
add({ files: { ...config("claude", "en"), "session.json": session("s-1") }, input: { conversationResume: null }, texts: ["/detach", "/reset"] });
add({ files: { ...config("claude", "en", { resume: legacy }), "session.json": session("s-old") }, input: { conversationResume: legacy }, script: { recentClaude: [scan(1)] }, texts: ["/resume", "/resume 1", "/detach"] });

for (const engine of engines) for (const text of ["/compact", "/context", "/Ultrareview@bot x", "/swarm go"]) for (const reply of [{ text: "" }, { text: "已完成\n\n第二段" }, { text: "No compactable history yet." }, { text: "Context compaction started. Working" }, { throw: "Compaction could not produce a useful summary. The attempt is recorded in the session log." }, { throw: "401 unauthorized: invalid api key" }, { throw: "socket closed" }])
  if (random(engine === "claude" || engine === "deepseek" || engine === "kimi" ? 1 : 3) === 0) add({ files: { ...config(engine, pick(locales), { ...(random(2) ? { workspacePath: "<state>/ws" } : {}), ...(random(2) ? { disableRuntimeTimeout: true } : {}), ...(engine === "antigravity" && random(2) ? { antigravityRuntime: "acp" } : {}), ...(engine === "antigravity" && random(3) === 0 ? { antigravityLegacyNormal: true } : {}) }), ...(random(2) ? { "session.json": session("s-old", { resume: legacy }) } : {}) }, message: random(3) ? {} : group, input: random(2) ? {} : { instanceName: "alpha" },
    script: { handleAuthorizedMessage: [reply], getContextUsage: ["throw" in reply ? null : pick([null, { projectedTokens: 45678, contextWindow: 200000 }, { projectedTokens: 45678, pressureTokens: 44000, contextWindow: 200000 }, { pressureTokens: 300000, contextWindow: 200000 }, { projectedTokens: 5, contextWindow: 0 }])] }, texts: [text] });
add({ files: config("claude", "zh"), script: { handleAuthorizedMessage: [{ text: "很长的回答。".repeat(1500) }] }, texts: ["/context"] });
for (const locale of locales) for (const reply of [{ text: "本轮没有文字", compaction: ["started", "completed"] }, { text: "本轮没有文字", compaction: ["started"] }, { text: "" }, { text: "Error: No messages to compact" }, { text: "Not enough messages to compact." }, { text: "Error: something else" }])
  add({ files: config("claude", locale), script: { handleAuthorizedMessage: [reply] }, texts: ["/compact", "/COMPACT@bot  只留结论\n和数字 ", "/compact"] });

const job = (id: string, more: Record<string, Json> = {}) => ({ id, channel: "lark", chatId: 1001, userId: 2001, chatType: "private", conversationKey: "gateway:conv-1", cronExpr: "0 9 * * *", timezone: "Asia/Tokyo", prompt: "早安总结", createdAt: "2024-05-01T10:00:00.000Z", updatedAt: "2024-05-01T10:00:00.000Z", ...more });
const jobs = { schemaVersion: 1, jobs: [job("aaaa1111"), job("bbbb2222", { cronExpr: "*/5 * * * *", enabled: false, lastRunAt: "{{now-5400}}", lastError: "超时", sessionMode: "reuse" }), job("cccc3333", { runOnce: true, targetAt: "{{now-172800}}", cronExpr: "30 8 1 5 *" }), job("dddd4444", { chatId: 9 }), job("eeee5555", { lastRunAt: "{{now-90}}", timezone: undefined, cronExpr: "05 07 * * 1", prompt: "晚间检查" })] };
const longJobs = { schemaVersion: 1, jobs: [job("aaaa1111"), job("bbbb2222", { prompt: "长".repeat(3900) }), job("cccc3333", { prompt: "😀".repeat(1900) })] };
const cronTexts = ["/cron", "/cron list", "/cron help", "/cron add", "/cron add 0 9 * * * 早安 总结", "/cron add * * * * * x", "/cron add 0 * * * * x", "/cron add 15 7 * * 6 x", "/cron add 15 7 31 * * x", "/cron add 15 7 * * 7 x", "/cron add 61 9 * * * x", "/cron add 0 9 30 2 * x", "/cron add a b c d e f", `/cron add 0 9 * * * ${"长".repeat(4001)}`, "/cron rm", "/cron rm aaaa1111", "/cron del bbbb2222 now", "/cron DELETE zzz", "/cron rm dddd4444", "/cron toggle aaaa1111", "/cron toggle bbbb2222", "/cron toggle", "/cron mode aaaa1111 reuse", "/cron mode aaaa1111 x", "/cron session bbbb2222 new_per_run", "/cron session-mode", "/cron run aaaa1111", "/cron run bbbb2222", "/cron run ffff0000", "/cron run", "/cron x", "/cron@bot list", "/cron　list"];
for (const text of cronTexts) for (const locale of locales) add({ scheduler: true, message: random(4) ? {} : group, files: { ...config("claude", locale, { timezone: pick(["Asia/Tokyo", "Europe/Paris"]) }), ...(random(5) ? { "cron-jobs.json": random(12) ? jobs : longJobs } : {}) }, script: random(3) ? {} : { runJobNow: [{ throw: "engine busy" }] }, texts: [text, "/cron list"] });

const goal = (more: Record<string, Json> = {}) => ({ threadId: "t-1", objective: "写完报告", status: "active", tokenBudget: null, tokensUsed: 0, timeUsedSeconds: 0.2, createdAt: 1, updatedAt: 2, ...more });
const goals = [null, goal(), goal({ status: "paused", tokenBudget: 50000, tokensUsed: 1234, timeUsedSeconds: 61.5 }), goal({ status: "complete", usageScope: "nativeGoalTurns", tokensUsed: 9 }), goal({ status: "budgetLimited", usageScope: "unavailable" })];
for (const engine of ["codex", "omp", "deepseek"]) for (const text of ["/goal", "/goal status", "/goal clear", "/goal pause", "/goal resume", "/goal edit", "/goal edit 新目标", "/goal edit -b 5k", "/goal edit --unbounded", "/goal edit --budget=2m 全部完成", "/goal 完成 A 和 B", "/goal --budget 50k 完成", "/goal --no-budget 完成"]) for (const found of goals) add({
  files: { ...config(engine, pick(locales), random(2) ? { workspacePath: "<state>/ws" } : { resume: legacy }), ...(random(2) ? { "session.json": session("s-old") } : {}) }, message: random(3) ? {} : { ...group, workspaceOverride: "<state>/ws" }, input: random(3) ? {} : { workspaceOverride: "<state>/codex-home" },
  script: { getThreadGoal: [{ goal: found }], updateThreadGoal: [{ goal: pick([null, goal({ objective: "新目标", tokensUsed: 7 })]) }], setThreadGoal: [{ goal: pick([null, goal({ tokenBudget: 50000 })]) }], clearThreadGoal: [{ cleared: random(2) === 0 }], ...(random(6) ? {} : { groupWorkspaces: [["a", "b"]] }) }, running: random(4) === 0, texts: [text] });
for (const engine of ["claude", "antigravity", "opencode"]) for (const text of ["/goal", "/goal reset", "/goal none", "/goal pause", "/goal edit x", "/goal -b 50k 完成\n第二行", "/goal --unbounded 完成", "/GOAL  完成  ", `/goal ${"长".repeat(4001)}`]) for (const locale of locales) add({ files: config(engine, locale), texts: [text] });
add({ files: config("codex", "zh"), script: { getThreadGoal: [{ throw: "app-server closed" }] }, texts: ["/goal"] });
// A conversation with its own model, and commands that omp has only in its terminal.
for (const engine of ["omp", "codex"]) add({ files: { ...config(engine, "zh", { model: "synthetic/bot" }), "session.json": session("s-1") }, message: { engineOverride: { model: "synthetic/own" } }, texts: ["/model", "/new topic", "/new"] });
// Its own choices stay when a command changes the default of the Bot.
for (const engine of ["claude", "codex", "kimi", "omp", "pi"]) for (const locale of locales) add({ files: config(engine, locale, { effort: "low" }), message: { engineOverride: { model: "synthetic/own", effort: "high" } }, texts: ["/model default", "/effort", "/effort default", "/model"] });
add({ files: { ...config("omp", "en"), "session.json": session("s-1") }, texts: ["/Clear", "/model"] });

const results = [];
for (const scenario of scenarios) results.push(await run(scenario));
rmSync(home, { recursive: true, force: true });
writeFileSync(new URL("commands-run.json", import.meta.url), `{"shared":[\n${shared.join(",\n")}\n],"scenarios":[\n${results.map(result => JSON.stringify(result)).join(",\n")}\n]}\n`);
const steps = results.flatMap(result => result.steps);
console.log(`${results.length} scenarios, ${steps.length} steps, ${steps.filter(step => step.error).length} failures, ${shared.length} different cards and log lines`);
