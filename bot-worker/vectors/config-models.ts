// Expected results from the original model lists and their discovery, for
// crates/config/src/model_vectors_tests.rs. Every engine is config-engine.mjs.
// Run: node_modules/.bin/tsx bot-worker/vectors/config-models.ts
import { ENGINES, emptyHome, outcome, random, save, type Random } from "./config-lib.js";
import { CODEX_CATALOGS, LEVELS, codexRow, ompRow, piRow, acpPlan, claudePayload, catalogPlan, engineEnv } from "./config-plans.js";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";

type Json = any;
const src = "../../src";
const pi = await import(`${src}/codex/pi-models.js`), kimi = await import(`${src}/codex/kimi-models.js`), deepseek = await import(`${src}/codex/deepseek-models.js`);
const agy = await import(`${src}/codex/antigravity-models.js`), agyAcp = await import(`${src}/codex/antigravity-acp-support.js`);
const { resolveAntigravityTurnModel } = await import(`${src}/codex/antigravity-turn-model.js`);
const custom = await import(`${src}/codex/custom-catalog-max.js`);
const cli = await import(`${src}/runtime/cli-model-discovery.js`), opencode = await import(`${src}/runtime/opencode-model-discovery.js`);
const catalogs = await import(`${src}/runtime/model-catalog.js`), display = await import(`${src}/runtime/engine-settings-display.js`);
const { discoverOmpModels } = await import(`${src}/runtime/omp-model-discovery.js`);
const { discoverPiModels } = await import(`${src}/runtime/pi-model-discovery.js`);

const rng = random(41);
const many = <T>(count: number, make: (from: Random) => T): T[] => Array.from({ length: count }, () => make(rng));
const out: Record<string, unknown[]> = {};

// ---- Pi -----------------------------------------------------------------
const PARTS = ["openai", "a/b", "ünï", "x%2F", "", " sp ", "tab\t", "org/model:latest", "m[1m]", "日本/モデル", "😀", "%", "%zz", "a?b&c=d#e", "plain", "(x)!*'~", "%E0%A4%A", "%c3%A9", "a b", "\u0085"];
out.piEncode = PARTS.flatMap(provider => PARTS.map(model => [provider, model, pi.encodePiModel(provider, model)]));
const joined = [...out.piEncode.map((row: Json) => row[2]), ...PARTS.flatMap(left => PARTS.map(right => `${left}/${right}`)), "", "/", "a/", "/a", "noslash"];
out.piDecode = [...new Set(joined)].map(text => [text, pi.decodePiModel(text) ?? null]);
out.piParse = [null, {}, [], [null, 3, "x", [], {}], ...many(150, from => Array.from({ length: Math.floor(from.next() * 7) }, () => piRow(from)))].map(rows => [rows, pi.parsePiModels(rows)]);

// ---- DeepSeek -----------------------------------------------------------
out.deepseekEncode = await Promise.all(PARTS.flatMap(provider => ["dsh-model:x", ...PARTS].map(async model => [provider, model, await outcome(() => deepseek.encodeDeepSeekModel(provider, model))])));
const routed = out.deepseekEncode.map((row: Json) => row[2].ok).filter(Boolean);
out.deepseekDecode = [...new Set([...joined, ...routed, ...routed.map((id: string) => id.toLowerCase()), "dsh-model:", "dsh-model:a", "dsh-model:a/b", "dsh-model:a%2Fb/c", "x".repeat(600)])].map(text => [text, deepseek.decodeDeepSeekModel(text) ?? null]);
const group = (from: Random): Json => from.chance(0.04) ? from.pick([null, 3, {}, { id: "x" }, { id: "", models: [] }]) : {
  id: from.pick(["deepseek-official", "openai", "a/b", "spa ce"]), models: from.chance(0.04) ? {} : Array.from({ length: Math.floor(from.next() * 4) }, () => from.chance(0.04) ? from.pick([null, {}, { id: 3 }, { id: "" }]) : {
    id: from.pick(["deepseek-v4", "deepseek-v4-flash", "org/x", "a b", "m%", "😀"]), ...(from.chance(0.6) ? { name: from.pick(["DeepSeek V4", " padded ", "", "bad\u0007", 4, "n".repeat(200)]) } : {}),
    ...(from.chance(0.6) ? { reasoning: from.chance(0.06) ? from.pick([null, {}, { efforts: 3 }]) : { efforts: from.shuffle([...LEVELS, "persistent", "auto"]).slice(0, Math.floor(from.next() * 6)).map(id => from.chance(0.05) ? null : { id }) } } : {}),
  }),
};
const deepseekCatalog = (from: Random): Json => ({
  groups: Array.from({ length: Math.floor(from.next() * 4) }, () => group(from)), failures: from.chance(0.15) ? [{ provider: "x" }] : [],
  routableProviders: from.chance(0.1) ? ["openai"] : ["deepseek-official", "openai", "a/b", "spa ce"],
  ...(from.chance(0.7) ? { default: from.pick([null, { provider: "deepseek-official", model: "deepseek-v4", reasoningEffort: "high" }, { provider: "openai", model: "a b" }, { provider: "", model: "x", reasoningEffort: 4 }, { provider: "a/b", model: "org/x", reasoningEffort: "" }]) } : {}),
});
out.deepseekParse = [null, [], {}, { groups: [], failures: [] }, { groups: [], failures: [], routableProviders: [] }, { groups: {}, failures: [], routableProviders: [] }, ...many(200, deepseekCatalog)].map(value => {
  const parsed = deepseek.parseDeepSeekModelCatalog(value);
  const wanted = ["", "deepseek-official/deepseek-v4", "deepseek-v4", "org/x", "a/b/org/x", "dsh-model:a%2Fb/org%2Fx", "openai/a b", ...parsed.models.slice(0, 2).map((model: Json) => model.id)];
  return [value, parsed, wanted.map(id => [id, deepseek.findDeepSeekModel(parsed.models, id)?.id ?? null])];
});

// ---- Kimi ---------------------------------------------------------------
const kimiModel = (from: Random, id: string) => [`[models.${JSON.stringify(id)}]`, ...from.shuffle([
  from.chance(0.95) && `provider = ${from.pick(["\"managed\"", "\"other\"", "3"])}`, from.chance(0.95) && `model = ${from.pick(["\"k3\"", "\"k3.1-pro\"", "\"a b\"", "\"\""])}`,
  from.chance(0.8) && `display_name = ${from.pick(["\"K3\"", "\" K3 \\u0007 x \"", "\"\"", "7", `"${"y".repeat(170)}"`])}`,
  from.chance(0.8) && `capabilities = ${from.pick(["[\"thinking\", \"always_thinking\"]", "[\"thinking\"]", "[]", "\"thinking\"", "[\"always_thinking\"]"])}`,
  from.chance(0.8) && `support_efforts = ${from.pick(["[\"low\", \"high\", \"max\"]", "[\"max\", \"medium\", \"low\"]", "[]", "\"high\"", "[3, \"high\"]"])}`,
  from.chance(0.6) && `default_effort = ${from.pick(["\"high\"", "\"max\"", "\"medium\"", "1"])}`,
]).filter(Boolean)].join("\n");
const kimiFile = (from: Random) => [
  from.chance(0.8) && `default_model = ${from.pick(["\"kimi-code/k3\"", "\"unlisted\"", "\"a b\"", "5", "\"k3.1\""])}`, from.chance(0.4) && `[thinking]\nenabled = ${from.pick(["true", "false", "\"no\""])}`,
  "[providers.managed]\ntype = \"kimi\"\napi_key = \"fixture-secret\"", ...from.shuffle(["kimi-code/k3", "k3.1", "10", "2", "a b", "ü"]).slice(0, Math.floor(from.next() * 6)).map(id => kimiModel(from, id)),
].filter(Boolean).join("\n");
const kimiHome = path.join(emptyHome, "kimi");
mkdirSync(path.join(kimiHome, ".kimi-code"), { recursive: true });
out.kimi = [];
for (const text of ["", "default_model = ", "models = 3", "default_model = \"x\"\n[models]", "[models.a]\nprovider=\"p\"\nmodel=\"m\"\n[models.a]\nmodel=\"n\"", ...many(120, kimiFile)]) {
  writeFileSync(path.join(kimiHome, ".kimi-code", "config.toml"), text);
  out.kimi.push([text, await kimi.readKimiModelConfig({ HOME: kimiHome })]);
}

// ---- Antigravity --------------------------------------------------------
const AGY = ["gemini-4-argon-high\tGemini 4 Argon (High)", "gemini-4-argon-low\tGemini 4 Argon (Low)", "gemini-4-argon-medium\t Gemini", "gemini-4-argon-medium\tGemini 4 Argon (Medium)", "gemini-pro-orchestrator\tOrchestrator", "gpt-oss-120b-medium\tGPT-OSS 120B (Medium)\textra",
  "\x1b[1mgemini-3.8-flash-high\x1b[0m\tGemini 3.8 Flash (High)", "gemini-3.8-flash-ultra\tUltra ", "gemini-3.8-flash-max\tMax", "  indented\tNo", "no tab", "-bad\tNo", "id/with/slash\tYes", "Fetching models...", "", `long\t${"z".repeat(170)}`, `${"q".repeat(130)}\tNo`, "gemini-3.8-flash\tFamily"];
const AGY_MODELS = ["", "gemini-4-argon", "gemini-4-argon-high", "gemini-4-argon-xhigh", "gemini-3.8-flash", "gemini-pro-orchestrator", "unknown", "id/with/slash"];
const agyText = (from: Random) => from.shuffle(AGY).slice(0, Math.floor(from.next() * AGY.length)).join(from.pick(["\n", "\r\n"])) + from.pick(["", "\n"]);
out.antigravityParse = ["", ...many(60, agyText)].map(text => {
  const models = agy.parseAntigravityModels(text);
  return [text, models, AGY_MODELS.map(model => agy.antigravityEffortChoices(models, model))];
});
out.antigravityPreset = [...AGY_MODELS, "-high", "a-high-low", "high", "x-persistent", "x-minimal"].map(model => [model, agy.antigravityPresetEffort(model) ?? null]);
out.antigravityVersion = ["", "1.5.10", "1.5.9", "1.5.4", "1.5.5", "v1.5.10\n", "agy version 1.6.0 (build)", "2.0.0-beta.1", "0.9.9", "1.5", "99999999999999999999.1.1", "agy 1.5.10+meta", "x1.5.10", "1.5.10x", "1.5.10.400", "10.2.3 1.0.0", "no", "1.5.05"].map(text => [text, agyAcp.antigravityVersionSupportsAcp(text), agyAcp.antigravityVersionSupportsSwarm(text)]);
out.antigravityEnv = [{}, { TELEGRAM_BOT_TOKEN: "t", A: "1" }, { AGY_CLI_HIDE_ACCOUNT_INFO: "0" }, { AGY_CLI_DISABLE_AUTO_UPDATE: "no", TELEGRAM_BOT_TOKEN: "" }].flatMap(env => ["darwin", "win32", "linux"].map(platform => [env, platform, agyAcp.applyAntigravityChildEnv(env, platform as NodeJS.Platform)]));

// ---- Claude and Codex rows ---------------------------------------------
out.claudeParse = [null, [], {}, { models: {} }, { models: [null, 3, {}] }, { fast_mode_state: "on" }, { fast_mode_disabled_reason: "  " }, ...many(220, claudePayload)].map(payload => [payload, cli.parseClaudeModels(payload)]);
out.codexParse = [[], [null, 3, {}], ...many(220, from => Array.from({ length: Math.floor(from.next() * 7) }, () => codexRow(from)))].map(rows => [rows, cli.parseCodexModels(rows)]);
const page = (from: Random, last: boolean): Json => from.chance(0.03) ? from.pick([null, {}, { data: {} }, { data: [null] }, { data: [{ id: "a b" }] }, { data: [], nextCursor: "" }, { data: [], nextCursor: 4 }])
  : { data: Array.from({ length: Math.floor(from.next() * 3) }, () => ({ ...codexRow(from, true) })), ...(last ? from.pick([{}, { nextCursor: null }]) : { nextCursor: from.chance(0.05) ? "same" : `p${Math.floor(from.next() * 1e6)}` }) };
const pageRuns = [...many(60, from => { const count = 1 + Math.floor(from.next() * 4); return Array.from({ length: count }, (_, index) => page(from, index === count - 1)); }),
  Array.from({ length: 13 }, (_, index) => ({ data: [], nextCursor: `n${index}` })), [{ data: Array.from({ length: 512 }, (_, index) => ({ id: `m${index}` })), nextCursor: "x" }, { data: [{ id: "more" }] }], [{ data: [{ model: null, id: "x" }] }], [{ data: [{ model: "a b", id: "x" }] }]];
out.codexPages = pageRuns.map(pages => {
  const reader = new cli.CodexModelPages(), steps: Json[] = [];
  for (const page of pages) {
    const params = reader.params();
    try { const found = reader.accept(page); steps.push([params, found ? { found } : null]); if (found) break; } catch (error) { steps.push([params, (error as Error).message]); break; }
  }
  return [pages, steps];
});

// ---- OpenCode -----------------------------------------------------------
const VALUES = [undefined, "", " ", "default", "None", "OFF", "off", "high", " High ", "xhigh", "max", "minimal", "ultra", "persistent", "auto", "weird"];
out.opencodeEffort = VALUES.map(value => [value ?? null, opencode.toOpenCodeEffort(value), opencode.fromOpenCodeEffort(value) ?? null]);
const effortOption = (from: Random): Json => ({ id: from.pick(["effort", "x"]), category: from.pick(["thought_level", "other", undefined]), ...(from.chance(0.9) ? { options: from.shuffle(VALUES).slice(0, 6).map(value => ({ value })) } : {}) });
out.opencodeOptions = [[], [{}], ...many(60, from => Array.from({ length: Math.floor(from.next() * 3) }, () => effortOption(from)))].map(options => [options, opencode.parseOpenCodeEffortOptions(options)]);

// ---- efforts of a model -------------------------------------------------
const NAMES = ["", "gpt-6.3-astra", "gpt-6-luna", "gpt-5.5", "GPT-6.3-Astra", "vendor-model", "opus", "opus[1m]", "claude-haiku-4-5", "sonnet", "k3", "openai/gpt", "deepseek-v4", "gemini-4-argon-high", "gemini-4-argon"];
const found = [{ id: "gpt-6-luna", efforts: ["", "low"] }, { id: "opus", efforts: [""] }, { id: "openai/gpt", provider: "openai", modelId: "gpt", efforts: ["", "off"] }, { id: "deepseek-official/deepseek-v4", provider: "deepseek-official", modelId: "deepseek-v4", efforts: ["", "max"] }, { id: "gemini-4-argon-high", efforts: ["", "high"] }];
out.efforts = ENGINES.flatMap(engine => NAMES.flatMap(model => [[engine, model, [], catalogs.modelEffortChoices(engine, model)], [engine, model, found, catalogs.modelEffortChoices(engine, model, found)]]));

const DEFAULTS = [undefined, { configPath: "/c/config.toml" }, { configPath: "/c/config.toml", model: "gpt-6-luna", effort: "high" }, { configPath: "/c/config.toml", effort: "max" }, { configPath: "/c/config.toml", warning: "unreadable" }];
out.display = (["zh", "en"] as const).flatMap(locale => ENGINES.flatMap(engine => [undefined, "", "high", "gpt-6-luna"].flatMap(explicit => (engine === "codex" ? DEFAULTS : [undefined]).map(defaults =>
  [engine, explicit ?? null, defaults ?? null, locale, display.renderEngineModelSetting(engine, explicit, defaults, locale), display.renderEngineEffortSetting(engine, explicit, defaults, locale)]))));

// ---- the lists, read from the programs ----------------------------------
let turn = 0;
/** Runs `work` with fake programs that answer `plan`; `$R` stands for the case's directory. */
async function withPlan<T>(plan: Json, files: Record<string, string>, work: (env: NodeJS.ProcessEnv, root: string) => Promise<T>) {
  const root = path.join(emptyHome, `case-${turn++}`);
  mkdirSync(path.join(root, "work"), { recursive: true });
  for (const [name, text] of Object.entries(files)) { mkdirSync(path.dirname(path.join(root, name)), { recursive: true }); writeFileSync(path.join(root, name), text); }
  writeFileSync(path.join(root, "plan.json"), JSON.stringify(plan));
  const result = await work(engineEnv(root), root);
  const log = existsSync(path.join(root, "plan.json.log")) ? readFileSync(path.join(root, "plan.json.log"), "utf8") : "";
  return { result, log: log.replaceAll(root, "$R").replace(/"[^"]*\/tarobird-opencode-catalog-[^"]*"/g, "\"$T\"") };
}
const recordedLog = (engine: string, log: string) => engine === "pi" || engine === "omp" ? null : log;

out.catalog = [];
const list = async (engine: string, plan: Json, options: Json = {}, files: Record<string, string> = {}, extra: Json = {}, cwd: "work" | "" | "missing" = "work") => {
  const { result, log } = await withPlan(plan, files, (env, root) => catalogs.readModelCatalogAnswer(engine, { ...env, ...extra }, cwd ? path.join(root, cwd) : undefined, false, options));
  out.catalog.push([engine, plan, options, files, extra, cwd, result, recordedLog(engine, log)]);
};
for (const engine of ENGINES) if (engine !== "deepseek") { await list(engine, {}); await list(engine, {}, {}, {}, { TAROBOT_MODEL_DISCOVERY: "0" }); }
for (const engine of ["codex", "claude", "antigravity", "opencode", "pi", "omp"]) for (let index = 0; index < (engine === "opencode" ? 26 : 16); index++) await list(engine, catalogPlan(engine, rng), engine === "opencode" && index % 3 === 0 ? { openCodeModels: ["openai/gpt-6", "nope", "vendor/deep/model"] } : {});
await list("codex", { codex: { initialize: { error: { code: 1, message: "no" } }, pages: [] } });
await list("claude", { claude: { error: "no" } });
await list("claude", { claude: { noise: ["not json", "[]", "null", "", "{\"broken\":", { type: "system" }], payload: claudePayload(rng) } });
await list("codex", { codex: { noise: ["banner", { method: "event", params: {} }], pages: [{ data: [{ model: "gpt-6-luna", displayName: "Luna", isDefault: true, supportedReasoningEfforts: ["low", "max"] }] }] } });
await list("antigravity", { models: AGY.join("\n"), exit: 3 });
await list("opencode", { models: "openai/gpt-6\nbad\nopenai/gpt-6\n vendor/deep/model \n\nx/y z\n" });
await list("opencode", { ...acpPlan(rng), models: "openai/gpt-6\n" }, {}, {}, {}, "");
await list("opencode", { acp: { initialize: { error: {} } }, models: "openai/gpt-6\n" });
await list("kimi", {}, {}, { "home/.kimi-code/config.toml": kimiFile(random(5)) });
await list("kimi", {}, {}, { "home/.kimi-code/config.toml": "default_model = \"kimi-code/k3\"\n[models.\"kimi-code/k3\"]\nprovider=\"p\"\nmodel=\"k3\"\nsupport_efforts=[\"low\",\"high\"]" });
for (const files of CODEX_CATALOGS) for (const cwd of ["work", "missing"] as const) await list("codex", { codex: { pages: [{ data: ["vendor-max", "vendor-plain", "gpt-6-luna"].map(model => ({ model, supportedReasoningEfforts: LEVELS })) }] } }, {}, files, {}, cwd);

out.discovered = [];
for (const engine of ["pi", "omp"] as const) for (const cwd of ["work", ""]) for (let index = 0; index < 12; index++) {
  const plan = { rpc: { models: Array.from({ length: Math.floor(rng.next() * 6) }, () => (engine === "pi" ? piRow : ompRow)(rng)), state: catalogPlan(engine, rng).rpc.state } };
  const { result } = await withPlan(plan, {}, (env, root) => (engine === "pi" ? discoverPiModels : discoverOmpModels)(env, cwd ? path.join(root, cwd) : undefined));
  out.discovered.push([engine, plan, cwd, result]);
}

out.turnModel = [];
for (const configured of [{}, { model: "gemini-4-argon-high", effort: "low" }, { model: "gemini-4-argon" , effort: "medium" }, { model: "opaque" }])
  for (const override of [undefined, {}, { model: "gemini-3.8-flash-high" }, { effort: "low" }, { effort: "xhigh" }, { model: "opaque", effort: "low" }, { model: "gemini-4-argon-medium", effort: "medium" }])
    for (const antigravityConversation of [false, true]) for (const plan of [{ models: AGY.slice(0, 4).join("\n") }, {}]) {
      const wanted = override && { ...override, ...(antigravityConversation ? { antigravityConversation } : {}) };
      const { result } = await withPlan(plan, {}, env => outcome(() => resolveAntigravityTurnModel({ ...configured }, wanted as Json, env.ANTIGRAVITY_EXECUTABLE!, { ...env, ANTIGRAVITY_EXECUTABLE: "/nowhere" })));
      out.turnModel.push([configured, wanted ?? null, plan, result]);
    }

out.probe = [];
for (const version of [undefined, "", "1.5.10", "1.5.6", "1.4.0", "agy 2.0.0\n"]) {
  const { result, log } = await withPlan({ version }, {}, async env => [await agyAcp.probeAntigravityAcpVersion(env.ANTIGRAVITY_EXECUTABLE!, { ...env, TELEGRAM_BOT_TOKEN: "x" }), await agyAcp.antigravitySupportsSwarm(env.ANTIGRAVITY_EXECUTABLE!, env)]);
  out.probe.push([version ?? null, result, log]);
}
out.customMax = [];
for (const files of CODEX_CATALOGS) for (const model of ["vendor-max", "vendor-plain", "vendor-twice", "gpt-6-luna", "a b", ""]) for (const effort of ["max", "high"]) {
  const plan = { codex: { pages: [{ data: [{ model: "vendor-max", supportedReasoningEfforts: LEVELS }, { model: "vendor-plain", supportedReasoningEfforts: ["low"] }] }] } };
  const { result } = await withPlan(plan, files, async (env, root) => [custom.isCustomCodexMax(model, effort), await custom.declaresCodexMax(model, effort, env), await custom.verifyCustomCodexMax(model, effort, env, path.join(root, "work"))]);
  out.customMax.push([files, model, effort, plan, result]);
}

save("config-models.json", out);
