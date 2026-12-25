// Expected results of the pure functions in the first half of
// src/core/message-handler.ts, for crates/core/src/message_handler/tests/vectors.rs.
// Run: npx tsx bot-worker/vectors/core-message.ts
//
// The module does not export them, so they are cut out of its source.
import { readFileSync, writeFileSync } from "node:fs";
import { stripTypeScriptTypes } from "node:module";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { extractCoreMessageBody } from "../../src/core/commands.js";
import { normalizeCoreMessage, splitMessageContext, type CoreNormalizedBridgeMessage } from "../../src/core/message-normalizer.js";

const source = readFileSync(new URL("../../src/core/message-handler.ts", import.meta.url), "utf8");
const cut = (start: string, end: string) => {
  const from = source.indexOf(start);
  if (from < 0) throw new Error(`not found: ${start}`);
  return source.slice(from, source.indexOf(end, from) + end.length);
};
const names = ["announcesUpcomingCoreAttachment", "parseCoreQueueEscape", "stripCoreQueuePrefix", "mergeBatchedTexts", "summarizeCoreFetchedMessage", "isWholeResponseFileBlockText"] as const;
const helpers = ["coreAttachmentSummary", "stripCoreAttachmentSummary", "parseJsonObject", "extractPlainStrings", "extractCoreCardText", "visitCoreCard", "isRecord"];
const code = [
  cut("const LARK_QUEUE_ESCAPE_RE", ";\n"), cut("const LARK_QUEUE_PREFIX_RE", ";\n"),
  ...[...names, ...helpers].map(name => cut(`\nfunction ${name}(`, "\n}\n")),
  `return { ${names.join(", ")} };`,
].join("\n");
const js = stripTypeScriptTypes(`function load() {${code}}`);
const core = new Function("splitMessageContext", "extractCoreMessageBody", `${js}\nreturn load();`)(splitMessageContext, extractCoreMessageBody) as Record<(typeof names)[number], (...args: any[]) => any>;

let state = 20261225;
const random = (limit: number) => {
  state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
  return ((state ^ (state >>> 13)) >>> 0) % limit;
};
const pick = <T>(list: readonly T[]): T => list[random(list.length)]!;
const compose = (parts: readonly string[], most: number) => Array.from({ length: 1 + random(most) }, () => pick(parts)).join("");

// Emoji would show a known difference: the gaps count characters there, not UTF-16 units.
const gap = (most: number) => random(3) ? "" : pick(["啊", " ", "a", "你"]).repeat(random(most) + 1);

withChannelProfile("gateway", () => {
  const announcing = [
    "我", "你", "先", "再", "又", "会", "准备", "打算", "马上", "待会", "待会儿", "等会儿", "等下", "稍后", "随后", "接着", "下一条", "下条", "一会儿", "这就", "刚", "要",
    "发", "传", "上传", "补发", "贴", "发现", "发布", "发票", "发生", "发给", "发言", "发热", "发的", "发你", "给你", "过来", "一", "两", "几", "个", "张", "份", "组", "段",
    "截图", "图", "图片", "照片", "文件", "附件", "文档", "表格", "压缩包", "视频", "音频", "录音", "还是", "也", "打不开", "看不到", "收不到", "识别不了", "吗", "，", "。", "！", " ", "\n", "帮我看看",
  ];
  const english = [
    "I'll ", "I’ll ", "i will ", "I am going to ", "I'm going to ", "I am about to ", "let me ", "Next message ", "next message will ", "send ", "share ", "upload ", "attach ", "post ", "you ", "a ", "an ", "the ", "my ", "this ",
    "image", "photo", "picture", "screenshot", "file", "attachment", "document", "pdf", "video", "audio", "files", " of the thing ", "sent ", "later", ". ", "\n", " ",
  ];
  const texts = [
    "我发你个图，帮我把名字抠出来，背景要透明", "我稍后发一个文件，请帮我检查", "我待会发你截图，帮我看看哪里错了", "我刚发的截图是什么意思", "我再发一遍文件你还是打不开吗", "我又发了一遍图片，你也看不到", "好的！我传份表格给你", "I'll send you a screenshot in a sec", "let me upload the full quarterly document", "Next message will share my pdf",
    ...Array.from({ length: 400 }, () => compose(announcing, 9)), ...Array.from({ length: 200 }, () => compose(english, 8)),
    // In the order in which the rules look for the parts, with gaps around their limits.
    ...Array.from({ length: 900 }, () => `${pick(["", "", "好的，", "x", "你说"])}${pick(["我", "我会", "我先", "我再", "我又", "马上", "等下", "下一条", "随后", "你"])}${gap(10)}${pick(["发", "传", "贴", "补发", "发布", "发的"])}${gap(18)}${pick(["截图", "图", "文件", "视频", "名单"])}${pick(["", "", "给你", `${gap(13)}${pick(["还是", "也", "又"])}${gap(9)}${pick(["打不开", "看不到", "收到"])}`])}`),
    ...Array.from({ length: 300 }, () => `${pick(["", "ok ", "mai"])}${pick(["I'll ", "I’m going to ", "i will ", "Let me\n", "next message ", "I am about to ", "we will "])}${pick(["send ", "share ", "send you ", "upload ", "attach ", "post", "resend "])}${pick(["", "a ", "the ", "my ", "another ", "x".repeat(39) + " ", "x".repeat(40) + " "])}${pick(["image", "PDF", "documents", "file", "audio"])}${pick(["", ".", "s"])}`),
  ];
  const announcements = texts.map(text => ({ text, announces: core.announcesUpcomingCoreAttachment(text) }));

  const queued = ["/q", "/Q", "/queue", "/QUEUE", "/quit", "/q@bot", "/queue@bot.name-1", "/q@", " ", "\t", "\n", "\r\n", "\u3000", "做这个", "price $$1 $& $`", "/q ", "@", "x"];
  const escapes = ["", "/q", "/q ", "/q x", "/q\nx", "/q\tx", "\n /q x", "/q@bot", "/q@bot\nx", "/q　x", ...Array.from({ length: 300 }, () => compose(queued, 5))].map(text => ({
    text, escape: core.parseCoreQueueEscape(text)?.kind ?? null, stripped: core.stripCoreQueuePrefix(text),
  }));

  const contents = ["", " ", "看这张图", "对比\n这两张", "[image:k1]", "[image:k1] ", "说明\n\n[image:k2]", "/ask@bot 你好", "#1\nx", "<lark_context>\nmessage_id: x\n</lark_context>\nbody", " \u3000边\u3000 "];
  const files = [[], [], [["image", "k1"]], [["image", "k2"]], [["file", "k3", "a b.txt"]], [["image", "k1"], ["audio", "k4", "voice.webm"]]] as string[][][];
  const batches = Array.from({ length: 300 }, () => {
    const members = Array.from({ length: 1 + random(4) }, () => ({ content: pick(contents), files: pick(files) }));
    const normalized = members.map((member, index) => normalizeCoreMessage({
      messageId: `m${index}`, chatId: "c", chatType: "p2p", senderId: "u", content: member.content, rawContentType: "text",
      resources: member.files.map(([type, fileKey, fileName]) => ({ type, fileKey, ...(fileName ? { fileName } : {}) })), mentions: [], mentionAll: false, mentionedBot: true,
    } as never, {}) as CoreNormalizedBridgeMessage);
    return { members, merged: core.mergeBatchedTexts(normalized) };
  });

  const quoted = ["", "  ", "plain", " a  \n\n b ", "{", "null", "3", "[1]", "{}", "\"x\"", "a \u3000\n\tb\n"];
  const quotes = [...quoted, ...quoted.map(text => JSON.stringify({ text })), JSON.stringify({ text: 3 }), JSON.stringify({ other: "x" }), JSON.stringify({ text: "长".repeat(1999) + "一二三" })].map(content => ({ content, summary: core.summarizeCoreFetchedMessage({ messageId: "m", messageType: "text", content }) }));

  const blocks = ["```", "```file:a.md\n", "```file: \n", "```file:`\n", "text\n", "\n", " ", "`", "```\n"];
  const fileBlocks = Array.from({ length: 200 }, (_, index) => index % 2 ? compose(blocks, 5) : `${pick(["", "\n", "a"])}\`\`\`file:${pick(["a.md", " ", "a`"])}\n${pick(["", "text\n", "`\n"])}\`\`\`${pick(["", " \n", "b"])}`).map(text => ({ text, whole: core.isWholeResponseFileBlockText(text) }));

  writeFileSync(new URL("./core-message.json", import.meta.url), `${JSON.stringify({ announcements, escapes, batches, quotes, fileBlocks }, null, 1)}\n`);
  console.log({ announcements: announcements.length, announced: announcements.filter(entry => entry.announces).length, escapes: escapes.length, batches: batches.length, quotes: quotes.length, fileBlocks: fileBlocks.length, whole: fileBlocks.filter(entry => entry.whole).length });
});
