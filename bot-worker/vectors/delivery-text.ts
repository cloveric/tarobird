// Expected texts of crates/delivery, for crates/delivery/tests/text_vectors.rs.
// Run: npx tsx bot-worker/vectors/delivery-text.ts
import { mkdtemp, rm } from "node:fs/promises";
import { writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { Readable } from "node:stream";
import {
  AntigravityCommandStreamInterruptedError, EngineCancellationUnconfirmedError, EngineHistoryBusyError, EngineIncompleteResponseError, EngineStartError, EngineStopTooLateError,
  EngineTurnCancelledError, ExtraWorkspacesUnsupportedError, KimiPromptFailureError, KimiTurnFailedError, lastErrorLine,
} from "../../src/codex/adapter.js";
import { CodexThreadArchivedError, CodexThreadMissingError } from "../../src/codex/app-server-adapter.js";
import { DeepSeekHarnessRunFailure } from "../../src/codex/deepseek-harness-failure.js";
import { DeepSeekHarnessStartupTimeoutError } from "../../src/codex/deepseek-harness-host.js";
import { DeepSeekDesktopSourceError } from "../../src/runtime/deepseek-config-source.js";
import { DeepSeekHarnessRpcError } from "../../src/codex/deepseek-harness-protocol.js";
import { OmpRpcCommandError, OmpStartupError } from "../../src/codex/omp-rpc-client.js";
import { OmpFrameError, OmpProtocolVersionError } from "../../src/codex/omp-rpc-protocol.js";
import { PiRpcCommandError, PiStartupError } from "../../src/codex/pi-rpc-client.js";
import { EngineRetryableError } from "../../src/codex/turn-retry.js";
import { normalizeAsyncUserInput } from "../../src/core/async-user-input.js";
import { backgroundTaskBody, backgroundTaskContext, backgroundTaskReplyTo } from "../../src/core/background-task-notice.js";
import { cleanCardText, normalizeCoreMarkdown, renderCoreNotificationCard } from "../../src/core/card-renderer.js";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { buildCoreRecoveryResponse, captionForCoreImage, hasCorePostTurnDelivery } from "../../src/core/delivery.js";
import {
  buildCoreDeliveryRepairBase, coreDeliveryFollowupInstruction, coreDeliveryFollowupRepairPrompt, coreDeliveryPreflightRepairPrompt, coreDeliveryRepairFailure,
  excludeAlreadyAcceptedCoreDeliveryRepairs, isCoreDeliveryFollowupRequest, renderCoreAcceptedDeliveryDirectives, renderCoreDeliveryPreflightFailure,
  renderCoreMergedDeliveryRepairDirectives, renderUnverifiedCoreDeliveryClaim, shouldRepairCoreDeliveryFollowup,
  type CoreDeliveryDirectivePreflight, type CoreDeliveryRepairFailure,
} from "../../src/core/delivery-followup.js";
import { recoveredReplyMarker } from "../../src/core/delivery-recovery.js";
import { renderCoreUserFacingError } from "../../src/core/errors.js";
import { CoreAttachmentTooLargeError, coreInboundRetentionDays, downloadCoreAttachments, formatCoreFileSize, safeSegment } from "../../src/core/files.js";
import { asyncAnswerFeedback, questionFeedback } from "../../src/core/question-feedback.js";
import { TeamworkBackgroundAnswerError } from "../../src/core/teamwork-background-answer.js";
import { classifyCoreTurnTermination } from "../../src/core/turn-termination.js";
import { ClaudeTurnWorkspaceUnavailableError } from "../../src/runtime/conversation-resume.js";
import { EngineRecoveryBudgetError, EngineRecoveryExhaustedError, EngineRecoveryTimeoutError, EngineRecoveryUnconfirmedError } from "../../src/runtime/engine-recovery.js";
import { ArchiveReadError } from "../../src/runtime/zip-archive.js";
import { GroupWorkspaceUnavailableError } from "../../src/state/pinned-folder.js";
import { SessionHistoryPendingError } from "../../src/state/session-history-error.js";
import { renderCronAddInvalidPayloadMessage } from "../../src/tools/cron-add-tool.js";

const LOCALES = ["zh", "en", "ja"] as const;
const PHASES = ["prepare", "engine", "tool"] as const;
let state = 1225;
const random = (limit: number) => {
  state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
  return ((state ^ (state >>> 13)) >>> 0) % limit;
};
const pick = <T>(list: readonly T[]): T => list[random(list.length)]!;
const compose = (parts: readonly string[], most: number) => Array.from({ length: 1 + random(most) }, () => pick(parts)).join("");
const bytes = (text: string, index: number) => Buffer.byteLength(text.slice(0, index));

/** `kind` names the constructor; the Rust test builds the same error. */
type Spec = { kind: string; [key: string]: unknown };
const retry = { sessionId: "s", canResume: true } as never;
function build(spec: Spec): Error {
  const text = String(spec.message ?? "");
  const inner = () => build(spec.cause as Spec);
  switch (spec.kind) {
    case "Error": return Object.assign(new Error(text), spec.name ? { name: spec.name } : {}, spec.code ? { code: spec.code } : {}, spec.cause ? { cause: inner() } : {});
    case "retryable": return new EngineRetryableError(text, { ...(retry as object), reason: spec.reason } as never, { cause: inner() });
    case "historyPending": return new SessionHistoryPendingError();
    case "historyBusy": return new EngineHistoryBusyError();
    case "extraWorkspaces": return new ExtraWorkspacesUnsupportedError(spec.reason as never);
    case "claudeWorkspace": return new ClaudeTurnWorkspaceUnavailableError();
    case "codexThreadMissing": return new CodexThreadMissingError("thread-1", text);
    case "codexThreadArchived": return new CodexThreadArchivedError("0199a1b2-0000-7000-8000-00000000beef", text);
    case "groupWorkspace": return new GroupWorkspaceUnavailableError(spec.reason as never, spec.folder as never);
    case "archive": return new ArchiveReadError(spec.code as never);
    case "recoveryBudget": return new EngineRecoveryBudgetError(text);
    case "recoveryTimeout": return new EngineRecoveryTimeoutError(Number(spec.limitMs));
    case "recoveryExhausted": return new EngineRecoveryExhaustedError(3, inner() as never);
    case "recoveryUnconfirmed": return new EngineRecoveryUnconfirmedError(inner(), spec.reason as never);
    case "antigravityInterrupted": return new AntigravityCommandStreamInterruptedError(text);
    case "kimiPrompt": return new KimiPromptFailureError(String(spec.nativeCode), inner());
    case "kimiTurn": return new KimiTurnFailedError(inner(), spec.nativeCode as never);
    case "incomplete": return new EngineIncompleteResponseError(text, spec.reason as never, spec.rejection as never, spec.rewind as never);
    case "start": return new EngineStartError(text, "Some `Agent`", spec.reason as never, spec.stderr === undefined ? String(spec.detail) : lastErrorLine(String(spec.stderr)));
    case "stopTooLate": return new EngineStopTooLateError();
    case "turnCancelled": return new EngineTurnCancelledError(text);
    case "cancellation": return new EngineCancellationUnconfirmedError(undefined, spec.reason as never);
    case "teamwork": return new TeamworkBackgroundAnswerError();
    case "tooLarge": return new CoreAttachmentTooLargeError(spec.attachment as never, Number(spec.bytes), Number(spec.limit), spec.file as never);
    case "piCommand": return new PiRpcCommandError("prompt", text, spec.piKind as never);
    case "piStartup": return new PiStartupError(text, spec.reason as never);
    case "ompCommand": return new OmpRpcCommandError("prompt", text, spec.code as never, spec.httpStatus === undefined ? undefined : { httpStatus: spec.httpStatus } as never);
    case "ompStartup": return new OmpStartupError(text, spec.reason as never);
    case "ompFrame": return new OmpFrameError(text);
    case "ompVersion": return new OmpProtocolVersionError(text, 9, [1]);
    case "dshRpc": return new DeepSeekHarnessRpcError({ code: String(spec.code), message: text }, spec.method as never);
    case "dshRun": return new DeepSeekHarnessRunFailure(text, spec.origin as never, String(spec.status), { code: spec.code, httpStatus: spec.httpStatus });
    case "dshStartup": return new DeepSeekHarnessStartupTimeoutError(Number(spec.timeoutMs));
    case "dshDesktop": return new DeepSeekDesktopSourceError();
    default: throw new Error(spec.kind);
  }
}

const plain = [
  "", "something odd happened", "not logged in", "Please run /login", "401 Unauthorized", "authentication required: agy login", "Antigravity auth failed: token expired", "opencode: authentication failed, please log in",
  "Kimi Code authentication required", "Kimi Code authentication required\ndetails", "EACCES: permission denied, open '/Users/bob/secret/file.txt'", "write access denied", "read-only file system", "EROFS: read-only file system, open '/x'",
  "EPERM: operation not permitted, open 'C:\\Users\\bob\\Documents\\图 片.png'", "EPERM: operation not permitted, copyfile \\\\server\\share\\a.txt -> C:/temp/b.txt", "ENOENT: no such file or directory, open '/Users/bob/work/a/b.txt'\nsecond line", "failed at /opt/tool/bin/run and /one/two/ and /single and http://example.com/a/b",
  "x".repeat(200), "图".repeat(200), "invalid session state", "session state is unreadable", "workflow state is unreadable", "file workflow failed", "Archive extraction failed: bad",
  "codex exited with code 1", "Codex process exited unexpectedly", "claude exited with code 137", "spawn codex ENOENT", "spawn /Applications/Some App/claude ENOENT\nmore", "engine process crashed",
  "selected model is at capacity. Please try a different model.", "no capacity available for model x on the server", "Overloaded", "503 Service Unavailable", "529 overloaded_error", "stream disconnected before completion", "ECONNRESET", "socket hang up", "fetch failed",
  "rate limit exceeded", "429 Too Many Requests", "You have hit your usage limit. Try again in 3 hours 10 minutes.", "usage limit reached|1766700000", "Claude usage limit reached. Your limit will reset at 3pm (Asia/Shanghai).", "quota exceeded", "insufficient_quota: You exceeded your current quota", "Kimi: 5-hour quota exceeded", "RESOURCE_EXHAUSTED: quota will reset after 2h3m",
  "content policy violation", "blocked by content filter", "invalid_prompt: flagged", "Turn timed out after 30 minutes", "Codex turn timed out after 1.5 minutes", "Codex turn became inactive after 10 minutes", "turn became inactive after  7.5  minutes of silence", "The turn timed out", "request timed out",
  "thread is locked by another writer\n\nHolder: pid 42\n\nClose the other window.", "The thread is already open in another process", "malformed tool input", "invalid tool arguments: Unexpected end of JSON input", "unsupported model gpt-x", "unknown option '--effort'", "Another turn is already running", "engine is busy",
  "context_length_exceeded", "prompt is too long: 210000 tokens > 200000 maximum", "maximum context length", "invalid_request_error: messages.0: bad", "400 Bad Request", "certificate has expired", "getaddrinfo ENOTFOUND api.example.com", "ETIMEDOUT", "Token sk-ant-REDACTED was rejected", "password=hunter2 in /a/b/c",
];
const errorSpecs: Spec[] = [
  ...plain.map(message => ({ kind: "Error", message })),
  { kind: "Error", message: "not logged in", name: "ClaudeError" }, { kind: "Error", message: "usage limit reached", name: "KimiError" }, { kind: "Error", message: "ENOENT: x", code: "ENOENT" }, { kind: "Error", message: "outer", cause: { kind: "Error", message: "not logged in" } },
  ...["capacity", "connection", "rate-limit"].flatMap(reason => [
    { kind: "retryable", message: `retry ${reason}`, reason, cause: { kind: "Error", message: "503 Service Unavailable" } },
    ...["receipt", "unfinished-work"].map(why => ({ kind: "recoveryUnconfirmed", reason: why, cause: { kind: "retryable", message: "x", reason, cause: { kind: "Error", message: "y" } } })),
  ]),
  { kind: "recoveryUnconfirmed", reason: "receipt", cause: { kind: "Error", message: "plain" } },
  { kind: "recoveryExhausted", cause: { kind: "retryable", message: "x", reason: "capacity", cause: { kind: "Error", message: "y" } } },
  { kind: "recoveryBudget", message: "Budget 1.00 USD reached." }, { kind: "recoveryTimeout", limitMs: 90_000 },
  { kind: "historyPending" }, { kind: "historyBusy" }, { kind: "extraWorkspaces", reason: "engine" }, { kind: "extraWorkspaces", reason: "cli_version" }, { kind: "claudeWorkspace" }, { kind: "codexThreadMissing", message: "no rollout found" }, { kind: "codexThreadArchived", message: "session x is archived" },
  ...["moved", "not_found", "not_directory", "no_access", "unconfirmed"].flatMap(reason => [{ kind: "groupWorkspace", reason, folder: "/Users/bob/Projects/示例" }, { kind: "groupWorkspace", reason }, { kind: "groupWorkspace", reason, folder: "/" }]),
  ...["invalid", "encrypted", "name", "path", "duplicate", "limit"].map(code => ({ kind: "archive", code })),
  { kind: "antigravityInterrupted", message: "stream ended" },
  ...["invalid_request", "rate_limit", "unauthorized", "session.occupied", "session.stale"].flatMap(nativeCode => ["bad input", "not logged in", "429 Too Many Requests"].map(message => ({ kind: "kimiPrompt", nativeCode, cause: { kind: "Error", message } }))),
  { kind: "kimiTurn", nativeCode: "E42", cause: { kind: "Error", message: "z" } }, { kind: "kimiTurn", cause: { kind: "Error", message: "z" } },
  ...["placeholder", "interrupted"].flatMap(reason => ["ended early", "not logged in", "usage limit reached", "codex exited with code 1", "Overloaded", "output limit reached", "max_output_tokens"].map(message => ({ kind: "incomplete", message, reason }))),
  { kind: "incomplete", message: "bad", reason: "interrupted", rejection: "invalid-argument" }, { kind: "incomplete", message: "bad", reason: "interrupted", rejection: "invalid-argument", rewind: true }, { kind: "incomplete", message: "bad", reason: "placeholder", rejection: "invalid-argument" },
  { kind: "stopTooLate" }, { kind: "turnCancelled", message: "cancelled" }, ...[undefined, "merged", "runtime-deadline", "tool-recovery"].map(reason => ({ kind: "cancellation", ...(reason ? { reason } : {}) })), { kind: "teamwork" },
  ...["image", "audio", "video", "file"].map((attachment, index) => ({ kind: "tooLarge", attachment, bytes: 1_500_000 * 10 ** index, limit: 104_857_600, ...(index % 2 ? { file: "a.bin" } : {}) })),
  ...["auth", "rate_limit", "overloaded", "unknown", "invalid_request", "quota"].flatMap(piKind => ["not logged in", "No API key found", "429 rate limited", "whatever"].map(message => ({ kind: "piCommand", message, piKind }))),
  { kind: "piStartup", message: "Pi executable was not found", reason: "spawn" }, { kind: "piStartup", message: "Pi exited during startup", reason: "exit" }, { kind: "ompStartup", message: "omp executable was not found", reason: "spawn" }, { kind: "ompStartup", message: "omp executable was not found", reason: "timeout" },
  ...[["cost_cap"], ["COST_CAP", 402], ["invalid_request", 400], [undefined, 400], [undefined, 422], ["unauthorized", 401], [undefined, 401], ["overloaded", 529], [undefined, 429], ["insufficient_quota", 402], [undefined, undefined]].flatMap(([code, httpStatus]) => ["request failed", "bad request"].map(message => ({ kind: "ompCommand", message, ...(code ? { code } : {}), ...(httpStatus ? { httpStatus } : {}) }))),
  ...["/srv/tools/agent", "agent", "C:\\tools\\agent.exe", ""].map(detail => ({ kind: "start", message: `executable not found: ${detail}`, reason: "missing", detail })), { kind: "start", message: "timed out", reason: "silent", detail: "15" },
  ...["", "  \n", "one\ntwo\n", "PlatformError: x: FileSystem.makeDirectory (/srv/data/log)\r\n    at run (/a.js:2:8) {\r\n  [cause]: Error: EACCES: permission denied, mkdir '/srv/data/log'\r\n}\r\n", "\u001b[31merror\u001b[0m: bad `flag`\nusage: agent", "Errors: 1\nfatal", "x: 图".repeat(80), "not logged in, please run /login", "Error: insufficient_quota", "panic at /srv/a b/c.rs:1"]
    .map(stderr => ({ kind: "start", message: `exited (code=1)\n${stderr}`, reason: "failed", stderr })),
  { kind: "ompFrame", message: "bad frame" }, { kind: "ompVersion", message: "version 9" },
  ...["internal", "not_found", "bad_request", "gateway/internal", "session/agent-busy", "session/writer-held", "transport/timeout", "strange"].flatMap(code => [undefined, "session/prompt", "session.prompt", "session/new"].map(method => ({ kind: "dshRpc", message: "refused", code, ...(method ? { method } : {}) }))),
  ...["turn-end", "reply-stream", "agent-error", "result-delivery", "prompt-rpc"].flatMap(origin => [["failed", undefined, undefined, "it stopped"], ["error", "invalid_api_key", 401, "401 Unauthorized"], ["error", "rate_limit", 429, "429 Too Many Requests"], ["cancelled", undefined, 500, "dsh exited with code 1"], ["error", "overloaded", 503, "503 Service Unavailable"]].map(([status, code, httpStatus, message]) => ({ kind: "dshRun", origin, status, message, ...(code ? { code } : {}), ...(httpStatus ? { httpStatus } : {}) }))),
  { kind: "dshStartup", timeoutMs: 45_000 }, { kind: "dshStartup", timeoutMs: 400 }, { kind: "Error", message: "boot failed", cause: { kind: "dshStartup", timeoutMs: 20_500 } },
  ...[{ kind: "dshDesktop", message: new DeepSeekDesktopSourceError().message }].flatMap(spec => [spec, { kind: "Error", message: "boot failed", cause: spec }]),
  ...[" (code=0, signal=none): dsh: cannot resolve profile bundle \"@acme/dsh-extra\" from /a/b", " (code=1, signal=none)", " (code=1, signal=none): 503 Service Unavailable", " (code=1, signal=none): not logged in"].map(end => ({ kind: "Error", message: `DeepSeek Harness exited before startup${end}` })),
];
/** The fields that the harness failure keeps, since Rust receives them as they are. */
const kept = (spec: Spec, error: Error) => spec.kind === "dshRun" ? { ...spec, message: error.message, status: (error as DeepSeekHarnessRunFailure).status, code: (error as DeepSeekHarnessRunFailure).code, httpStatus: (error as DeepSeekHarnessRunFailure).httpStatus } : spec;
const errors = errorSpecs.map(spec => {
  const error = build(spec);
  return {
    spec: kept(spec, error), message: error.message,
    text: Object.fromEntries(PHASES.map(phase => [phase, LOCALES.map(locale => renderCoreUserFacingError(error, phase, locale))])),
    termination: classifyCoreTurnTermination(error, undefined),
    aborted: classifyCoreTurnTermination(error, AbortSignal.abort()),
  };
});
const terminations = ["inactive after 12 minutes", "Turn became inactive after 0.4 minutes", "swarm timed out after 90 minutes", "turn timed out after 2.5 minutes", "turn timed out after 30 minutes while waiting for office_render; x", "task was stopped", "Stopped by user", "unstopped by users", "aborted", "The task was stopped."].map(message => ({
  message, termination: classifyCoreTurnTermination(new Error(message), undefined), aborted: classifyCoreTurnTermination(new Error(message), AbortSignal.abort()),
}));

const asks = [
  "怎么没收到文件", "我没收到那个 docx", "刚才的图我没收到", "那份报告我没看到", "没看到你发的图", "没收到附件", "图片没收到", "我没有收到", "文件呢", "我没看到你说的那个函数在哪", "刚才那个报错我没看到具体行号", "帮我查一下为什么日志里没看到 ERROR", "这段代码我没看懂,你没看到问题吗", "你没收到我上一条消息吗", "日志里没看到 ERROR 是不是级别配错了", "我没看到收益提升", "这个报告写得不错", "文件读取失败了吗", "请解释为什么机器人有时会回复‘往上翻’，以及整个交付机制应该如何重构", "config 文件里没看到这个字段", "没看到图片", "这边还没收到附件。", "结果到底在哪里？", "we have not seen the images", "i did not receive them", "did you send the files", "where are the images", "i haven't seen that function anywhere", "we did not receive approval from legal",
  "好了吗", "好了吗？", "图呢", "图呢?!", "再发一次", "重新发一下。", "发了没", "图给我看看", "把文件发我", "把刚才的图发给我看看", "给我看看图片", "让我瞧瞧你发的那个报告.pdf", "没收到", "怎么没收到文件", "我这边还没有看到你刚发来的 图片呢", "文件没收到", "刚才的图我没看见啊", "图片在哪", "文件里面怎么没发出来", "附件没看到吗",
  "我没看到 config.json 里有这个字段", "图片在哪里可以改大小", "is it done?", "Done yet", "did you send the file?", "Didn't you upload images", "did you send it", "where is my report", "Where are those files?", "I didn't receive the attachment.", "we never got it", "i did not see the error in the log", "the file never arrived", "That report is missing!", "files are missing here", "", "  好了吗  ", "好了吗\n", "好了吗  ？", "没 收到", "a.pdf 没收到", "my report.docx 没收到了", "K.PDF没收到", "x".repeat(170), `没收到${"那个".repeat(100)}`,
];
const askParts = ["怎么", "为什么", "把", "将", "我", "我这边", "咱们", "那个", "这份", "刚才的", "你发来的 ", "我要的", "图片", "图", "文件", "报告.pdf", "它们", "png", "没收到", "还没有看到", "未看见", "给我看看", "让我看一下", "发给我", "传我瞧瞧", "在哪", "没发出来", "了", "吧", "？", "。", " ", "abc", "发"];
const followups = [...asks, ...Array.from({ length: 700 }, () => compose(askParts, 6))].map(text => ({ text, is: isCoreDeliveryFollowupRequest(text) }));
const claimParts = ["已经发送", "刚刚发给你了", "文件", "图片", "已上传", "没有发送成功", "发送失败", "往上翻", "上面就能看到", "前面有", "发过来", "通过后发你。", "好了我主动发", "，", "。", "\n", " ", "我", "你", "正在生成", "找不到", "路径", "交付", "发过", "发出去了", "already sent", "just uploaded", "I sent the files earlier", "scroll up", "haven't sent", "still working", "cannot find", "sent it above", "Sent them  already", "resent", "好了", "Done.", "已完成！", "ready", "- item", "\r\n", "\n\n\n", "[send-file:/tmp/none.txt]", "发", "送", "之前", "已", "传"];
const claims = await Promise.all(["已经发过了 [send-file:/tmp/workspace-none/a.txt]", "P1\n[send-image:/tmp/workspace-none/p1.png]", "还在生成第 5 张，尚未发送。", "文件不存在，无法发送。", "还没好——返工agent跑到第3步了（共5步）：新页和脚本已经写完，之后还有beta联动测试和结果汇总。它跑完我立刻让codex复审，通过后把文件发你。等着就行，好了我主动发。", "现在如实汇报交付状态：成品还没好，这一刻没有可交付的文件。流程走完后，我会把最终版连同修订说明一起用 [send-file:] 发过来。", "已经发过了:\n```file:a.txt\nhi\n```\n就这样", "```file:a.txt\nhi\n```", "```file:.env\n已经发过了\n```", ...Array.from({ length: 900 }, () => compose(claimParts, 7))].map(async text => ({
  text,
  repair: await shouldRepairCoreDeliveryFollowup("好了吗", text),
  base: [[], [{ path: "x", reason: "not-found" as const }]].map(issues => buildCoreDeliveryRepairBase(text, { sawDirective: true, artifactCount: 1, issues, acceptedArtifacts: [], deliveryMessages: [] })),
})));

const call = (name: string, payload: unknown) => `\`\`\`tool-call\n${JSON.stringify({ name, payload })}\n\`\`\``;
const answers = [
  "P1 标题\n", "## 标题 ##\n", "一段很长的话。".repeat(12) + "\n", "\n", "\n\n", "\r\n", " ", "text ", "[send-image:/tmp/a.png]", "[send-image:/tmp/图 1.png]", "[send-file:/tmp/b.pdf]", "[send.batch=a]", "`[send-image:/tmp/quoted.png]`",
  call("send.file", { path: "/tmp/c.txt", caption: "说明" }), call("send.image", { path: "/tmp/d.png", caption: " C " }), call("send.audio", { path: "/tmp/e.mp3" }), call("send.video", { path: "/tmp/f.mp4", caption: "dropped" }),
  call("send.batch", { images: ["/tmp/g.png", { path: "/tmp/h.png", caption: "H" }], files: ["/tmp/i.pdf", { path: "/tmp/j.jpg", caption: "J" }], audios: ["/tmp/k.mp3"], videos: ["/tmp/l.mp4"], message: " 完成 " }), call("send.batch", { message: "only text" }), call("send.batch", { files: "bad" }), call("send.file", {}), call("cron.add", { in: "5m", prompt: "x" }), call("send.widget", { html: "<p>x</p>" }),
  "[tool:{\"name\":\"send.file\",\"payload\":{\"path\":\"/tmp/m.txt\"}}]", "```tool-call\n{\"name\":\"send.file\",\n```", "```tool-call\n{broken\n```", "[cron-add:{\"in\":\"5m\",\"prompt\":\"y\"}]", "```file:note.md\n# Hi\n```", "```file:note.md\n# Hi\n",
];
const responses = [...answers, ...Array.from({ length: 700 }, () => compose(answers, 6))].map(text => {
  const at = text.indexOf("[send-image:");
  return { text, recovery: buildCoreRecoveryResponse(text), postTurn: hasCorePostTurnDelivery(text), ...(at < 0 ? {} : { caption: { index: bytes(text, at), text: captionForCoreImage(text, at) ?? null } }) };
});

const REASONS = ["outside-workspace", "credentials-file", "not-found", "permission-denied", "read-error", "too-large", "batch-too-large", "delivery-uncertain", "invalid-directive"] as const;
const FAILURES: CoreDeliveryRepairFailure[] = ["invalid-directive", "missing-replacement", "incomplete-replacement", "rejected-replacement", "interrupted"];
const KINDS = ["file", "image", "audio", "video"] as const;
const paths = ["/tmp/a.txt", "/tmp/a.txt", "/tmp/报告 (1).pdf", "/tmp/we\"ird`.txt", "C:\\dir\\win.txt", "/tmp/dir/", "D:x.txt", "/", `/tmp/${"n".repeat(170)}`];
const synthetic = (): CoreDeliveryDirectivePreflight => ({
  sawDirective: true,
  artifactCount: random(4),
  issues: Array.from({ length: random(3) }, () => ({
    path: pick(paths), reason: pick(REASONS),
    ...(random(4) ? { kind: pick(KINDS) } : {}), ...(random(2) ? { caption: pick(["标题", "Cap"]) } : {}),
    ...(random(2) ? { fileBytes: pick([0, 1, 1024 * 1024, 27 * 1024 * 1024 + 1]) } : {}), ...(random(2) ? { workspaceRoot: "/tmp/workspace \"1\"" } : {}),
  })),
  acceptedArtifacts: Array.from({ length: random(4) }, () => ({ path: pick(paths), kind: pick(KINDS), ...(random(2) ? { caption: pick(["标题", "Cap"]) } : {}), fileIdentity: pick(["1", "2", "3", "4", "5"]) })),
  deliveryMessages: Array.from({ length: random(3) }, () => pick(["两份报告如下", " 两份报告如下 ", "已发送图片", "好了", "正文\n已经发送了\n\n\n结尾", " "])),
});
const repairs = Array.from({ length: 260 }, () => {
  const [initial, repaired] = [synthetic(), synthetic()];
  const [failure, confirmed] = [pick(FAILURES), random(3)];
  return {
    initial, repaired, failure, confirmed,
    left: excludeAlreadyAcceptedCoreDeliveryRepairs(initial, repaired).acceptedArtifacts.map(artifact => repaired.acceptedArtifacts.indexOf(artifact)),
    merged: renderCoreMergedDeliveryRepairDirectives(initial, repaired),
    accepted: [true, false].map(includeMessages => renderCoreAcceptedDeliveryDirectives(initial, { includeMessages })),
    prompt: coreDeliveryPreflightRepairPrompt(initial),
    kinds: [0, 1].map(count => coreDeliveryRepairFailure(repaired, count)),
    notice: LOCALES.map(locale => renderCoreDeliveryPreflightFailure(locale, repaired, initial, failure, confirmed)),
  };
});

const markdownParts = ["# 标题\n", "## a **b** c ##\n", "> ### quoted\n", "   #### deep   ###  \n", "#no\n", "====\n", "> ===\n", "Title\n===\n", "\n", "\n\n\n", "```\n", "```ts\n", "~~~~\n", "~~~\n", "> ```\n", "`code # $x$`", "`` a`b ``", "`", "$a \\rightarrow b$", "Fee $5 \\to $10", "$5 \\to $10 now", "$$x_{12}^{2} \\leq y$$", "\\(\\frac{1}{2}\\)", "\\[ \\sqrt{x} + \\alpha \\]", "\\[1\\]", "\\text{hi}", "$\\unknown{x}$", "C:\\dir\\to $\\pi$", "**“引用”**", "**'x'**", "**\"q\"**", "**‘x’**", "plain ", "$1 and $2", " ", "\t", "\\left( a \\right)", "$\\mathbf{v} \\cdot \\text{n\\_x}$", "~~del~~", "\r\n", "- item\n"];
const markdown = [...markdownParts, ...Array.from({ length: 900 }, () => compose(markdownParts, 7))].map(text => ({ text, plain: normalizeCoreMarkdown(text) }));
const cardParts = [...answers, ...markdownParts, "<!-- GOAL_COMPLETE -->", " <!--GOAL_COMPLETE-->\n", "\ue200cite\ue202a\ue201", ":codex-file-citation{path=\"/a/b.md\"}"];
const cards = [...cardParts, ...Array.from({ length: 400 }, () => compose(cardParts, 5))].map(text => {
  const locale = pick(LOCALES);
  const background = pick([undefined, { origin: "bound" as const, context: "ctx", status: pick(["done", " Completed ", "FAILED", "killed", "in_progress", "odd"]) }, { origin: "unattributed" as const, context: "ctx", contentKind: "command_output" as const, conversationWork: true as const }]);
  return { text, locale, background, clean: withChannelProfile("gateway", () => cleanCardText(text, locale)), card: withChannelProfile("gateway", () => renderCoreNotificationCard("**H**", text, locale, background)) };
});

const segments = ["om_1", "../..", "..", ".", "a/b\\c", "消息", "", " x ", "a".repeat(100), "...", ".a.", "gm_01:02", "😀😀"].map(text => ({ text, out: safeSegment(text) }));
const sizes = [0, 1, 1023, 1024, 1536, 1024 * 1024 - 1, 1024 * 1024, 10.5 * 1024 * 1024, 104_857_600, 5 * 1024 ** 3].map(size => ({ size, out: formatCoreFileSize(size) }));
const names = [
  "a.txt", "报告.pdf", "clip.mp4?sign=abc&t=1", "what?.txt", "a?b=c", "a.tar.gz?x=1?y=2", "..", ".", "...", "", "dir/x.txt", "dir\\x.txt", "a:b*c|d<e>f\"g.txt", "CON", "con.txt", "com1", "COM0", "nul.tar.gz", "tail. . ", "\u0001ctl.txt", "a.txt?q=1\nx", "é.txt", " lead.txt", "noext",
];
const root = await mkdtemp(path.join(os.tmpdir(), "delivery-text-"));
const files = [];
try {
  for (const [index, fileName] of [...names, undefined].entries()) {
    for (const kind of KINDS) {
      const channel = { downloadMessageResource: async () => Readable.from(Buffer.from("x")) } as never;
      const out = await downloadCoreAttachments({ channel, stateDir: root, messageId: `m${index}${kind}`, attachments: [{ kind, fileKey: "key_1", ...(fileName === undefined ? {} : { fileName }) }] as never })
        .then(done => ({ name: path.basename(done[0]!.localPath) }), (error: Error) => ({ error: (error as NodeJS.ErrnoException).code ?? error.message }));
      files.push({ fileName, kind, ...out });
    }
  }
} finally { await rm(root, { recursive: true, force: true }); }

const feedback = {
  answers: (["queued", "sent", "processing", "finished", "interrupted", "failed", "skipped", "blocked"] as const).map(phase => ({ phase, text: LOCALES.map(locale => asyncAnswerFeedback(phase, locale)) })),
  progress: [undefined, ...(["sent", "thinking", "working", "replying", "finished", "interrupted", "unknown", "waiting_input"] as const).map(phase => ({ phase })), ...["Read", "Edit", "Grep", "Bash", "TodoWrite", "Agent", "Odd", "WebSearch", "mcp__x__y"].map(toolName => ({ phase: "working" as const, toolName }))].map(progress => ({ progress, text: LOCALES.map(locale => questionFeedback(progress as never, locale)) })),
};
const notices = [undefined, "bound", "unattributed"].flatMap(origin => [undefined, "no_result", "engine_exit"].flatMap(reason => [undefined, "artifact_delivery_unconfirmed", "review_timeout", "review_failed", "review_interrupted"].flatMap(note => [{ text: "Result" }, { text: "", summary: " Build " }].map(rest => {
  const event = { type: "task_notification", ...rest, ...(origin ? { origin } : {}), ...(reason ? { reason } : {}), ...(note ? { note } : {}) } as never;
  return { event, body: LOCALES.map(locale => backgroundTaskBody(event, locale)), context: LOCALES.map(locale => backgroundTaskContext(event, locale) ?? null), replyTo: backgroundTaskReplyTo(event, "om_1", "gateway") ?? null };
}))));
const attempt = (run: () => unknown) => { try { return { ok: run() ?? null }; } catch (error) { return { error: (error as Error).name }; } };
const questions = [
  null, {}, { questions: [] }, { questions: "x" }, { questions: [{ question: "A?" }] }, { questions: [{ title: "T" }, { question: "T" }, { question: "T", header: "H" }] }, { questions: [{ header: "only" }] }, { questions: [{ question: " " }] },
  { questions: [{ question: " Q ", options: ["a", { label: " b ", description: "d", preview: "p", extra: 1 }], multiSelect: true, required: false }] }, { questions: [{ question: "Q", options: null, multi_select: true, multiSelect: false }] }, { questions: [{ question: "Q", options: [""] }] }, { questions: [{ question: "Q", options: [{ description: "x" }] }] },
  { questions: Array.from({ length: 101 }, () => ({ question: "Q" })) }, { questions: [{ question: "Q" }, { question: "Q (2)" }, { question: "Q" }, { question: "Q" }] }, { questions: [{ question: 1 }] },
].map(raw => ({ raw, out: LOCALES.map(locale => attempt(() => normalizeAsyncUserInput(raw, locale))) }));

writeFileSync(new URL("./delivery-text.json", import.meta.url), JSON.stringify({
  errors, terminations, followups, claims, responses, repairs, markdown, cards, segments, sizes, files, feedback, notices, questions,
  constants: {
    instruction: coreDeliveryFollowupInstruction("好了吗"), prompt: coreDeliveryFollowupRepairPrompt(), claim: LOCALES.map(renderUnverifiedCoreDeliveryClaim), marker: LOCALES.map(recoveredReplyMarker),
    cron: ["at must be a valid date-time", "invalid at timestamp: \"x\"", "in must match pattern ^x", "in must be a duration like 10m, 2h, or 1d", "other"].map(detail => ({ detail, text: LOCALES.map(locale => renderCronAddInvalidPayloadMessage(detail, locale)) })),
    retention: [undefined, "", "0", "1.5", "7", "x", "-1", " 3 "].map(value => ({ value, days: coreInboundRetentionDays(value === undefined ? {} : { TAROBOT_INBOUND_FILE_RETENTION_DAYS: value }) })),
  },
}));
