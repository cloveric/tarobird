// Expected results of the account quota parsers and what they stand on, for
// crates/engine-kit/tests/quota.rs. Run: npx tsx bot-worker/vectors/kit-quota.ts
// All accounts, names and numbers are made up.
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { parse as parseToml } from "smol-toml";
import * as quota from "../../src/codex/account-quota.ts";
import { AdapterQuotaCache, codexCatalogCredentialLayers, readPlatformEnv, resolvePlatformHome } from "../../src/codex/adapter-account-quota.ts";
import { normalizeBalanceDecimal, parseDeepSeekAccountBalance } from "../../src/codex/deepseek-account-quota.ts";
import { normalizeLoopbackOrigin, parseKimiManagedUsage } from "../../src/codex/kimi-account-quota.ts";
import { loadCodexUserDefaults, renderCodexEffortSetting, renderCodexModelSetting } from "../../src/codex/user-defaults.ts";
import { proveQuotaAccount, quotaAccountProofReplySchema, quotaAccountProofRequestSchema } from "../../src/runtime/engine-quota-scope.ts";

const now = Date.parse("2026-11-21T00:00:00Z");
let state = 2611;
const random = (below: number) => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return Math.floor(state / 2 ** 32 * below); };
const pick = <T>(list: readonly T[]) => list[random(list.length)]!;
const attempt = (work: () => unknown) => { try { return { ok: work() ?? null }; } catch (error) { return { failed: (error as Error).message }; } };

const values: unknown[] = [null, 0, 1, -1, 0.4, 2.5, 40, 100, 101, 1000.5, 1e300, true, false, "", "0", "text", "2026-11-21T03:00:00+00:00", "2026-11-22T00:00:00.123456Z", "1970-01-01T00:00:00Z", "2026-13-41T00:00:00Z", "soon", "x\u0007y", "a".repeat(130), [], {}, [1], { a: 1 }, 1795651200, 253402300799, 253402300800, "allowed", "rejected", "five_hour", "weekly", "5h", "critical"];
/** The value with a few random places replaced, removed or doubled. */
function mutate(value: unknown): unknown {
  const copy = structuredClone(value) as any;
  for (let count = 1 + random(2); count > 0; count--) {
    const places: Array<[any, string | number]> = [];
    const visit = (node: any) => { if (node && typeof node === "object") for (const key of Object.keys(node)) { places.push([node, key]); visit(node[key]); } };
    visit(copy);
    if (!places.length) break;
    const [node, key] = pick(places);
    const kind = random(8);
    if (kind === 0) { if (Array.isArray(node)) node.splice(Number(key), 1); else delete node[key]; }
    else if (kind === 1 && Array.isArray(node)) node.push(structuredClone(node[key as number]));
    else if (kind === 2 && typeof node[key] === "number") node[key] = node[key] * pick([0.5, 3, 1000, -1]);
    else if (typeof node[key] === "number" && random(2)) node[key] = pick([0, 0.25, 1, 12, 99.99, 1795651260]);
    else node[key] = structuredClone(pick(values));
  }
  return copy;
}
const variants = (bases: unknown[], count: number) => [...bases, ...Array.from({ length: count }, () => mutate(pick(bases)))];

// Codex.
const account = { account: { type: "chatgpt", email: "person@example.invalid", planType: "pro", workspaceName: "Example" }, userId: "user-1", requiresOpenaiAuth: true, workspaceRouting: { chatgptAccountId: "account-1" } };
const accounts = [account, { account: { type: "apiKey" }, requiresOpenaiAuth: false }, { account: { type: "gcp" }, requiresOpenaiAuth: false }, { account: null, requiresOpenaiAuth: true }, { account: null, requiresOpenaiAuth: false }, {}, null, [], { ...account, workspaceRouting: null, userId: null }];
const limits = [
  { ordinaryUsageAllowed: true, rateLimits: { primary: { usedPercent: 40, windowDurationMins: 300 } } },
  { rateLimitsByLimitId: { one: { primary: { usedPercent: 120, windowDurationMins: 300 }, normalModelSlug: "gpt-6" }, second: { secondary: { usedPercent: 0, resetsAt: 1795651200 } }, "10": { primary: null }, "9": { credits: { balance: null, unlimited: true, hasCredits: true } } } },
  { ordinaryUsageAllowed: false, rateLimits: { primary: { usedPercent: 2 }, spendControlReached: true, rateLimitReachedType: "workspace_member_credits_depleted", credits: { balance: "12.345", unlimited: false, hasCredits: true } } },
  { rateLimits: { primary: null, secondary: null, credits: null, normalModelSlug: "bad slug!" } }, { rateLimits: { individualLimit: { remainingPercent: 25, resetsAt: 1795651200 } } }, null, { rateLimits: null },
  { rateLimitsByLimitId: Object.fromEntries(Array.from({ length: 65 }, (_, index) => [`l${index}`, {}])) },
];
const codexModes = variants(accounts, 200).map(value => [value, attempt(() => { const mode = quota.codexAccountMode(value); return [mode.authMode, mode.identity, mode.userId ?? null, mode.accountId ?? null]; })]);
const codex = [...accounts.map(value => [value, limits[0]]), ...[...limits, ...variants(limits.slice(0, 5), 500)].map(value => [account, value])].map(([who, value]) => [who, value, attempt(() => quota.parseCodexQuota(who, value, now))]);

// Claude.
const events = [
  { type: "rate_limit_event", rate_limit_info: { status: "allowed", rateLimitType: "five_hour", utilization: 0.4, resetsAt: 1795651200 } },
  { type: "rate_limit_event", rate_limit_info: { status: "rejected", rateLimitType: "five_hour" } },
  { type: "rate_limit_event", rate_limit_info: { status: "allowed_warning", overageStatus: "rejected", overageDisabledReason: "out_of_credits", overageResetsAt: 1795651200 } },
  { type: "rate_limit_event", rate_limit_info: { status: "allowed", overageStatus: "allowed", unifiedWindows: { five_hour: { utilization: 0.4, resetsAt: 1795651200, status: "allowed_warning" }, seven_day: { utilization: 0.07, status: "allowed" }, unknown_window: { utilization: 3 }, seven_day_opus: {} } } },
  { type: "rate_limit_event", rate_limit_info: { status: "allowed", overageDisabledReason: "org_level_disabled", rateLimitType: "__proto__", utilization: 0.1 } },
  { type: "assistant", usage_report: { rate_limits: { limits: [{ kind: "session", percent: 40.5, resets_at: "2026-11-21T03:00:00+00:00", severity: "normal", is_active: true }, { kind: "weekly_all", percent: 4, resets_at: null, severity: "critical", is_active: false }, { kind: "weekly_scoped", percent: 0, severity: "warning", is_active: true }] } } },
  { type: "assistant", message: "hello" }, { type: "assistant", usage_report: {} }, { type: "assistant", usage_report: { rate_limits: {} } }, null,
];
const claudeEvents: unknown[] = [];
let previous: ReturnType<typeof quota.applyClaudeQuotaEvent>;
for (const [index, event] of variants(events, 550).entries()) {
  const at = now + index * 9_000, before = previous && structuredClone(previous);
  const result = attempt(() => previous = quota.applyClaudeQuotaEvent(previous, event, at) ?? previous);
  // Either continues with the last snapshot or starts anew.
  claudeEvents.push([before ? 1 : 0, event, at, result]);
  if (random(12) === 0) { previous = undefined; claudeEvents.push(null); }
}
const usages = [
  { rate_limits_available: true, rate_limits: { five_hour: { utilization: 12, resets_at: "2026-11-21T03:00:00+00:00" }, seven_day: { utilization: 61.5, resets_at: 1795651200 }, seven_day_opus: null, seven_day_sonnet: { utilization: null }, model_scoped: [{ display_name: "Fable", utilization: 64, resets_at: "2026-11-25T02:00:00+00:00" }, { display_name: "<b>", utilization: 1 }, { display_name: "Sonnet 5.5", utilization: 3 }] } },
  { rate_limits_available: false, rate_limits: null }, { rate_limits_available: true, rate_limits: { five_hour: null } }, { rate_limits_available: true, rate_limits: { model_scoped: [{ display_name: "Fable", utilization: 5, resets_at: null }] } },
];
const claudeUsages = variants(usages, 400).map(value => [value, attempt(() => quota.parseClaudeUsage(value, now))]);
const claudeModels = [usages[0], usages[3]].flatMap(value => [undefined, "", "claude-fable-5-2[1m]", "claude-sonnet-5-5", "opus"].map(model => { const reading = quota.parseClaudeUsage(value, now); return [reading, model ?? null, quota.claudeQuotaForModel(reading, model)]; }));

// Antigravity.
const reply = { num_turns: 0, status: "SUCCESS", command: { name: "usage", data: { groups: [
  { name: "Group A", description: "Models within this group: Orchestrator (Neon), Gemini 4 Argon ,", buckets: [{ id: "a", name: "Five hours", window: "5h", remaining_fraction: 0.6789, reset_time: "2026-11-21T03:00:00Z" }, { id: "not a plain id!", window: "weekly", remaining_fraction: 1, reset_time: "1970-01-01T00:00:00Z" }] },
  { name: "Gemini 4 Argon", description: "Any prose.\nModels within this group: X", buckets: [{ id: "b", name: "Odd window", window: "monthly" }, { id: "c", name: "n".repeat(121), remaining_fraction: 0.00005 }] }, { name: "Empty", buckets: [] }] } } };
const antigravity = variants([reply, { ...reply, command: { name: "usage", data: { groups: [] } } }], 800).map(value => [value, attempt(() => quota.parseAntigravityQuota(value, now))]);
const catalog = [{ id: "gemini-pro-orchestrator-neon", label: "Orchestrator (Neon)" }, { id: "argon-high", label: "Gemini 4 Argon (High)" }, { id: "bad id", label: "Gemini 4 Argon" }, { id: "no-label" }, { id: "other", label: "Other" }, { id: "x/y.z-1", label: "gemini 4 ARGON ultra" }];
const reading = quota.parseAntigravityQuota(reply, now);
const withIds = [[], catalog, Array.from({ length: 40 }, (_, index) => ({ id: `m${index}`, label: "Gemini 4 Argon" }))].map(models => [reading, models, quota.withAntigravityModelIds(reading, models)]);
const versions = ["", "1.1.10", "1.1.11", "v1.5.21", "1.5.22", "1.5.22-beta.1", "1.5.22+build.5", "1.5.22-beta+b", "agy version 1.6.0", "2.0.0-rc", "0.9.9", "1.5", "12345678901234567890.1.1", "x1.5.22", " 1.5.23\n", "10.0.1.2", "1.0.99"].map(text => [text, quota.antigravityQuotaArgs(text) ?? null]);

// Kimi and DeepSeek.
const kimiReplies = [
  { data: { kind: "ok", quota: { usages: { limit5h: { usedRatio: 0.125, resetAt: "2026-11-21T03:00:00Z" }, limit7d: { usedRatio: 1.00005 }, monthTotal: { usedRatio: 0, resetAt: "bad" }, monthCode: null }, extraUsage: { currency: " usd ", balanceCents: 1234.5, monthlyChargeLimitEnabled: true, monthlyChargeLimitCents: 5000, monthlyUsedCents: 1234 } } } },
  { kind: "ok", quota: {} }, { data: { kind: "ok", quota: { extraUsage: { balanceCents: 0, currency: "¥" } } } },
  ...[401, 404, 408, 429, 500, 504, undefined].map(status => ({ data: { kind: "error", status, message: "" } })),
  ...["No token for x", "run /login first", "re-login required", "relogin required", "Usage endpoint not available", "Kimi For Coding", "rate limit", "rate-limit", "Too Many Requests", "Request timed out", "a timeout happened", "timeouts", "API key only", "apikey", "other"].map(message => ({ data: { kind: "error", message } })), null, [], "x",
];
const kimi = variants(kimiReplies, 700).map(value => [value, attempt(() => parseKimiManagedUsage(value, now))]);
const origins = ["http://127.0.0.1:8080", "http://localhost", "http://localhost:80/path?x#y", "https://localhost:443", "https://[::1]:9", "http://[::1]", "http://[0:0:0:0:0:0:0:1]:5", "http://user@127.0.0.1", "http://:pw@127.0.0.1", "http://127.1:3", "http://0x7f.1", "http://2130706433/", "http://example.invalid", "http://localhost.example.invalid", "ftp://localhost", "localhost:1", "", "http://", "HTTP://LOCALHOST:8080/", " http://127.0.0.1:1 ", "http://127.0.0.1:99999", "http://127.0.0.1:", "file:///x"].map(text => [text, normalizeLoopbackOrigin(text) ?? null]);
const balances = [
  { status: "ready", value: [{ currency: "CNY", balance: "12.5" }, { currency: "usd", balance: 0.1 }], bonusWallets: [{ currency: "CNY", balance: "0E-16" }] }, { status: "ready", value: [] }, { status: "failed" }, null, [], "x", { status: "ready", value: [{ currency: "CNY", balance: "1" }], bonusWallets: null },
  { status: "ready", value: Array.from({ length: 9 }, (_, index) => ({ currency: `C${index}`, balance: "1" })) }, { status: "ready", value: [{ currency: "CNY", balance: "1" }, { currency: " cny", balance: "2" }] },
  ...[1e21, 1e-7, 123456789.123, 5, 1.5e300, 1e-90, -1].map(balance => ({ status: "ready", value: [{ currency: "CNY", balance }] })),
];
const deepseek = variants(balances, 500).map((value, index) => [value, index % 2 === 0, attempt(() => parseDeepSeekAccountBalance(value, { now, hasApiKey: index % 2 === 0 }))]);
const decimals = [...new Set(["", " ", ".", ".5", "5.", "5.000000", "0E-16", "1e21", "1e76", "1e77", "1e78", "9.99e77", "1e-77", "1e-78", "1e-79", "0x10", "-1", "+1", "1_0", "1e", "1e+2", "1E-2", "00012.500", "1e99999999999999999999", "1".repeat(77), "1".repeat(78), "1".repeat(80), "1".repeat(81), "0." + "0".repeat(70) + "1234567890".slice(0, 8), "1." + "3".repeat(78), "0." + "3".repeat(78), "1".repeat(70) + "." + "9".repeat(9), "０", "\u30001.5\ufeff",
  ...Array.from({ length: 900 }, () => { const digits = (count: number) => Array.from({ length: random(count) }, () => random(3) ? "0" : String(random(10))).join(""); return digits(pick([4, 60])) + pick(["", ".", "."]) + digits(pick([4, 60])) + pick(["", "", `e${random(90) - 45}`, `E+${random(80)}`]); })])].map(text => [text, normalizeBalanceDecimal(text)]);

// Account proofs.
const key = Buffer.alloc(32, 7);
const proofs = [["account-1", "user-1", "stamp"], ["a b", "user-1", "stamp"], ["account-1", "", "stamp"], [null, "user-1", "stamp"], ["account-1", "user-1", ""], ["é", "u", "s"], ["x".repeat(512), "u", "s"], ["x".repeat(513), "u", "s"], ["~!\"'\\<", "u", "s"]].flatMap(([accountId, userId, scopeStamp]) => (["codex", "claude"] as const).map(engine => [engine, accountId, userId, scopeStamp, attempt(() => proveQuotaAccount(key, { engine, accountId, userId, scopeStamp: scopeStamp as string }))]));
const schemas = variants([{ scopeId: "a.b:c-1", expectedRevision: "r_1", revision: "r_1" }, { scopeId: "a", expectedRevision: "r" }, { scopeId: "a", revision: "r", accountKey: "0".repeat(64) }, { scopeId: "a", revision: "r", accountKey: "0".repeat(63) }], 60).map(value => [value, quotaAccountProofRequestSchema.safeParse(value).success, quotaAccountProofReplySchema.safeParse(value).success]);

// TOML, as the credential checks see it.
const view = (value: unknown, listed = false): unknown => value instanceof Date ? listed ? value.toISOString() : {} : Array.isArray(value) ? value.map(item => view(item, true)) : value && typeof value === "object" ? Object.fromEntries(Object.entries(value).map(([name, item]) => [name, view(item, listed)])) : value;
const documents = ["", "\ufeffa = 1", "a = 1\r\nb = 'x'\r\n", "model = \"gpt-6\"\nmodel_reasoning_effort = 'high'\n[model_providers.x]\nname = \"X\"\nbase_url = \"http://localhost:1/v1\"\nenv_key = \"X_KEY\"\nhttp_headers = { \"A-B\" = \"1\", c.d = 2 }\n", "a.b.c = 1\na.b.d = [1, 'x', {y = 2}, [1.5, true]]\n[a.e]\nf = \"\"\"\nfirst\\n  \\\n   second\"\"\"\ng = '''\nraw \\n'''", "[[servers]]\nname = 'a'\n[servers.env]\nX = '1'\n[[servers]]\nname = 'b'", "d = 1979-05-27T07:32:00Z\nl = [1979-05-27T07:32:00.123456-07:00, 1979-05-27, 07:32:00, 1979-05-27T07:32:00]", "i = 9007199254740991", "i = 9007199254740992", "i = -9007199254740993", "h = 0xDEAD_BEEF\no = 0o17\nb = 0b101\nu = 1_000", "f = 1e3\ng = -0.0\nn = nan\ni = inf\nm = -inf\nz = 0.1", "a = 1\na = 2", "[a]\n[a]", "[a]\nb = 1\n[a.b]", "a = {b = 1}\n[a.c]", "a = [1,\n 2, # c\n]", "a = {b = 1,}", "a = {\nb = 1}", "a = ", "a", "= 1", "a = 'x", "a = \"\\q\"", "a = \"\\u00e9\\U0001F600\"", "a = \"\\e\\x41\"", "'quoted key' = 1\n\"\" = 2\n\"a.b\" = 3", "a = 01", "a = 1__0", "a = +5", "a = 5 b = 6", "# only a comment", "a = \"tab\there\"", "a = \"\u0007\"", "[ a . 'b c' ]\nx = 1", "ключ = 1", "\"ключ\" = \"значение 😀\"", "9 = 'y'\n10 = 'x'\nb = 1\na = 2", "__proto__ = 1", "a.__proto__.b = 1", "t = 25:00:00", "a = true false", "a = [1 2]", "a = \"\"\"\"quoted\"\"\"\"", "\u00a0a = 1", "a\u00a0= 1"];
const toml = documents.map(text => [text, attempt(() => view(parseToml(text)))]);

// Scopes of Codex and Claude: relative paths, so that the digests do not depend on the machine.
const directory = mkdtempSync(path.join(tmpdir(), "tb-kit-scope-"));
process.chdir(directory);
const token = (claims: object) => ["e30", Buffer.from(JSON.stringify(claims)).toString("base64url"), "c2ln"].join(".");
const login = { tokens: { access_token: "synthetic-access", account_id: "account-1", id_token: token({ iss: "https://issuer.invalid", sub: "subject-1" }) } };
type Scope = { engine: "codex" | "claude"; files: Record<string, string>; env: Record<string, string>; platform?: NodeJS.Platform; cwd?: string };
const codexAuth = [JSON.stringify(login), JSON.stringify({ tokens: { ...login.tokens, access_token: "refreshed" } }), JSON.stringify({ tokens: { ...login.tokens, id_token: "x.y.z" } }), JSON.stringify({ tokens: { ...login.tokens, id_token: token({ iss: 1, sub: "s" }) } }), JSON.stringify({ OPENAI_API_KEY: "synthetic" }), "{}", "[]", "not json", "null", JSON.stringify({ tokens: null })];
const codexConfigs = ["", "model = \"a\"\n", "cli_auth_credentials_store = \"file\"\n", "cli_auth_credentials_store = \"keyring\"\n", "include = \"x.toml\"", "model_provider = \"p\"\n[model_providers.p]\nbase_url = \"http://localhost\"\nenv_key = \"K\"\nname = \"P\"\nquery_params = {b = \"1\", a = \"2\"}\n[model_providers.p.http_headers]\nX = \"y\"\n[projects.\"/x\"]\ntrust_level = \"trusted\"", "openai_base_url = \"http://localhost\"\n[model_providers.p.auth]\ncommand = [\"a\", 1979-05-27, 1.0, {z=1, a=2}]", "broken = "];
const claudeFiles = ["", JSON.stringify({ claudeAiOauth: { accessToken: "synthetic" } }), JSON.stringify({ claudeAiOauth: { accessToken: "" } }), "[1]"];
const scopes: Array<[Scope, unknown]> = [];
function scope(value: Scope) {
  for (const [file, text] of Object.entries(value.files)) { mkdirSync(path.dirname(file), { recursive: true }); writeFileSync(file, text); }
  const cache = new AdapterQuotaCache(value.engine, "engine-program", value.env, value.cwd, value.files["bot/config.json"] === undefined ? undefined : "bot/config.json", value.platform, key);
  scopes.push([value, cache.capture("generation-1")]);
  for (const file of Object.keys(value.files)) rmSync(file);
}
const secret = { "bot/quota-scope.key": "0f".repeat(32) + "\n" };
for (const auth of codexAuth) for (const config of codexConfigs) scope({ engine: "codex", files: { "home/auth.json": auth, ...(config ? { "home/config.toml": config } : {}) }, env: { CODEX_HOME: "home", OPENAI_X: "2", CHATGPT_A: "1", OTHER: "z" }, platform: "linux" });
for (const config of codexConfigs) for (const project of ["model = \"b\"", "auth_command = \"x\"", "forced_login_method = \"chatgpt\""]) scope({ engine: "codex", files: { "home/auth.json": codexAuth[0]!, "home/config.toml": config, "project/.codex/config.toml": project, ...secret, "bot/config.json": pick(["{\"engine\":\"codex\"}", "chatgpt_base_url = 1\r\n  env_key=2  \nx", "cli_auth_credentials_store = 'auto'"]) }, env: { HOME: ".", CODEX_HOME: " home ", OPENAI_API_KEY: pick(["", "k"]) }, cwd: "project", platform: "linux" });
for (const env of [{ codex_home: "home", Openai_B: "1", OPENAI_A: "2", openai_a: "3" }, { Codex_Home: "wrong", CODEX_HOME: "home", openai_api_key: "k" }]) scope({ engine: "codex", files: { "home/auth.json": pick(codexAuth) }, env, platform: "win32" });
scope({ engine: "codex", files: { ".codex/auth.json": codexAuth[0]! }, env: { HOME: "." }, platform: "linux" });
scope({ engine: "codex", files: { "home/auth.json": " ".repeat(1024 * 1024 + 1) }, env: { CODEX_HOME: "home" }, platform: "linux" });
for (const platform of ["darwin", "linux", "win32"] as const) for (const file of claudeFiles) for (const env of [{}, { CLAUDE_CODE_USE_BEDROCK: "1" }, { ANTHROPIC_API_KEY: "k", AWS_X: "1" }, { ANTHROPIC_AUTH_TOKEN: "t" }, { CLAUDE_CODE_OAUTH_TOKEN: "o", GOOGLE_B: "2", AZURE_A: "1" }]) scope({ engine: "claude", files: { "home/.credentials.json": file, ...(random(2) ? { "home/settings.json": pick(["{}", "{\"apiKeyHelper\" : 1}", "{\"env\":{\"ANTHROPIC_X\":1}}"]) } : {}), ...(random(2) ? { "project/.claude/settings.local.json": pick(["{}", "{\"CLAUDE_CODE_OAUTH_TOKEN\":1}"]) } : {}) }, env: { CLAUDE_CONFIG_DIR: "home", ...env }, cwd: "project", platform });
const layers = [{}, { K: "v" }, { k: "v" }].flatMap(env => [...codexConfigs, "model_catalog_json = \"sub/../catalog.json\"\nprofile = \"x\"", "model_catalog_json = \"\"\nenv_key = \"NONE\"\n[a]\nmodel_catalog_json = \"/abs/c.json\""].map(text => {
  writeFileSync("layer.toml", text);
  const result = codexCatalogCredentialLayers(["layer.toml"], env as never);
  return [env, text, { ...result, catalogs: result.catalogs.map(file => path.relative(process.cwd(), file)).map(file => file.startsWith("..") ? "/abs/c.json" : file), material: result.material.map(item => Array.isArray(item) ? item.map(part => part ?? null) : item) }];
}));
const platformEnvs = [{ HOME: " /h ", USERPROFILE: "/u" }, { home: "/h", userprofile: "/u", UserProfile: "/v" }, { HOME: " ", USERPROFILE: "/u" }, { HOME: "/h" }].flatMap(env => (["linux", "win32"] as const).map(platform => [env, platform, readPlatformEnv(env as never, "HOME", platform) ?? null, readPlatformEnv(env as never, "USERPROFILE", platform) ?? null, attempt(() => { const home = resolvePlatformHome(env as never, platform); return ["/h", "/u", "/v"].includes(home) ? home : "(home)"; })]));

// Codex's user defaults.
const defaults: unknown[] = [];
for (const text of ["model = \"a\" # x\nmodel_reasoning_effort='high'\nservice_tier = fast", "model = \"a # b\"\nmodel = \"c\"", "[x]\nmodel = \"a\"", "  model=\"a\\\"b\"\r\n model_reasoning_effort = \"\"\n", "model = 'it'\nservice_tier = \"unterminated", "model = \nmodel = \"b\"", "model =   \nmodel_reasoning_effort = # c\nservice_tier = '", "modelx = 1\nmodel = plain text # c", "model = \"tab\\u0009\"", "model = \"a\" \"b\""]) {
  mkdirSync("defaults", { recursive: true }); writeFileSync("defaults/config.toml", text);
  const found = await loadCodexUserDefaults({ CODEX_HOME: "defaults" } as never);
  defaults.push([text, found.model ?? null, found.effort ?? null, found.serviceTier ?? null, ...(["zh", "en", "ja"] as const).map(locale => [renderCodexModelSetting(undefined, found, locale), renderCodexEffortSetting("", found, locale), renderCodexModelSetting("explicit", found, locale), renderCodexEffortSetting(undefined, undefined, locale)])]);
}
process.chdir("/");
rmSync(directory, { recursive: true, force: true });

// What a cache remembers: random sequences of its calls. Times that follow the
// clock are recorded as "NOW".
const clock = Date.now;
Date.now = () => now;
const oldTime = "2020-01-01T00:00:00.000Z", newTime = "2099-01-01T00:00:00.000Z";
const cacheRuns = Array.from({ length: 240 }, (_, index) => {
  const engine = (["codex", "claude", "antigravity", "kimi"] as const)[index % 4]!;
  const cache = new AdapterQuotaCache(engine, "program", {}, undefined, undefined, "linux", Buffer.alloc(32, 7));
  const steps = Array.from({ length: 9 }, () => {
    const scope = { revision: pick(["r1", "r1", "r1", "r2"]), credentialRevision: "c", accountIdentity: "i", verifiable: random(6) > 0, authMode: pick(["subscription", "subscription", "subscription", "subscription", "api_key", "unknown"] as const) };
    const kind = random(9);
    let call: unknown[];
    if (kind < 4) {
      const state = pick(["ready", "ready", "unavailable", "offline", "login_required", "unknown"] as const);
      const snapshot: any = { state, availability: pick(["available", "unknown", "unknown"]), authMode: "subscription", capability: { mode: "active" }, pools: random(2) ? [{ id: "p" }] : [], constraints: random(5) ? [] : [{ id: "c" }] };
      if (random(4)) snapshot.observedAt = pick([oldTime, newTime]);
      if (random(3)) snapshot.lastAttemptAt = pick([oldTime, newTime]);
      if (random(2)) snapshot.reason = pick(["timeout", "native_error"]);
      const proof = random(3) ? undefined : { engine, accountKey: "k", scopeStamp: "s" };
      call = ["store", scope, snapshot, proof ?? null, random(3) ? pick([7, 9]) : null];
    } else if (kind === 4 && !random(4)) call = ["invalidate"];
    else call = ["response", scope, random(2) === 0, pick([null, null, "", "r1", "r2"]), random(8) === 0, random(2) ? pick([7, 9]) : null];
    let result: unknown;
    if (call[0] === "store") result = cache.store(call[1] as never, { snapshot: call[2] as never, ...(call[3] ? { proof: call[3] as never } : {}) }, call[4] === null ? undefined : Buffer.alloc(32, call[4] as number));
    else if (call[0] === "response") {
      const abort = new AbortController(); if (call[4]) abort.abort();
      result = cache.response(call[1] as never, { refresh: call[2] as boolean, ...(call[3] === null ? {} : { expectedRevision: call[3] as string }), signal: abort.signal, ...(call[5] === null ? {} : { accountProofKey: Buffer.alloc(32, call[5] as number) }) });
    } else cache.invalidate();
    return [...call, JSON.parse(JSON.stringify(result ?? null).replaceAll(new Date(now).toISOString(), "NOW"))];
  });
  return [engine, steps];
});
Date.now = clock;

writeFileSync(new URL("./kit-quota.json", import.meta.url), JSON.stringify({ now, codexModes, codex, claudeEvents, claudeUsages, claudeModels, antigravity, withIds, versions, kimi, origins, deepseek, decimals, proofs, schemas, toml, scopes, layers, platformEnvs, defaults, cacheRuns }) + "\n");
const failed = (rows: unknown[]) => rows.filter(row => row && (row as unknown[]).some(item => item && typeof item === "object" && "failed" in item)).length;
console.log(Object.fromEntries(Object.entries({ codexModes, codex, claudeEvents, claudeUsages, antigravity, kimi, deepseek, toml }).map(([name, rows]) => [name, [rows.length, failed(rows)]])), scopes.length, scopes.filter(([, value]) => (value as { verifiable: boolean }).verifiable).length);
