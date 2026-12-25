// Expected results of the pure text code shared by the engine adapters, for
// crates/engine-kit/tests/text.rs. Run: npx tsx bot-worker/vectors/kit-text.ts
import { readFileSync, writeFileSync } from "node:fs";
import { literalCommandOutput } from "../../src/codex/literal-command-output.ts";
import { CodexModelUnavailableError, EngineHistoryBusyError, EngineIncompleteResponseError, KimiPromptBusyError, KimiPromptFailureError } from "../../src/codex/adapter.ts";
import { acpExtraWorkspaces } from "../../src/codex/acp-extra-workspaces.ts";
import { AcpHistoryReplay } from "../../src/codex/acp-history-replay.ts";
import { knownCodexModelMaxEffort, knownCodexModelSupportsEffort, isExtendedCodexEffort } from "../../src/codex/model-capabilities.ts";
import { OmpRpcCommandError, OmpStartupError } from "../../src/codex/omp-rpc-client.ts";
import { OmpFrameError, OmpProtocolVersionError } from "../../src/codex/omp-rpc-protocol.ts";
import { isValidOpenCodeModelId, parseOpenCodeModelId } from "../../src/codex/opencode-models.ts";
import { PiRpcCommandError } from "../../src/codex/pi-rpc-client.ts";
import { codexSubagentActivity } from "../../src/codex/subagent-activity.ts";
import { engineRetryReason } from "../../src/codex/turn-retry.ts";
import { renderPrivateTurnInstructions } from "../../src/codex/turn-instructions.ts";
import { parseCoreEnvExtras, parseCoreEnvFile } from "../../src/core/env-parser.ts";
import { backgroundArtifactPaths, parseBackgroundArtifactCall } from "../../src/core/app-artifact-args.ts";
import { parseEtimeSeconds, parseInstanceProcessGroup } from "../../src/runtime/background-processes.ts";
import { FileWorkflowPreparationError } from "../../src/runtime/file-workflow.ts";
import * as errors from "../../src/runtime/error-classification.ts";
import { renderRuntimeTimeoutMessage } from "../../src/runtime/runtime-timeout-message.ts";
import { redactSecrets } from "../../src/runtime/secret-redaction.ts";
import { EngineConfigError } from "../../src/state/engine-config-error.ts";
import { SessionHistoryPendingError } from "../../src/state/session-history-error.ts";

const locales = ["zh", "en", "ja"] as const;
let state = 1225;
const random = (below: number) => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return Math.floor(state / 2 ** 32 * below); };
const pick = <T>(list: readonly T[]) => list[random(list.length)]!;
/** Rendered texts repeat a lot: each is written once. */
const texts: string[] = [], known = new Map<string, number>();
const intern = (text: string | undefined) => {
  if (text === undefined) return -1;
  if (!known.has(text)) { known.set(text, texts.length); texts.push(text); }
  return known.get(text)!;
};

/** The string literals of test files: the wordings people met in practice. */
function literals(...files: string[]): string[] {
  const found = new Set<string>();
  for (const file of files) for (const line of readFileSync(new URL(`../../tests/${file}`, import.meta.url), "utf8").split("\n")) {
    if (/^import |https?:/.test(line)) continue;
    for (const [literal] of line.matchAll(/"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`(?:[^`\\]|\\.)*`/g)) {
      const body = literal.slice(1, -1).replace(/\$\{[^}]*\}/g, "x").replace(/\\(?:u([0-9a-fA-F]{4})|(.))/g, (_all, hex, char) => hex ? String.fromCharCode(parseInt(hex, 16)) : ({ n: "\n", r: "\r", t: "\t" } as Record<string, string>)[char] ?? char);
      found.add(body);
    }
  }
  return [...found].filter(text => text.length > 2 && text.length < 3000 && text.isWellFormed());
}

// Error classification.
type Spec = { class?: string; text?: string; value?: unknown; code?: string; props?: Record<string, unknown>; cause?: Spec };
function make(spec: Spec): unknown {
  if ("value" in spec) return spec.value;
  const text = spec.text ?? "", props = (spec.props ?? {}) as Record<string, any>;
  switch (spec.class) {
    case undefined: return text;
    case "Error": return Object.assign(new Error(text), spec.code ? { code: spec.code } : {});
    case "TypeError": return new TypeError(text);
    case "Named": { const error = new Error(text); error.name = props.name; return error; }
    case "PiRpcCommandError": return new PiRpcCommandError("prompt", text, props.kind, props.provider);
    case "OmpRpcCommandError": return new OmpRpcCommandError("prompt", text, spec.code, props);
    case "OmpStartupError": return new OmpStartupError(text, "spawn");
    case "OmpFrameError": return new OmpFrameError(text);
    case "OmpProtocolVersionError": return new OmpProtocolVersionError(text, 9, [1]);
    case "SessionHistoryPendingError": return new SessionHistoryPendingError();
    case "EngineConfigError": return new EngineConfigError(props.setting);
    case "FileWorkflowPreparationError": return new FileWorkflowPreparationError("record", make(spec.cause!));
    case "CodexModelUnavailableError": return new CodexModelUnavailableError(text);
    case "EngineHistoryBusyError": return new EngineHistoryBusyError();
    case "EngineIncompleteResponseError": return new EngineIncompleteResponseError(text, "interrupted");
    case "KimiPromptBusyError": return new KimiPromptBusyError();
    case "KimiPromptFailureError": return new KimiPromptFailureError(props.nativeCode, make(spec.cause!) as Error);
  }
  throw new Error(`class ${spec.class}`);
}
const failures: unknown[] = [];
function failure(spec: Spec, locale: (typeof locales)[number]) {
  const error = make(spec);
  const category = errors.classifyFailure(error);
  const mismatch = errors.extractModelEffortMismatch(error);
  failures.push([spec, error instanceof Error ? error.message : null, locale, category, engineRetryReason(error) ?? null, errors.piProviderFailureCategory(error) ?? null, mismatch ?? null, [
    errors.renderGenerationFailure(error, category, locale), errors.renderDeepSeekOfficeTimeout(error, locale), errors.renderEngineSettingsError(error, locale),
    errors.renderPiProviderFailure(error, category, locale), errors.renderEngineBusyError(locale, error), errors.extractQuotaResetHint(error),
  ].map(intern)]);
}
const phrases = `A response attempt was discarded due to a generation error|Output retries exhausted after 4 attempts|Output retries exhausted after 1000 attempts|DeepSeek Harness turn timed out after 12 minutes waiting for office_render;|DeepSeek Harness turn timed out after 1 minute waiting for document_convert;
invalid model selection: --model some/preset-high conflicts with --effort=LOW|invalid model selection: vendor/model-a has no "max" effort (available: low, high, XHIGH)|invalid model selection (note): the current model has no "ultra" effort (available: none)|invalid model selection: 模型 x has no "off" effort (available: low)|invalid model selection: foo is not available in Pi.|invalid model selection: foo is not available in omp.|invalid model selection: foo is not available in OpenCode.|invalid model selection: foo does not support effort
antigravity_preset_catalog_unavailable|antigravity_preset_unavailable|DeepSeek Harness model_unavailable|DeepSeek Harness model_id_invalid|DeepSeek Harness effort_incompatible|DeepSeek Harness model_catalog_unavailable|DeepSeek Harness selection_unconfirmed|engine_config_unreadable: Bot budget configuration is invalid|engine_config_unreadable: other
Kimi did not process this message: the prompt ended at once with no output and no queue receipt|session s is already owned by an active write handle|quota resets in 3 hours; later|limit will reset on Monday 9:00. Then|resets at 10:30pm (Asia/Tokyo)
DeepSeek Messages stream: tool input is invalid JSON|DeepSeek Harness agent failed: DeepSeek Messages stream: tool input is invalid JSON\nat x|DeepSeek Harness received invalid tool arguments from the model|⚠️ MCP startup warnings: server x: 401 Unauthorized|⚠️ MCP startup warning: a
thread t already has an active writer|thread already has an in-flight turn|approval mode changed while busy|You've hit your usage limit|You've hit your fast limit|you’ve hit your limit|You've reached your 5-hour usage limit|Quota exceeded|usageLimitExceeded|quota will reset when the current|purchase extra usage|insufficient_quota|insufficient balance|credits depleted|out of credits|out-of-budget|codex 402|Payment Required|kimi: payment required
telegram 429 Too Many Requests|lark rate limit exceeded|api_error_status=429|API Error: 429|rate limit exceeded|rate_limit reached|429 too many requests|429 resource_exhausted|claude status code: 429|4290 tokens
Content Exists Risk|ResponsibleAI policy violation|content filter blocked|safety-policy violation|blocked by the content filter|codex content_filter|policy_violation|Not logged in|Unauthorised|missing bearer|Please run /login|401|84012 tokens|error 401.
read-only file system|EACCES: permission denied|write permission|409 Conflict|another process is polling|Telegram attachment is too large to download via Bot API|Lark attachment is too large to download|Reconnecting... 3/5|reconnecting (2 / 5)|API Error: 529|selected model is at capacity|No capacity available for model x|codex overloaded|overloaded
Codex turn timed out after 60 minutes|turn became inactive after 30 minutes|turn timed out after 2 hours|background task b is still running|Conversation "abc-1" not found|agy: session not found: x_1!|session not found: x y|Antigravity ACP error: Session not found: s1.
codex cli failed|the pi is 3.14|pi rpc closed|PiRpcTimeoutError|omp session failed|oh-my-pi worker crash|/usr/bin/codex exited|codex: failed|engine process exited|engine room|turn.failed|engine cli|claude-code failed|kimi stream disconnected
sendMessage failed|message is too long|message to edit not found|invalid file workflow state|usage state is corrupt|archive summary|pdf text|session binding|no conversation found|session id not found|no such session
502 Bad Gateway|ECONNRESET|connect ETIMEDOUT 10.0.0.1:443|stream disconnected before completion|connection reset|network error|fetch failed|error sending request|error decoding response body|503|5030|EAI_AGAIN`.split(/[|\n]/);
const wild = ["", " ", "\n", "—", "x", "\r\n", "İstanbul", "K", "ſession", "😀", "\u2028", "\n\n[engine diagnostics]\n"];
const found = literals("error-classification.test.ts", "core-lark-cli-error.test.ts");
for (const text of [...phrases, ...found]) {
  failure({ text }, pick(locales));
  failure({ class: "Error", text }, pick(locales));
  if (random(3) === 0) failure({ class: "EngineIncompleteResponseError", text }, pick(locales));
  if (random(4) === 0) failure({ text: text.toUpperCase() }, pick(locales));
  if (random(4) === 0) failure({ class: "TypeError", text }, pick(locales));
  if (random(6) === 0) failure({ value: { type: "error", error: { message: text } } }, pick(locales));
}
for (let round = 0; round < 1800; round++) {
  const text = Array.from({ length: 2 + random(3) }, () => pick(random(5) === 0 ? wild : phrases)).join(pick(["", " ", "\n", ": ", "; "]));
  failure(random(2) ? { text } : { class: "Error", text }, pick(locales));
}
for (const value of [null, 0, 12, true, [], {}, ["codex failed"], { code: 401 }, { status: 429, message: "rate limit" }]) failure({ value }, "zh");
const words = [undefined, "", "model not found", "model_not_found", "The model `x` does not exist", "context length exceeded", "`` ticks ``", "ends with `", "maximum context", "you do not have access to the model", "plain reason"];
for (const status of [undefined, 400, 401, 403, 404, 408, 413, 422, 429, 500, 503]) for (const connection of [undefined, true]) for (let round = 0; round < 5; round++) {
  const provider = { status, code: pick([undefined, "", "bad_request", "model_not_found", "payload_too_large", "rate_limit"]), reason: pick(words), connection };
  failure({ class: "PiRpcCommandError", text: pick(["Pi model request failed", "permission denied", "insufficient_quota", "content filter blocked", ""]), props: { kind: "failed", provider: JSON.parse(JSON.stringify(provider)) } }, pick(locales));
}
for (const kind of ["no-model", "model-unavailable", "auth", "busy", "compacting", "failed", "other"]) for (const locale of locales) failure({ class: "PiRpcCommandError", text: "Native text", props: { kind } }, locale);
for (const code of [undefined, "", "cost_cap", "BUDGET_EXCEEDED", "quota_exceeded", "no_model", "no-model", "model_unavailable", "model-unavailable", "Invalid_Model", "invalid_thinking_level", "goal_continuation_disabled", "auth", "unauthorized", "unauthenticated", "rate_limit", "rate_limited", "session_busy", "busy", "compacting", "other"]) for (const httpStatus of [undefined, 401, 408, 418, 429, 500]) {
  failure({ class: "OmpRpcCommandError", text: pick(["omp said no", "network error", "read-only"]), code, props: httpStatus === undefined ? {} : { httpStatus } }, pick(locales));
}
for (const locale of locales) {
  for (const name of ["OmpStartupError", "OmpFrameError", "OmpProtocolVersionError", "SessionHistoryPendingError", "CodexModelUnavailableError", "EngineHistoryBusyError", "KimiPromptBusyError"]) failure({ class: name, text: "some text 401" }, locale);
  for (const setting of ["permissions", "budget"]) failure({ class: "EngineConfigError", props: { setting } }, locale);
  for (const name of ["EngineRecoveryUnconfirmedError", "EngineRecoveryExhaustedError", "EngineRecoveryBudgetError", "EngineRecoveryTimeoutError", "PiStartupError", "PiRpcTimeoutError", "PiBridgeControlError", "CodexThreadMissingError", "CodexThreadArchivedError"]) failure({ class: "Named", text: "overloaded codex", props: { name } }, locale);
  failure({ class: "Error", code: "session/writer-held", text: "held" }, locale);
  failure({ class: "FileWorkflowPreparationError", cause: { class: "Error", text: "401" } }, locale);
}
for (const nativeCode of ["provider.rate_limit", "provider.auth_error", "x"]) for (const text of ["401 unauthorized", "insufficient_quota", "429 too many requests", "broken", "rate limit exceeded"]) failure({ class: "KimiPromptFailureError", props: { nativeCode }, cause: { class: "Error", text } }, pick(locales));
const semantics = [...new Set(failures.map(row => (row as unknown[])[3] as errors.FailureCategory)), "write-permission" as const].map(category => [category, errors.getBusErrorSemantics(category)]);

// Redaction.
const secretNames = ["lark_app_secret", "app_secret", "client_secret", "secret", "access_token", "tenant_access_token", "api_key", "apiKey", "token", "TOKEN", "Authorization", "Proxy-Authorization", "authorization", "tokens", "my_token", "x-api-key"];
const marks = [":", "=", " = ", ": ", "\":\"", "\\\": \\\"", ":\n", " "], values = ["Bearer abc.def-123", "Basic dXNlcjpwYXNz", "abc123", "\"quoted value\"", "'single'", "\"unterminated", "'it\\'s'", "a,b", "x;y", "", "Token abc", "Bearer", "\\\"esc\\\\aped\\\" rest", "汉字😀", "{\"a\":1}"];
const redactions = [...new Set([...literals("core-redaction.test.ts", "secret-redaction.test.ts", "redacted-log-tail.test.ts"),
  ...Array.from({ length: 1500 }, () => Array.from({ length: 1 + random(3) }, () => pick(["", " ", "\"", "{\"", "\\\"", "?", "&", "\n", "-H '"]) + pick(secretNames) + pick(["", "\"", "\\\"", " "]) + pick(marks) + pick(values) + pick(["", " ", "\"", "\n", "}", ",", ";", "\r\n"])).join(pick(["", " ", "\n"])))])].map(text => [text, redactSecrets(text)]);

// Small pure functions.
const timeouts = [undefined, "codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode", "custom-acp"].flatMap(engine => [true, false].flatMap(enabled => (["status", "on", "off"] as const).flatMap(action => locales.map(locale => [engine ?? null, enabled, action, locale, intern(renderRuntimeTimeoutMessage(engine as never, enabled, action, locale))]))));
const literalOutputs = ["", "plain", "[send:x]", "```\n[send:x]\n```", "`[send:x]` and `````", "[send:x] [keep]"].map(text => [text, literalCommandOutput(text, value => value.includes("[keep]") || /^\[send:/.test(value) || value.includes("````` "), () => "fallback"), literalCommandOutput(text, undefined, () => "fallback")]);
const activityBase = { type: "subAgentActivity", id: "a", kind: "started", agentThreadId: "t", agentPath: "/root/a" };
const activities = [activityBase, { ...activityBase, model: "m", reasoningEffort: "high" }, { ...activityBase, model: null, reasoningEffort: "" }, { ...activityBase, model: 3 }, { ...activityBase, kind: "other" }, { ...activityBase, id: "" }, { ...activityBase, id: "x".repeat(512) }, { ...activityBase, id: "x".repeat(513) }, { ...activityBase, extra: 1, kind: "completed" }, { type: "other" }, null, [], "x"].map(item => [item, codexSubagentActivity(item) ?? null]);
const modelIds = ["", " ", "a", "a/", "/a", "a/b", " a/b ", "a/b/c", "-a/b", "a b/c", "a/b\u00a0c", "a/\u0007", "a/" + "x".repeat(510), "a/" + "x".repeat(511), "提供商/模型", "a/\u3000", "a\u0085/b", "\ufeffa/b"].map(value => [value, isValidOpenCodeModelId(value), parseOpenCodeModelId(value) ?? null]);
const efforts = ["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "persistent"] as const;
const capabilities = [undefined, "", "gpt-6-astra", " GPT-6-Astra ", "gpt-6.3-astra", "gpt-6-luna", "gpt-5.5", "gpt-5.4", "gpt-5.3-codex-spark", "custom", "gpt-6.3-astra-x", "a b", "x\u0007", "x".repeat(128), "x".repeat(129), "x\u3000"].map(model => [model ?? null, knownCodexModelMaxEffort(model) ?? null, efforts.map(effort => [knownCodexModelSupportsEffort(model, effort) ?? null, isExtendedCodexEffort(effort)])]);
const instructions = [undefined, "", "  \n", " do this ", "\u3000x\ufeff", "a\nb"].map(text => [text ?? null, renderPrivateTurnInstructions(text) ?? null]);
const workspaceCases = [{}, { agentCapabilities: {} }, { agentCapabilities: { sessionCapabilities: { additionalDirectories: {} } } }, { agentCapabilities: { sessionCapabilities: { additionalDirectories: null } } }, { agentCapabilities: { sessionCapabilities: { additionalDirectories: true } } }].flatMap(initialized => [undefined, [], ["/one", "/two"]].map(extras => {
  try { return [initialized, extras ?? null, acpExtraWorkspaces(initialized as never, extras), null]; } catch (error) { return [initialized, extras ?? null, null, [(error as Error).name, (error as Error).message]]; }
}));
const replays = [[], [{ sessionUpdate: "usage_update", used: 1 }], [{ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "héllo 😀" } }], [{ sessionUpdate: "x", b: 1, a: [2, { z: 1, Y: 2, y: 3, "é": 4, e: 5, "10": 1, "9": 2, _: 1, "-": 2 }] }, { sessionUpdate: "notice" }, { sessionUpdate: "x", n: 1.5e21, m: -0 }], [{ a: 1, B: 2, b: 3, A: 4, "a b": 5, "ab": 6, "a-b": 7, "a_b": 8, "a1": 9, "a10": 10, "a2": 11, "": 12, sessionUpdate: "tool_call" }], [{ sessionUpdate: "x", ...Object.fromEntries(Array.from("_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$ 5aA").flatMap(sign => [[`x${sign}y`, 1], [sign, { [`${sign}b`]: 2, [`b${sign}`]: 3 }]])) }]].map(updates => {
  const replay = new AcpHistoryReplay("s", () => new Error("overflow"));
  for (const update of updates) replay.add(update as never);
  return [updates, replay.digest()];
});

// Env files.
const envFiles = [...literals("core-service-compat.test.ts", "core-audit-fixes.test.ts", "core-audit3-fixes.test.ts").filter(text => text.includes("=") && text.includes("\n")),
  "LARK_APP_ID=cli_1\nLARK_APP_SECRET='a b'\n# X=1\n FOO = bar \nBAR=\"a\\nb\\\\\\\"\\$\\`\\q\\\"\nBAZ='it'\\''s'\nQUX=\n=x\nno equals\nA B=1\n1A=2\nNODE_OPTIONS=x\nhttp_proxy=y\nKIMI_API_KEY=k\nkimi_model_api_key=k2\nKIMI_BASE_URL=z\nTINGWU_ASR_DIR=/x\nTINGWU_OTHER=1\nasr_x=1\nCCTB_LARK_ELEMENT_STREAM=1\r\nFOO=second\r\nX=a=b=c",
  "A=\"\nB='\nC=\"\"\nD=''\nE=\"a\nF=\"a\\\"\nG=\"\\\"\nH=\"a\\", "A=\"x\\", "\ufeffLARK_DOMAIN=feishu", "TAROBOT_ELEMENT_STREAM=\u3000on\u3000\nĄ=1\nſHELL=1\nkımı_x=1"];
for (let round = 0; round < 250; round++) envFiles.push(Array.from({ length: 1 + random(5) }, () => pick(["LARK_APP_ID", "FOO", "bar_1", "CODEX_X", "TOKEN", "SSL_CERT_FILE", "ssl_cert_dir", "TAROCUB_INSTANCE", "Kimi_Api_Key", "1X", "x-y", "#A", ""]) + pick(["=", " = ", "", "=="]) + Array.from({ length: random(6) }, () => pick(["\"", "'", "\\", "n", "$", "`", " ", "'\\''", "x", "=", "#", "é"])).join("")).join(pick(["\n", "\r\n", "\n\n"])));
const envs = [...new Set(envFiles)].map(content => { const dropped: string[] = []; const extras = parseCoreEnvExtras(content, dropped); return [content, Object.entries(parseCoreEnvFile(content)), Object.entries(extras), dropped]; });

// Host artifact calls.
const file = { path: "/tmp/a.png", kind: "image" };
const artifactCases: Array<[string, unknown]> = [["app_send_file", file], ["app_send_file", { ...file, caption: "汉" }], ["app_send_file", { ...file, path: "relative" }], ["app_send_file", { ...file, path: "" }], ["app_send_file", { ...file, kind: "other" }], ["app_send_file", { ...file, extra: 1 }], ["app_send_file", { ...file, caption: "x".repeat(12_000) }], ["app_send_file", { ...file, caption: "x".repeat(12_001) }], ["app_send_file", { ...file, path: "/" + "x".repeat(4095) }], ["app_send_file", { ...file, path: "/" + "x".repeat(4096) }], ["app_send_file", null], ["app_send_file", { artifacts: [file] }],
  ["app_send_batch", { artifacts: [file, { path: "/b", kind: "file", caption: "c" }], caption: "all" }], ["app_send_batch", { artifacts: [] }], ["app_send_batch", { artifacts: Array(50).fill(file) }], ["app_send_batch", { artifacts: Array(51).fill(file) }], ["app_send_batch", file], ["app_send_batch", { artifacts: [{ ...file, x: 1 }] }],
  ["app_send_batch", { artifacts: Array(5).fill({ ...file, caption: "汉".repeat(12_000) }), caption: "x".repeat(12_000) }], ["app_send_batch", { artifacts: Array(5).fill({ ...file, caption: "汉".repeat(12_000) }), caption: "汉".repeat(12_000) }], ["app_send_batch", { artifacts: Array(17).fill({ ...file, caption: "\"".repeat(6_000) }) }], ["app_send_batch", { artifacts: Array(18).fill({ ...file, caption: "\"".repeat(6_000) }) }], ["other", file]];
const compact = (value: unknown): unknown => JSON.parse(JSON.stringify(value), (_key, item) => typeof item === "string" && item.length > 200 ? { repeat: item[item.length - 1], count: item.length, first: item[0] } : item);
const artifacts = artifactCases.map(([name, args]) => { const call = parseBackgroundArtifactCall(name, args, "call"); return [name, compact(args), call !== undefined, call ? backgroundArtifactPaths([call]).map(path => path.length) : null]; });

// Process lists.
const etimes = ["00:01", "1:02:03", "2-03:04:05", "2-04:05", "x", "", "5", " 01:02 ", "1-", "99999:59", "1:2:3:4"].map(text => [text, parseEtimeSeconds(text)]);
const groups: unknown[] = [];
for (let round = 0; round < 150; round++) {
  const count = 3 + random(12), rows: string[] = [];
  for (let pid = 1; pid <= count; pid++) rows.push(`${pick(["", "  "])}${pid * 10} ${pick([50, 50, 50, 60])} ${random(count + 1) * 10} ${random(900_000)} ${pick(["00:10", "05:00", "1-00:00:00", "bad", "01:00:00"])} ${pick(["node worker.js", "sh -c x", "x".repeat(130), "汉字 ".repeat(50), "tail ", "\u3000wide", "ps -eo pid=,pgid=,ppid=,rss=,etime=,command="])}`);
  const output = [...rows, pick(["", "garbage", "10 50 1"])].join("\n"), service = (1 + random(count + 1)) * 10;
  groups.push([output, service, parseInstanceProcessGroup(output, service)]);
}

writeFileSync(new URL("./kit-text.json", import.meta.url), JSON.stringify({ texts, failures, semantics, redactions, timeouts, literalOutputs, activities, modelIds, capabilities, instructions, workspaceCases, replays, envs, artifacts, etimes, groups }) + "\n");
console.log({ failures: failures.length, texts: texts.length, redactions: redactions.length, envs: envs.length });
process.exit(0);
