/**
 * Joins the parts `pi-calls.config.ts` left in `PI_CALLS_DIR` and adds cases of
 * its own: variants of every text, damaged frames, and pairs of dialogs and answers.
 *
 *     PI_CALLS_DIR=… npx tsx bot-worker/vectors/pi-calls-join.ts
 */
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";
import * as host from "../../src/codex/pi-bridge-host.js";
import * as identity from "../../src/codex/pi-question-identity.js";
import * as protocol from "../../src/codex/pi-rpc-protocol.js";
import * as store from "../../src/codex/pi-session-store.js";
import * as mapper from "../../src/codex/pi-turn-mapper.js";

process.env.PATH = "/var/empty";

type Call = { name: string; args?: unknown[]; result?: unknown; [key: string]: unknown };
const dir = process.env.PI_CALLS_DIR!;
const parts = readdirSync(dir).filter(name => name.endsWith(".json")).sort();
const recorded = parts.flatMap(name => JSON.parse(readFileSync(path.join(dir, name), "utf8")) as Call[]);
const pure: Record<string, (...args: never[]) => unknown> = { ...protocol, ...mapper, ...identity, ...store, ...host } as never;

const repository = path.resolve(import.meta.dirname, "../..");
const seen = new Set<string>(), calls: Call[] = [];
function add(call: Call): void {
  const key = JSON.stringify([call.name, call.args, call.steps, call.result]);
  // Paths of this machine (a test's temporary directory, the checkout) are not recorded.
  if (seen.has(key) || key.length > 60_000 || key.includes(repository) || key.includes("tarobot-test-tmp")) return;
  seen.add(key);
  calls.push(call);
}
const plain = (value: unknown) => value === undefined ? null : JSON.parse(JSON.stringify(value));
/** Calls the original now, with these arguments. */
function ask(name: string, ...args: unknown[]): void {
  add({ name, args: plain(args), result: plain(pure[name](...args as never[])) });
}

for (const call of recorded.filter(call => call.name !== "runPiNativeCommand")) add(call);

// ------------------------------------------------------------ texts
const TEXTS = ["sanitizePiErrorText", "piDisplayText", "classifyPiError", "piProviderFailure", "parsePiSlashCommand"];
const own = [
  "", " ", "429", "500 Internal Server Error", "401 {\"error\":{\"message\":\"no key\"}}", "Error: 403 Forbidden: https://api.example.test/v1/models?key=abc123",
  "Provider returned error 503: {\"error\":{\"message\":\"overloaded\",\"type\":\"overloaded_error\",\"code\":529}}", "{\"message\":\"plain body\"}", "{\"detail\":\"Not allowed\"}",
  "{\"error\":\"a string\"}", "400: [{\"error\":{\"message\":\"in a list\",\"status\":\"INVALID_ARGUMENT\"}}]", "OpenAI API error (404): not json at all", "400 {broken json",
  `Bearer ${"sk-synthetic"}-0123456789abcdef0123456789 was refused`, `${"token"}=${"ghp_"}synthetic0123456789synthetic0123456789 x`, "Authorization: Basic c3ludGhldGljOnN5bnRoZXRpYw==",
  "failed at /synthetic/home/tester/.pi/agent/auth.json line 3", "C:\\synthetic\\someone\\file.txt is missing", "see file:///synthetic/a%20b.txt and https://user:pass@host.example.test/x",
  "Error: outer\n    at fn (/synthetic/x.js:1:2)\n    at other (/synthetic/y.js:3:4)", "\u001b[31mred\u001b[0m text\u0007 with\u200b hidden \u202e marks", "a".repeat(700), "😀".repeat(400), "汉字 ".repeat(300),
  "Agent is already processing a prompt", "Cannot compact while streaming", "compaction in progress", "No API key found for provider x", "No models available", "Model not found: a/b", "model x is not supported",
  "The model `x` does not exist or you do not have access to it.", "Use /login to log into a provider", "invalid api key", "insufficient_quota: You exceeded your current quota", "Unauthorized",
  "/model", "/model  a/b c ", "/MODEL x", "//x", "/ x", "/a-b_c:d e\nf", "/name\nsecond line", "/x\t y", " /model", "/模型 值", "/skill:one two", "/", "!ls", "/compact\u00a0now",
];
const texts = [...new Set([...own, ...recorded.filter(call => TEXTS.includes(call.name)).map(call => call.args![0] as string)])].filter(text => typeof text === "string" && text.length < 4_000);
for (const text of texts) {
  const middle = Math.floor(text.length / 2);
  const variants = [text, text.slice(0, middle), text.slice(middle), `${text}\r\n${text}`, text.toUpperCase(), `  ${text}\n`, `502: ${text}`, JSON.stringify({ error: { message: text, code: "synthetic_code", type: "synthetic_type" } })];
  // A cut inside a pair leaves half a character, which has no recorded form.
  for (const variant of variants.filter(variant => variant.isWellFormed())) {
    for (const name of TEXTS) ask(name, variant);
    ask("sanitizePiErrorText", variant, 40);
  }
}
for (const text of ["", "abc", "日本語テキスト", "a😀b"]) for (const units of [0, 1, 2, 3, 10]) if (text.slice(0, units).isWellFormed()) ask("piClip", text, units);

// ------------------------------------------------------------ frames
const fixtures = path.join(import.meta.dirname, "../../tests/fixtures/pi-rpc");
const files = readdirSync(fixtures).filter(name => name.endsWith(".jsonl")).sort().map(name => readFileSync(path.join(fixtures, name), "utf8").split("\n").filter(Boolean));
const lines = [...files.flat(), ...recorded.filter(call => call.name === "parsePiFrame").map(call => call.args![0] as string)];
const shapes = new Map<string, number>();
for (const line of lines) {
  let frame: Record<string, unknown>;
  try { frame = JSON.parse(line); } catch { continue; }
  if (!frame || typeof frame !== "object" || Array.isArray(frame) || line.length > 3_000) continue;
  const shape = [frame.type, frame.method, frame.command, ...Object.keys(frame)].join(" ");
  if (shapes.has(shape)) continue;
  shapes.set(shape, 1);
  ask("parsePiFrame", line);
  for (const key of Object.keys(frame)) {
    const { [key]: _removed, ...without } = frame;
    ask("parsePiFrame", JSON.stringify(without));
    for (const value of [null, 5, "", [], {}, true]) ask("parsePiFrame", JSON.stringify({ ...frame, [key]: value }));
  }
}
for (const line of ["{\"type\":\"agent_start\"}garbage", "\u{feff}{\"type\":\"agent_start\"}", "{\"type\":\"agent_start\",\"type\":\"turn_start\"}", " {\"type\":\"agent_start\"} ", "{\"type\":\"agent_start\",}"]) ask("parsePiFrame", line);

// ------------------------------------------------------------ mapper
for (const file of files) {
  const frames = file.map(line => protocol.parsePiFrame(line)).flatMap(frame => frame.kind === "event" ? [frame.event] : []);
  // As recorded, and with every third or fifth event lost: a mapper never relies on having seen the start of something.
  for (const lost of [0, 3, 5]) {
    const map = new mapper.PiTurnMapper("synthetic-session"), steps: unknown[] = [];
    for (const event of frames.filter((_, index) => !lost || index % lost)) {
      const out = map.apply(event);
      const { currentText, finalText, usage, lastAssistant, runStarted, settled, hasOpenTools } = map;
      steps.push(plain({ event, out, state: { currentText, finalText, usage, lastAssistant: Boolean(lastAssistant), runStarted, settled, hasOpenTools } }));
    }
    if (steps.length) add({ name: "PiTurnMapper", sessionId: "synthetic-session", steps });
  }
}
const contents = [undefined, null, "", "text", [], [{ type: "text", text: "a" }, { type: "image", data: "x" }, { type: "text", text: "b" }], [{ type: "text" }, { type: "text", text: 5 }, null, "x"], { type: "text", text: "x" }];
for (const content of contents) {
  ask("piMessageText", { role: "assistant", content });
  for (const limit of [undefined, 1, 5]) ask("piToolResultText", { content, structuredContent: { output: "structured" } }, ...(limit ? [limit] : []));
  ask("piToolResultText", content);
}
for (const result of [{}, 5, true, "日本語テキスト", { output: "x" }, { content: [{ type: "text", text: "汉字汉字汉字" }] }, { error: { message: "m" } }, [1, 2]]) for (const limit of [3, 64]) ask("piToolResultText", result, limit);
const usages = [undefined, {}, { input: 1, output: 2, cacheRead: 3, cacheWrite: 4, cost: { total: 0.5 } }, { input: 10, output: 1 }, { input: -1, output: 1.5, cost: { total: 0 } }, { input: "x", cost: null }];
for (const total of [undefined, { inputTokens: 5, outputTokens: 6 }, { inputTokens: 1, outputTokens: 1, cachedTokens: 2, costUsd: 0.25 }]) for (const usage of usages) try { ask("addPiUsage", total, usage); } catch { /* not a usage Pi sends */ }
const magic: Record<string, number[]> = {
  png: [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52], jpeg: [0xff, 0xd8, 0xff, 0xe0, 0, 16, 0x4a, 0x46], jpegLs: [0xff, 0xd8, 0xff, 0xf7, 0, 16], gif: [...Buffer.from("GIF89a")], gif87: [...Buffer.from("GIF87a")],
  webp: [...Buffer.from("RIFF"), 1, 2, 3, 4, ...Buffer.from("WEBPVP8 ")], riff: [...Buffer.from("RIFF"), 1, 2, 3, 4, ...Buffer.from("WAVEfmt ")], bmp: [...Buffer.from("BM")], tiff: [0x49, 0x49, 0x2a, 0], text: [...Buffer.from("hello world")],
};
const image = (bytes: number[]) => add({ name: "piImageMimeType", args: [{ $base64: Buffer.from(bytes).toString("base64") }], result: mapper.piImageMimeType(Uint8Array.from(bytes)) });
for (const bytes of Object.values(magic)) for (let length = 0; length <= bytes.length; length++) { image(bytes.slice(0, length)); image([...bytes.slice(0, length), ...Array(80).fill(0)]); }
const bmp = (edit: Record<number, number>) => { const bytes = Buffer.alloc(80); bytes.write("BM"); for (const [at, value] of [[2, 80], [10, 54], [14, 40], [18, 2], [22, 2], [26, 1], [28, 24]] as const) bytes[at] = value; for (const [at, value] of Object.entries(edit)) bytes[Number(at)] = value; image([...bytes]); };
bmp({});
for (const at of [2, 6, 10, 14, 18, 22, 26, 28, 30]) for (const value of [0, 1, 4, 8, 12, 16, 25, 32, 40, 124, 200, 255]) bmp({ [at]: value });

// ------------------------------------------------------------ dialogs
const dialog = (method: string, rest: object) => ({ type: "extension_ui_request", id: "d", method, ...rest });
const requests = [
  dialog("select", { title: "Pick", options: ["A", " A ", "B", "", " "] }), dialog("select", { title: " ", options: ["yes", "yes"] }), dialog("select", { title: "None", options: [] }),
  dialog("confirm", { title: "Sure?", message: "" }), dialog("confirm", { title: "", message: " detail \n" }), dialog("input", { title: "Name" }), dialog("input", { title: "Name", placeholder: "p" }), dialog("input", { title: "Name", placeholder: "" }),
  dialog("editor", { title: "Edit", prefill: "old\ntext" }), dialog("editor", { title: "Edit", prefill: "" }), dialog("notify", { message: "m" }), dialog("setTitle", { title: "t" }),
];
for (const locale of ["en", "zh", "ja"]) for (const request of requests) {
  const question = mapper.piDialogQuestion(request as never, locale as never);
  ask("piDialogQuestion", request, locale);
  if (!question) continue;
  const key = question.question, by = (answer: unknown) => ({ answers: { [key]: answer } });
  const first = question.options[0]?.label ?? "typed";
  const answers = [
    undefined, null, 5, {}, { answers: null }, by(first), by(` ${first} `), by("A"), by("B"), by(""), by([]), by([first, "B"]), by([5, "B"]), by(7), { answers: { [key.trim()]: "B" } }, { answers: { other: "A" } },
    { selections: [] }, { selections: null, ...by("B") }, { selections: [{ options: [0] }] }, { selections: [{ options: [1] }], ...by("A") }, { selections: [{ options: [0, 0] }] }, { selections: [{ options: [0, 1] }] }, { selections: [{ options: [9] }] },
    { selections: [{ options: [-1, 1.5, "1", 1] }] }, { selections: [{ text: "free" }] }, { selections: [{ options: [], text: "" }], ...by("label") }, { selections: ["x"] }, { selections: [{ options: "0", text: 5 }] },
  ];
  for (const answer of answers) {
    ask("piDialogResponse", request, question, answer, locale);
    ask("piQuestionSelection", answer);
    ask("piLabelAnswer", answer, key);
  }
}
for (const [title, detail] of [["T", undefined], ["T", ""], ["T", "  "], ["T", " d\n"], ["", "d"]]) ask("piQuestionWithDetail", title, detail);
for (const value of ["", " ", "x", " x ", "\u3000"]) ask("piQuestionText", value, "fallback");
const options = [{ label: "A", value: 1 }, { label: " A", value: 2 }, { label: "B", value: 3 }, { label: "B ", value: 3 }, { label: "", value: 4 }];
for (const answer of ["A", " A", "B", "C", "", " ", "a"]) ask("piLabelValue", options, answer);

// ------------------------------------------------------------ names and paths
for (const id of ["a", "a-b_c.d", "", ".", "..", ".hidden", "-x", "a/b", "a\\b", "a b", "ä", "x".repeat(300), "0193f3c4-7a5b-7c3d-9e8f-001122334455", "a:b", "a\n"]) ask("isSafePiSessionId", id);
const places = ["/synthetic/ws", "/synthetic/ws/", "/synthetic//ws", "/synthetic/./ws", "/synthetic/x/../ws", "/synthetic/WS", "/", "/synthetic/a b/日本", "/synthetic/a:b\\c"];
for (const left of places) { ask("piWorkspaceCwd", left); ask("piNativeSessionDir", left, "/synthetic/agent"); for (const right of places) ask("samePiWorkspace", left, right); }
for (const model of [undefined, "", "a/b", "日本/x"]) for (const effort of [undefined, "", "high"]) ask("piBotDefaultFingerprint", model, effort);
for (const value of ["", "plain", "$HOME", "$$", "a$", "${x}", "!cmd", "!!", "x!y", "日本$"]) ask("escapePiConfigLiteral", value);

// A frame that is passed on as it came is written as "=".
for (const call of calls.filter(call => call.name === "parsePiFrame")) {
  const result = call.result as { kind: string; event?: { type: string; raw?: unknown }; response?: { data?: unknown } };
  if (result.kind !== "event" && result.kind !== "response") continue;
  const raw = JSON.parse(call.args![0] as string);
  if (isDeepStrictEqual(result.event, raw)) result.event = "=" as never;
  else if (result.event && isDeepStrictEqual(result.event.raw, raw)) result.event.raw = "=";
  if (result.response && isDeepStrictEqual(result.response, raw)) result.response = "=" as never;
}
const write = (name: string, value: unknown) => writeFileSync(new URL(name, import.meta.url), `${JSON.stringify(value)}\n`);
write("./pi-calls.json", calls);
// A test's own temporary directory is written as "{ROOT}".
const commands = recorded.filter(call => call.name === "runPiNativeCommand" && !call.stoppedMeanwhile && JSON.stringify(call).length < 40_000);
write("./pi-commands.json", JSON.parse(JSON.stringify(commands).replace(/\/[^"\s]*\/pi-export-name-\w{6}/g, "{ROOT}")));
const counts: Record<string, number> = {};
for (const call of calls) counts[call.name] = (counts[call.name] ?? 0) + 1;
console.log(counts, recorded.filter(call => call.name === "runPiNativeCommand").length);
