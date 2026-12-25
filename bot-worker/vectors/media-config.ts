// Expected results of the settings, delivery and image helpers of crates/media,
// for crates/media/tests/config_vectors.rs. Run: npx tsx bot-worker/vectors/media-config.ts
import { writeFileSync } from "node:fs";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { extractWholeResponseFileBlock, isCoreSendToolName, normalizeCoreSendTool, preflightCoreInlineFile, resolveReplyArtifactPath, type CoreSendToolName } from "../../src/core/delivery-preflight.js";
import { buildCloudAsrChildEnv, detectCloudAsrOverride, readCloudAsrConfig } from "../../src/runtime/asr-cloud.js";
import { isResetCommand } from "../../src/runtime/command-detection.js";
import { createCronSnapshotter } from "../../src/runtime/cron-snapshot.js";
import { detectImageMediaType, normalizeImageFileName, type SupportedImageMediaType } from "../../src/runtime/image-media.js";
import { parseIntegrationEnvironment } from "../../src/runtime/integration-environment.js";
import { bridgeConversationLockId, resolveBridgeTurnLockPath } from "../../src/runtime/turn-lock.js";
import { formatPreparedVideoInput } from "../../src/runtime/video-input.js";
import { legacyVoiceMode } from "../../src/runtime/voice-policy.js";

let state = 20261226;
const random = (limit: number) => {
  state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
  return ((state ^ (state >>> 13)) >>> 0) % limit;
};
const pick = <T>(list: readonly T[]): T => list[random(list.length)]!;
const compose = (parts: readonly string[], most: number) => Array.from({ length: 1 + random(most) }, () => pick(parts)).join("");
const many = (count: number, make: () => string) => Array.from({ length: count }, make);

const environmentParts = [
  "ASR_HTTP_URL", "ASR_CLI_SCRIPT", "TINGWU_ASR_DIR", "ASR_MODEL_PATH", "NODE_OPTIONS", "asr_http_url", "=", "=", "=", " ", "\t", "\u00a0", "\ufeff", "\n", "\n", "\r\n", "\r", "#", "\"", "\"", "'", "'", "\\", "\\n", "\\\"", "\\\\", "\\$", "\\`", "\\x", "'\\''", "$(x)", "/a b/c", "路径😀", "export ",
];
const environments = [
  "", "ASR_HTTP_URL=", "ASR_HTTP_URL", "=x", " ASR_HTTP_URL = x ", "ASR_HTTP_URL=a=b", "ASR_HTTP_URL=1\nASR_HTTP_URL=2", "ASR_CLI_SCRIPT=2\nASR_HTTP_URL=1\r\nASR_CLI_SCRIPT=3", "#ASR_HTTP_URL=x", "ASR_HTTP_URL=\"", "ASR_HTTP_URL='", "ASR_HTTP_URL=\"a\\", "ASR_HTTP_URL=\"a\\\"", "ASR_HTTP_URL='it'\\''s'", "ASR_HTTP_URL=\"\\😀\"",
  ...many(300, () => compose(environmentParts, 14)),
].map(text => ({ text, out: parseIntegrationEnvironment(text) }));

const sendNames = ["send.file", "send.image", "send.audio", "send.video", "send.batch", "send.widget", "Send.file", ""];
const entries: unknown[] = ["/a/报告.PDF", "/a/图.PNG", " /a/b.jpg ", "", "  ", "/a/.gif", "/a.webp/x", "/x.JpEg", null, 1, true, [], ["/a"], {}, { path: "/a/b.png" }, { path: " /a/b.txt ", caption: " 标题 " }, { path: "/a", caption: "" }, { path: "/a", caption: "\u3000" }, { path: "/a", caption: 1 }, { path: "" }, { path: 1 }, { path: null, caption: "x" }];
const list = () => random(9) === 0 ? pick<unknown>([null, "/a", {}, 1, false, ""]) : Array.from({ length: random(4) }, () => pick(entries));
const strings = () => random(8) === 0 ? pick<unknown>([null, "/a", {}, ["/a", 1], [null]]) : Array.from({ length: random(3) }, () => pick(["/a.mp3", "", " ", "/图.mp4"]));
const payload = (): unknown => {
  const out: Record<string, unknown> = {};
  if (random(2)) out.files = list();
  if (random(2)) out.images = list();
  if (random(4) === 0) out.audios = strings();
  if (random(4) === 0) out.videos = strings();
  if (random(3) === 0) out.message = pick<unknown>(["说明", "", "  x ", 1, null, {}]);
  return out;
};
const sends = [
  ...entries.flatMap(entry => (["send.file", "send.video"] as CoreSendToolName[]).map(name => ({ name, payload: entry as unknown }))),
  ...[null, "x", [], 1].map(value => ({ name: "send.batch" as CoreSendToolName, payload: value as unknown })),
  { name: "send.batch" as CoreSendToolName, payload: { images: Array.from({ length: 21 }, (_, index) => `/p${index}.png`) } },
  ...Array.from({ length: 260 }, () => ({ name: "send.batch" as CoreSendToolName, payload: payload() })),
].map(call => ({ ...call, out: normalizeCoreSendTool(call.name, call.payload) }));

const blockParts = ["```file:", "```", "a.md", "报告 v2.txt", "/tmp/dir/x.csv", ".env", "\n", "\n", "\r\n", " ", "`", "body", "正文😀", "~~~", "id_rsa", "\u3000", "C:\\x\\y.txt"];
const blocks = [
  "", "```file:a.md\nhello\n```", "  ```file: a.md \nhello```\n", "```file:a.md\n```", "```file:\nx```", "```file: \nx```", "x ```file:a\nb```", "```file:a\nb``` x", "```file:a\nb```c```", "```file:a\r\nb\r\n```", "```file:dir/\nb```", "```file:/\nb```", "```file:a\n\n```", "```file:.env\nTOKEN=1\n```", "```file:private.key\nx\n```", "```file:a\nb\n```file:c\nd\n```", "```FILE:a\nb```",
  ...many(260, () => "```file:" + compose(blockParts, 8) + (random(3) ? "\n```" : "")),
].map(text => {
  const out = extractWholeResponseFileBlock(text);
  return { text, out, check: out && withChannelProfile("gateway", () => preflightCoreInlineFile(out)) };
});

const speechParts = ["强制云端转写", "强制本地转写", "强制", "云端转写", "<lark_context>", "</lark_context>", "<lark_comment_context>", "</lark_comment_context>", "<forwarded_lark_messages>", "</forwarded_lark_messages>", "[audio:", "[file: ", "[image:x]", "[AUDIO:", "]", "\n", "\n", "\r\n", " ", "请", "x"];
const speech = ["", "强制云端转写", "请强制本地转写，强制云端转写", "[audio:强制云端转写.m4a]", "a [audio:强制云端转写.m4a]", "[audio:强制云端转写.m4a]\r\n", ...many(260, () => compose(speechParts, 12))].map(text => ({ text, out: detectCloudAsrOverride(text) }));

const numbers = [undefined, "", " ", "0", "-1", "1", "12.5", " 30 ", "1e3", "0x10", "Infinity", "NaN", "abc", "5s", "１"];
const clouds = [
  {}, { TINGWU_ASR_DIR: "" }, { TINGWU_ASR_DIR: "  " }, { TINGWU_ASR_DIR: " /missing/tw " }, { TINGWU_ASR_DIR: "/missing/tw", ASR_CLOUD_MODE: "local" }, { TINGWU_ASR_DIR: "/missing/tw", ASR_CLOUD_MODE: "cloud" }, { TINGWU_ASR_DIR: "/missing/tw", ASR_CLOUD_MODE: "Cloud" }, { ASR_CLOUD_MODE: "cloud" }, { TINGWU_ASR_DIR: "/missing/tw/", ASR_CLOUD_MODE: "auto" }, { TINGWU_ASR_DIR: "relative/../tw", ASR_CLOUD_MODE: "" },
  ...["ASR_CLOUD_THRESHOLD_SECONDS", "ASR_CLOUD_TASK_TIMEOUT_SECONDS", "ASR_CLOUD_JOB_RETENTION_DAYS"].flatMap(key => numbers.map(value => ({ TINGWU_ASR_DIR: "/missing/tw", ...(value === undefined ? {} : { [key]: value }) }))),
].map(env => ({ env, out: readCloudAsrConfig(env) }));
const modes = [undefined, "", " ", "local", "cloud", "auto", "AUTO", " cloud ", "off", "x"].flatMap(mode => [undefined, "", " ", "/d"].map(directory => ({ mode: mode ?? null, directory: directory ?? null, out: legacyVoiceMode(mode, directory) })));
const childNames = ["PATH", "HOME", "LANG", "HTTPS_PROXY", "https_proxy", "SSL_CERT_FILE", "PYTHONUTF8", "PYTHONPATH", "NODE_OPTIONS", "LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "ANTHROPIC_API_KEY", "OPENAI_API_KEY", "ALIBABA_CLOUD_ACCESS_KEY_SECRET", "TAROBOT_HOST_DIR", "USER", "LOGNAME", "TMPDIR", "TMP", "TEMP", "LC_ALL", "LC_CTYPE", "TZ", "SSL_CERT_DIR", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "HTTP_PROXY", "ALL_PROXY", "NO_PROXY", "http_proxy", "all_proxy", "no_proxy", "SystemRoot", "SYSTEMROOT", "WINDIR", "COMSPEC", "PATHEXT", "PYTHONIOENCODING", "Path"];
const childEnv = { source: Object.fromEntries(childNames.map(name => [name, `v-${name}`])), out: buildCloudAsrChildEnv(Object.fromEntries(childNames.map(name => [name, `v-${name}`]))) };

const resets = ["/reset", " /RESET ", "/reset@bot now", "/reset@", "/resetx", "/reset-x", "/reset\nx", "/reset\u3000x", "x /reset", "/reset@机器人", "", "/reset@a b", "/reset@a-b"].map(text => ({ text, out: isResetCommand(text) }));

const png = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a], webp = [0x52, 0x49, 0x46, 0x46, 1, 2, 3, 4, 0x57, 0x45, 0x42, 0x50];
const images = [png, png.slice(0, 7), [...png, 1, 2], [0xff, 0xd8, 0xff], [0xff, 0xd8], [...Buffer.from("GIF87a")], [...Buffer.from("GIF89a!")], [...Buffer.from("GIF88a")], [...Buffer.from("GIF89")], webp, webp.slice(0, 11), [...Buffer.from("RIFFxxxxWAVE")], [], [0]].map(bytes => ({ bytes, out: detectImageMediaType(Uint8Array.from(bytes)) }));
const imageNames = ["a.png", "a.PNG", "a.jpg", "a.jpeg", "a.JPEG", "a.webp", "a.gif", "a", "", ".png", ".gitignore", "a.", "a.b.c", "图 😀.txt", "dir/a.png", "dir.x/a", "a.png/", "a.pngx", "..", "a..png"].flatMap(name =>
  (["image/png", "image/jpeg", "image/webp", "image/gif"] as SupportedImageMediaType[]).map(type => ({ name, type, out: normalizeImageFileName(name, type) })));

const videos = [
  { name: "clip.mp4", prepared: { durationSeconds: 7.25, framePaths: ["a", "b"], mode: "frames" as const } },
  { name: "引号\"\\\n😀.mov", prepared: { durationSeconds: null, framePaths: [], mode: "direct" as const } },
  { name: "l.mp4", prepared: { durationSeconds: 30.05, framePaths: [], mode: "direct" as const } },
  { name: "l.mp4", prepared: { durationSeconds: 1e-7, framePaths: ["x"], mode: "frames" as const } },
].map(item => ({ ...item, out: formatPreparedVideoInput(item.name, item.prepared) }));

const locks = [{ chatId: 1 }, { chatId: -5, messageThreadId: 0 }, { chatId: 9007199254740991, messageThreadId: 7 }, { chatId: 1, conversationKey: "gw:群\"😀" }, { chatId: 1, conversationKey: "" }]
  .flatMap(scope => [undefined, "", "/home/a/\"y\"/会话.jsonl"].map(namespace => ({ scope, namespace: namespace ?? null, out: bridgeConversationLockId(scope, namespace) })))
  .map(item => ({ ...item, file: resolveBridgeTurnLockPath(item.out).split(/[\\/]/).slice(-2).join("/") }));

const reference = "2026-12-25T10:20:30.000Z";
const job = { id: "j", channel: "lark", chatId: 3, userId: 4, cronExpr: "*/10 * * * *", prompt: "早报 😀", enabled: true, runOnce: false, failureCount: 0, maxFailures: 3, createdAt: reference, updatedAt: reference };
const jobs: Record<string, unknown>[] = [
  // Without a time zone the computer's own counts, so only that job's schedule is the same everywhere.
  job, { ...job, cronExpr: "0 9 * * 1-5", timezone: "Asia/Shanghai" }, { ...job, cronExpr: "0 9 * * 1-5", timezone: "America/New_York" }, { ...job, timezone: "No/Zone" }, { ...job, cronExpr: "bad" }, { ...job, cronExpr: "0 0 30 2 *" }, { ...job, enabled: false }, { ...job, runOnce: true }, { ...job, runOnce: true, targetAt: "2027-01-01T00:00:00.000Z" }, { ...job, runOnce: true, targetAt: "" }, { ...job, targetAt: "2027-01-01T00:00:00.000Z" }, { ...job, enabled: false, runOnce: true, targetAt: "2027-01-01T00:00:00.000Z" },
  { ...job, lastRunAt: reference, lastSuccessAt: reference, lastError: "", failureCount: 2, larkChatId: "c", larkThreadId: "t", larkMessageId: "m" }, { ...job, channel: "telegram", lastError: "x" },
];
const snapshotter = createCronSnapshotter(new Date(reference));
const snapshots = { reference, jobs: jobs.map(item => ({ job: item, out: snapshotter(item as never) })) };

const replyPaths = await Promise.all(["/missing/a%20b.txt", " /missing/a%20b%20c.txt ", "/missing/a%20", "/missing/x%20/b.txt", "relative%20x.txt", "/missing/a%2520b.txt", "/missing/a%20b%2Fc", "", "/%20a", "/missing/a b.txt"].map(async text => ({ text, out: await resolveReplyArtifactPath(text) })));

const out = { environments, sendNames: sendNames.map(name => ({ name, out: isCoreSendToolName(name) })), sends, blocks, speech, clouds, modes, childEnv, resets, images, imageNames, videos, locks, snapshots, replyPaths };
writeFileSync(new URL("./media-config.json", import.meta.url), JSON.stringify(out) + "\n");
console.log(Object.entries(out).map(([name, value]) => `${name}=${Array.isArray(value) ? value.length : "ok"}`).join(" "), JSON.stringify(out).length);
