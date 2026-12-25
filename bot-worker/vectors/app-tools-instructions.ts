// Results of src/gateway/agent-instructions.ts and src/core/agent-instructions.ts
// for bot-worker/crates/gateway/tests/app_instructions.rs.
// Run: npx tsx bot-worker/vectors/app-tools-instructions.ts
import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import * as app from "../../src/gateway/agent-instructions.js";
import * as core from "../../src/core/agent-instructions.js";
import * as widgets from "../../src/gateway/widget-guidance.js";
import * as design from "../../src/gateway/design-guidance.js";

const root = new URL("../../", import.meta.url);
const sha = (value: string) => createHash("sha256").update(value).digest("hex");
// Recorded texts are shared: a result is an index into `outputs`, or null.
// Of long texts only the hash is kept, unless `complete` asks for more.
const outputs: string[] = [], known = new Map<string, number>();
const keep = (text: string | undefined, complete = false): number | null => {
  if (text === undefined) return null;
  if (!known.has(text)) known.set(text, outputs.push(complete || text.length <= 1200 ? text : `sha256:${sha(text)}`) - 1);
  return known.get(text)!;
};
delete process.env.TAROBOT_HOST_DIR;

// Every combination of options. Texts are numbered as they first appear; one
// hash per engine and context covers the numbers of all combinations of the
// flags, in the order of these loops.
class Numbered {
  readonly numbers = new Map<string, number>();
  number(text: string): number {
    if (!this.numbers.has(text)) this.numbers.set(text, this.numbers.size);
    return this.numbers.get(text)!;
  }
  get texts() { return sha(JSON.stringify([...this.numbers.keys()])); }
}
const agentTexts = new Numbered(), capabilityTexts = new Numbered();
const engines = [undefined, "codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode", "custom-acp"] as const;
const contexts = ["chat", "card", "comment", "cron", "bus", "meeting", "discussion"] as const;
const flags = [false, true];
type Options = app.AppInstructionOptions;
const matrix = (engine: Options["engine"], context: Options["context"]): Options[] => {
  const all: Options[] = [];
  for (const claudeChrome of flags) for (const timezone of [undefined, "Asia/Shanghai"]) for (const ticketWorker of flags) for (const botMessageTask of flags)
    for (const widgetsEnabled of [undefined, false, true]) for (const nativeWidgets of flags) for (const nativeDelivery of flags) for (const nativeBatchDelivery of flags)
      all.push({ engine, context, claudeChrome, timezone, ticketWorker, botMessageTask, widgetsEnabled, nativeWidgets, nativeDelivery, nativeBatchDelivery });
  return all;
};
const agent = engines.flatMap(engine => contexts.map(context => {
  const all = matrix(engine, context);
  return { engine: engine ?? null, context, sha256: sha(JSON.stringify(all.map(options => agentTexts.number(app.appAgentInstructions(options))))) };
}));
const capabilities = engines.flatMap(engine => contexts.map(context => {
  const all = matrix(engine, context);
  return { engine: engine ?? null, context, sha256: sha(JSON.stringify(all.map(options => app.APP_CAPABILITIES.map(topic => [true, false].map(workbench => capabilityTexts.number(app.appCapabilityInstructions(topic, options, workbench))))))) };
}));
// A few complete texts, to see what differs.
const samples = ([{}, { engine: "codex", nativeDelivery: true, nativeBatchDelivery: true, nativeWidgets: true }, { engine: "claude", claudeChrome: true, timezone: "Asia/Shanghai" }, { engine: "kimi", context: "cron", widgetsEnabled: false }, { engine: "codex", context: "discussion" }, { engine: "claude", context: "bus", botMessageTask: true }, { engine: "claude", ticketWorker: true }] as Options[])
  .map(options => ({ options, agent: keep(app.appAgentInstructions(options), true), topics: app.APP_CAPABILITIES.map(topic => [keep(app.appCapabilityInstructions(topic, options), true), keep(app.appCapabilityInstructions(topic, options, false))]) }));

// Texts of users: handwritten ones, every string of the tests, and mixtures of
// the words that the patterns look for.
const source = readFileSync(new URL("src/gateway/agent-instructions.ts", root), "utf8");
const body = source.slice(source.indexOf("export function appTurnInstructions"), source.indexOf("export function infiniteCanvasInstructions"));
const words = [...new Set([...body.matchAll(/\/((?:[^/\\\n]|\\.)+)\/(?:iu|u)\.test/gu)].flatMap(match => match[1]!.replace(/\\[bsdSD]|\\p\{[^}]*\}|\\/gu, " ").split(/[^\p{L}\p{N}-]+/u)).filter(word => word.length > 0))];
const handwritten = [
  "", " ", "你好", "hello", "帮我画一张图", "画一幅图片", "修复画图按钮", "画图软件", "画个图标", "画一张结构示意图", "生成剖面图", "做架构图", "做一个对比的图", "绘制 A-B 对比图", "画\n图", "修好代码里的图表", "修复图表然后画一张趋势图",
  "把本周和上周的销售数据对比一下", "compare weekly revenue", "comparison of apples", "Compare the metrics of both teams", "分析一下", "比较急", "Visual Studio", "refactor the chart code", "refactor the chart code and draw a diagram", "debug the simulator",
  "show me a very long line of text before the charts that is over forty characters wide in total chart", "show me the trend", "create an interactive widget", "Plot", "plots", "plotting", "graphQL", "paragraph", "结构化报表", "report 格式", "--report-file x.json", "structured report", "Report Format",
  "发给另一个 Bot", "跨主机协作", "跨 bot", "另外两台机器上的Bot", "Bot之间协作", "send this to the bot", "send it to everyone and later maybe a bot", "COLLABORATE", "messages send", "转交", "委托",
  "https://example.com", "HTTP://EXAMPLE.COM", "打开浏览器", "搜索", "搜尋", "查找", "查询", "Login", "ſearch", "\u212Aeynote slides", "google doc", "googledoc", "GDocs", "谷歌文档", "云文档", "在线文档", "明天提醒我", "每天早上", "每周", "每年", "remind me", "cronjob", "schedule",
  "宝玉设计", "宝玉 design", "宝育画布", "宝玉的画布", "Baoyu Canvas", "baoyu-design", "baoyudesign", "baoyu design ppt", "工作台画布", "工作台里打开一个新的画布", "画布在工作台", "workbench canvas", "canvas of the workbench", "design a new canvas", "canvas design", "design 画布", "畫布 design", "工作台 簡報 画布", "工作台演示画布", "keynote canvas design",
  "无限画布", "infinite canvas", "infinite-canvas", "infinitecanvas", "canvas agent", "canvas   agent", "文件夹在哪里", "外置磁盘", "GDrive", "external drive", "directory", "导出视频文件", "发送图片附件", "download the file",
  "计算器", "what-if", "What-If analysis", "what if", "parameter explorer", "时间线", "dashboard", "饼图", "数据对比", "指标比较", "发图片给我", "图纸", "画图纸", "画图片", "做图表", "做个张图", "画图像", "画图板", "画图 标", "做一做图",
];
const texts = new Set(handwritten);
for (const name of readdirSync(new URL("tests/", root)).filter(name => name.endsWith(".test.ts")).sort()) {
  const text = readFileSync(new URL(`tests/${name}`, root), "utf8");
  if (/appTurnInstructions|larkMediaTaskInstruction/u.test(text)) for (const match of text.matchAll(/"((?:[^"\\\n]|\\.)*)"/gu)) try { texts.add(JSON.parse(match[0]) as string); } catch { /* not JSON */ }
}
for (const word of words) texts.add(word);
let seed = 7;
const next = (limit: number) => { seed = seed * 48271 % 2147483647; return seed % limit; };
const fill = ["", " ", "", " ", "的", " the ", "一", "x", "\n", "-", "，", "abcdefghijkl", "一二三四五六七八九十"];
while (texts.size < 3400) texts.add(Array.from({ length: 2 + next(4) }, () => words[next(words.length)]! + fill[next(fill.length)]!).join(""));
const turnOptions: Options[] = [
  {}, { widgetsEnabled: false }, { nativeWidgets: true, nativeDelivery: true, nativeBatchDelivery: true, engine: "codex" }, { engine: "claude", claudeChrome: true },
  { engine: "claude", claudeChrome: true, nativeDelivery: true }, { context: "discussion" }, { ticketWorker: true, context: "cron", timezone: "Asia/Shanghai" }, { context: "bus", botMessageTask: true, engine: "kimi" },
];
const turns = turnOptions.map(options => ({ options, results: [...texts].map(text => keep(app.appTurnInstructions(text, options))) }));

const messages = [undefined, "", "msg_1"], conversations = [undefined, "", "conv_1", "conv with space"];
const dispatchers = messages.flatMap(message => flags.flatMap(scheduled => flags.flatMap(delegated => conversations.map(conversationId => ({
  message: message ?? null, options: { scheduled, delegated, conversationId },
  execution: keep(app.dispatcherExecutionInstructions(message, { scheduled, delegated, conversationId })), complete: keep(app.dispatcherInstructions(message, { scheduled, delegated, conversationId })),
})))));
const workers = messages.map(message => ({ message: message ?? null, result: keep(app.workerExecutionInstructions(message)) }));
const fixed = { question: keep(app.botMessageQuestionInstructions()), handoff: keep(app.teamworkHandoffAuthorizationInstructions()), collaboration: keep(app.botCollaborationInstructions()) };
const canvas = [undefined, { connected: false, projectId: "p1" }, { connected: true }, { connected: true, projectId: "" }, { connected: true, projectId: "p1" }, { connected: true, projectId: "p1", title: "" }, { connected: true, projectId: "p1", title: "标题 \"x\"\n" }, { connected: true, title: "only a title" }]
  .flatMap(status => [[undefined, undefined], ["conv_1", undefined], ["conv_1", ""], ["conv_1", "msg_1"]].map(([conversation, message]) => ({ status: status ?? null, conversation: conversation ?? null, message: message ?? null, result: keep(app.infiniteCanvasInstructions(status, conversation, message)) })));
const plugins = [[], [{ pluginId: "com.example.arcade", tabId: "tab_1", title: "街机 \u2028", tools: 3 }]]
  .flatMap(list => [[undefined, undefined], ["conv_1", "msg_1"]].map(([conversation, message]) => ({ list, conversation: conversation ?? null, message: message ?? null, result: keep(app.pluginAgentInstructions(list as never, conversation, message)) })));

const target = { deviceId: "device", windowId: "window", tabId: "tab" }, opener = { deviceId: "device", windowId: "window" };
const edit = { requestId: "edit_1", boardId: "board_1", baseRevision: 4, originalElementId: "element_1", attachmentIds: ["att_1", "att_2"] };
const workbenchContexts: unknown[] = [
  undefined, null, "text", {}, { target: 1 }, { target }, { target, kind: "design" }, { target, kind: "whiteboard", revision: 0 }, { target, kind: "markdown", revision: 3, openTarget: opener },
  { openTarget: opener }, { openTarget: { ...opener, tabId: "tab" } }, { target, openTarget: opener, kind: "design", revision: 9 },
  { target, selection: [] }, { target, selection: ["a", "b"] }, { target, selection: Array.from({ length: 60 }, (_, i) => `element_${i}`) }, { target, selection: ["é".repeat(120)] }, { target, selection: ["x".repeat(125), "y".repeat(124)] },
  { target, source: { messageId: "msg_9", blockIndex: 0, version: 2 }, kind: "chart" }, { target, imageEdit: edit }, { target, imageEdit: { ...edit, originalAttachmentId: "att_0", referenceAttachmentIds: ["att_3"] }, kind: "whiteboard", selection: ["element_1"] },
  { target, unknown: true }, { target, revision: -1 },
];
const workbench = workbenchContexts.flatMap(context => [undefined, false].map(widgetsEnabled => ({
  ...(context === undefined ? {} : { context }), options: { widgetsEnabled }, result: keep(app.workbenchInstructions("conv_1", "msg_1", context, undefined, { widgetsEnabled })),
})));
const omitted = keep(app.workbenchInstructions("conv_1", "msg_1", { target }, "history_limit"));

// The core functions read the environment and look for installed programs.
const home = realpathSync(mkdtempSync(path.join(os.tmpdir(), "tb-vectors-")));
const files = ["both/.tarobot/integrations/qwen3-asr/transcribe.py", "both/.tarobot/integrations/qwen3-asr/.venv/bin/python", "both/projects/qwen3-asr/transcribe.py", "both/projects/qwen3-asr/venv/bin/python3", "legacy/projects/qwen3-asr/transcribe.py", "legacy/projects/qwen3-asr/venv/bin/python3", "it's/python", "it's/script.py", "cloud dir/transcribe.py", "cloud dir/.venv/bin/python", "cloud dir/venv/bin/python"];
const environments: Array<Record<string, string>> = [
  {}, { HOME: "" }, { HOME: "$H/none" }, { HOME: "$H/both" }, { USERPROFILE: "$H/legacy" }, { HOME: "$H/legacy" }, { HOME: "$H/none", USERPROFILE: "$H/legacy" },
  { HOME: "$H/none", ASR_CLI_PYTHON: "$H/it's/python", ASR_CLI_SCRIPT: "$H/it's/script.py" }, { HOME: "$H/both", ASR_CLI_PYTHON: "" }, { HOME: "$H/both", ASR_CLI_SCRIPT: "$H/missing" },
  { HOME: "$H/none", ASR_HTTP_URL: " http://127.0.0.1:9/it's " }, { HOME: "$H/both", ASR_HTTP_URL: "" }, { HOME: "$H/both", ASR_HTTP_URL: "  " }, { HOME: "$H/none", ASR_HTTP_URL: "" }, { HOME: "$H/both", ASR_HTTP_URL: "http://127.0.0.1:9/t" },
  ...["60", "0", "-5", "+90", " 120s", "1e3", "x", "1", "99999999999999999999999"].map(value => ({ HOME: "$H/both", ASR_MAX_AUDIO_SECONDS: value })),
  { HOME: "$H/none", TINGWU_ASR_DIR: "$H/cloud dir" }, { HOME: "$H/both", TINGWU_ASR_DIR: "$H/cloud dir" }, { HOME: "$H/both", TINGWU_ASR_DIR: "$H/missing" }, { HOME: "$H/both", TINGWU_ASR_DIR: "" },
  ...["60", "90", "0", "-1", "x", "7200.5", "1e2", " 61 ", "0x10", "Infinity"].map(value => ({ HOME: "$H/both", TINGWU_ASR_DIR: "$H/cloud dir", ASR_CLOUD_THRESHOLD_SECONDS: value })),
  ...["local", "cloud", " AUTO ", "Cloud", "other", ""].flatMap(mode => ["$H/cloud dir", " $H/cloud dir ", ""].map(dir => ({ HOME: "$H/both", TINGWU_ASR_DIR: dir, ASR_CLOUD_MODE: mode }))),
  ...["", "missing", "mode2", "mode2-local", "mode1", "mode1-off", "future", "damaged", "public"].map(name => ({ HOME: "$H/both", TINGWU_ASR_DIR: "$H/env dir", TAROBOT_HOST_DIR: name && `$H/hosts/${name}` })),
];
const policy = { revision: "r1", directory: "$H/cloud dir", thresholdSeconds: 120, receipts: [] };
const hosts: Record<string, string> = {
  mode2: JSON.stringify({ format: 2, mode: "cloud", ...policy }), "mode2-local": JSON.stringify({ format: 2, mode: "local", ...policy }), mode1: JSON.stringify({ format: 1, enabled: true, ...policy }), "mode1-off": JSON.stringify({ format: 1, enabled: false, ...policy }),
  future: JSON.stringify({ format: 3, mode: "cloud", ...policy }), damaged: "{", public: JSON.stringify({ format: 2, mode: "cloud", ...policy }),
};
const mediaTexts = [...handwritten.slice(0, 6), "transcribe this", "podcast", "整理成一份文字", "整理成很长很长的文字", "下载一个视频", "x.mp3", "x.mp3a", "speech to text", "speech-to-text", "youtu.be/x", "字幕",
  "[Bridge media transcription completed]\nFile: talk.mp3\nUse the transcript below as the audio\nTranscript:\nhello there\n[End bridge media transcription]",
  "[Bridge media transcription completed]\r\nTranscript:\r\nthe video is great\r\n[End bridge media transcription]\r\n总结", "[Bridge media transcription completed]\nFile: a.wav\nTranscript: \nplain",
  "[bridge media transcription completed]\nFile: a.wav", "File: a.wav\n[Bridge media transcription completed]\n[End bridge media transcription]\nUse the transcript below: audio"];
for (const file of files) { mkdirSync(path.join(home, path.dirname(file)), { recursive: true }); writeFileSync(path.join(home, file), ""); }
for (const [name, text] of Object.entries(hosts)) {
  mkdirSync(path.join(home, "hosts", name), { recursive: true });
  const file = path.join(home, "hosts", name, "voice-settings.json");
  writeFileSync(file, text.replace("$H", home));
  chmodSync(file, name === "public" ? 0o644 : 0o600);
}
const original = { ...process.env };
const environment = (values: Record<string, string>) => {
  for (const name of Object.keys(process.env)) if (/^(?:ASR_|TINGWU|TAROBOT|HOME$|USERPROFILE$|QWEN|VOICE)/u.test(name)) delete process.env[name];
  for (const [name, value] of Object.entries(values)) process.env[name] = value.replace("$H", home);
};
const place = (text: string | undefined) => keep(text?.replaceAll(home, "$H"));
const speech = environments.map(env => {
  environment(env);
  return { env, local: place(core.localAsrAgentInstruction()), cloud: place(core.cloudAsrAgentInstruction()), media: mediaTexts.map(text => place(core.larkMediaTaskInstruction(text))) };
});
Object.assign(process.env, original);
rmSync(home, { recursive: true });
const merges = [[], [null], [null, ""], [" a ", null, "\n b\n\nc\t"], ["a"], ["\u3000", "\ufeffx"]].map(list => ({ list, result: core.mergeTurnInstructions(...list.map(text => text ?? undefined)) ?? null }));

writeFileSync(new URL("./app-tools-instructions.json", import.meta.url), JSON.stringify({
  topics: app.APP_CAPABILITIES, constants: { ...widgets, ...design }, agent, agentTexts: agentTexts.texts, capabilities, capabilityTexts: capabilityTexts.texts, samples, texts: [...texts], turns, dispatchers, workers, fixed, canvas, plugins, workbench, omitted, files, hosts, speech, mediaTexts, merges, outputs,
}, null, 1) + "\n");
console.log(`${texts.size} texts, ${outputs.length} outputs`);
