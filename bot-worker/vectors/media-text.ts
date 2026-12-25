// Expected results of the text helpers of crates/media, for
// crates/media/tests/text_vectors.rs. Run: npx tsx bot-worker/vectors/media-text.ts
import { writeFileSync } from "node:fs";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { normalizeCoreMessage, stableCoreNumericId, buildCoreConversationKey, buildCoreGroupTaskKey, coreSessionThreadIdForMessage, coreAccessConversationKeyFromConversationKey, coreAccessChatIdFromConversationKey } from "../../src/core/message-normalizer.js";
import { extractCronAddTagMatches, stripCronAddTags } from "../../src/core/shared/cron-tags.js";
import { extractDeliveryTagMatches, extractInvalidDeliveryPseudoTagMatches, maskMarkdownCode, stripDeliveryTags, stripInvalidDeliveryPseudoTags } from "../../src/core/shared/delivery-tags.js";
import { isGoalClearAction } from "../../src/core/shared/goal-clear-command.js";
import { extractCoreToolTagMatches, isMalformedCoreAttachmentDirective, isMalformedCoreWidgetDirective, parseCoreToolTagPayload, stripCoreToolTags } from "../../src/core/shared/tool-tags.js";
import { renderCodexFileCitations } from "../../src/runtime/codex-file-citations.js";
import { addCodexWebSources, renderCodexWebCitations } from "../../src/runtime/codex-web-citations.js";
import { chunkMarkdown } from "../../src/runtime/markdown-chunks.js";
import { hasTranscribableAudioExtension, hasTranscribableVideoExtension } from "../../src/runtime/media-extensions.js";
import { PartialMediaTranscriptionError, formatBridgeMediaTranscript, formatBridgePartialMediaTranscript } from "../../src/runtime/media-transcript.js";
import { renderPairingMessage, renderSessionResetMessage, renderSingleChatLockedMessage, renderUnauthorizedMessage, renderUsageMessage } from "../../src/runtime/message-renderer.js";

let state = 20261225;
const random = (limit: number) => {
  state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
  return ((state ^ (state >>> 13)) >>> 0) % limit;
};
const pick = <T>(list: readonly T[]): T => list[random(list.length)]!;
const compose = (parts: readonly string[], most: number) => Array.from({ length: 1 + random(most) }, () => pick(parts)).join("");
const attempt = (run: () => unknown) => {
  try { return { ok: run() ?? null }; } catch (error) { return { error: `${(error as Error).name}: ${(error as Error).message}` }; }
};
/** Positions are byte offsets in the native version. */
const bytes = (text: string, index: number) => Buffer.byteLength(text.slice(0, index));
const offsets = <T extends { index: number }>(text: string, matches: T[]) => matches.map(match => ({ ...match, index: bytes(text, match.index) }));
/** `null` when the text comes back unchanged. */
const changed = (text: string, out: string) => out === text ? null : out;

const markdown = [
  "```\n", "```ts\n", "````\n", "~~~\n", "~~~~ md\n", "  ```\n", "\t```\n", "```", "~~~", "```\r\n", "``` \r\n", "`", "``", "`code`", "\n", "\n\n", "\n\n\n", "\r\n", "\r", "> ", ">", "> > ", "  > ", "   > ```\n", "> ```\n", " ", "\t", "\u00a0", "\u3000",
  "plain words ", "你好，世界。", "😀", "👨‍👩‍👧", "e\u0301", "x".repeat(17), "[", "]", "{", "}", "\"", "\\", "\\\"", ":", "- item\n", "| a | b |\n",
];
const tags = [
  ...markdown, "[send-file:/tmp/a.txt]", "[send-file: /tmp/报告 [1].pdf ]", "[send-image:/tmp/图😀.png]", "[send-file:]", "[send-image:", "[send-FILE:/x]", "[send-", "[send.batch=a,b]", "[Send.File = x]", "[send.image=", "[send.audio=[x]]", "[\u017fend.video=1]",
  "[tool:{\"name\":\"send.file\",\"payload\":{\"path\":\"/a]b\"}}]", "[tool:{\"tool\":\"x\",\"args\":[1,{\"a\":\"\\\"]\"}]} ]", "[tool:]", "[tool:x]", "[tool:", "[tool: {\"name\":\"a\"", "```tool-call\n{\"name\":\"send.batch\"}\n```", "~~~tool-call x\n{}\n~~~\n", "```tool-call\n",
  "[cron-add:{\"cron\":\"* * * * *\",\"prompt\":\"a ] b\"}]", "[cron-add:\n{\"in\":\"5m\"}\n]", "[cron-add:]", "[cron-add:", "[cron-add:later]", "[cron-add:{\"a\":[1,2]}\u3000]",
];
const fileMarks = [
  ...markdown, ":codex-file-citation{path=\"/Users/test/报告.xlsx\" sheet=\"表1\" range=\"A1:B2\"}", ":codex-file-citation{path=\"C:\\\\dir\\\\a.txt\"}", ":codex-file-citation{path=\"C:\\dir\\u0061.txt\"}", ":codex-file-citation{ path = \"/a/b`c.md\" range=\"\"}", ":codex-file-citation{path=\"/x/..\"}", ":codex-file-citation{bad}", ":codex-file-citation{}", ":codex-file-citation{path=\"a}b\"", ":codex-file-citation{", ":codex-file-cit", ":codex-", ":codex",
  ":codex-followup[Do \\[this\\] next]{prompt=\"secret } text\"}", ":codex-followup[]{x}", ":codex-followup[a\u0001\u0002b]{", ":codex-followup[no body] ", ":codex-followup[", ":codex-followup[继续 😀]{}", ":codex-foll",
];
const [START, STOP, SPLIT] = ["\ue200", "\ue201", "\ue202"];
const webMarks = [
  ...markdown, `${START}cite${SPLIT}a${STOP}`, `${START}cite${SPLIT}a${SPLIT}b${STOP}`, `${START}cite${SPLIT}six${SPLIT}zz${STOP}`, `${START}cite${SPLIT}twice${STOP}`, `${START}cite${SPLIT}a${SPLIT}a${STOP}`, `${START}cite${SPLIT}a`, `${START}cite`, `${START}ci`, START, STOP, SPLIT, `${START}video${SPLIT}a${STOP}`, `${START}cite${SPLIT}${STOP}`, `${START}cite${SPLIT}port${STOP}`, `${START}cite${SPLIT}a b${STOP}`, "\\`", "\\\\`", " \n", "> \n", "\t\r\n",
];

const fixedTexts = [
  "", "a", "\n", "```", "```\n```", "```\n```\n[send-file:/a]", "```js\ncode", "  ```\na\n  ``` \nafter [send-file:/b]", "````\n```\n[send-file:/c]\n```\n````\n[send-file:/d]", "~~~\n```\n~~~\n[send-file:/e]", "> [send-file:/quoted]\n[send-file:/f]", "> `a` b\n[send-file:/g] `c`\n", "`[send-file:/h]` [send-file:/i]", "a\r\n```\r\n[tool:{}]\r\n```\r\n[tool:{\"name\":\"x\"}]\r\n", "```a\rb\n[send-file:/j]\n```\n",
  "text\n\n\n\n[send-file:/k]\n\n\n\nend  ", "[send-file:/a[b[c]]d.txt] and [send-image:/e]", "[send-file:/multi\nline.txt]", "[tool:{\"name\":\"send.widget\",\"payload\":{\"html\":\"<b>`x`</b>\\n```\"}}]", "x [tool: {\"name\": \"a\", \"payload\": \"```\"}] y", "> > ```\n> > [send-file:/q]\n> > ```\n[send-file:/r]",
];
const texts = [...fixedTexts, ...Array.from({ length: 420 }, () => compose(tags, 14))];
const tagCases = texts.map(text => ({
  text, masked: changed(text, maskMarkdownCode(text)), files: offsets(text, extractDeliveryTagMatches(text)), withoutFiles: changed(text, stripDeliveryTags(text)), withoutImages: changed(text, stripDeliveryTags(text, match => match.preferPhoto)),
  pseudo: offsets(text, extractInvalidDeliveryPseudoTagMatches(text)), withoutPseudo: changed(text, stripInvalidDeliveryPseudoTags(text)), tools: offsets(text, extractCoreToolTagMatches(text)), withoutTools: changed(text, stripCoreToolTags(text)), cron: offsets(text, extractCronAddTagMatches(text)), withoutCron: changed(text, stripCronAddTags(text)),
}));
const payloads = ["", "{}", "[]", "null", "1", "{\"name\":\" a \"}", "{\"name\":1,\"tool\":\"b\",\"args\":{\"x\":1}}", "{\"name\":\"a\",\"payload\":null,\"args\":[2]}", "{\"name\":\"a\",\"payload\":false,\"args\":1}", "{\"name\":\"\",\"tool\":\"b\"}", "{\"name\":\"  \"}", "{\"name\":\"a\",}", " { \"name\" : \"send.widget\" , \"payload\": {\"html\":\"<b>", "{\"tool\":\"send.widget\"}", "{\"name\":\"send.widget\"", "{\"name\":\"send.widgets\"}", "{\"name\":\"send.file\",", "send.batch x", "{\"payload\":\"send_file\"}", "{\"name\":\"a\",\"payload\":\"{\\\"x\\\":1}\"}"]
  .map(raw => ({ raw, parsed: attempt(() => parseCoreToolTagPayload(raw)), widget: isMalformedCoreWidgetDirective(raw), attachment: isMalformedCoreAttachmentDirective(raw) }));

const chunkTexts = [...fixedTexts, "word ".repeat(40), "长".repeat(90), "😀".repeat(50), "a\n".repeat(60), "```js\n" + "let a = 1;\n".repeat(20) + "```\ntail", "```js\n" + "y".repeat(200) + "\n```", "intro\n~~~~ python title\n" + "print('😀')\n".repeat(12) + "~~~\n~~~~\nend", "\n".repeat(80), ...Array.from({ length: 220 }, () => compose(markdown, 30))];
const chunks = chunkTexts.map(text => ({ text, out: [1, 9, 24, 60].map(limit => attempt(() => chunkMarkdown(text, limit))) }));
const badLimits = [0, -1].map(limit => attempt(() => chunkMarkdown("abc", limit)));

const locales = ["zh", "en", "ja"] as const;
const annotations = [...fixedTexts, `:codex-file-citation{path="/a/${"n".repeat(300)}.txt"}`, `:codex-followup[${"长".repeat(260)}]{p}`, ...Array.from({ length: 320 }, () => compose(fileMarks, 12))].map((text, index) => ({
  text, locale: locales[index % 3]!, final: changed(text, renderCodexFileCitations(text, locales[index % 3])), streaming: changed(text, renderCodexFileCitations(text, locales[index % 3], { streaming: true })),
}));

const urls = [
  "https://example.com/a", "http://example.com:80/x?y=1#z", "https://EXAMPLE.com:443", "https://user:pw@example.com/", "https://user@example.com/", "ftp://example.com/", "javascript:alert(1)", "https://例子.测试/路径?q=你好", "https://[2001:db8::1]:8443/a[1]", "https://[::1]/", "https://a.b/`{}|\\^[]", "https://a.b/%zz", "https://a b.com/", "https://a.b/\u0001", "https://a.b/<x>", "not a url", "", "https://", "https:///a.b/c", "https:example.com/z", "https://a_b.example/x", "https://10.2.3/x", "https://0x7f.1/", "https://a.b/" + "p".repeat(8200), "https://a.b/../c/./d", "HTTPS://A.B/%e4%bd%a0", "https://a.b?x", "https://a.b#`f`", "https://a.b/\"q\"'s'", "https://xn--fsq.com/", "https://a.b/\ud800x",
].filter(url => url.isWellFormed());
const sourceLists = [
  urls.map((url, index) => ({ refId: `u${index}`, url, title: index % 2 ? ` Title ${index} ` : undefined })),
  [{ refId: "a", url: "https://example.com/one", title: "One" }, { refId: "b", url: "https://sub.example.org/two_(x)?q=[1]" }, { refId: "six", url: "http://[2001:db8::7]/v6" }, { refId: "port", url: "https://example.net:8443/" }, { refId: "twice", url: "https://x.example/1" }, { refId: "twice", url: "https://x.example/2" }, { refId: "bad id", url: "https://x.example/3" }, { url: "https://x.example/4" }, { refId: "long", url: "https://x.example/5", title: "标".repeat(200) }, { refId: "__proto__", url: "https://x.example/6" }, { refId: "10", url: "https://x.example/7" }, { refId: "2", url: "https://x.example/8" }],
  Array.from({ length: 300 }, (_, index) => ({ refId: `n${index}`, url: `https://x.example/${index}` })),
];
const entries = (sources: ReturnType<typeof addCodexWebSources>) => sources ? Object.entries(sources) : null;
const known = addCodexWebSources(undefined, sourceLists[1]);
const sources = sourceLists.map(list => ({ list, out: entries(addCodexWebSources(undefined, list)), again: entries(addCodexWebSources(addCodexWebSources(undefined, sourceLists[1]), list)) }));
const urlLinks = urls.map((url, index) => ({ url, out: renderCodexWebCitations(`${START}cite${SPLIT}u${index}${STOP}`, "en", { sources: addCodexWebSources(undefined, sourceLists[0]) }) }));
const citations = [...fixedTexts, ...Array.from({ length: 420 }, () => compose(webMarks, 12))].map((text, index) => ({
  text, locale: locales[index % 3]!, final: changed(text, renderCodexWebCitations(text, locales[index % 3], { sources: known })), streaming: changed(text, renderCodexWebCitations(text, locales[index % 3], { sources: known, streaming: true })), kept: changed(text, renderCodexWebCitations(text, locales[index % 3], { sources: known, preserveUnresolved: true })), none: changed(text, renderCodexWebCitations(text, locales[index % 3])),
}));

const names = ["a.M4A", " b.ogg ", "c.tar.mp4", ".mp3", "d", "e.webm/", "/x/y.3GPP", "f.mp3 ", "会议.wav", "g.mp3?x", "h."].map(name => ({ name, audio: hasTranscribableAudioExtension(name), video: hasTranscribableVideoExtension(name) }));
const speech = ["", "  \n", "hello", " [End bridge media transcription] now [BRIDGE MEDIA TRANSCRIPTION COMPLETED] and [bridge media transcription partial] ", "说话\r\n第二行\u2028x"];
const fileNames = ["a.m4a", "  ", "a\r\n\tb\"c\\.mp3", "名".repeat(300), "\u0007x"];
const transcripts = speech.flatMap(text => fileNames.map(name => ({ text, name, full: formatBridgeMediaTranscript(name, text), partial: [[[2, 1, 2, 9, 0], 5], [[], 3], [[7], 3]].map(([failed, total]) => ({ failed, total, out: formatBridgePartialMediaTranscript(name, text, failed as number[], total as number) })) })));
const partialError = new PartialMediaTranscriptionError("x", [1, 3], 4).message;

const usages = [
  { totalInputTokens: 0, totalOutputTokens: 0, totalCachedTokens: 0, totalCostUsd: 0, requestCount: 0, lastUpdatedAt: "2026-12-25T01:02:03.000Z" },
  { totalInputTokens: 1234567, totalOutputTokens: 999, totalCachedTokens: 45678, totalCostUsd: 1.23456, requestCount: 12, unmeteredRequestCount: 3, lastUpdatedAt: "2026-12-25T01:02:03.000Z" },
  { totalInputTokens: 10, totalOutputTokens: 20, totalCachedTokens: 0, totalCostUsd: 0.000049, requestCount: 5, unmeteredRequestCount: 5, lastUpdatedAt: "" },
  // Reported, estimated and missing amounts, together and alone, with and without requests from before they were told apart.
  ...[
    {}, { reportedCostRequestCount: 4 }, { reportedCostRequestCount: 9 }, { estimatedCostUsd: 0.00129, estimatedRequestCount: 3, estimateRatesDate: "2026-12-24" }, { estimatedCostUsd: 0, estimatedRequestCount: 0 },
    { unpricedRequestCount: 2 }, { reportedCostRequestCount: 2, estimatedCostUsd: 1234.56789, estimatedRequestCount: 3, estimateRatesDate: "2026-12-24", unpricedRequestCount: 4, unmeteredRequestCount: 1 },
    { reportedCostRequestCount: 2, estimatedCostUsd: 0.5, estimatedRequestCount: 3, unpricedRequestCount: 1200 },
  ].flatMap(amounts => [0, 2.5].map(totalCostUsd => ({ ...amounts, totalInputTokens: 10, totalOutputTokens: 20, totalCachedTokens: 5, totalCostUsd, requestCount: 9, lastUpdatedAt: "2026-12-25T01:02:03.000Z" }))),
];
const messages = locales.map(locale => ({ locale, usage: usages.map(usage => ({ usage, out: renderUsageMessage(usage, locale) })), reset: [renderSessionResetMessage(false, locale), renderSessionResetMessage(true, locale)], unauthorized: renderUnauthorizedMessage(locale), locked: renderSingleChatLockedMessage(locale), pairing: renderPairingMessage("AB12CD", locale) }));
const goals = ["clear", "OFF", "reset", "stop", "Cancel", "none", "", "clear ", "clears"].map(action => ({ action, plain: isGoalClearAction(action, false), native: isGoalClearAction(action, true) }));

const base = { messageId: "m1", chatId: "app_c1", chatType: "p2p", senderId: "owner", content: "hi" };
const rawMessages: Record<string, unknown>[] = [
  base, { ...base, content: undefined }, { ...base, content: "  /help x " }, { ...base, chatType: "group" }, { ...base, chatType: "group", content: "/status" }, { ...base, chatType: "group", content: "/Users/test" }, { ...base, chatType: "group", content: "/STATUS@bot.x now" }, { ...base, chatType: "group", content: "/unknown" }, { ...base, chatType: "group", mentionedBot: true, chatMode: "group", threadId: "t1" }, { ...base, chatType: "group", mentionAll: true, chatMode: "topic", threadId: "t1" }, { ...base, chatType: "group", mentionedBot: true, threadId: "t1" }, { ...base, chatType: "group", mentionedBot: true, threadId: "" },
  { ...base, threadId: "side", chatName: "", senderName: "Ann", replyToMessageId: "r1", rootId: "x", workspaceOverride: "/w", asrRoutingText: "", mentions: [{ id: "u" }] }, { ...base, content: "<lark_context>\n{}\n</lark_context>\n\nbody" }, { ...base, rawContentType: "merge_forward", content: " a\nb " }, { ...base, rawContentType: "merge_forward", content: " " }, { ...base, senderId: "用户😀" }, { ...base, reviewAdmission: "native", teamworkBackground: true },
  { ...base, reviewAdmission: "native", chatType: "group", mentionedBot: true }, { ...base, reviewAdmission: "native", botSource: { botId: "b" } }, { ...base, groupSchedule: { id: "s" } }, { ...base, groupSchedule: { id: "s" }, groupDiscussion: { id: "d" } }, { ...base, agentBus: { id: "bus" }, teamworkTurn: { id: "tw" }, reviewAdmission: "native" },
  { ...base, chatType: "group", mentionedBot: true, botSource: { botId: "b" }, groupTask: { id: "task", memberConversationId: "member" } }, { ...base, groupTask: { id: "task", memberConversationId: "member" } },
  { ...base, content: "", resources: [{ type: "image", fileKey: "k1", fileName: "图.png", fileSize: 5, mime: "image/png" }, { type: "file", fileKey: "", fileName: "x" }, { type: "sticker", fileKey: "k" }, { type: "audio", fileKey: "k2", fileSize: " 12 ", recording: true }, { type: "video", fileKey: "k3", fileSize: -1, fileName: "", mime: "" }, { type: "file", fileKey: "k4", fileSize: "1x", recording: false }, { type: "file", fileKey: "k5", fileSize: 0 }] },
  { ...base, content: "look", resources: [{ type: "file", fileKey: "k1", fileName: "a b.txt" }] },
];
const normalized = withChannelProfile("gateway", () => rawMessages.map(raw => ({ raw, mention: normalizeCoreMessage(raw as never, { requireMentionInGroup: true }), open: normalizeCoreMessage(raw as never, { requireMentionInGroup: false }) })));
const ids = ["", "a", "lark:app_c1", "user:用户😀", "x".repeat(200)].map(text => ({ text, id: stableCoreNumericId(text) }));
const keys = ["lark:c", "lark:c:t", "lark:c:group-task:m:t", "lark:", "lark::x", "chat:1", "", "lark:c:\nx", "lark:c\nd:e"].map(key => ({ key, access: coreAccessConversationKeyFromConversationKey(key), id: coreAccessChatIdFromConversationKey(key) }));
const threads = [["p2p", "t", undefined], ["group", "t", undefined], ["group", "t", "group"], ["group", "t", "topic"], ["group", "", "topic"], ["p2p", undefined, "group"]].map(([type, thread, mode]) => ({ type, thread: thread ?? null, mode: mode ?? null, out: coreSessionThreadIdForMessage(type as never, thread, mode as never) ?? null }));
const built = [buildCoreConversationKey("c"), buildCoreConversationKey("c", "t"), buildCoreConversationKey("c", ""), buildCoreGroupTaskKey("c", "m", "t")];

const out = { tagCases, payloads, chunks, badLimits, annotations, sources, urlLinks, citations, names, transcripts, partialError, messages, goals, normalized, ids, keys, threads, built };
writeFileSync(new URL("./media-text.json", import.meta.url), JSON.stringify(out) + "\n");
