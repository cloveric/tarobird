// What the original Bus server writes to a raw socket, for
// crates/bus/tests/server_wire.rs. Run: npx tsx bot-worker/vectors/bus-http.ts
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

import { createBusServer, startBusServer, stopBusServer, type BusTalkHandler } from "../../src/bus/bus-server.js";

/** `[text]` sends, `[null]` closes the sending side, `[number]` waits. A long
 * run of one letter is written as `<x*1000>`. */
type Step = [string | number | null, number?];
const root = mkdtempSync(path.join(tmpdir(), "tb-bus-http-"));
const dirs: Record<string, string> = {};
for (const [name, bus] of Object.entries({ open: { peers: ["peer"], secret: "s\u00e9cret", maxDepth: 2 }, off: undefined })) {
  dirs[name] = path.join(root, name);
  mkdirSync(dirs[name]!);
  writeFileSync(path.join(dirs[name]!, "config.json"), JSON.stringify({ engine: "codex", bus }));
}

const talk = (body: string, headers = "", version = "1.1") => `POST /api/talk HTTP/${version}\r\nHost: x\r\nAuthorization: Bearer s\u00e9cret\r\nContent-Length: ${Buffer.byteLength(body)}\r\n${headers}\r\n${body}`;
const body = (prompt: string, more = {}) => JSON.stringify({ fromInstance: "peer", prompt, depth: 0, ...more });
const get = (rest: string) => `GET ${rest}`;
const health = "GET /api/health HTTP/1.1\r\nHost: x\r\n\r\n";
const chunked = (text: string, headers = "") => `POST /api/talk HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer s\u00e9cret\r\nTransfer-Encoding: chunked\r\n${headers}\r\n${text}`;
const ok = body("echo hi");
const hex = (text: string) => Buffer.byteLength(text).toString(16);
const cases: [string, Step[], string?][] = [
  ["health", [[health]]],
  ["health closes", [[get("/api/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")]]],
  ["health 1.0", [[get("/api/health HTTP/1.0\r\n\r\n")]]],
  ["health 1.0 kept", [[get("/api/health HTTP/1.0\r\nconnection: Keep-Alive\r\n\r\n")]]],
  ["health with a query", [[get("/api/health?x HTTP/1.1\r\nHost: x\r\n\r\n")]]],
  ["health as HEAD", [["HEAD /api/health HTTP/1.1\r\nHost: x\r\n\r\n"]]],
  ["health as POST", [["POST /api/health HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\n\r\nab"], [40], [health]]],
  ["talk as GET", [[get("/api/talk HTTP/1.1\r\nHost: x\r\n\r\n")]]],
  ["absolute url", [[get("http://x/api/health HTTP/1.1\r\nHost: x\r\n\r\n")]]],
  ["two at once", [[health + health]]],
  ["one after the other", [[health], [40], [talk(ok)], [80], [health]]],
  ["byte by byte", [[talk(ok), 1]]],
  ["in halves", [[talk(ok), 90]]],
  ["answer", [[talk(ok)]]],
  ["answer and close", [[talk(ok, "Connection: close\r\n")]]],
  ["answer 1.0", [[talk(ok, "", "1.0")]]],
  ["empty prompt", [[talk(body(""))]]],
  ["not json", [[talk("{")]]],
  ["empty body", [[talk("")]]],
  ["no length", [["POST /api/talk HTTP/1.1\r\nHost: x\r\n\r\n"]]],
  ["unknown key", [[talk(body("echo", { other: 1 }))]]],
  ["broken utf-8", [["POST /api/talk HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer s\u00e9cret\r\nContent-Length: 53\r\n\r\n{\"fromInstance\":\"peer\",\"depth\":0,\"prompt\":\"echo \xff\xfe\xe4!\"}".replace("53", String(`{"fromInstance":"peer","depth":0,"prompt":"echo ...!"}`.length))]]],
  ["no secret", [["POST /api/talk HTTP/1.1\r\nHost: x\r\nContent-Length: " + ok.length + "\r\n\r\n" + ok]]],
  ["wrong secret", [[talk(ok).replace("Bearer s", "Bearer S")]]],
  ["short secret", [[talk(ok).replace("cret\r", "cre\r")]]],
  ["lower case scheme", [[talk(ok).replace("Bearer", "bearer")]]],
  ["first of two secrets", [[talk(ok, "Authorization: Bearer other\r\n")]]],
  ["unknown peer", [[talk(body("echo", { fromInstance: "a\"b" }))]]],
  ["too deep", [[talk(body("echo", { depth: 2 }))]]],
  ["bus off", [[talk(ok)]], "off"],
  ["bus off, wrong secret", [[talk(ok).replace("Bearer s", "Bearer S")]], "off"],
  ["handler fails", [[talk(body("fail now"))]]],
  ["handler answers badly", [[talk(body("invalid"))]]],
  ["handler reports an error", [[talk(body("error"))]]],
  ["slow handler", [[talk(body("sleep"))], [150]]],
  ["client leaves", [[talk(body("hang"))], [60], [null]]],
  ["client leaves with its request", [[talk(body("hang"))], [null]]],
  ["body cut off", [[talk(ok).slice(0, -5)], [null]]],
  ["head cut off", [["POST /api/talk HT"], [null]]],
  ["nothing", [[null]]],
  ["too large", [[talk("x".repeat(300_000))], [80], [health]]],
  ["too large and close", [[talk("x".repeat(262_145), "Connection: close\r\n")]]],
  ["just not too large", [[talk("x".repeat(262_144))]]],
  ["chunks", [[chunked(`${hex(ok)}\r\n${ok}\r\n0\r\n\r\n`)]]],
  ["chunks with extras", [[chunked(`5;a=b\r\n${ok.slice(0, 5)}\r\n${hex(ok.slice(5))}\r\n${ok.slice(5)}\r\n000\r\nX: y\r\n\r\n`), 20], [40], [health]]],
  ["chunks byte by byte", [[chunked(`5\r\n${ok.slice(0, 5)}\r\n${hex(ok.slice(5))}\r\n${ok.slice(5)}\r\n0\r\n\r\n`), 1]]],
  ["chunk size wrong", [[chunked("zz\r\nab\r\n0\r\n\r\n")]]],
  ["chunk end wrong", [[chunked("2\r\nabc\r\n0\r\n\r\n")]]],
  ["chunks too large", [[chunked(`50000\r\n${"x".repeat(0x50000)}\r\n0\r\n\r\n`)], [80], [health]]],
  ["chunks and a length", [["POST /api/talk HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"]]],
  ["other encoding", [["POST /api/talk HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: gzip\r\n\r\nab"]]],
  ["two lengths", [["POST /api/talk HTTP/1.1\r\nHost: x\r\nContent-Length: 2\r\nContent-Length: 2\r\n\r\n{}"]]],
  ["bad length", [["POST /api/talk HTTP/1.1\r\nHost: x\r\nContent-Length: +2\r\n\r\n{}"]]],
  ["empty length", [["POST /api/talk HTTP/1.1\r\nHost: x\r\nContent-Length: \r\n\r\n{}"]]],
  ["expects 100", [[talk(ok, "Expect: 100-continue\r\n")]]],
  ["expects 100 before the body", [[talk(ok, "Expect: 100-Continue\r\n").slice(0, -ok.length)], [40], [ok]]],
  ["expects more", [[talk(ok, "Expect: other\r\n")], [40], [health]]],
  ["expects more and close", [[talk(ok, "Expect: other\r\nConnection: close\r\n")]]],
  ["no host", [["GET /api/health HTTP/1.1\r\n\r\n"]]],
  ["no host, HEAD", [["HEAD /api/health HTTP/1.1\r\n\r\n"]]],
  ["upgrade", [[get("/api/health HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")]]],
  ["tunnel", [["CONNECT x:1 HTTP/1.1\r\nHost: x\r\n\r\n"]]],
  ["no request", [["hello"]]],
  ["no request, whole", [["hello there\r\n\r\n"]]],
  ["lower case method", [["get / HTTP/1.1\r\nHost: x\r\n\r\n"]]],
  ["unknown method", [["FOO / HTTP/1.1\r\nHost: x\r\n\r\n"]]],
  ["known method", [["REPORT /x HTTP/1.1\r\nHost: x\r\n\r\n"]]],
  ["http/2", [["PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n"]]],
  ["version 1.2", [[get("/ HTTP/1.2\r\nHost: x\r\n\r\n")]]],
  ["version 2.0", [[get("/ HTTP/2.0\r\nHost: x\r\n\r\n")]]],
  ["no version", [[get("/\r\nHost: x\r\n\r\n")]]],
  ["line feeds only", [[get("/ HTTP/1.1\nHost: x\n\n")]]],
  ["empty lines first", [["\r\n\r\n" + health]]],
  ["space in a name", [[get("/ HTTP/1.1\r\nHost : x\r\n\r\n")]]],
  ["name without value", [[get("/ HTTP/1.1\r\nHost\r\n\r\n")]]],
  ["continued line", [[get("/ HTTP/1.1\r\nHost: x\r\nA: b\r\n c\r\n\r\n")]]],
  ["control character", [[get("/ HTTP/1.1\r\nHost: x\r\nA: b\x01\r\n\r\n")]]],
  ["large header", [[get(`/ HTTP/1.1\r\nHost: x\r\nA: ${"a".repeat(17_000)}\r\n\r\n`)]]],
  ["large header without end", [[get(`/ HTTP/1.1\r\nHost: x\r\nA: ${"a".repeat(17_000)}`)]]],
  ["header below the limit", [[get(`/ HTTP/1.1\r\nHost: x\r\nA: ${"a".repeat(16_000)}\r\n\r\n`)]]],
  ["options of a connection", [[get("/ HTTP/1.1\r\nHost: x\r\nConnection: foo ,Close\r\n\r\n")]]],
];

const out = [];
for (const [name, steps, where = "open"] of cases) {
  const calls: string[] = [];
  const handler: BusTalkHandler = async (req, context) => {
    calls.push(`start ${req.prompt}`);
    context!.abortSignal!.addEventListener("abort", () => calls.push("aborted"));
    if (req.prompt.startsWith("fail")) throw new Error("boom \u4f60");
    if (req.prompt === "invalid") return { success: true, text: "x", errorCode: "" };
    if (req.prompt === "error") return { success: false, text: "", error: "e", errorCode: "x", retryable: true, durationMs: 1.5 };
    if (req.prompt === "sleep") await sleep(100);
    if (req.prompt === "hang") await new Promise<void>(resolve => { context!.abortSignal!.addEventListener("abort", () => resolve()); });
    return { success: true, text: req.prompt.toUpperCase(), fromInstance: "me" };
  };
  const server = createBusServer("me", dirs[where]!, handler);
  const port = await startBusServer(server, 0);
  const socket = net.connect({ port, host: "127.0.0.1", allowHalfOpen: true });
  const received: Buffer[] = [];
  let closed = false;
  socket.on("data", chunk => received.push(chunk));
  socket.on("end", () => { closed = true; });
  socket.on("close", () => { closed = true; });
  socket.on("error", () => {});
  await new Promise(resolve => { socket.once("connect", resolve); });
  for (const [step, size] of steps) {
    if (typeof step === "number") await sleep(step);
    else if (step === null) socket.end();
    else {
      const bytes = Buffer.from(step, "latin1");
      for (let at = 0; at < bytes.length; at += size ?? bytes.length) {
        socket.write(bytes.subarray(at, at + (size ?? bytes.length)));
        if (size) await sleep(size < 10 ? 0 : 5);
      }
    }
  }
  await sleep(name.includes("large") ? 200 : 100);
  const short = steps.map(([step, size]) => [typeof step === "string" ? step.replace(/([xa])\1{999,}/g, (run: string) => `<${run[0]}*${run.length}>`) : step, ...(size ? [size] : [])]);
  out.push({ name, where, steps: short, received: Buffer.concat(received).toString("latin1").replace(/Date: [^\r]+/g, "Date: <now>").replace(/"pid":\d+/g, '"pid":0'), closed, calls });
  socket.destroy();
  await stopBusServer(server, 0);
}
writeFileSync(path.join(import.meta.dirname, "bus-http.json"), `${JSON.stringify(out, null, 1)}\n`);
rmSync(root, { recursive: true, force: true });
