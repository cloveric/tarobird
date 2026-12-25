// Expected results from the real Kimi helper modules, for
// crates/engine-kimi/tests/helpers.rs. Run: npx tsx bot-worker/vectors/kimi.ts
import { appendFileSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { normalizeLoopbackOrigin, parseKimiManagedUsage } from "../../src/codex/kimi-account-quota.js";
import { ensureKimiHookRelayPlugin, isKimiHookRelayVersionSupported, parseKimiHookEvent } from "../../src/codex/kimi-hook-relay.js";
import { readKimiModelConfig } from "../../src/codex/kimi-models.js";
import { KimiContinuationPlanReader, parseKimiWireRecord } from "../../src/codex/kimi-plan-wire.js";
import { syncKimiWorkspaceInstructions } from "../../src/codex/kimi-workspace.js";
import { random } from "./board-lib.js";
import { kimiModelConfig } from "../../tests/fixtures/kimi-model-config.js";

const root = realpathSync(mkdtempSync(path.join(tmpdir(), "tb-kimi-vectors-")));
let folders = 0;
const folder = (): string => { const dir = path.join(root, `f${folders++}`); mkdirSync(dir); return dir; };
const next = random(20261225);
const pick = <T>(values: readonly T[]): T => values[Math.floor(next() * values.length)]!;
const attempt = async (work: () => unknown): Promise<object> => { try { return { ok: await work() ?? null }; } catch (error) { return { error: (error as Error).message }; } };
/** A text may name long runs as `{repeat x 5}`. */
const expand = (text: string): string => text.replace(/\{repeat (.) (\d+)\}/g, (_, letter: string, count: string) => letter.repeat(Number(count)));

// --- versions and origins -------------------------------------------------
const versions = ["0.32.0\n", "Kimi Code CLI 1.0.0\n", "0.31.9\n", "unknown\n", "", "0.32", "v0.32.0", "kimi 2.8.0 (build 5)", "0.32.0-beta", "0.32.0.1", "1.2.3.400 0.40.0", "00.032.1", "0.9", "10.0", "x 0.32\ty", "99999999999999999999.1.0", "\u00a00.33.0\u00a0"]
  .map((text) => ({ text, out: isKimiHookRelayVersionSupported(text) }));
const origins = ["http://127.0.0.1:58627", "http://127.0.0.1:58627/", "http://localhost:58627/extra/path?q=1", "http://[::1]:58627", "http://[::1]:58627/", "http://user:pass@127.0.0.1:58627", "http://user@127.0.0.1", "http://example.com:58627", "file:///etc/passwd", "", "127.0.0.1:80", " http://127.0.0.1:1 ", "HTTP://LOCALHOST:80", "http://127.0.0.1:80", "http://127.0.0.1", "http://127.1:8", "http://0x7f.1:8", "http://2130706433/", "http://127.0.0.2:8", "http://localhost.:8", "http://[0:0:0:0:0:0:0:1]:8", "http://[::ffff:127.0.0.1]:8", "ws://127.0.0.1:8", "http:127.0.0.1:8", "http:\\\\127.0.0.1:8", "http://127.0.0.1:99999", "http://@127.0.0.1:8", "http://127.0.0.1:8#x"]
  .map((text) => ({ text, out: normalizeLoopbackOrigin(text) ?? null }));

// --- hook events ----------------------------------------------------------
const events = ["TurnStarted", "Stop", "StopFailure", "Interrupt", "TaskStarted", "Notification", "SubagentStop", "PreCompact", "PostCompact", "UserPromptQueued", "SessionHeartbeat"];
const fields = ["cwd", "turn_id", "origin_kind", "origin_name", "origin_task_id", "origin", "prompt", "input", "stop_hook_active", "error_type", "error_message", "reason", "task_id", "kind", "description", "status", "detached", "started_at", "notification_type", "source_id", "title", "body", "severity", "source_kind", "agent_name", "response", "prompt_id", "queue_length"];
const odd = [null, "", " \n", " x ", "\u00a0y\ufeff", 0, 52, 1.5, -3, 1e21, true, false, [], {}, ["a", { text: " b " }, null, { text: 3 }, [" c"]], [" ", { text: "" }], { kind: " task ", name: "n", taskId: 7, task_id: "t" }, { kind: "user", task_id: "t" }, { text: "z" }];
const hookInputs: unknown[] = [null, 1, "x", [], {}, { hook_event_name: "Stop" }, { session_id: "s" }, { hook_event_name: " Stop ", session_id: " s " }];
for (const name of events) for (let round = 0; round < 45; round++) {
  const input: Record<string, unknown> = { hook_event_name: name, session_id: "session-1" };
  for (const field of fields) {
    if (next() < 0.35) continue;
    input[field] = next() < 0.6 ? pick([`${field} text`, 7, true]) : pick(odd);
  }
  hookInputs.push(input);
}
const hooks = hookInputs.map((input) => ({ input, out: parseKimiHookEvent(input) }));

// --- managed usage --------------------------------------------------------
const now = Date.parse("2026-11-24T08:00:00Z");
const messages = ['No token for "kimi-code". Run /login to authenticate.', "Stored token was rejected; re-login required.", "relogin required", "Authorization failed.", "Usage endpoint not available. Try Kimi For Coding.", "Too many requests", "rate-limit", "ratelimit", "Request timed out after 10000ms", "timeout", "timeouts", "Bad API key", "apikey", "boom", "", 5, null];
const usagePayloads: unknown[] = [null, 5, "x", [], {}, { data: null, kind: "ok", quota: {} }, { data: [], kind: "error", message: "timeout" }, { data: { kind: "ok" } }, { data: { kind: "ok", quota: [] } }, { data: { kind: "ok", quota: {} } }, { data: { kind: "ok", quota: { usages: [], extraUsage: [] } } }, { kind: "odd", quota: {} }];
for (const message of messages) for (const status of [undefined, 401, 403, 404, 408, 429, 504, "401"]) usagePayloads.push({ code: 0, data: { kind: "error", status, message } });
for (let round = 0; round < 260; round++) {
  const limit = () => next() < 0.12 ? pick([null, [], "x", {}, { usedRatio: "1" }, { usedRatio: -0.1 }, { usedRatio: 1000.5 }]) : {
    usedRatio: pick([0, 0.125, 0.4125, 1, 1.005, 0.333333, 0.00005, 0.00015, 999.99999, Math.round(next() * 1e6) / 1e6]),
    resetAt: pick([undefined, null, "", "2026-11-24T12:30:00Z", "2026-11-30T08:00:00.123456Z", "2026-12-01T00:00:00+08:00", "2026-12-01T00:00Z", "2026-13-01T00:00:00Z", "2026-02-30T00:00:00Z", "2026-12-01T24:00:00Z", "2026-12-01T00:00:00Zx", "2026-12-01 00:00:00Z", 5]),
  };
  const usages: Record<string, unknown> = {};
  for (const key of ["limit5h", "limit7d", "monthTotal", "monthCode"]) if (next() < 0.6) usages[key] = limit();
  const cents = () => pick([0, 1, 4550, 12.5, 0.5, 1.5, 100.5, 1e15, 1e22, 123456789012, -1, "5", null, undefined, Math.floor(next() * 1e6)]);
  const extraUsage = next() < 0.2 ? pick([null, "x", undefined]) : {
    balanceCents: cents(), currency: pick(["CNY", " usd ", "", "$", "a".repeat(17), 5, undefined, "ｃｎｙ"]), totalCents: cents(),
    monthlyChargeLimitEnabled: pick([true, true, true, false, "true", undefined]), monthlyChargeLimitCents: cents(), monthlyUsedCents: cents(),
  };
  usagePayloads.push({ code: 0, msg: "success", data: { kind: "ok", quota: { usages, extraUsage } } });
}
const usage = [];
for (const payload of usagePayloads) {
  const input = JSON.parse(JSON.stringify(payload)) as unknown;
  usage.push({ input, ...await attempt(() => parseKimiManagedUsage(input, now)) });
}

// --- models ---------------------------------------------------------------
const model = (id: string, rest: string): string => `default_model = "${id}"\n[models."${id}"]\nprovider = "p"\nmodel = "m"\n${rest}\n`;
const configs = [
  kimiModelConfig, kimiModelConfig.replace('default_model = "kimi-code/k3.1-pro"', 'default_model = "kimi-code/kimi-for-coding-highspeed"'), kimiModelConfig.replace("enabled = true", "enabled = false"),
  kimiModelConfig.replace("enabled = true", "enabled = false").replaceAll('["thinking", "always_thinking"]', '["thinking"]'), kimiModelConfig.replaceAll('["thinking", "always_thinking"]', '["always_thinking"]'),
  "", "invalid [ toml", 'default_model = "legacy-model"', "x = \"{repeat x 1048576}\"", "# {repeat x 1048000}\ndefault_model = \"m\"", '\ufeffdefault_model = "m"', "default_model = 5", 'default_model = "a b"', 'default_model = "{repeat a 128}"', 'default_model = "{repeat a 129}"', 'default_model = ""', "models = 5", "models = []", "[[models]]\nmodel = 1", "[models]\na = 1\n[models.b]\nprovider = 'p'",
  'default_model="custom"\n[models.custom]\nmodel="native"\nprovider="custom"\nsupport_efforts=["high", "future"]\ndefault_effort="future"\n',
  model("a", 'display_name = "  Tab\\tName\\u007f  "'), model("a", 'display_name = ""'), model("a", 'display_name = "{repeat n 200}"'), model("a", 'display_name = "名字😀"\nsupport_efforts = ["max", "low", 5]\ndefault_effort = "low"'), model("a", 'support_efforts = "low"\ndefault_effort = "low"'), model("a", 'capabilities = "always_thinking"'),
  model("a", 'capabilities = ["always_thinking"]\n[thinking]\nenabled = false'), model("a", 'capabilities = ["thinking"]\n[thinking]\nenabled = false'), model("a", 'capabilities = ["thinking"]\n[thinking]\nenabled = "false"'), model("a", "[models.10]\nprovider='p'\nmodel='x'\n[models.2]\nprovider='p'\nmodel='y'\n[models.z]\nprovider='p'\nmodel='z'"),
  "[models.a]\nprovider = 1\nmodel = 'x'\n[models.b]\nprovider='p'\nmodel='bad id'\n[models.'']\nprovider='p'\nmodel='x'\n[models.'c d']\nprovider='p'\nmodel='x'\n[models.'e\u2003f']\nprovider='p'\nmodel='x'\n[models.ok]\nprovider=''\nmodel='x'",
  Array.from({ length: 520 }, (_, index) => `[models.m${index}]\nprovider='p'\nmodel='x'\n`).join(""), 'a = 1979-05-27T07:32:00Z\nb = 07:32:00\nc = 0x1f\nd = inf\ndefault_model = "m"', "a.b = 1\na.b = 2\ndefault_model = 'm'",
];
const models = [];
for (const text of configs) {
  const home = folder();
  writeFileSync(path.join(home, "config.toml"), expand(text));
  models.push({ text, out: await readKimiModelConfig({}, home) });
}

// --- workspace instructions -----------------------------------------------
const start = "<!-- TaroCub Kimi system instructions: start -->", end = "<!-- TaroCub Kimi system instructions: end -->";
const oldStart = "<!-- TaroCub Kimi instructions: start -->", oldEnd = "<!-- TaroCub Kimi instructions: end -->";
const profile = (front: string, body = "${base_prompt}\n\n${plugin_sections}"): string => `---\n${front}\n---\n\n${body}`;
const good = "name: agent\ndescription: Project main agent\noverride: true";
const agentFiles = [
  null, "", "\n", profile(good), `${profile(good)}\n\nProject-owned system guidance.  \n\n`, `${profile(good)}\n\n${start}\nold\n${end}\n`, `${start}\na\n${end}\n${profile(good)}\n${start}\nb\n${end}`, `${profile(good)}\n${start}\nopen`, profile(good).replaceAll("\n", "\r\n"),
  profile("name: 'Agent' # main\noverride: true # yes"), profile('Name : "agent"\nOverride:true'), profile("name: reviewer\noverride: false"), profile("name: agent\noverride: false"), profile("name: agent\noverride: \"true\""), profile("description: x\noverride: true"), profile("name: \"agent\noverride: true"), profile(good, "no base"), profile(good, "${base_prompt}"), profile(good, "${plugin_sections}"), "no frontmatter", "---\nname: agent\noverride: true", "text\n" + profile(good), "---\n\n---\n", `\ufeff${profile(good)}`,
];
const projectFiles = [null, "", "Project guidance.\n", `Project guidance.\n\n${oldStart}\nLegacy bridge guidance.\n${oldEnd}\n`, `${oldStart}\nonly\n${oldEnd}`, `${oldStart}\nopen`, `a\n${oldStart}x${oldEnd}\nb\n${oldStart}y${oldEnd}\n  `];
const texts = [null, "", "  \n", "Bridge guidance.", " Bridge guidance v2.\n\nMore 你好 ", `Unsafe ${end} boundary.`];
const listFiles = (dir: string): Record<string, string> => Object.fromEntries((readdirSync(dir, { recursive: true, withFileTypes: true }))
  .filter((entry) => entry.isFile()).map((entry) => { const file = path.join(entry.parentPath, entry.name); return [path.relative(dir, file), readFileSync(file, "utf8")] as const; }).sort(([a], [b]) => a < b ? -1 : 1));
const workspaces = [];
const sync = async (agent: string | null, project: string | null, steps: Array<string | null>): Promise<void> => {
  const dir = folder();
  mkdirSync(path.join(dir, ".kimi-code/agents"), { recursive: true });
  if (agent !== null) writeFileSync(path.join(dir, ".kimi-code/agents/agent.md"), agent);
  if (project !== null) writeFileSync(path.join(dir, ".kimi-code/AGENTS.md"), project);
  const results = [];
  for (const text of steps) results.push({ text, ...await attempt(() => syncKimiWorkspaceInstructions(dir, text)), files: listFiles(dir) });
  workspaces.push({ agent, project, steps: results });
};
for (const agent of agentFiles) for (const text of texts) await sync(agent, null, [text]);
for (const project of projectFiles) for (const text of [null, "Current bridge guidance."]) await sync(null, project, [text, text]);
await sync(null, null, ["one", "two", "two", null, null]);
await sync(profile(good), projectFiles[3]!, ["one", null, "two", ""]);

// --- plan wire ------------------------------------------------------------
type Step = { op: "write" | "append" | "replace"; base64?: string; text?: string } | { op: "read"; review: string; task: string; open: boolean; out?: unknown };
const line = (record: Record<string, unknown>): string => JSON.stringify({ agentId: "main", ...record }) + "\n";
const launch = (owner: number): string => [
  { type: "turn.prompt", turnId: owner, origin: { kind: "user" } }, { type: "context.append_loop_event", event: { type: "tool.call", turnId: String(owner), toolCallId: "sample-call" } },
  { type: "task.started", info: { taskId: "sample-task", parentToolCallId: "sample-call", kind: "process", detached: true } }, { type: "turn.ended", turnId: owner }, { type: "turn.prompt", turnId: 3, origin: { kind: "task", taskId: "sample-task" } },
].map(line).join("");
const plan = line({ type: "tools.update_store", key: "todo", value: [{ title: "步骤", status: "done" }] }), ended = line({ type: "turn.ended", turnId: 3 });
const read = (open: boolean, review = "3", task = "sample-task"): Step => ({ op: "read", review, task, open });
const cut = Buffer.from(plan).indexOf(Buffer.from("步")) + 1;
const sequences: Array<{ folder?: string; steps: Step[] }> = [
  { steps: [
    { op: "write", text: launch(1) + line({ type: "context.append_loop_event", event: { type: "tool.result", output: "{repeat x 4194305}" } }) }, { op: "append", base64: Buffer.from(plan).subarray(0, cut).toString("base64") }, read(true),
    { op: "append", base64: Buffer.from(plan).subarray(cut).toString("base64") }, read(true), read(false), { op: "append", text: ended }, read(false), read(false),
  ] },
  { steps: [{ op: "write", text: launch(1) + plan + ended }, read(false), { op: "replace", text: launch(2) + plan + ended }, read(false)] },
  { steps: [{ op: "write", text: launch(1) + plan + ended }, read(false), { op: "write", text: "" }, read(false), { op: "write", text: launch(2) + plan + ended }, read(false)] },
  { steps: [{ op: "write", text: launch(1) + plan }, read(true), { op: "append", text: line({ type: "turn.prompt", turnId: 4, origin: { kind: "user" } }) }, read(true)] },
  { steps: [{ op: "write", text: launch(1) + ended }, read(false)] }, { steps: [read(true)] }, { folder: "sub", steps: [{ op: "write", text: launch(1) + plan }, read(true)] },
];
for (let round = 0; round < 90; round++) {
  const id = () => pick<unknown>([1, 2, 3, "3", "1", 4, null, 1.5]), task = () => pick(["a", "a", "b", 5]), call = () => pick(["c1", "c1", "c2", 1]);
  // Most start with a real launch of the tasks `a` and `b`; `turn` is the running turn.
  const records = [line({ type: "turn.prompt", turnId: 1, origin: { kind: "user" } })];
  let turn: unknown = 1;
  if (next() < 0.8) for (const taskId of ["a", "b"]) records.push(
    line({ type: "context.append_loop_event", event: { type: "tool.call", turnId: "1", toolCallId: `c-${taskId}` } }),
    line({ type: "task.started", info: { taskId, parentToolCallId: `c-${taskId}`, kind: "process", detached: true } }),
  );
  const prompt = () => ({ type: "turn.prompt", turnId: turn = pick([2, 3, 4]), origin: { kind: "task", taskId: pick(["a", "b"]) } });
  const store = () => ({ type: "tools.update_store", key: "todo", value: [{ title: `T${records.length}`, status: pick(["done", "pending", "in_progress"]) }] });
  for (let count = 6 + Math.floor(next() * 14); count > 0; count--) {
    const record: Record<string, unknown> = pick([
      ...Array(6).fill(prompt), ...Array(10).fill(store), () => ({ type: "turn.ended", turnId: turn, reason: "completed" }), () => ({ type: "turn.ended", turnId: turn }), () => ({ type: "turn.ended", turnId: String(turn) }),
      () => ({ type: "turn.prompt", turnId: id(), origin: pick([{ kind: "user" }, { kind: "task", taskId: task() }, { kind: "task", taskId: task() }, { kind: "cron_job" }, undefined, null]) }),
      () => ({ type: "context.append_loop_event", event: pick([{ type: "tool.call", turnId: "1", toolCallId: call() }, { type: "tool.call", turnId: id(), toolCallId: call() }, { type: "tool.result" }, undefined]) }),
      () => ({ type: "context.append_loop_event", event: { type: "tool.call", turnId: "1", toolCallId: call() } }),
      () => ({ type: "task.started", info: { taskId: task(), parentToolCallId: call(), kind: pick(["process", "process", "process", "agent"]), detached: pick([true, true, true, false]) } }),
      () => ({ type: "task.started", info: { taskId: task(), parentToolCallId: "c1", kind: "process", detached: true } }),
      () => ({ type: "tools.update_store", key: pick(["todo", "todo", "todo", "other"]), value: pick<unknown>([[{ title: "One", status: "done" }, { title: "Two", status: "pending" }], [], [{ title: "三", status: "in_progress" }], [{ title: " ", status: "done" }], [{ title: "x", status: "odd" }], [null], "x"]) }),
      () => ({ type: "turn.ended", turnId: id(), reason: pick([undefined, "completed", "cancelled", 5]) }),
      () => ({ type: "turn.ended", turnId: id(), agentId: pick(["main", "child", undefined]) }),
    ])();
    records.push(next() < 0.04 ? pick(["not json \"turn.prompt\"\n", "\n", "[\"turn.ended\"]\n", "{\"type\":\"turn.ended\"\n"]) : line(record));
  }
  const bytes = Buffer.from(records.join("")), steps: Step[] = [{ op: "write", text: "" }];
  for (let at = 0; at < bytes.length;) {
    const until = Math.min(bytes.length, at + 1 + Math.floor(next() * 700));
    steps.push({ op: "append", base64: bytes.subarray(at, until).toString("base64") });
    for (const review of ["1", "2", "3", "4"]) if (next() < 0.5) steps.push(read(next() < 0.5, review, pick(["a", "b"])));
    at = until;
  }
  for (const review of ["1", "2", "3", "4", "1.5"]) for (const name of ["a", "b"]) steps.push(read(false, review, name));
  sequences.push({ steps });
}
for (const sequence of sequences) {
  const dir = path.join(folder(), sequence.folder ?? "main"), file = path.join(dir, "wire.jsonl"), reader = new KimiContinuationPlanReader("1");
  mkdirSync(dir);
  for (const step of sequence.steps) {
    if (step.op === "read") { step.out = await reader.read([file], step.review, step.task, step.open); continue; }
    const data = step.base64 !== undefined ? Buffer.from(step.base64, "base64") : Buffer.from(expand(step.text!));
    if (step.op === "replace") renameSync(file, `${file}.old`);
    if (step.op === "append") appendFileSync(file, data); else writeFileSync(file, data);
  }
}
const records = ['{"a":1}', "[]", "null", "5", '"x"', "", "{", '{"a":1} ', "\ufeff{}"].map((text) => ({ text, out: parseKimiWireRecord(text) ?? null }));

// --- relay plugin ---------------------------------------------------------
process.execPath = "/opt/it's a/node";
const registry = (plugins: unknown, version: unknown = 1): string => JSON.stringify({ version, plugins, more: 1 });
const relay = { id: "tarocub-hook-relay", root: "{home}/plugins/tarocub-hook-relay", source: "local-path", enabled: true, installedAt: "2026-01-01T00:00:00.000Z", originalSource: "{home}/plugins/tarocub-hook-relay" };
const other = { id: "existing-plugin", root: "/tmp/existing-plugin", source: "local-path", enabled: true, installedAt: "2026-01-01T00:00:00.000Z" };
const plugins = [];
for (const before of [null, registry([other]), registry([other, relay]), registry([{ ...relay, enabled: false, note: "kept" }, other]), registry([{ ...relay, root: "/old", updatedAt: "2026-01-02T00:00:00.000Z" }]), registry([{ enabled: true, id: "tarocub-hook-relay" }]), registry([relay, { ...relay, extra: 1 }]), registry([]), registry([], 2), registry({}), registry([null]), "{", "null", ""]) {
  const home = folder(), file = path.join(home, "plugins/installed.json");
  mkdirSync(path.dirname(file));
  if (before !== null) writeFileSync(file, before.replaceAll("{home}", home));
  const result = await attempt(() => ensureKimiHookRelayPlugin(home));
  const mask = (value: unknown): unknown => JSON.parse(JSON.stringify(value).replaceAll(home, "{home}").replace(/\d{4}-\d\d-\d\dT[\d:.]+Z/g, (time) => Math.abs(Date.parse(time) - Date.now()) < 3_600_000 ? "{now}" : time));
  const modes = Object.fromEntries(Object.keys(listFiles(home)).map((name) => [name, (statSync(path.join(home, name)).mode & 0o777).toString(8)]));
  plugins.push(mask({ before, ...result, files: listFiles(home), modes }));
}

rmSync(root, { recursive: true, force: true });
const file = path.join(path.dirname(new URL(import.meta.url).pathname), "kimi.json");
const all = { now, versions, origins, hooks, usage, models, workspaces, records, sequences, plugins };
const text = `{\n${Object.entries(all).map(([key, value]) => `${JSON.stringify(key)}: ${Array.isArray(value) ? `[\n${value.map((item) => JSON.stringify(item)).join(",\n")}\n]` : JSON.stringify(value)}`).join(",\n")}\n}\n`;
if (text.includes(root) || text.includes(process.env.HOME ?? "\0")) throw new Error("a path of this computer is in the results");
writeFileSync(file, text);
console.log(Object.entries(all).map(([key, value]) => Array.isArray(value) ? `${key} ${value.length}` : "").join(" "), text.length);
