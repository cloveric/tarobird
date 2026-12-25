// Random answers of the engines' programs, for config-models.ts and
// config-settings.ts.
import { closedPath, type Random } from "./config-lib.js";
import path from "node:path";

type Json = any;
export const LEVELS = ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const some = <T>(from: Random, items: readonly T[], most = items.length): T[] => from.shuffle(items).slice(0, Math.floor(from.next() * (most + 1)));
const TIERS = ["priority", "ultrafast", "flex", "fast", "default", "Priority", "turbo", "bad id", 4];

/** Every program is the fake one; nothing of the developer's machine is looked at. */
export function engineEnv(root: string): Record<string, string> {
  const fake = path.join(import.meta.dirname, "config-engine.mjs");
  return {
    PATH: closedPath, HOME: path.join(root, "home"), USERPROFILE: path.join(root, "home"), CODEX_HOME: path.join(root, "home", ".codex"), FAKE_ENGINE: path.join(root, "plan.json"), DSH_EXECUTABLE: path.join(root, "none"),
    ...Object.fromEntries(["CODEX", "CLAUDE", "ANTIGRAVITY", "OPENCODE", "PI", "OMP"].map(name => [`${name}_EXECUTABLE`, fake])),
  };
}

export const piRow = (from: Random): Json => from.chance(0.05) ? from.pick([null, 3, [], {}, { provider: "x" }, { provider: "", id: "y" }, { provider: "x", id: "a\nb" }]) : {
  provider: from.pick(["openai", "first", "second", "a/b", "ünï"]), id: from.pick(["gpt-6", "org/model:latest", "m[1m]", "two words", "shared", "other"]),
  ...(from.chance(0.8) ? { name: from.pick(["Shared name", "Shared name", " GPT 6 ", "", "bad\u0001", 5, "w".repeat(170)]) } : {}), ...(from.chance(0.8) ? { reasoning: from.pick([true, true, false, "yes"]) } : {}),
  ...(from.chance(0.5) ? { thinkingLevelMap: Object.fromEntries(some(from, LEVELS).map(level => [level, from.pick([null, level, "x"])])) } : {}), baseUrl: "https://private.invalid",
};
export const ompRow = (from: Random): Json => {
  const { thinkingLevelMap: _, ...row } = piRow(from) ?? {};
  return row.id === undefined ? row : {
    ...row, ...(from.chance(0.8) ? { thinking: from.chance(0.05) ? null : { ...(from.chance(0.8) ? { efforts: some(from, LEVELS) } : {}), ...(from.chance(0.4) ? { requiresEffort: from.pick([true, false]) } : {}), ...(from.chance(0.4) ? { suppressWhenOff: from.pick([true, false]) } : {}) } } : {}),
    ...(from.chance(0.6) ? { serviceTiers: from.chance(0.05) ? "priority" : some(from, ["priority", "ultrafast", " Flex ", "", "  ", 3], 3) } : {}),
    ...(from.chance(0.6) ? { serviceTierCost: from.chance(0.05) ? null : Object.fromEntries(some(from, ["priority", "ultrafast", "flex", " Flex", "7"], 4).map(tier => [tier, from.pick([2, 2.5, 0.5, 6, 0, -1, "3", null])])) } : {}),
  };
};
const ompState = (from: Random): Json => Object.fromEntries([
  ["fastModeSupported", [true, true, false, "x"]], ["fastModeEnabled", [true, false]], ["fastModeActive", [true, false, null]], ["slowModeSupported", [true, false]], ["slowModeEnabled", [false, true]], ["slowModeScope", ["session", 3]],
].filter(() => from.chance(0.5)).map(([key, values]) => [key as string, from.pick(values as unknown[])]));

export const codexRow = (from: Random, valid = false): Json => !valid && from.chance(0.06) ? from.pick([null, 3, "x", {}, { model: "a b" }, { model: "", id: "by-id" }]) : {
  ...(from.chance(0.3) ? { id: from.pick(["row-1", "row-2", "a b"]) } : {}), model: from.pick(["gpt-6.3-astra", "gpt-6-luna", "gpt-6.2-sol", "vendor-max", "vendor-plain", "gpt-5.5"]),
  ...(from.chance(0.8) ? { displayName: from.pick(["GPT", " Padded ", "", "bad\u0000", 5, "d".repeat(100), "名"]) } : {}), ...(from.chance(0.2) ? { hidden: from.pick([true, false, "true"]) } : {}), ...(from.chance(0.3) ? { isDefault: from.pick([true, false]) } : {}),
  ...(from.chance(0.9) ? { supportedReasoningEfforts: from.chance(0.04) ? {} : some(from, [...LEVELS, "persistent", "auto", null]).map(level => from.chance(0.8) && level ? { reasoningEffort: level, description: "" } : level) } : {}),
  ...(from.chance(0.5) ? { serviceTiers: from.chance(0.05) ? {} : some(from, TIERS, 4).map(id => from.chance(0.05) ? null : { id, ...(from.chance(0.7) ? { name: from.pick(["Fast", " Ultra ", "", 3, "Slow (Flex)"]) } : {}), ...(from.chance(0.5) ? { description: from.pick(["Quicker answers.", "", " trimmed ", "e".repeat(230), 1]) } : {}) }) } : {}),
  ...(from.chance(0.3) ? { additionalSpeedTiers: some(from, TIERS, 3) } : {}), ...(from.chance(0.4) ? { defaultServiceTier: from.pick([null, "fast", "Priority", "default", "flex", "a b", 3]) } : {}),
};
const claudeRow = (from: Random): Json => from.chance(0.05) ? from.pick([null, 3, {}, { value: "a b" }]) : {
  value: from.pick(["default", "opus", "opus[1m]", "sonnet", "haiku", "claude-fable-5-1", "claude-opus-5-5", "claude-nova-6"]),
  ...(from.chance(0.8) ? { resolvedModel: from.pick(["claude-opus-5-5", "claude-fable-5-2", "claude-haiku-5-5", "claude-fable-5-1", "a b", null]) } : {}),
  ...(from.chance(0.9) ? { displayName: from.pick(["Opus 5.5", "Fable 5.2", "Default (recommended)", "", " Haiku ", 1, "d".repeat(90)]) } : {}),
  ...(from.chance(0.5) ? { supportsEffort: from.pick([true, true, false]) } : {}), ...(from.chance(0.8) ? { supportedEffortLevels: from.chance(0.04) ? "low" : some(from, LEVELS) } : {}),
  ...(from.chance(0.5) ? { supportsFastMode: from.pick([true, true, false, "x"]) } : {}),
};
const REASONS = ["extra_usage_disabled", "free", "preference", "model_not_allowed", "not_first_party", "disabled_by_env", "sdk_opt_in_required", "pending", "network_error", "unknown", "org_policy", "Credit balance", "rate_limited", "COOLDOWN", "something else", "", "bad\u0002", "r".repeat(180)];
export const claudePayload = (from: Random): Json => ({
  commands: [], ...(from.chance(0.95) ? { models: Array.from({ length: Math.floor(from.next() * 8) }, () => claudeRow(from)) } : {}),
  ...(from.chance(0.4) ? { fast_mode_state: from.pick(["on", "off", "maybe"]) } : {}), ...(from.chance(0.5) ? { fast_mode_disabled_reason: from.pick(REASONS) } : {}),
});

const OPEN = ["openai/gpt-6", "vendor/deep/model", "anthropic/claude", "opencode/zen", "bad id", "nope", " padded/x ", ""];
const effortOptions = (from: Random) => ({ id: from.pick(["effort", "thinking"]), category: from.pick(["thought_level", "model_config"]), options: some(from, ["default", "none", "low", "medium", "high", "xhigh", "max", "weird"]).map(value => ({ value, name: value })) });
export const acpPlan = (from: Random): Json => {
  const ids = some(from, OPEN), current = from.pick([...OPEN.slice(0, 4), undefined, " ", 3]);
  const model = (value: unknown) => ({ id: from.pick(["model", "m"]), category: "model", currentValue: value, options: ids.map(id => ({ value: from.chance(0.03) ? 3 : id, ...(from.chance(0.8) ? { name: from.pick([`Name of ${id}`, " ", 3]) } : {}) })) });
  return { acp: {
    session: from.chance(0.04) ? from.pick([null, { error: { code: 1, message: "auth" } }]) : { ...(from.chance(0.95) ? { sessionId: "s-1" } : {}), ...(from.chance(0.95) ? { configOptions: from.shuffle([effortOptions(from), model(current)]) } : {}) },
    changed: Object.fromEntries(OPEN.map(id => id.trim()).filter(id => id && from.chance(0.85)).map(id => [id, from.chance(0.05) ? {} : { configOptions: [model(from.chance(0.1) ? "openai/gpt-6" : from.chance(0.1) ? undefined : id), effortOptions(from)] }])),
    ...(from.chance(0.1) ? { deletes: false } : {}),
  } };
};

/** A program that answers for one engine, now and then with nothing useful. */
export function catalogPlan(engine: string, from: Random): Json {
  switch (engine) {
    case "codex": {
      const count = 1 + Math.floor(from.next() * 3);
      return { codex: { pages: Array.from({ length: count }, (_, index) => from.chance(0.03) ? { error: { code: -1, message: "no" } } : { data: Array.from({ length: Math.floor(from.next() * 5) }, () => codexRow(from, true)), nextCursor: index === count - 1 ? null : `page-${index}` }) } };
    }
    case "claude": return { claude: { payload: claudePayload(from) } };
    case "antigravity": return { models: some(from, ["gemini-4-argon-high\tArgon (High)", "gemini-4-argon-low\tArgon (Low)", "gemini-4-argon-medium\tArgon (Medium)", "gemini-pro-orchestrator\tOrchestrator", "gemini-3.8-flash-ultra\tUltra", "noise"]).join("\n") + "\n" };
    case "opencode": return { ...acpPlan(from), ...(from.chance(0.5) ? { models: "openai/gpt-6\nvendor/deep/model\n" } : {}) };
    default: {
      const row = engine === "pi" ? piRow : ompRow, models = Array.from({ length: 1 + Math.floor(from.next() * 6) }, () => row(from)), chosen = from.pick(models);
      return { rpc: { models, state: { ...(from.chance(0.8) ? { model: from.chance(0.1) ? { provider: "unknown", id: "unknown" } : typeof chosen?.id === "string" ? { provider: chosen.provider, id: chosen.id } : null } : {}), thinkingLevel: "off", ...(engine === "omp" ? ompState(from) : {}) } } };
    }
  }
}

const catalogFile = (rows: Json[]) => JSON.stringify({ models: rows });
const level = (...efforts: string[]) => efforts.map(effort => ({ effort }));
/** Codex homes with and without a catalog of the owner's own. */
export const CODEX_CATALOGS: Record<string, string>[] = [
  { "home/.codex/config.toml": "model = \"vendor-max\"\n" },
  { "home/.codex/config.toml": "model_catalog_json = \"mine.json\"\n", "home/.codex/mine.json": catalogFile([
    { slug: "vendor-max", visibility: "list", supported_reasoning_levels: level("low", "max") }, { slug: "vendor-plain", visibility: "hide", supported_reasoning_levels: level("max") },
    { slug: "gpt-6-luna", visibility: "list", supported_reasoning_levels: level("max") }, { slug: "vendor-twice", visibility: "list", supported_reasoning_levels: level("max") }, { slug: "vendor-twice", visibility: "list", supported_reasoning_levels: level("max") }, null, 3,
  ]) },
  { "home/.codex/config.toml": "model_catalog_json = \"missing.json\"\n" },
  { "home/.codex/config.toml": "model_catalog_json = \"mine.json\"\n", "home/.codex/mine.json": "{broken" },
  { "home/.codex/config.toml": "model_catalog_json = 3\n" },
];
