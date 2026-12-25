// Records what the text rules of src/state and src/runtime make of ordinary,
// odd and random input: redaction, failure categories, time zones, credential
// paths, log summaries. Run with `npx tsx bot-worker/vectors/state-text.ts`;
// replayed by crates/state/src/vector_tests.rs.
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";

import { isCredentialStylePath } from "../../src/runtime/credential-files.js";
import { classifyFailure } from "../../src/runtime/error-classification.js";
import { boundArchiveSummary } from "../../src/runtime/file-workflow.js";
import { normalizeLocale } from "../../src/runtime/locale.js";
import { redactSecrets } from "../../src/runtime/secret-redaction.js";
import { filterAuditEvents, getLatestFailure, parseAuditEvents, summarizeAuditEvents } from "../../src/state/audit-log.js";
import { parseCronStoreState } from "../../src/state/cron-store.js";
import { formatInCronTimezone, normalizeCronTimezone, resolveDefaultCronTimezone } from "../../src/state/cron-timezone.js";
import { computeObligationId } from "../../src/state/delivery-obligation-store.js";
import { redactLogMetadata } from "../../src/state/log-redaction.js";
import { filterTimelineEvents, parseTimelineEvents, summarizeTimelineEvents } from "../../src/state/timeline-log.js";

let seed = 20_261_225;
const random = (below: number) => { seed = (Math.imul(seed, 1_103_515_245) + 12_345) & 0x7fffffff; return (seed >>> 8) % below; };
const pick = <T>(list: readonly T[]) => list[random(list.length)]!;
const short = (text: string) => createHash("sha256").update(text).digest("hex").slice(0, 12);
const mixed = (parts: readonly string[], rounds: number, most: number) => Array.from({ length: rounds }, () => Array.from({ length: 1 + random(most) }, () => pick(parts)).join(""));
const attempt = (work: () => unknown) => { try { return work() ?? null; } catch (error) { return `! ${(error as Error).message}`; } };

const secretParts = ["Authorization", "authorization", "Proxy-Authorization", "token", "access_token", "app-secret", "API_KEY", "apiKey", "client_secret", "tenant_access_token", "password", "bearer", "Bearer", ":", ": ", "=", " = ", '"', "'", '\\"', "\\", " ", "\t", ",", ";", "&", "}", "{", "\r\n", "\n", "Basic abc123==", "Bearer abc.def-ghi", "raw", "sk-abc", "x", "1", "?", "/", "https://a.example/?", "é", "你好"];
const headers = ["Basic Zml4dHVyZTpzZWNyZXQ=", "Instance alpha:fixture-secret", "basic abc123", "raw-credential"].flatMap(value => ["Authorization", "authorization", "Proxy-Authorization"].map(header => `${header}: ${value}\r\nContent-Type: application/json\r\nX-Trace: 1`));
const redacted = [...headers, "Authorization: Basic abc, retry=1; next", "Authorization: Bearer abc", "Authorization:\r\nX-Trace: 1", "Authorization: tok and more", "Authorization: Instance alpha:secret tail", "Authorization: [redacted]", "Authorization: Bearer [redacted]",
  '{"authorization":"Basic fixture-secret","status":401}', "authorization: 'Instance alpha:fixture-secret', status: 401", '{"Authorization" : "Basic pretty-secret", "status":401}', '"Authorization":"Basic cut-secret', 'Authorization: "Basic cut-secret\nnext diagnostic',
  String.raw`{\"authorization\":\"Basic escaped-secret\",\"status\":401}`, String.raw`\"authorization\":\"Basic cut-secret`, String.raw`\"Proxy-Authorization\":\"Basic proxy-secret\"`, String.raw`\"token\":\"escaped-token\"`, '"Authorization":"Basic interrupted-secret\\', '"Authorization":"Basic interrupted-secret\\\nnext diagnostic', ...mixed(secretParts, 1500, 12)];

// Every phrase the classifier looks for, by itself and mixed with others.
const source = readFileSync(new URL("../../src/runtime/error-classification.ts", import.meta.url), "utf8");
const phrases = [...source.matchAll(/includes\("([^"\\]+)"\)|"((?:[^"\\\n]|\\.){6,})"/g)].map(match => match[1] ?? match[2]!).filter(text => !text.includes("\\") && !/^(?:\.|node:)/.test(text));
const failureParts = [...new Set([...phrases, "429", "401", "402", "api error: 529", "Codex", "claude", "kimi", "dsh", "agy", "omp cli", "pi rpc", "PiStartupError", "OmpFrameError: x", "\n", ": ", " ", " failed", " exited", "session", "engine", "telegram ", "Lark ", "rate limit", "too many requests", "overloaded", "content_filter", "safety policy", " rejected", " blocked", "reconnecting 3/5",
  "turn timed out after 5 minutes", "background task", "still running", "⚠️ MCP startup warning:", "⚠️ MCP startup warnings: unauthorized", "Session not found: abc", 'conversation "a1" not found', "agy: ", "Invalid model selection: x is not available in omp.", 'Invalid model selection: kimi-default has no "xhigh" effort (available: low, high, max)', "Invalid model selection: x does not support effort",
  "--model gpt-high conflicts with --effort=low", "out of credits", "insufficient balance", "status code: 429", "HTTP 429", "engine_config_unreadable:", "DeepSeek Messages stream: tool input is invalid JSON"])];
const failures = [...failureParts, ...failureParts.map(part => `Codex CLI failed: ${part}`), ...mixed(failureParts, 2500, 4)];

const pathParts = ["/", "\\", "C:", "~", "home", "tmp", "private", "var", "folders", "path", "to", "absolute", "abs", "example", "Example.png", "sample-1", "placeholder", "Users", "test", ".cctb", ".codex", "auth.json", ".env", "bot.env", "a.pem", "id_rsa", "id_rsa.pub", ".aws", "credentials", "sso", "cache", "gh", "hosts.yml", "gcloud", "credentials.db", ".docker", "config.json", "Chrome", "Default", "Cookies", "User Data", "Network", "firefox", "Profiles", "logins.json", "Library", "Cookies.binarycookies", ".kimi-code", "config.toml", "opencode", "weixin-clawbot", "link.json.bak", "report.md", ".", ".."];
const files = [...mixed(pathParts.filter(part => !"/\\".includes(part)), 100, 2), ...Array.from({ length: 2500 }, () => `${pick(["/", "", "C:\\", "~/"])}${Array.from({ length: 1 + random(5) }, () => pick(pathParts)).join(pick(["/", "/", "\\"]))}${pick(["", "", "/"])}`)]
  // Home folders belong to an example user, as the upload check demands.
  .map(file => file.replace(/((?:^|[\\/])(?:Users|home)([\\/]+))(?!test(?:$|[\\/]))(?=[^\\/])/g, "$1test$2"))
  .filter(file => !/(?:^|[\\/])(?:Users|home)[\\/]+(?!test(?:$|[\\/]))[^\\/]/.test(file));

const zones = [...new Set([...Intl.supportedValuesOf("timeZone"), "UTC", "GMT", "Etc/GMT+5", "Etc/GMT-14", "EST", "EST5EDT", "PST8PDT", "MST7MDT", "CST6CDT", "WET", "CET", "MET", "EET", "HST", "MST", "JST", "PST", "IST", "Zulu", "US/Pacific", "Asia/Calcutta", "Asia/Kolkata", "Asia/Saigon", "Asia/Ho_Chi_Minh", "Europe/Kyiv", "America/Buenos_Aires",
  "asia/shanghai", "ASIA/TOKYO", " Asia/Tokyo ", "utc", "+08:00", "-0330", "+5", "+05", "+24:00", "-00:00", "\u221205:30", "08:00", "", " ", "Local", "Nowhere/City", "Asia", "GMT+8", "UTC+8", "Etc/GMT+15", "Asia/Shanghai\u0000", "America/Argentina/Buenos_Aires", "Factory", "localtime", "posixrules"])];
const instants = ["1995-07-01T00:30:00.000Z", "2010-01-15T12:00:00.000Z", "2016-10-30T01:30:00.000Z", "2024-01-15T23:45:00.000Z", "2024-07-15T10:10:00.000Z", "2026-06-01T05:00:00.000Z"];
const defaults = [{ TZ: "Asia/Tokyo" }, { CCTB_TIMEZONE: " Europe/Paris ", TZ: "Asia/Tokyo" }, { CCTB_TIMEZONE: "bad", TZ: "utc" }];

const timelineTypes = ["input.received", "turn.started", "turn.completed", "turn.retried", "crew.run.started", "crew.run.completed", "crew.run.failed", "crew.run.cancelled", "workflow.failed", "engine.lock.waiting", "service.error", "service.health", "file.rejected", "budget.blocked", "unknown.type"];
function log(timeline: boolean): string {
  return Array.from({ length: random(14) }, () => {
    if (random(9) === 0) return pick(["", "  ", "{broken", "null", "[]", '{"type":1}', '{"timestamp":"2026-12-25","type":"turn.completed"}']);
    const event: Record<string, unknown> = {};
    if (random(6)) event.timestamp = `2026-12-${10 + random(20)}T01:02:03.${100 + random(900)}Z`;
    event.type = timeline ? pick(timelineTypes) : pick(["update.handle", "bot.start", "access.denied"]);
    if (random(2)) event.chatId = random(3);
    if (random(3)) event.outcome = pick(["success", "error", "", "ok"]);
    if (random(2)) event.detail = pick(["unauthorized", "read-only", "Codex CLI failed", "", "plain"]);
    if (timeline && random(2)) event.channel = pick(["lark", "gateway", "telegram"]);
    if (random(2)) event.metadata = pick([{ reason: "turn_pool" }, { reason: "other" }, { failureCategory: "auth" }, { failureCategory: "nonsense" }, {}]);
    if (random(5) === 0) event.future = [1];
    return `${JSON.stringify(event)}${pick(["", "\r", " "])}`;
  }).join("\n");
}
const clean = (value: unknown) => JSON.parse(JSON.stringify(value)) as unknown;
const filters = [{}, { chatId: 1 }, { outcome: "error" }, { outcome: "" }, { tail: 2 }, { tail: 0 }, { chatId: 0, tail: 1 }];
console.error = console.warn = () => {};
const audits = Array.from({ length: 120 }, () => log(false)).map(raw => { const events = parseAuditEvents(raw); return { raw, events: events.length, summary: clean(summarizeAuditEvents(events)), failure: clean(getLatestFailure(events) ?? null), filtered: filters.map(filter => filterAuditEvents(events, filter).map(event => events.indexOf(event))) }; });
const timelines = Array.from({ length: 160 }, () => log(true)).map(raw => { const events = parseTimelineEvents(raw); return { raw, events: events.length, summary: clean(summarizeTimelineEvents(events)), filtered: [...filters, { channel: "lark" as const }, { type: "turn.completed" as const }].map(filter => filterTimelineEvents(events, filter).map(event => events.indexOf(event))) }; });

const job = { id: "0a1b2c3d", chatId: 1, userId: 2, cronExpr: "* * * * *", prompt: "p", createdAt: "2026-12-25T01:02:03.456Z", updatedAt: "2026-12-25T01:02:03.456Z" };
const cron = [null, [], {}, { jobs: null }, { jobs: [] }, { jobs: [job] }, { jobs: [{ ...job, runOnce: true }] }, { jobs: [{ ...job, runOnce: true, deliveryMode: "agent" }, { ...job, timezone: "asia/tokyo" }] }, { jobs: [{ ...job, deliveryMode: null }] }, { jobs: [{ ...job, id: "x" }, 5] }, { jobs: [job], more: 1 }]
  .map(input => ({ input, out: attempt(() => parseCronStoreState(input, "Etc/UTC")) }));

let nested: unknown = "token=deep";
for (let depth = 0; depth < 24; depth++) nested = depth % 2 ? [nested] : { inner: nested };
const metadata = [{}, { token: 1, Authorization: null, note: "Bearer abc", list: ["password=x", 5, { app_secret: {} }], tokens: [], "x-api-key": "k", api_key: "k", ok: true, none: null }, { nested }].map(value => [value, redactLogMetadata(value)]);

const locales = ["zh", "ZH-Hant", "ja_JP", "en-US", "fr", "", " zh-CN ", "zhx", "-zh"].map(text => [text, normalizeLocale(text)]);
const obligations = [["k", "m", "text"], ["", "", ""], ["群", "消息", "内容 😀"]].map(([key, ref, content]) => [key, ref, content, computeObligationId(key!, ref!, content!)]);
const bounded = mixed(["Archive: a.zip\n", "Files: 3\n", "Key files:\n- a\n- b\n", "Tree:\n", "- dir/\n", "x".repeat(400), "\n", 'Reply "继续分析"', "你好".repeat(100), "\n\nReply \"继续分析\" or press Continue Analysis to continue this archive. Bare /continue resumes the latest waiting archive."], 80, 14).flatMap(text => [3900, 600, 200].map(limit => [text, limit, short(boundArchiveSummary(text, limit))]));

writeFileSync(new URL("./state-text.json", import.meta.url), `${JSON.stringify({
  redacted: redacted.map(text => [text, redactSecrets(text)]).map(([text, out]) => text === out ? [text] : [text, out]),
  failures: failures.map(text => [text, classifyFailure(text)]),
  files: files.map(file => [file, isCredentialStylePath(file)]),
  zones: zones.map(zone => { const known = normalizeCronTimezone(zone); return [zone, known ?? null, known === undefined ? null : instants.map(at => formatInCronTimezone(at, zone).slice(0, 16)).join("|")]; }), instants,
  defaults: defaults.map(env => [env, resolveDefaultCronTimezone(env)]),
  audits, timelines, filters, cron, metadata, locales, obligations, bounded,
})}\n`);
