// Expected results of the stream framing and ACP message checks, for
// crates/engine-kit/tests/frames.rs. Run: npx tsx bot-worker/vectors/kit-frames.ts
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { StringDecoder } from "node:string_decoder";
import { extractGeneratedImagePath, appendUniqueSendImageTag } from "../../src/codex/generated-files.ts";
import { sideAttachmentPrompt } from "../../src/codex/side-attachments.ts";
import { StdoutLineBuffer } from "../../src/codex/stdout-line-buffer.ts";
import { describeLockHolderApp, renderThreadWriterLockDiagnosis } from "../../src/codex/thread-writer-lock.ts";
import { mergeAllowedTurnExtraEnv } from "../../src/codex/turn-env.ts";
import { BoundedJsonlDecoder } from "../../src/runtime/bounded-jsonl-decoder.ts";
import { createUtf8LineDecoder, isValidAcpJsonRpcResponse, parseAcpInitializeCapabilities, readCustomAgentsFile } from "../../src/runtime/custom-acp-agents.ts";

let state = 77;
const random = (below: number) => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return Math.floor(state / 2 ** 32 * below); };
const pick = <T>(list: readonly T[]) => list[random(list.length)]!;

const pieces = ["a", "\n", "\n", "\r\n", "\r", " ", "{\"x\":1}", "汉", "😀", "é", "xxxxxxxxxx", "\u2028", "\0", "\ufeff"].map(text => Buffer.from(text));
const broken = [[0xff], [0xc3], [0xe6, 0xb1], [0xf0, 0x9f, 0x98], [0xed, 0xa0, 0x80], [0x80], [0xc0, 0xaf], [0xf4, 0x90, 0x80, 0x80]].map(bytes => Buffer.from(bytes));
const streams: unknown[] = [];
for (let round = 0; round < 700; round++) {
  const wire = Buffer.concat(Array.from({ length: random(16) }, () => random(9) === 0 ? pick(broken) : pick(pieces)));
  const cuts: number[] = [];
  for (let at = 0; at < wire.length;) { at = Math.min(wire.length, at + 1 + random(round % 3 ? 5 : 40)); cuts.push(at); }
  const chunks = cuts.map((end, index) => wire.subarray(cuts[index - 1] ?? 0, end));
  const text = new StringDecoder("utf8"), texts = chunks.map(chunk => text.write(chunk));
  texts.push(text.end());
  const max = pick([4, 8, 12, 20, 1000]), decoder = new BoundedJsonlDecoder(max, () => new Error("overflow")), frames: unknown[] = [];
  let failed = false;
  // A caller stops at the first overflow; the records before it are delivered.
  for (const chunk of [...chunks, undefined]) {
    const records: string[] = [];
    try { for (const record of chunk ? decoder.records(chunk) : decoder.end()) records.push(record); } catch { failed = true; }
    frames.push([records, failed]);
    if (failed) break;
  }
  const lines = new StdoutLineBuffer(value => value.startsWith("{\"")), buffered = texts.map(value => { const done = lines.push(value); return [done, lines.pendingLength, lines.hasStructuredPrefix()]; });
  const utf8 = createUtf8LineDecoder(), utf8Lines = [...chunks.map(chunk => utf8.push(chunk)), utf8.flush()];
  streams.push([wire.toString("hex"), cuts, texts, max, frames, buffered, lines.takePending(), utf8Lines]);
}

const messages = [{}, { jsonrpc: "2.0" }, { jsonrpc: "2.0", result: null }, { jsonrpc: "2.0", result: 1, error: null }, { jsonrpc: "2.0", error: null }, { jsonrpc: "2.0", error: { code: 1, message: "m" } }, { jsonrpc: "2.0", error: { code: 1.5, message: "m" } }, { jsonrpc: "2.0", error: { code: -32000 } }, { jsonrpc: "2.0", error: { code: 1e21, message: "" } }, { jsonrpc: "2.0", error: [] }, { jsonrpc: "1.0", result: {} }, { jsonrpc: "2.0", error: { code: "1", message: "m" } }].map(message => [message, isValidAcpJsonRpcResponse(message)]);
const initialized = [
  {}, { protocolVersion: 1 }, { protocolVersion: 2 }, { protocolVersion: "1" }, { protocolVersion: 1.0, agentCapabilities: null, agentInfo: null },
  { protocolVersion: 1, agentCapabilities: { loadSession: true, toolApprovals: true, models: [" a ", "", { id: "b", label: " B " }, { modelId: "c", name: "" }, { id: 3, modelId: "d" }, { id: " " }, 7, null], sessionCapabilities: { list: {} }, promptCapabilities: { image: true, audio: 1, embeddedContext: true } }, agentInfo: { name: " n ", title: "t".repeat(200), version: "v".repeat(70) } },
  { protocolVersion: 1, agentCapabilities: { permissionCapabilities: { requestPermission: true }, modelSelection: true, sessionCapabilities: { list: null } }, models: ["x"], agentInfo: { name: "  ", version: 3 } },
  { protocolVersion: 1, agentCapabilities: { sessionCapabilities: { list: true } }, models: Array.from({ length: 200 }, (_, index) => `m${index}`) },
  { protocolVersion: 1, agentCapabilities: [], models: { a: 1 }, agentInfo: "x" }, { protocolVersion: 1, models: ["x".repeat(600)] }, { protocolVersion: 1, agentInfo: { name: "😀".repeat(100) } },
].map(result => { try { return [result, parseAcpInitializeCapabilities(result), null]; } catch (error) { return [result, null, (error as Error).name]; } });

const agent = { id: "agent-1", name: "Example", protocol: "acp-stdio", executable: "/opt/example", args: ["--stdio"], verifiedAt: null, capabilities: null };
const directory = mkdtempSync(path.join(tmpdir(), "tb-kit-agents-"));
const files = [undefined, "", "{}", "[]", { version: 1, agents: [] }, { version: 1, agents: [agent] }, { version: 2, agents: [] }, { version: 1, agents: [{ ...agent, name: " padded " }, { ...agent, id: "agent-2", cwd: " /tmp ", verifiedAt: 5, capabilities: initialized[1]![1] }], receipt: { requestId: "r", revision: "v" } },
  { version: 1, agents: [{ ...agent, extra: 1 }] }, { version: 1, agents: [{ ...agent, name: "" }] }, { version: 1, agents: [{ ...agent, id: "bad id/" }] }, { version: 1, agents: [{ ...agent, args: Array(33).fill("a") }] }, { version: 1, agents: [{ ...agent, executable: "relative\u0000" }] }, { version: 1, agents: [{ ...agent, verifiedAt: -1 }] }, { version: 1, agents: [], receipt: { requestId: 1 } }].map(content => {
  const file = path.join(directory, "custom-agents.json");
  if (content !== undefined) writeFileSync(file, typeof content === "string" ? content : JSON.stringify(content));
  try { return [content ?? null, content === undefined, readCustomAgentsFile(directory), null]; } catch (error) { return [content, false, null, [(error as Error).name, (error as Error).message]]; }
});
const agentFile = (() => { try { readFileSync(path.join(directory, "custom-agents.json")); return true; } catch { return false; } })();
rmSync(directory, { recursive: true, force: true });
if (!agentFile) throw new Error("the file of custom agents has another name");

const attachment = { id: "1", name: "a.txt", path: "/tmp/a.txt", mime: "text/plain", kind: "text", size: 10, text: "body\nline" };
const attachments = [[], [attachment], [{ ...attachment, partial: true }, { ...attachment, kind: "image", mime: "image/png", size: 2048, text: undefined }, { ...attachment, kind: "binary", mime: "application/pdf", size: 1572864, text: undefined }], [{ ...attachment, text: undefined, size: 1023 }], ...[1024, 1535, 1536, 1048575, 1048576, 1101005, 1153434, 0].map(size => [{ ...attachment, size }])];
const prompts = attachments.flatMap(list => ["", " \n", "Question?"].flatMap(text => [{ paths: true, native: [] }, { paths: false, native: ["image"] }, { paths: false, native: ["image", "text"] }, { paths: true, native: ["binary"] }].map(mode => {
  const prompt = sideAttachmentPrompt(text, list as never, mode as never), fence = /<<<attachment-1-([0-9a-f]{12})/.exec(prompt)?.[1] ?? "0".repeat(12);
  return [text, list, mode, fence, prompt];
})));

const images = [null, "x", {}, { savedPath: "/a.png" }, { saved_path: "/b.png" }, { savedPath: " ", saved_path: "/b.png" }, { path: "/c.png" }, { result: { savedPath: "/d.png" } }, { savedPath: 3 }, { item: { saved_path: "/e.png" } }, { savedPath: "" }].map(value => [value, extractGeneratedImagePath(value as never) ?? null]);
const tags = [["", "/a.png"], ["text", "/a.png"], ["text\n", "/a.png"], ["see [send-image:/a.png]", "/a.png"], ["[send-image:/a.png", "/a.png"], ["  ", "/a b.png"]].map(([text, file]) => [text, file, appendUniqueSendImageTag(text!, file!)]);
const commands = ["/Applications/ChatGPT.app/Contents/x codex app-server", "/Applications/Codex.app/x", "Codex (Service)", "node /opt/bin/codex app-server", "codex exec", "codexx", "/usr/bin/vim notes", "CODEX\nAPP-SERVER", ""].map(command => [command, describeLockHolderApp(command) ?? null]);
const holders = [null, { pid: 5, isOwnChild: true }, { pid: 6, isOwnChild: false }, { pid: 7, isOwnChild: false, appLabel: describeLockHolderApp("codex exec"), command: "codex exec" }].map(holder => [holder, renderThreadWriterLockDiagnosis(holder as never)]);
const turnEnvs = [undefined, {}, { PATH: "/new", CCTB_SEND_URL: "u", OTHER: "x", CCTB_CRON_URL: "y", TAROBOT_ACTIVE_TURN: "" }, { path: "/x", TAROBOT_MESSAGE_ID: "m" }].map(extra => { const base = { A: "1", PATH: "/old", CCTB_CRON_TOKEN: "t", CCTB_SEND_TOKEN: "old" }; return [base, extra ?? null, Object.entries(mergeAllowedTurnExtraEnv(base, extra as never))]; });

writeFileSync(new URL("./kit-frames.json", import.meta.url), JSON.stringify({ streams, messages, initialized, files, prompts, images, tags, commands, holders, turnEnvs }) + "\n");
console.log({ streams: streams.length, overflows: streams.filter(row => (row as unknown[][])[4]!.some(frame => (frame as unknown[])[1])).length, files: files.map(row => row[3] ? "x" : "ok").join() });
