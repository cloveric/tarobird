// What the original OMP engine makes of synthetic input: its pure functions,
// and complete runs of the adapter against a scripted process (the scenarios
// of omp-scenarios.ts). For crates/engine-omp/tests/vectors.rs.
// Run: npx tsx bot-worker/vectors/omp.ts
import { EventEmitter } from "node:events";
import { mkdir, mkdtemp, readdir, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { writeFileSync } from "node:fs";
import { connect, type Socket } from "node:net";
import { randomUUID } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import type { AppPlatformTools, CodexUserMessageInput } from "../../src/codex/adapter.js";
import { openOmpBridgeEndpoint } from "../../src/codex/omp-bridge-host.js";
import { parseOmpFormRequest } from "../../src/codex/omp-form.js";
import { mapOmpGoalStatus, OmpRpcAdapter, unwrapOmpGoal } from "../../src/codex/omp-rpc-adapter.js";
import { OmpRpcCommandError, OmpStartupError } from "../../src/codex/omp-rpc-client.js";
import { encodeOmpRecord, ompExtensionUiNeedsResponse, OmpFrameDecoder, OmpFrameError, OmpProtocolVersionError, selectOmpProtocolVersion } from "../../src/codex/omp-rpc-protocol.js";
import { OmpSessionStore, readOmpSessionHeader, sanitizeOmpDirSegment } from "../../src/codex/omp-session-store.js";
import { classifyFailure, renderEngineSettingsError } from "../../src/runtime/error-classification.js";
import scenarios, { type Decision, type Frame, type Json, type Reaction, type Scenario } from "./omp-scenarios.js";

// Every process here is a fake; nothing real can be found or started.
process.env.PATH = "/nonexistent";

const failure = (error: unknown): Json => {
  const { name, message, code } = error as Error & { code?: string };
  const usage = Object.getOwnPropertySymbols(error as object).map(key => (error as Record<symbol, Json>)[key]).find(value => value && typeof value === "object");
  return { name, message, category: classifyFailure(error), ...(code === undefined ? {} : { code }), ...(usage ? { usage } : {}) };
};
const attempt = (work: () => unknown): Json => {
  try { return { ok: work() as Json }; } catch (error) { return { error: failure(error) }; }
};

// The pure functions.
const control = (tag: string) => `<form>${tag}</form>`;
const formPages = [
  "", "no markup", "<form></form>", "<p>Only text</p>", control("<input name=a>"), control("<input>"), control("<input id=i>"), control("<input id=i name=n>"), control("<input name=''>"), control("<input name=' '>"),
  ...["text", "TEXT", "email", "password", "number", "checkbox", "radio", "hidden", "submit", "button", "reset", "image", "file", "date", "range", ""].flatMap(type => [control(`<input type="${type}" name=n>`), control(`<label>Title <input type="${type}" name=n value=v placeholder=p required></label>`), control(`<input type="${type}" name=n checked disabled>`)]),
  control("<label for=a>First &amp; last</label><input id=a name=n><label for=b>Second</label>"), control("<label for=late>Late</label><textarea id=late>  old\n text </textarea>"), control("<textarea name=t required placeholder='Say &lt;it&gt;'>a<b>b</b></textarea>"),
  control("<label>Size<select name=s><option>S</option><option value=m selected>Medium </option><option value=''>None</option><option disabled value=x>X</option></select></label>"), control("<select name=s multiple required><optgroup label=G><option value=1>One<option value=2>Two</optgroup></select>"), control("<select name=s></select>"),
  control("<fieldset><legend>Colour</legend><label><input type=radio name=c value=r checked>Red</label><label><input type=radio name=c value=g>Green</label></fieldset>"), control("<fieldset><legend>Pick</legend><input type=checkbox name=c id=x value=1><label for=x>One</label><input type=checkbox name=c id=y><label for=y>Two</label></fieldset>"),
  control("<p>Two things.</p><fieldset><legend>Where</legend><p>One needs a server.</p><label><input type=radio name=s value=a> A</label><label><input type=radio name=s value=b> B</label><p>How long?</p><input name=d></fieldset><fieldset><legend>Terms</legend><label><input type=checkbox name=ok> I agree</label></fieldset>"),
  control("<input type=radio name=c value=a> A <input type=radio name=c value=b> B"), control("<input type=checkbox name=solo>"), control("<label><input type=checkbox name=solo value=yes> I agree</label>"), control("<fieldset><legend>Outer</legend><fieldset><legend>Inner</legend><input name=in></fieldset><input name=out></fieldset><input name=free>"),
  control("<h2>Head</h2><p>Explain</p><input name=q aria-label='Spoken'>"), control("<input name=q title=Tip>"), control("<label>Unclosed <input name=u"), control("<LABEL FOR=A>Upper</LABEL><INPUT ID=A NAME=A TYPE=Number VALUE=5>"), control("<script>var a='<input name=no>'</script><!-- <input name=no> --><input name=yes>"), control("<label>汉字 &#x1F600; &nbsp;<input name=uni value='&quot;x&quot;'></label>"), control("<input name=same><input name=same>"), control("<button name=b>Go</button><output name=o></output>"), "<input name=outside><label>Outside <select name=o><option>1</select></label>",
  // The text around the fields, what is picked before, decks and tables.
  "<p>before</p><form><p>in</p><input name=a></form><p>after</p><form><input name=b></form>", control("<input type=checkbox name=a value=1 checked> One <p>Between</p><input type=checkbox name=a value=2> Two <h3>Next</h3><textarea name=t>\n\nkeep </textarea><p>Last<br>  words </p>"),
  control("<fieldset><legend>Extras</legend><label><input type=checkbox name=t> Tests</label><label><input type=checkbox name=d> Docs</label></fieldset><fieldset><p>Untitled</p><label><input type=radio name=x value=1>Other: mine</label><label><input type=radio name=x value=2 disabled>B</label></fieldset>"),
  control("<input type=radio name=r value=1><p>Why?</p><input name=why><input type=radio name=r value=2><p>Then</p>"), control("<input type=radio name=n value=1><input type=radio name=n value=2><input name=n placeholder='or your own'>"), control("<select name=s><option value=''></option><option disabled selected>X</option></select><select name=m multiple><option value=1 selected>One</select>"),
  control("<ol><li>First <code>x</code></li><li></li><li>Second</li></ol><ul><li><label><input type=checkbox name=l value=1>In a list</label></li></ul><pre class=mermaid>\ngraph TD\nA--&gt;B\n</pre><pre>a ``` b</pre><img src=x.png alt=' A  picture '><svg><title>no</title><text>no</text></svg><input name=q>"),
  control("<table><tr></tr><tr><td>a|b</td><td>2<br>3</td></tr></table><table></table><table><thead><tr><th>Pick</th><th>Store</th></tr></thead><tr><td><input type=radio name=s value=1></td><td>SQL</td><td>slow</td></tr><tr><td><label><input type=radio name=s value=2> Redis</label></td><td>Redis</td></tr><tr><td><input type=radio name=s value=3></td></tr></table>"),
  control("<table><tr><th>Item</th><th>Yes</th><th>No</th></tr><tr><td>Leak</td><td><input type=radio name=l value=y></td><td><input type=radio name=l value=n aria-label=Never></td></tr><tr><td>Note</td><td colspan=2><input name=note title=ignored></td></tr></table>"),
  control("<p>Fix?</p><booldeck yes=' Fix ' no=''><card name=a><h4>Leak</h4><p>Two<br>lines</p><ul><li>x</li></ul><input name=no></card><card name=b yes=Now no=Later><img src=b alt=Badge></card><card><p>nameless</p></card><card name=c><booldeck><card name=d><p>Inner</p></card></booldeck></card></booldeck><p>Thanks</p>"), "<card name=loose><p>Text</p></card><input name=__proto__x>",
];
const formFields: Json[] = [
  [], [null], ["x"], [{}], [{ name: "" }], [{ name: " a " }], ...["text", "Radio", "CHECKBOX", "multi", "multiselect", "select", "textarea", "multiline", "number", "other", ""].flatMap((type): Json[] => [[{ name: "n", type }], [{ name: "n", type, label: " L ", options: ["x", { label: "Y" }, { label: "Z", value: "z", description: "last" }, { label: "W", value: "", description: "" }] }]]),
  [{ name: "n", label: "", placeholder: "", value: "" }], [{ name: "n", label: " ", placeholder: "p", value: "v", required: false }], [{ name: "n", required: true }, { name: "n" }, { name: " " }],
];
const forms = [...formPages.flatMap(html => [{ html }, { html, title: "T" }]), ...formFields.map(fields => ({ fields })), { fields: [{ name: " " }], html: control("<input name=fallback>") }, { fields: "x", html: control("<input name=x>") }, {}]
  .map(request => ({ request, out: attempt(() => parseOmpFormRequest(request as never)) }));

const protocolVersions: Json[] = [1, 2, 3, 0, 1.5, "2", null], lists: Json[] = [[], [1], [2], [1, 2], [2, 3], [3], ["2"], [1.5, 2], [null], "x"];
const limits: Json[] = [0, 1, 2, -5, 1.5, 4096, 1e9, 1e300, "x", null];
const versions = [
  {}, ...protocolVersions.map(protocolVersion => ({ protocolVersion })), ...protocolVersions.slice(0, 4).flatMap(protocolVersion => lists.map(supportedProtocolVersions => ({ protocolVersion, supportedProtocolVersions }))), ...lists.map(supportedProtocolVersions => ({ supportedProtocolVersions })),
  ...limits.flatMap(limit => [{ protocolVersion: 2, maxFrameBytes: limit }, { protocolVersion: 1, maxReassembledFrameBytes: limit }]),
].map(ready => ({ ready, out: attempt(() => selectOmpProtocolVersion(ready as never)) }));

const part = (index: Json, data: string, more: Record<string, Json> = {}): Json => ({ type: "rpc_chunk", chunkId: "c", index, count: 2, byteLength: 20, data: Buffer.from(data).toString("base64"), ...more });
const line = (value: Json) => `${JSON.stringify(value)}\n`;
const wires: Array<{ max?: number; wire: string[] }> = [
  { wire: [""] }, { wire: ["\n\n \n"] }, { wire: ["{\n", "x\n", "[]\n", "null\n", "1\n", '{"a":1}\n', '{"type":1}\n', '{"type":"x"}\n'] }, { wire: ['{"type":"a"}\r\n{"type":"b"}'] }, { wire: ['{"ty', 'pe":"汉', '字"}\n{"type":"b"}\n{"ty'] }, { wire: ["\ufeff{\"type\":\"a\"}\n"] },
  { wire: [line({ type: "ready", protocolVersion: 1, maxFrameBytes: 40 }), line({ type: "x", text: "y".repeat(40) }), line({ type: "after" })] }, { wire: [line({ type: "ready", maxFrameBytes: 60 }), line({ type: "ready", maxFrameBytes: 5 }), line({ type: "x", text: "y".repeat(20) })] }, { wire: [line({ type: "ready", maxFrameBytes: 30 }), "z".repeat(20), "z".repeat(20), line({ type: "after" })] },
  { wire: [line(part(0, '{"type":"a",')), line(part(1, '"b":123}'))] }, { wire: [line(part(0, '{"type":"a",')), line(part(1, '"b":12}'))] }, { wire: [line(part(0, '{"type":"a",')), line(part(1, '"b":12345}'))] }, { wire: [line(part(0, '{"type":"a",')), line({ type: "x" }), line({ type: "y" })] }, { wire: [line(part(0, '{"type":"a",')), line(part(0, "x"))] }, { wire: [line(part(1, "x"))] }, { wire: [line(part(0, "x"))] },
  ...[{ chunkId: "" }, { chunkId: 5 }, { index: 0.5 }, { index: "0" }, { count: 0 }, { count: 1.5 }, { byteLength: -1 }, { byteLength: "x" }, { data: 5 }, { data: null }].map(more => ({ wire: [line(part(0, "x", more)), line({ type: "next" })] })), { max: 10, wire: [line(part(0, "x"))] }, { max: 0, wire: [line(part(0, "x"))] }, { max: 20, wire: [line(part(0, "x"))] },
  ...[{ chunkId: "d" }, { count: 3 }, { byteLength: 21 }].map(more => ({ wire: [line(part(0, "x")), line(part(1, "y", more)), line({ type: "next" })] })),
  ...["[]", "null", "5", '{"type":5}', "{}", "{", '"text"', "\u00ff"].map(text => ({ wire: [line(part(0, text, { count: 1, byteLength: Buffer.byteLength(text) })), line({ type: "next" })] })), { wire: [line(part(0, "", { count: 1, byteLength: 2, data: "//4=" }))] }, { wire: [line(part(0, "", { count: 1, byteLength: 0 }))] },
];
const decoder = wires.map(({ max, wire }) => {
  const reader = new OmpFrameDecoder();
  if (max !== undefined) reader.setMaxReassembledBytes(max);
  // Which parser complains, and how, is not part of the contract.
  const plain = (out: Json): Json => {
    const error = (out as { error?: { name: string; message: string } }).error;
    return error && error.name !== "OmpFrameError" ? { error: { name: error.name } } : out;
  };
  return { max: max ?? null, wire, out: [...wire.map(text => plain(attempt(() => reader.push(Buffer.from(text))))), plain(attempt(() => reader.end()))] };
});
const encoded = [{}, { type: "x", text: "汉\u2028\ud83d\ude00\n\"\\/\u0001" }, { type: "x", n: 1e21, z: -0, f: 1.50, nested: { b: [null, true], a: {} } }].map(record => ({ record, out: encodeOmpRecord(record) }));
const methods = ["confirm", "input", "editor", "select", "ask", "form", "cancel", "notify", "setStatus", "setWidget", "setTitle", "set_editor_text", "open_url", "wizard", ""].map(method => ({ method, out: ompExtensionUiNeedsResponse(method) }));

const statuses = ["active", "running", "paused", "blocked", "usageLimited", "usage_limited", "usage-limited", "budgetLimited", "budget_limited", "budget-limited", "complete", "completed", "done", "dropped", "cancelled", "canceled", "Active", "", "odd"];
const goalStatuses = [...statuses.map(status => ({ status, out: mapOmpGoalStatus(status) })), { status: null, out: mapOmpGoalStatus(undefined) }];
const record = { objective: "O", status: "active" }, nested = { goal: { objective: "N", status: "paused" }, tokensUsed: 5 };
const rawGoals: Json[] = [null, "x", 5, [], {}, record, nested, { goal: null }, { goal: record, enabled: false, reason: "why" }, { goal: record, enabled: "no", reason: 5 }, { goal: record, objective: "both" }, { objective: 5 }, { enabled: true }];
const rawStates: Json[] = [null, {}, { goal: record }, { goal: null, enabled: true }, { enabled: false, reason: "state" }, { goal: record, enabled: false }];
const goals = rawGoals.flatMap(goal => rawStates.map(state => ({ goal, state, out: attempt(() => unwrapOmpGoal(goal as never, state as never)) })));
const segments = ["", "s", "a/b\\c", "..", ".", "汉字😀", "x".repeat(120), "汉".repeat(97), "a b\nc", "omp_12-3.x"].map(id => ({ id, out: sanitizeOmpDirSegment(id) }));

// What the Bot makes of the engine's errors.
const shown = (error: Error): Json => ({ ...failure(error) as object, en: renderEngineSettingsError(error, "en"), zh: renderEngineSettingsError(error, "zh") });
const codes = ["cost_cap", "budget_exceeded", "quota_exceeded", "no_model", "no-model", "model_unavailable", "model-unavailable", "invalid_model", "invalid_thinking_level", "goal_continuation_disabled", "auth", "unauthorized", "unauthenticated", "rate_limit", "rate_limited", "session_busy", "busy", "compacting", "entry_not_found", "NO_MODEL", ""];
const failures = [
  ...["Unsupported omp protocol version 99", ""].map(message => ({ kind: "version", message, out: shown(new OmpProtocolVersionError(message, 99, [1, 2])) })), ...["RPC frame exceeded 67108864 bytes", "x"].map(message => ({ kind: "frame", message, out: shown(new OmpFrameError(message)) })), ...["omp executable was not found", "omp did not become ready"].map(message => ({ kind: "startup", message, out: shown(new OmpStartupError(message, "spawn")) })),
  ...[undefined, ...codes].flatMap(code => [undefined, 401, 429].map(httpStatus => ({ kind: "command", message: "Synthetic", code: code ?? null, httpStatus: httpStatus ?? null, out: shown(new OmpRpcCommandError("prompt", "Synthetic", code, { httpStatus })) }))),
  ...[400, 402, 403, 404, 408, 500, 502, 503, 529].map(httpStatus => ({ kind: "command", message: "Synthetic", code: null, httpStatus, out: shown(new OmpRpcCommandError("prompt", "Synthetic", undefined, { httpStatus })) })),
  ...["rate limit reached", "Insufficient credits", "Not logged in", "overloaded_error", "context length exceeded"].map(message => ({ kind: "command", message, code: null, httpStatus: null, out: shown(new OmpRpcCommandError("prompt", message)) })),
];

// The store.
const names = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g;
const temporary = async () => realpath(await mkdtemp(path.join(os.tmpdir(), "omp-vectors-")));
const place = <T extends Json | undefined>(value: T, folder: string): T => value === undefined ? value : JSON.parse(JSON.stringify(value).replaceAll("$dir", folder)) as T;
const put = async (folder: string, name: string, content: string) => {
  await mkdir(path.dirname(path.join(folder, name)), { recursive: true });
  await writeFile(path.join(folder, name), content.replaceAll("$dir", folder));
};
const headers = await (async () => {
  const folder = await temporary();
  const named = (title: Json) => JSON.stringify({ type: "title", v: 1, title, pad: "  " });
  const titled = ['{"type":"session","id":"a","cwd":"/x"}\n', "", "\n", '{"type":"title","title":"again"}\n{"type":"session","id":"a"}\n'].map(rest => `${named(" Name ")}\n${rest}`);
  const lines = [...titled, named("alone"), ...["", " ", 5, null, "汉".repeat(250)].map(title => `${named(title)}\n{"type":"session","id":"a"}`), `${named("x".repeat(66_000))}\n{"type":"session","id":"a"}\n`, "", "\n", "{}\n", "x\n", "null\n", '"session"\n', '{"type":"session"}\n', '{"type":"session","id":""}\n', '{"type":"session","id":5}\n', '{"type":"other","id":"a"}\n', '{"type":"session","id":"a"}', '{"type":"session","id":"a","cwd":" /x ","timestamp":"t","parentSession":"p"}\nmore', '{"type":"session","id":"a","cwd":" ","timestamp":5,"parentSession":null}\r\n', '\n{"type":"session","id":"a"}\n', `{"type":"session","id":"a","cwd":"/${"x".repeat(70_000)}"}\n`];
  const out = [];
  for (const [index, text] of lines.entries()) {
    await writeFile(path.join(folder, `${index}`), text);
    out.push({ text, out: await readOmpSessionHeader(path.join(folder, `${index}`)) ?? null });
  }
  await rm(folder, { recursive: true });
  return out;
})();
const storeFiles: Json[] = ["", "{", "null", "[]", "{}", '{"version":1,"sessions":[]}', '{"version":1,"sessions":null}', '{"version":7,"other":1,"sessions":{"a":null,"b":[],"c":"x","d":{},"e":{"sessionFile":" ","cwd":"","title":" ","external":false,"serviceTier":"fast","touchedAt":"1"},"f":{"sessionFile":" /x ","cwd":" /y ","title":" t ","external":true,"serviceTier":"flex","touchedAt":5,"extra":1}}}'];
const stores = await Promise.all(storeFiles.map(async text => {
  const folder = await temporary();
  await put(folder, "omp/state.json", text as string);
  const store = new OmpSessionStore({ stateDir: folder, childEnv: { OMP_CONFIG_DIR: path.join(folder, "home") } });
  const records: Record<string, Json> = {};
  for (const id of ["a", "d", "e", "f", "missing"]) records[id] = (await store.getRecord(id) ?? null) as Json;
  await store.setRecord("new", { cwd: "/w", title: "汉字 😀 \u2028", external: false });
  await store.setRecord("f", { title: "changed" });
  await store.setServiceTier(["f", "tier"], "priority");
  await store.setServiceTier(["d"], undefined);
  const written = await readFile(path.join(folder, "omp/state.json"), "utf8");
  await rm(folder, { recursive: true });
  return { text, records, written: written.replace(/"touchedAt": \d{12,}/g, '"touchedAt": 0') };
}));

// The adapter.
class FakeOmp extends EventEmitter {
  static last = 1_000_051_514;
  readonly stdin = new PassThrough();
  readonly stdout = new PassThrough();
  readonly stderr = new PassThrough();
  readonly pid = ++FakeOmp.last;
  exitCode: number | null = null;
  /** The session file it has open, for a scenario with `files`. */
  file = "";
  readonly received: Array<Record<string, Json>> = [];

  constructor(onCommand: (command: Record<string, Json>, omp: FakeOmp) => void) {
    super();
    let rest = "";
    this.stdin.on("data", (chunk: Buffer) => {
      const parts = (rest + chunk.toString("utf8")).split("\n");
      rest = parts.pop()!;
      for (const text of parts) {
        const command = JSON.parse(text) as Record<string, Json>;
        this.received.push(command);
        onCommand(command, this);
      }
    });
    this.stdin.on("end", () => this.exit(0));
  }
  send(frames: Json[]): void {
    if (frames.length) this.stdout.write(frames.map(frame => `${JSON.stringify(frame)}\n`).join(""));
  }
  exit(code: number): void {
    if (this.exitCode !== null) return;
    this.exitCode = code;
    this.emit("exit", code, null);
    this.emit("close", code, null);
  }
  kill = () => { this.exit(0); return true; };
}

/** The wire of the approval bridge as the extension inside OMP sees it. */
class FakeExtension {
  readonly received: Json[] = [];
  readonly asked = new Map<string, string>();
  private readonly waiting = new Map<string, (frame: Json) => void>();
  private readonly socket: Socket;

  constructor(endpoint: string, token: string, terminalCommands?: string[]) {
    this.socket = connect(endpoint).on("error", () => {});
    let rest = "";
    this.socket.on("data", chunk => {
      const lines = (rest + chunk.toString("utf8")).split("\n");
      rest = lines.pop()!;
      for (const text of lines) {
        const { id, ...frame } = JSON.parse(text) as Record<string, Json> & { id: string };
        if (frame.type !== "response") this.received.push(frame);
        if (frame.type === "response") this.waiting.get(id)?.(frame);
        if (frame.type === "request") this.write({ v: 1, type: "response", id, result: frame.method === "terminal_commands" ? { names: terminalCommands } : { gate: (frame.payload as { gate: boolean }).gate } });
      }
    });
    void this.request("", "hello", { token, protocol: 1 }).then(frame => { this.received.push(frame as Json); });
  }
  private write(frame: Json): void { this.socket.write(`${JSON.stringify(frame)}\n`); }
  request(name: string, method: string, payload: Json): Promise<unknown> {
    const id = randomUUID();
    this.asked.set(name, id);
    return new Promise(resolve => {
      this.waiting.set(id, resolve);
      this.write({ v: 1, type: "request", id, method, payload });
    });
  }
  withdraw(name: string): void { this.write({ v: 1, type: "cancel", id: this.asked.get(name)! }); }
  hangUp(): void { this.socket.destroy(); }
}

const defaultState = {
  model: { id: "claude-sonnet-4-6", name: "Claude Sonnet 4.6", provider: "anthropic", reasoning: true, input: ["text"], contextWindow: 200000, maxTokens: 16384 },
  thinkingLevel: "medium", isStreaming: false, isCompacting: false, isSettled: true, hasPendingAsyncWork: false, steeringMode: "one-at-a-time", followUpMode: "one-at-a-time", interruptMode: "immediate",
  sessionId: "omp-sess-1", sessionFile: "/tmp/omp-sess-1.jsonl", autoCompactionEnabled: true, messageCount: 0, pendingMessageCount: 0,
};
const sleep = (ms: number) => new Promise<void>(resolve => { setTimeout(resolve, ms); });

async function play(scenario: Scenario): Promise<Json> {
  const folder = await temporary();
  const extensions: FakeExtension[] = [], secrets: Array<[string, string]> = [];
  const processes: FakeOmp[] = [], starts: Json[] = [], seen = new Map<string, number>();
  const approvals: Json[] = [], toolCalls: Json[] = [], registered: string[] = [];
  const events: Record<string, Json[]> = {}, outcomes: Record<string, Json[]> = {}, results: Record<string, Json> = {}, deltas: Record<string, string[]> = {};
  const running = new Map<string, Promise<void>>(), stops = new Map<string, AbortController>();
  let prompt = "", state: { [key: string]: Json } = { ...defaultState, ...scenario.state }, entries: Json = scenario.entries ?? { entries: [], leafId: null };
  const fill = (value: Json, id = ""): Json => JSON.parse(JSON.stringify(value).replaceAll('"$id"', JSON.stringify(id)).replaceAll('"$prompt"', JSON.stringify(prompt)).replaceAll("$dir", folder)) as Json;

  const onCommand = (command: Record<string, Json>, omp: FakeOmp) => {
    const type = command.type as string, id = command.id as string, index = seen.get(type) ?? 0;
    seen.set(type, index + 1);
    if (type === "prompt") prompt = id;
    if (type === "extension_ui_response" || type === "host_tool_result" || type === "host_tool_update") return;
    const script = scenario.script?.[type];
    const reaction: Reaction = (Array.isArray(script) ? script[Math.min(index, script.length - 1)] : script) ?? {};
    if (type === "switch_session" || type === "open_session") {
      const file = type === "switch_session" ? command.sessionPath as string : `${command.sessionDir as string}/new.jsonl`;
      omp.file = processes.some(other => other !== omp && other.exitCode === null && other.file === file) ? `${file}.copy` : file;
    }
    const data = type === "get_state" ? { ...state, ...(scenario.files ? { sessionFile: omp.file } : {}), ...(reaction.data as object | undefined) }
      : reaction.data !== undefined ? reaction.data
      : type === "get_available_commands" ? { commands: [] } : type === "get_entries" ? entries : type === "negotiate_protocol" ? { protocolVersion: 2 } : {};
    const answer = { id, type: "response", command: type, success: !reaction.error, ...(reaction.error ? { error: reaction.error[0], ...(reaction.error[1] ? { code: reaction.error[1] } : {}) } : reaction.empty ? {} : { data }) };
    omp.send([...(reaction.before ?? []), ...(reaction.silent ? [] : [answer as Json]), ...(reaction.after ?? []) as Json[]].map(frame => fill(frame as Json, id)));
    state = { ...state, ...reaction.now?.state };
    entries = reaction.now?.entries ?? entries;
    if (reaction.exit !== undefined) setTimeout(() => omp.exit(reaction.exit!), 5);
  };

  const decide = (decisions: Decision[]): CodexUserMessageInput["onApprovalRequest"] => async request => {
    const { abortSignal, ...rest } = request;
    approvals.push(rest as Json);
    const decision = decisions.shift() ?? { deny: true };
    if ("fail" in decision) throw new Error("synthetic failure");
    if ("wait" in decision) {
      await new Promise<void>(resolve => { if (abortSignal!.aborted) resolve(); else abortSignal!.addEventListener("abort", () => resolve(), { once: true }); });
      return { behavior: "deny" };
    }
    if ("deny" in decision) return { behavior: "deny" };
    return { behavior: "allow", scope: decision.session ? "session" : "once", ...("input" in decision ? { updatedInput: decision.input } : {}) } as never;
  };
  const tools = (list: string[]): AppPlatformTools => ({
    definitions: list.map(name => ({ name, description: `Tool ${name}`, inputSchema: { type: "object", properties: {} } })),
    instructions: "Use the App's tools.",
    isRegistered: async () => false,
    register: async sessionId => { registered.push(sessionId); },
    call: async ({ abortSignal, onActivity, ...call }) => {
      toolCalls.push(call as Json);
      onActivity?.();
      if (call.name === "ok") return { text: `ok ${JSON.stringify(call.arguments)}` };
      if (call.name === "error") return { text: "bad", isError: true };
      if (call.name !== "wait") throw new Error(`${call.name} failed`);
      await new Promise<void>(resolve => { abortSignal.addEventListener("abort", () => resolve(), { once: true }); });
      return { text: "stopped" };
    },
  });
  const listen = (as: string) => { const list: Json[] = events[as] = []; return (event: unknown) => { list.push(JSON.parse(JSON.stringify(event)) as Json); }; };

  const configPath = path.join(folder, "config.json");
  await writeFile(configPath, JSON.stringify(scenario.config ?? { engine: "omp", approvalMode: "bypass" }));
  const { carriesHostDirectives, ...options } = scenario.options ?? {};
  const adapter = new OmpRpcAdapter({
    launch: { command: "/nonexistent/omp", args: [] }, workspacePath: folder, stateDir: folder, configPath, childEnv: { OMP_CONFIG_DIR: path.join(folder, "home", ".omp") }, ...options,
    ...(carriesHostDirectives ? { carriesHostDirectives: (text: string) => text.includes(carriesHostDirectives) } : {}),
    ...(scenario.bridge ? { bridgeExtensionPath: "/synthetic/omp-bridge-extension.js", openBridgeFn: openOmpBridgeEndpoint } : {}),
    spawnFn: ((_command: string, args: string[], spawnOptions: { cwd?: string; env?: NodeJS.ProcessEnv }) => {
      starts.push({ args: [...args], cwd: spawnOptions.cwd ?? null, env: { ...spawnOptions.env } as Json });
      const omp = new FakeOmp(onCommand);
      processes.push(omp);
      if (scenario.bridge) {
        const endpoint = spawnOptions.env!.TAROBIRD_OMP_BRIDGE_ENDPOINT!, token = spawnOptions.env!.TAROBIRD_OMP_BRIDGE_TOKEN!;
        secrets.push([endpoint, "$endpoint"], [token, "$token"]);
        const extension = new FakeExtension(endpoint, token, scenario.bridge === true ? undefined : scenario.bridge);
        extensions.push(extension);
        omp.on("exit", () => extension.hangUp());
      }
      setImmediate(() => omp.send([{ type: "ready", protocolVersion: 1, supportedProtocolVersions: [1, 2], maxFrameBytes: 1048576, maxReassembledFrameBytes: 67108864 }]));
      return omp;
    }) as never,
    killProcessTreeFn: pid => { processes.find(omp => omp.pid === pid)?.kill(); },
  });
  const start = (as: string, work: () => Promise<unknown>) => {
    running.set(as, Promise.resolve().then(work).then(
      value => { results[as] = { ok: value === undefined ? null : JSON.parse(JSON.stringify(value)) as Json }; },
      (error: unknown) => { results[as] = { error: failure(error) }; },
    ));
  };
  const patient = async (what: string, work: Promise<void>) => {
    let timer: NodeJS.Timeout;
    const late = new Promise<never>((_, reject) => { timer = setTimeout(() => reject(new Error(`${scenario.name}: ${what} never happened`)), 3000); });
    await Promise.race([work, late]).finally(() => clearTimeout(timer));
  };

  for (const step of scenario.steps) {
    if (step.do === "send") {
      const { tools: list, decisions, quiet, override, ...input } = place(step.input as unknown as Json, folder) as unknown as typeof step.input;
      const stop = new AbortController();
      stops.set(step.as, stop);
      start(step.as, () => adapter.sendUserMessage(step.session ?? "s", {
        files: [], ...input, abortSignal: stop.signal, ...(override ? { engineOverride: override } : {}), ...(list ? { appPlatformTools: tools(list) } : {}), ...(decisions ? { onApprovalRequest: decide([...decisions]) } : {}), ...(quiet ? {} : { onEngineEvent: listen(step.as) }),
      } as CodexUserMessageInput));
    } else if (step.do === "until") {
      await patient(step.kind, (async () => { while ((seen.get(step.kind) ?? 0) < (step.count ?? 1)) await sleep(1); })());
    } else if (step.do === "emit") {
      const omp = processes.at(-1)!;
      if (step.frames[0]!.type === "$exit") omp.exit(1);
      else omp.send(step.frames.map(frame => fill(frame as Json)));
    } else if (step.do === "await") {
      await patient(step.as, running.get(step.as)!);
    } else if (step.do === "abort") {
      stops.get(step.as)!.abort();
    } else if (step.do === "steer") {
      const list: Json[] = outcomes[step.as] = [];
      start(step.as, () => adapter.steerActiveTurn(step.session ?? "s", { text: step.text, throwOnError: step.strict, onOutcome: (outcome: Json, meta?: { live?: boolean }) => { list.push([outcome, meta?.live ?? null]); } } as never));
      await patient(step.as, running.get(step.as)!);
    } else if (step.do === "call") {
      const args = place(step.args, folder) as Array<Record<string, unknown>>;
      if (step.method === "watchThreadGoal") {
        const { decisions, ...input } = args[1]! as { decisions?: Decision[] };
        const stop = new AbortController();
        stops.set(step.as, stop);
        args[1] = { ...input, abortSignal: stop.signal, onEngineEvent: listen(step.as), ...(decisions ? { onApprovalRequest: decide([...decisions]) } : {}) };
      }
      if (step.method === "askAside" && args[2]) {
        const list: string[] = deltas[step.as] = [];
        args[2] = { ...args[2], onDelta: (delta: string) => { list.push(delta); } };
      }
      start(step.as, async () => (adapter as unknown as Record<string, (...args: unknown[]) => unknown>)[step.method]!(...args.map(value => value ?? undefined)));
      if (step.wait !== false) await patient(step.as, running.get(step.as)!);
    } else if (step.do === "ask") {
      start(step.as, () => extensions.at(-1)!.request(step.as, "approve", step.payload));
      if (step.wait !== false) await patient(step.as, running.get(step.as)!);
    } else if (step.do === "withdraw") {
      extensions.at(-1)!.withdraw(step.as);
    } else if (step.do === "hang-up") {
      extensions.at(-1)!.hangUp();
    } else if (step.do === "config") {
      await writeFile(configPath, JSON.stringify(step.value));
    } else if (step.do === "file") {
      await put(folder, step.name, step.content);
    } else {
      await sleep(step.ms);
    }
  }
  const pending = { native: adapter.hasPendingNativeWork(), steering: adapter.supportsSessionSteering("s") };
  await patient("the end", adapter.destroy());
  await sleep(5);

  const saved = await readFile(path.join(folder, "omp", "state.json"), "utf8").catch(() => null);
  const files = (await readdir(folder, { recursive: true })).map(name => name.replaceAll("\\", "/").replaceAll(names, "$UUID")).sort();
  await rm(folder, { recursive: true });
  const commands = processes.map(omp => omp.received.map(({ id, ...command }) => command.type === "extension_ui_response" || command.type === "host_tool_result" ? { id, ...command } : command));
  const bridges = extensions.map(extension => extension.received);
  return tidy({ starts, commands, bridges, events, approvals, toolCalls, registered, outcomes, deltas, results, pending, state: saved, files } as Json, folder, secrets);
}

/** Without what differs from run to run. */
function tidy(value: Json, folder: string, secrets: Array<[string, string]>): Json {
  const known = new Map<string, string>();
  const text = (raw: string) => secrets.reduce((shown, [secret, name]) => shown.replaceAll(secret, name), raw).replaceAll(folder, "$dir").replace(names, name => { if (!known.has(name)) known.set(name, `$uuid${known.size}`); return known.get(name)!; })
    .replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z/g, "$time").replace(/"touchedAt": \d{12,}/g, '"touchedAt": 0');
  const walk = (item: Json | undefined): Json => {
    if (typeof item === "string") return text(item);
    if (typeof item === "number") return item > 1e12 ? 0 : item;
    if (Array.isArray(item)) return item.map(walk);
    if (!item || typeof item !== "object") return item ?? null;
    const compaction = item.type === "context_compaction";
    return Object.fromEntries(Object.entries(item).filter(([, entry]) => entry !== undefined).map(([key, entry]) => [text(key), compaction && key === "durationMs" ? 0 : walk(entry)]));
  };
  return walk(value);
}

const runs: Json[] = [];
// The adapter's own timers do not keep the program alive.
setInterval(() => {}, 1000);
for (const scenario of scenarios) {
  try { runs.push({ scenario: scenario as unknown as Json, out: await play(scenario) }); }
  catch (error) { console.error(`${scenario.name}: ${(error as Error).message}`); process.exitCode = 1; }
}
const data = { forms, versions, decoder, encoded, methods, goalStatuses, goals, failures, segments, headers, stores, runs };
writeFileSync(new URL("./omp.json", import.meta.url), `${JSON.stringify(data, null, 1)}\n`);
console.log(Object.entries(data).map(([name, list]) => `${name} ${list.length}`).join(", "));
process.exit();
