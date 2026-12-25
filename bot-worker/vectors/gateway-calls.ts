// Results of the handlers of Hub calls for bot-worker/crates/gateway/tests/calls_vectors.rs.
// Run: npx tsx bot-worker/vectors/gateway-calls.ts
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { KimiPromptBusyError, KimiPromptFailureError, KimiTurnFailedError } from "../../src/codex/adapter.js";
import { CoreSideSessions, SideSessionError, sideErrorCode } from "../../src/core/side-sessions.js";
import { materializeSideAttachments } from "../../src/core/side-attachments.js";
import { createCoreServiceRuntime } from "../../src/core/runtime.js";
import { applyGatewayGroupMode, gatewayCommands, gatewayNativeCommandHelp, GATEWAY_COMMAND_POLICIES, renderGatewayHelp } from "../../src/gateway/commands.js";
import { readGatewayConfig } from "../../src/gateway/config.js";
import { gatewayConversationHistory } from "../../src/gateway/conversation-history.js";
import { gatewayConversationTitleSummary } from "../../src/gateway/conversation-title.js";
import { loadGatewayConfiguration } from "../../src/gateway/environment.js";
import { groupWorkspaceTurn, requireGroupMainFolder } from "../../src/gateway/group-workspaces.js";
import { parseIsolatedResult } from "../../src/gateway/isolated-answer.js";
import { isSideAudio } from "../../src/gateway/side-audio.js";
import { workbenchSteerText, botSteerText } from "../../src/gateway/steering.js";
import { SessionStore } from "../../src/state/session-store.js";

const LOCALES = ["en", "zh", "ja"] as const;
const root = realpathSync(mkdtempSync(path.join(os.tmpdir(), "gateway-calls-")));
/** Paths of this run never enter the results. */
const plain = <T>(value: T): T => JSON.parse(JSON.stringify(value).replaceAll(JSON.stringify(root).slice(1, -1), "$ROOT").replaceAll(path.basename(root), "$NAME")) as T;
const directory = (name: string) => { const at = path.join(root, name); mkdirSync(at, { recursive: true }); return at; };

const ENGINES = ["codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode", "custom-acp", "unknown"];
const QUERIES = ["/", "s", "/S", "/MO", "re", "goal", "zz", "//", " s", "İ", "Plan"];
const ADVERTISED: Array<Array<{ name: string; description?: string }>> = [
  [{ name: "help", description: "from the engine" }, { name: "deploy", description: "Ship it" }, { name: "deploy", description: "again" }, { name: "no-text" }],
  [{ name: "/slash", description: "x" }, { name: "UPPER", description: "" }, { name: "with space", description: "y" }, { name: "swarm", description: "own swarm" }, { name: "review", description: "own review" },
    { name: "agents", description: "own agents" }, { name: "a:b", description: "namespaced" }, { name: "x".repeat(80), description: "z".repeat(400) }, { name: "", description: "none" }, { name: "计划", description: "中文" }],
];
const commands = {
  policies: Object.fromEntries([...Object.keys(GATEWAY_COMMAND_POLICIES), "swarm", "unknown", ""].map(command => [command, GATEWAY_COMMAND_POLICIES[command] ?? null])),
  full: ENGINES.map(engine => ({ engine, commands: gatewayCommands(engine) })),
  names: ENGINES.flatMap(engine => QUERIES.map(query => ({ engine, query, names: gatewayCommands(engine, query).map(item => item.command) }))),
  restart: ENGINES.flatMap(engine => [true, false].map(restart => ({ engine, restart, names: gatewayCommands(engine, "", [], restart).map(item => item.command) }))),
  advertised: ENGINES.flatMap(engine => ADVERTISED.flatMap((list, index) => ["", "s", "dep"].map(query => ({ engine, query, index, commands: gatewayCommands(engine, query, list).filter(item => list.some(own => own.name === item.command) || query) })))),
  lists: ADVERTISED,
  help: ENGINES.flatMap(engine => LOCALES.flatMap(locale => [undefined, true, false].map(restart => ({ engine, locale, restart: restart ?? null, text: renderGatewayHelp(engine, locale, restart) })))),
  native: [...Object.keys(GATEWAY_COMMAND_POLICIES), "unknown"].flatMap(command => LOCALES.map(locale => ({ command, locale, text: gatewayNativeCommandHelp(command, locale) ?? null }))),
};

const groupModes = [];
for (const [index, [chatId, isGroup, action, listens, before]] of ([
  ["gw_room", true, "status", true, undefined], ["gw_room", true, "", false, undefined], ["gw_room", true, "all", true, undefined], ["gw_room", true, "at", false, "all"],
  ["gw_room", true, "maybe", true, undefined], ["oc_room", true, "all", true, undefined], [undefined, true, "all", true, undefined], ["gw_room", false, "all", true, undefined], ["gw_room", true, "status", true, "all"],
] as Array<[string | undefined, boolean, string, boolean, string | undefined]>).entries()) for (const locale of LOCALES) {
  const stateDir = directory(`mode-${index}-${locale}`);
  if (before) await applyGatewayGroupMode(stateDir, chatId, true, before, locale);
  groupModes.push({ chatId: chatId ?? null, isGroup, action, defaultRequiresMention: listens, before: before ?? null, locale, text: await applyGatewayGroupMode(stateDir, chatId, isGroup, action, locale, listens) });
}

const REQUESTS = [{}, { canSave: true }, { files: [{ id: "f1", name: "a.txt" }, { id: "f2", name: "b.txt" }] }, { files: [{ id: "f1", name: "a.txt" }], opened: [{ id: "f1", text: "content" }], canSave: true }];
const OUTPUTS = [
  "", " ", "Just an answer.", "  spaced answer \n\n", '{"type":"reply"}\nHello', '{"type":"reply"}', '{"type":"reply","text":"inline"}', '{"type":"reply","text":"inline"}\nbelow', '{"type":"reply"}\n\n  Two\nlines  \n',
  '```json\n{"type":"reply"}\nFenced\n```', '```\n{"type":"reply"}\n```\nAfter', '```json\nplain\n```', '```json {"type":"reply"}\nx', '```json  \n{"type":"outside"}\n```', '{"type":"outside"}', '{"type":"outside"}\nignored', '{"type":"outside","extra":1}',
  '{"type":"open","files":["f1"]}', '{"type":"open","files":["f1","f2"]}', '{"type":"open","files":["f3"]}', '{"type":"open","files":[]}', '{"type":"open","files":["f1","f1","f1","f1","f1","f1"]}', '{"type":"open"}',
  '{"type":"document","title":"Report","summary":"Short."}\n# Report\n\nText', '{"type":"document","title":"Report","summary":"Short."}', '{"type":"document","title":"","summary":"Short."}\nbody', `{"type":"document","title":"${"t".repeat(200)}","summary":"s"}\nbody`,
  '{"type":"document","title":"Report","summary":"Short.","body":"inline"}', '{"type":"document","title":" Report ","summary":" Short. "}\r\nbody\r\n', '{"type":"other"}\nx', '{"type":', '{broken}\nx', '{"type":"reply"} trailing\nx', '{ "type" : "reply" }  \nx',
  '{"type":"reply","text":5}\nx', '[1]', '"text"', '\uFEFF{"type":"reply"}\nbom', '{"type":"reply"}\n{"type":"outside"}', "x".repeat(30_000), `{"type":"reply"}\n${"y".repeat(60_000)}`, "{", "{}", "{}\nx", '{"type":"reply"}\n```code```', "```", "```\n", '\u00a0{"type":"reply"}\nnbsp',
];
const isolated = REQUESTS.map(request => ({ request, results: OUTPUTS.map(output => parseIsolatedResult(output, request as never) ?? null) }));

const folders = ["main", "main/nested", "other/main", "with \"quotes\" and\ttab", "项目"].map(directory);
writeFileSync(path.join(root, "a-file"), "x");
const missing = path.join(root, "gone"), file = path.join(root, "a-file");
const groups = [];
for (const [list, cwd] of [
  [[], undefined], [[folders[0]!], folders[0]], [[folders[0]!, folders[2]!], folders[0]], [[folders[0]!, folders[2]!], undefined], [folders, folders[1]], [[folders[0]!, missing], folders[0]], [[folders[0]!, file], `${folders[0]}/`],
  [[missing, folders[0]!], missing], [[missing, folders[0]!], folders[0]], [[file, folders[0]!], file], [[folders[4]!, folders[3]!], `${root}/x/../项目`],
] as Array<[string[], string | undefined]>) {
  const run = async (work: Promise<unknown>) => { try { return { value: await work ?? null }; } catch (error) { return { error: (error as Error).message, name: (error as Error).name }; } };
  groups.push({ folders: list, cwd: cwd ?? null, turn: await run(groupWorkspaceTurn(list, cwd)), main: await run(requireGroupMainFolder(list, cwd)) });
}

const environments = [];
const ENV_FILES: Array<{ files: Record<string, string>; base: Record<string, string> }> = [
  { files: {}, base: { PATH: "/usr/bin", TAROCUB_INSTANCE: "other", TAROBOT_MESSAGE_ID: "m", TAROBOT_ACTIVE_TURN: "1", CCTB_LARK_ALLOW_ANY_FILE_PATH: "1", TAROBOT_INSTANCE: "wrong" } },
  { files: { "state/bot.env": "TAVILY_API_KEY=own\nPATH=/evil\nTAROBOT_ELEMENT_STREAM=1\nASR_HTTP_URL='http://127.0.0.1:9/x'\nexport BRAVE_API_KEY=\"b c\"\n# TAVILY_API_KEY=no\nUNKNOWN=1\n", "state/lark.env": "TAVILY_API_KEY=old\nEXA_API_KEY=exa\nLARK_APP_ID=cli_x\nCCTB_LARK_ELEMENT_STREAM=0\nLARK_INBOUND_FILE_RETENTION_DAYS=7\n", "home/.tarobot/integrations.env": "ASR_MODEL_PATH=/m\nEXA_API_KEY=shared\nASR_HTTP_URL=http://127.0.0.1:8/y\n", "home/.cctb/shared.env": "SERPER_API_KEY=s\nASR_CLOUD_MODE=auto\n" }, base: { HOME: "$HOME", EXA_API_KEY: "from-process" } },
  { files: { "home/.tarobot/integrations.env": "ASR_HTTP_URL=http://127.0.0.1:8412/transcribe\nASR_MODEL_PATH=/m\n" }, base: { USERPROFILE: "$HOME", TAROBOT_ALLOW_ANY_FILE_PATH: "0", CCTB_LARK_ALLOW_ANY_FILE_PATH: "1" } },
];
for (const [index, { files, base }] of ENV_FILES.entries()) {
  const place = directory(`env-${index}`), stateDir = path.join(place, "state"), home = path.join(place, "home");
  mkdirSync(stateDir, { recursive: true });
  for (const [name, text] of Object.entries(files)) { mkdirSync(path.dirname(path.join(place, name)), { recursive: true }); writeFileSync(path.join(place, name), text); }
  const { env, defaultAsrInstall } = await loadGatewayConfiguration(stateDir, "bot_a", Object.fromEntries(Object.entries(base).map(([key, value]) => [key, value.replace("$HOME", home)])));
  environments.push({ files, base, env: Object.fromEntries(Object.entries(env).filter(([, value]) => value !== undefined)), defaultAsrInstall });
}

const configs = [];
for (const [index, text] of [undefined, "{}", '{"gateway":{}}', '{"gateway":{"enabled":true,"hubUrl":"ws://10.0.0.1:1/instance","secretPath":"/s","alertChatId":"oc_a-b"}}', '{"gateway":{"enabled":"yes"}}', '{"gateway":{"hubUrl":"no url"}}', '{"gateway":{"alertChatId":"gw_x"}}', '{"gateway":{"secretPath":""}}', "[]", "{"].entries()) {
  const stateDir = directory(`config-${index}`);
  if (text !== undefined) writeFileSync(path.join(stateDir, "config.json"), text);
  try { configs.push({ text: text ?? null, config: await readGatewayConfig(stateDir) }); } catch { configs.push({ text: text ?? null, config: null }); }
}

const TITLES = ['{"title":"Fix the build"}', '{"title":null}', '{"title":"  padded  "}', '{"title":""}', '{"title":"a","x":1}', '{"title":"line\\nbreak"}', '{"title":"zero\\u200bwidth"}', '{"title":"a<b"}', '{"title":"`code`"}', '{"title":"see https://x.y"}', '{"title":"in C:\\\\Users"}', '{"title":"/Users/bob/x"}', '{"title":"/TMP/x"}', '{"title":"/opt/x"}', '{"title":"sep\\u2028arator"}',
  `{"title":"${"t".repeat(80)}"}`, `{"title":"${"t".repeat(81)}"}`, `{"title":"${"题".repeat(80)}"}`, `{"title":"${"😀".repeat(41)}"}`, '```json\n{"title":"x"}\n```', "plain", "[]", '"title"', `{"title":"x"}${" ".repeat(1100)}`, ' {"title":"x"} ', '{"title":5}', '{"title":"a","title":"b"}'];
const titles = [];
const titleState = directory("title");
writeFileSync(path.join(titleState, "config.json"), JSON.stringify({ engine: "claude", locale: "en" }));
await new SessionStore(path.join(titleState, "session.json")).upsert({ telegramChatId: 1, conversationKey: "lark:gw_chat", codexSessionId: "session-1", updatedAt: "2026-01-01T00:00:00.000Z", status: "idle" });
let titlePrompt = "";
for (const answer of TITLES) {
  const summary = gatewayConversationTitleSummary({ stateDir: titleState, botId: "bot_a",
    readConversation: async () => ({ id: "gw_chat", type: "direct", title: "", ownerId: "owner", botIds: ["bot_a"], memberIds: ["owner"], archived: false }) as never,
    bridge: {
      sideCapability: () => ({ context: "native", concurrent: true, readOnly: "no-tools", residue: "none", seesInProgressTurn: false }) as never,
      openSideSession: async () => ({ nativeId: "side", send: async (input: { text: string }) => { titlePrompt = input.text; return { text: answer }; }, dispose: async () => {} }) as never,
    } });
  titles.push({ answer, title: await summary.call({ conversationId: "gw_chat", userId: "owner", prompt: "Why does \"it\" fail?\n", reply: "因为 <x> & 'y'" }) });
}

const history = [];
for (const action of [{ kind: "fork", scope: "whole" }, { title: " My copy ", scope: "whole", kind: "fork" }, { kind: "rewind", anchorId: "msg_1" }, { anchorId: "msg_1", kind: "fork", scope: "anchor", title: "T" }]) for (const extra of [{}, { anchorSessionId: "native-1", nativeAnchor: { b: 1, a: [null, "x"] }, anchorGeneration: "gen_1" }]) {
  const stateDir = directory(`history-${history.length}`), published: unknown[] = [], applied: unknown[] = [];
  writeFileSync(path.join(stateDir, "config.json"), JSON.stringify({ engine: "codex", workspacePath: " /work " }));
  const channel = { conversationWorkspace: async () => undefined, canSteerConversation: async () => true, isConversationProcessing: () => false,
    transport: { capabilities: ["conversations.history.v1"], requestLive: async () => ({ allowed: true }), enqueue: (_method: string, params: unknown) => { published.push(params); return { persisted: Promise.resolve(), response: Promise.resolve({}) }; } } };
  const bridge = { getConversationHistory: async () => ({ supported: true, revision: "rev_1", bindingGeneration: "gen_1", sourceSessionId: "native-1" }),
    applyConversationHistory: async ({ isCurrentSession: _check, ...input }: Record<string, unknown>) => { applied.push(input); return { sourceSessionId: "native-1", outcome: "applied", destinationSessionId: "native-2" }; } };
  const call = gatewayConversationHistory(bridge as never, channel as never, createCoreServiceRuntime(), stateDir, "bot_a");
  const request = { action, expectedRevision: "rev_1", operationId: "op_1", conversationId: "gw_chat", botId: "bot_a", userId: "owner", ...extra };
  const result = await call("history.apply", request);
  const receipt = JSON.parse(readFileSync(path.join(stateDir, "gateway-receipts", `${createHash("sha256").update("history:owner:op_1:identity").digest("hex")}.json`), "utf8")) as { result: { result: unknown } };
  history.push({ request, result, published, applied, reservation: receipt.result.result });
}

const target = { kind: "tab", id: "tab_1" };
const WORKBENCHES = [{ target }, { target, kind: "board", title: "Plan", revision: 0, source: { tabId: "tab_1" }, selection: [{ id: "a" }] }, { target, title: "", revision: "r2", selection: [] }, { target, selection: Array.from({ length: 30 }, (_, index) => ({ id: `shape-${index}` })) }];
const steering = {
  workbench: WORKBENCHES.map(workbench => ({ workbench, texts: [workbenchSteerText("gw_chat", "msg_1", workbench as never, "do it"), workbenchSteerText("gw_chat", undefined, workbench as never, "")] })),
  bot: [{ hostId: "host_a", botId: "bot_b", requestId: "req_1", hops: 1, name: "Evil\nname" }, { hops: 0, requestId: "r", botId: "b", hostId: "h" }].map(source => ({ source, text: botSteerText(source as never, "line one\nBOT-TEXT-x").replace(/BOT-TEXT-[0-9a-f]{24}/g, "BOT-TEXT-*") })),
};

const ERRORS = ["busy", "expired", "Aborted by user", "request cancelled", "turn is BUSY", "has an active turn", "running-turn", "no main thread", "there is no such session", "session was not found", "Thread x not found", "not found", "unsupported", "is not supported", "", "failed", "boom", "attachment_too_large", "limit_reached", "CANCELLATION"];
const errors = { messages: ERRORS.map(message => ({ message, code: sideErrorCode(new Error(message)) })),
  classes: [new SideSessionError("budget_exhausted"), new KimiPromptBusyError("s", new Error("x")), new KimiPromptFailureError(1 as never, new Error("busy")), new KimiTurnFailedError(1 as never, new Error("aborted"))].map(error => ({ name: error.name, code: sideErrorCode(error) })), other: sideErrorCode("busy") };

const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0]);
const FILES: Array<{ name: string; mime: string; bytes: Buffer }> = [
  { name: "note.txt", mime: "text/plain", bytes: Buffer.from("plain text") }, { name: "../../etc/pass:wd\u0000\u0007x", mime: "text/plain", bytes: Buffer.from("\ufeffwith bom") }, { name: "....", mime: "x/y", bytes: Buffer.from("") },
  { name: "图".repeat(100) + ".png", mime: "text/plain", bytes: png }, { name: "a".repeat(300) + ".bin", mime: "application/octet-stream", bytes: Buffer.from([1, 2, 3, 0]) }, { name: "😀".repeat(60), mime: "text/csv", bytes: Buffer.from("a,b\n" + "x".repeat(99_990)) },
  { name: "more.txt", mime: "text/plain", bytes: Buffer.from("0123456789") }, { name: "bad.txt", mime: "text/plain", bytes: Buffer.from([0x61, 0xff]) }, { name: "cut.txt", mime: "text/plain", bytes: Buffer.from([0x61, 0xe5, 0x9b]) }, { name: "control.txt", mime: "text/plain", bytes: Buffer.from("\u0001".repeat(9)) }, { name: "few.txt", mime: "text/plain", bytes: Buffer.from("\u0001".repeat(8)) },
  { name: "long.txt", mime: "text/plain", bytes: Buffer.from("é".repeat(200_010)) }, { name: "empty.txt", mime: "text/plain", bytes: Buffer.alloc(0) },
];
const refs = FILES.map(({ name, mime, bytes }, index) => ({ id: `att_${index}`, name, mime, size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") }));
async function* pieces(bytes: Buffer) { for (let at = 0; at < bytes.length; at += 65_536) yield bytes.subarray(at, at + 65_536); }
const materialized = await materializeSideAttachments({ directory: path.join(root, "copies"), refs, signal: new AbortController().signal, download: async id => pieces(FILES[Number(id.slice(4))]!.bytes) });
const attachments = { files: FILES.map(({ name, mime, bytes }) => ({ name, mime, bytes: bytes.length > 1_000 ? { length: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") } : bytes.toString("base64") })),
  copies: materialized.map(file => ({ ...file, path: path.relative(root, file.path), ...(file.text !== undefined ? { text: { length: file.text.length, sha256: createHash("sha256").update(file.text).digest("hex") } } : {}) })) };
const audio = [["binary", "audio/mp4", "voice.m4a"], ["binary", "AUDIO/ogg", "voice-message.ogg"], ["binary", "audio/webm", "voice-1700000000000.webm"], ["text", "audio/mp4", "voice-1700000000000.m4a"], ["binary", "video/mp4", "voice-1700000000000.m4a"], ["binary", "audio/mpeg", "song.mp3"]]
  .flatMap(([kind, mime, name]) => [undefined, true, false].map(recording => ({ kind, mime, name, recording: recording ?? null, audio: isSideAudio({ kind } as never, { mime, name, recording } as never) })));

/** One handle through its whole life, as the Hub sees it. */
const scenario: unknown[] = [];
{
  let now = 1_000_000, finish: ((text: string) => void) | undefined, fail: ((error: Error) => void) | undefined, emit: ((event: never) => void) | undefined;
  const settle = async () => { for (let turn = 0; turn < 20; turn++) await new Promise(resolve => setImmediate(resolve)); };
  const sessions = new CoreSideSessions({ now: () => now, beforeAsk: async () => {}, record: async () => {}, prepareAttachments: async () => [{ attachmentId: "att_1", path: "/x", name: "a.txt", mime: "text/plain", size: 3, kind: "text", text: "a", partial: true }], releaseAttachments: async () => {},
    deliveryTools: (_scope, _side, _request, _signal, publish) => { publish({ id: "del_1", attachments: [{ type: "image", attachmentId: "att_9", title: "p.png" }] }); return { definitions: [], instructions: "deliver", register: async () => {}, isRegistered: async () => true, call: async () => ({ text: "" }) }; },
    open: async () => ({ nativeId: "n", dispose: async () => {}, send: async (input: { onEngineEvent: typeof emit; text: string }) => { emit = input.onEngineEvent; return new Promise((resolve, reject) => { finish = text => resolve({ text } as never); fail = reject; }); } }) as never });
  const scope = { conversationId: "gw_chat", userId: "owner", deviceId: "device" };
  const capability = { supported: true, concurrent: true, liveContext: false, tools: "inherited", delivery: true } as never;
  let id = "";
  const step = async (name: string, work: () => unknown) => { let result: unknown; try { result = await work(); } catch (error) { result = { thrown: (error as Error).message }; } scenario.push({ step: name, reply: JSON.stringify(result).replaceAll(id || "side_none", "side_1") }); await settle(); };
  await step("open", () => { const reply = sessions.open(scope, "req_open", capability); id = (reply as { view: { id: string } }).view.id; return reply; });
  await step("read", () => sessions.read(scope, id));
  await step("ask", () => sessions.ask(scope, id, "q1", "first?"));
  emit!({ type: "assistant_text", text: "Hel", delta: true } as never); emit!({ type: "assistant_text", text: "lo", delta: true } as never); emit!({ type: "assistant_text", text: "next block" } as never);
  await step("read streaming", () => sessions.read(scope, id, 1));
  await step("ask while busy", () => sessions.ask(scope, id, "q2", "second?"));
  await step("ask again", () => sessions.ask(scope, id, "q1", "first?"));
  await step("ask changed", () => sessions.ask(scope, id, "q1", "other"));
  finish!("Final answer"); await settle();
  await step("read complete", () => sessions.read(scope, id));
  await step("ask with files", () => sessions.ask(scope, id, "q3", "", [{ id: "att_1", name: "a.txt", mime: "text/plain", size: 3, sha256: "0".repeat(64) }, { id: "att_2", name: "b.png", mime: "image/png", size: 4, sha256: "1".repeat(64) }], { images: true, files: "any", paths: false } as never));
  fail!(new Error("engine is busy")); await settle();
  await step("read failed", () => sessions.read(scope, id));
  await step("ask long", () => sessions.ask(scope, id, "q4", "long?"));
  await step("stop", () => sessions.stop(scope, id));
  fail!(new Error("aborted")); await settle();
  await step("read stopped", () => sessions.read(scope, id));
  await step("ask unsupported file", () => sessions.ask(scope, id, "q5", "x", [{ id: "att_2", name: "b.png", mime: "image/png", size: 4, sha256: "1".repeat(64) }]));
  await step("read unchanged", () => sessions.read(scope, id, 999));
  await step("wrong owner", () => sessions.read({ ...scope, deviceId: "other" }, id));
  now += 90_001;
  await step("read expired", () => sessions.read(scope, id));
  await step("close", () => sessions.close(scope, id));
  await step("close unknown", () => sessions.close(scope, "side_none"));
  await sessions.closeAll();
}

writeFileSync(new URL("./gateway-calls.json", import.meta.url), `${JSON.stringify(plain({
  commands, groupModes, isolated: { outputs: OUTPUTS, cases: isolated }, groups, environments, configs, titles: { prompt: titlePrompt, cases: titles }, history, steering, side: { errors, attachments, audio, scenario },
}), null, 1)}\n`);
rmSync(root, { recursive: true, force: true });
