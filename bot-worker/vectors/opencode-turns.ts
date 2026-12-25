// Records whole conversations of the OpenCode adapter with a played engine:
// random but plausible streams of messages, tool calls, child sessions,
// questions, stops and wakes, and after every step what the adapter told the
// app and wrote to the engine.
//   npx tsx bot-worker/vectors/opencode-turns.ts
// Replayed by the `turns` test of crates/engine-opencode.
import { EventEmitter } from "node:events";
import { rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { PassThrough } from "node:stream";
import { mock } from "node:test";
import { OpenCodeAcpAdapter } from "../../src/codex/opencode-acp-adapter.js";
import { failedTurnUsage } from "../../src/codex/adapter.js";
import { chance, pick, random, reseed, save, some, tempDir } from "./opencode-lib.js";

// No program can be found, let alone a real engine.
process.env.PATH = "";
const realTimeout = globalThis.setTimeout;
const SCENARIOS = Number(process.env.SCENARIOS ?? 170);
const times = <T>(count: number, make: (index: number) => T) => Array.from({ length: count }, (_, index) => make(index));
const settle = async () => { for (let turn = 0; turn < 12; turn++) await new Promise(resolve => setImmediate(resolve)); };
type Json = Record<string, any>;
const sorted = (value: unknown): unknown => Array.isArray(value) ? value.map(sorted)
  : value && typeof value === "object" ? Object.fromEntries(Object.entries(value).filter(([, field]) => field !== undefined).sort(([a], [b]) => a < b ? -1 : 1).map(([key, field]) => [key, sorted(field)])) : value;

// ---- What the engine says --------------------------------------------------------
const TOOLS = ["t1", "t2", "t3"], LAUNCHES = ["s1", "s2", "s3"], CHILDREN = ["ses_a", "ses_b", "ses_c"], LABELS = ["Audit A", "Audit B", "Build", "Subagent"];
const text = (value: string) => ({ type: "text", text: value });
const chunk = (kind: string) => ({ sessionUpdate: kind, content: chance(94) ? text(pick(["One ", "two。", "done\n", "ses_a finished", " ", ""])) : { type: "image", data: "aa", mimeType: "image/png" }, ...(chance(60) ? { messageId: pick(["m1", "m1:0", "m2:1", "m3"]) } : {}) });
const shown = () => pick([[{ type: "content", content: text(pick(["line\n", "sessionID: ses_b", "It is working in the background", ""])) }], [{ type: "diff", path: "a.txt", oldText: "old\n", newText: "new\n" }], [{ type: "diff", path: " ", oldText: null, newText: "x\n" }], []]);
const tool = (ids: readonly string[]) => ({
  sessionUpdate: pick(["tool_call", "tool_call_update", "tool_call_update"]), toolCallId: pick(ids), title: pick(["bash", "Audit A: Run it", "read"]),
  ...some({ status: ["pending", "in_progress", "in_progress", "completed", "completed", "failed"], kind: ["execute", "read"], rawInput: [{ command: "ls" }, { cwd: "/w" }], locations: [[{ path: "/w/b.txt" }]], name: ["bash", "read"], content: [shown(), shown()],
    rawOutput: [{ output: "raw", metadata: { exit: 0 } }, { metadata: { exit: 2, truncated: true } }] }, 45),
});
const launch = () => {
  const status = pick(["pending", "in_progress", "in_progress", "completed", "completed", "completed", "failed"]), child = pick(CHILDREN);
  return {
    sessionUpdate: pick(["tool_call", "tool_call_update", "tool_call_update"]), toolCallId: pick(LAUNCHES), title: pick(["subagent", "task", pick(LABELS)]), ...(chance(80) ? { name: pick(["subagent", "task"]) } : {}), ...(chance(92) ? { status } : {}),
    ...(chance(65) ? { rawInput: some({ description: LABELS, prompt: ["Check everything"], subagent_type: ["explore"], run_in_background: [true, true, false], sessionID: [child], task_id: [child] }, 35) } : {}),
    ...(status === "completed" && chance(80) || chance(12) ? { rawOutput: chance(85) ? { metadata: { sessionID: child, ...some({ status: ["running", "running", "completed", "failed", "idle", "cancelled"] }, 65) } } : { output: "no session" } } : {}),
    ...(chance(15) ? { content: shown() } : {}),
  };
};
/** An update of a child session; returns the session it is sent for. */
const ofChild = (): [string, Json] => {
  const id = pick([...CHILDREN, "ses_a", "ses_deep"]);
  const update: Json = pick([() => chunk("agent_message_chunk"), () => chunk("agent_message_chunk"), () => chunk("agent_thought_chunk"), () => tool(["c1", "c2"]), () => tool(["c1", "c2"]), () => ({ sessionUpdate: "session_info_update", ...some({ title: ["New title"] }) }), () => ({ sessionUpdate: "usage_update", used: 9, size: 10 })])();
  const mark = { ...some({ title: LABELS, status: ["idle", "idle", "failed", "busy"] }, 25), ...(id === "ses_deep" ? { parentID: "ses_a" } : some({ parentID: ["ses_main"] })), ...some({ parentToolCallId: LAUNCHES }, 20) };
  if (chance(70)) return ["ses_main", { ...update, _meta: { "opencode/child-session": { id, depth: 1, ...mark } } }];
  if (chance(50)) return ["ses_main", { ...update, _meta: { "opencode/childSessionId": id, ...mark } }];
  return [id, chance(60) ? { ...update, _meta: mark } : update];
};
/** The same as `opencode/session/child_update`, which an engine sends when both sides name it in `initialize`. */
const ofChildApart = (): Json => {
  const id = pick([...CHILDREN, "ses_deep"]);
  const update = pick([() => chunk("agent_message_chunk"), () => chunk("agent_thought_chunk"), () => tool(["c1", "c2"]), () => ({ sessionUpdate: "session_info_update", ...some({ title: ["Named"] }) })])();
  return { method: "opencode/session/child_update", params: { rootSessionId: "ses_main", childSessionId: id, parentSessionId: id === "ses_deep" ? "ses_a" : "ses_main", depth: 1, ...some({ title: LABELS }, 80),
    ...(chance(45) ? { type: "status", status: pick(["created", "running", "running", "completed", "completed", "interrupted", "failed"]) } : { type: "update", update }) } };
};
const GOALS = [null, { objective: "Ship it", status: "active", rounds: 2, maxRounds: 5 }, { objective: "Ship it", status: "blocked", reason: "no access", rounds: 3 }, { objective: "", status: "done" }, { objective: "Plain" }, 5];
const other = () => pick<() => Json>([
  () => ({ sessionUpdate: "plan", entries: times(random(4), () => ({ content: pick(["Read", " Write ", " "]), status: pick(["pending", "in_progress", "completed"]), priority: "high" })) }),
  () => ({ sessionUpdate: "usage_update", used: pick([1200, 5000]), size: pick([200_000, 0]), ...some({ cost: [{ amount: 0.01, currency: "USD" }, { amount: 0.0325, currency: "USD" }] }) }),
  () => ({ sessionUpdate: "usage_update", used: 700, size: 1000 }),
  () => ({ sessionUpdate: "session_info_update", _meta: { "opencode/goal": pick(GOALS) } }),
  () => ({ sessionUpdate: "session_info_update", _meta: { "opencode/compaction": { status: pick(["started", "completed", "completed", "failed", "odd"]), messageId: "msg_c" } } }),
  () => ({ sessionUpdate: "available_commands_update", availableCommands: [...COMMANDS, ...times(3, index => ({ name: pick(["review", "a b", " init ", "", `x${index}`]), description: pick([" Reviews ", ""]) }))] }),
  () => ({ sessionUpdate: "current_mode_update", currentModeId: "plan" }),
  () => ({ sessionUpdate: "config_option_update", configOptions: chance(30) ? [] : options(pick(["a/one", "b/two"]), pick(["default", "high"]), pick(["build", "plan"])) }),
  () => ({ sessionUpdate: "odd_update", x: 1 }),
])();

const select = (id: string, category: string, currentValue: string, values: string[]) => ({ type: "select", id, name: id, category, currentValue, options: values.map(value => ({ value, name: value })) });
const options = (model: string, effort: string, mode: string) => [select("model", "model", model, ["a/one", "b/two"]), select(chance(90) ? "effort" : "level", "thought_level", effort, ["default", "none", "high", ...(model === "a/one" ? ["persistent"] : [])]), select("mode", "mode", mode, ["build", "plan"])];

const permission = () => ({ method: "session/request_permission", params: {
  sessionId: chance(75) ? "ses_main" : pick([...CHILDREN, "ses_x"]),
  toolCall: { toolCallId: pick([...TOOLS, "c1", "c2"]), title: pick(["bash", "edit"]), ...some({ name: ["bash"], kind: ["execute"], rawInput: [{ command: "rm x" }] }), ...(chance(15) ? { _meta: { "opencode/childSessionId": pick(CHILDREN) } } : {}) },
  options: [["allow_once", "once"], ["allow_always", "always"], ["reject_once", "no"], ["reject_always", "never"]].filter(() => chance(80)).map(([kind, optionId]) => ({ kind, optionId, name: optionId })),
} });
const choices = () => [{ const: "red", title: "Red" }, { const: "b", title: " Blue ", description: " Sky " }, { const: "x", title: " " }].slice(0, 1 + random(3));
const field = () => pick<() => Json>([
  () => ({ type: "string", ...some({ oneOf: [choices()], enum: [["Red", "Blue"]] }, 40) }), () => ({ type: "string", oneOf: choices() }), () => ({ type: "string" }), () => ({ type: "boolean" }), () => ({ type: "number" }), () => ({ type: "integer" }),
  () => ({ type: "array", items: { type: "string", enum: ["Red", "Blue"] } }), () => ({ type: "array", items: { anyOf: choices() } }), () => ({ type: "array", items: chance(50) ? { type: "odd" } : { anyOf: choices() } }), () => chance(25) ? { type: "odd" } : { type: "string", enum: ["Red", "Blue"] },
])();
const form = () => {
  const properties: Json = {};
  for (let index = 0, count = chance(5) ? 0 : 1 + random(4); index < count; index++) {
    properties[`q${index}`] = { ...field(), ...some({ title: ["Color", " "], description: ["Which one?", "Which one?", " Why? "] }, 55) };
    if (chance(35)) properties[`q${index}${pick(["_custom", "_other"])}`] = chance(85) ? { type: "string" } : field();
  }
  return { method: "elicitation/create", params: { mode: "form", sessionId: chance(97) ? "ses_main" : "ses_a", message: pick(["Please choose", " "]), requestedSchema: { type: "object", properties, ...some({ title: ["Form"], required: [Object.keys(properties).filter(() => chance(50))] }) } } };
};
const oddFrames = [{ jsonrpc: "2.0", id: 70, method: "fs/read_text_file", params: { path: "/x" } }, { jsonrpc: "2.0", method: "session/other", params: {} }, { jsonrpc: "2.0", id: 9_999, result: {} }, { jsonrpc: "2.0", id: "e1", method: "session/request_permission" }, { jsonrpc: "2.0", method: "session/update", params: { sessionId: "ses_main" } }, [1], 5, { jsonrpc: "1.0", method: "x" }];

const DECISIONS = ["once", "session", "session", "deny", "throws", "waits"];
/** What the person answers, made to fit the questions most of the time. */
const decide = (request: Json): Json => {
  const kind = pick(DECISIONS);
  if (request.toolName !== "AskUserQuestion" || kind === "deny" || kind === "throws" || kind === "waits") return { kind };
  const answers: Json = {};
  request.toolInput.questions.forEach((question: Json, index: number) => {
    const labels = question.options.map((option: Json) => option.label);
    const answer = pick<() => unknown>([() => pick([...labels, "Red"]), () => pick([...labels, "Red"]), () => pick([...labels, "Red"]).toUpperCase(), () => labels.slice(0, 2), () => labels.join("，"), () => "Teal, Red", () => pick(["yes", "0", "是", "maybe"]), () => pick(["12", " 1.5 ", "abc", 7, "0x10", "1e3", ""]), () => null, () => true, () => "  free text "])();
    if (chance(92)) answers[chance(85) ? question.question : `q${index}`] = answer;
  });
  return { kind, answers };
};

// ---- What happens -----------------------------------------------------------------
// The last three: without modes these texts go to OpenCode as they are.
const COMMANDS = ["review", "init", "goal", "compact", "plan", "build", "PLAN"].map(name => ({ name, description: "" }));
const frame = (apart = false): Json => {
  const dice = random(100);
  const update = (value: Json, sessionId = "ses_main") => ({ method: "session/update", params: { sessionId, update: value } });
  if (dice < 13) return update(chunk("agent_message_chunk"));
  if (dice < 19) return update(chunk("agent_thought_chunk"));
  if (dice < 34) return update(tool(TOOLS));
  if (dice < 56) return update(launch());
  if (dice < 82 && apart) return ofChildApart();
  if (dice < 82) { const [sessionId, value] = ofChild(); return update(value, sessionId); }
  if (dice < 90) return update(other());
  if (dice < 95) return permission();
  if (dice < 99) return form();
  return { raw: pick(oddFrames) };
};
const FILES = ["picture.png", "notes with space é.txt", "data.bin", "missing.txt", "folder", "LOUD.PNG", "cut.txt"];
const sent = (): Json => ({
  text: pick(["Do it", "Do it", "Do it", "  padded\n", "/plan look around", "/build", "/plan", "/PLAN", "/goal Ship it", "/goal pause", "/goal resume", "/goal clear", "/goal", "/goal status", "/compact", "/review now", "see $DIR/notes with space é.txt", "/build /goal x"]),
  ...some({ authoredText: ["Do it", "/plan typed"] }, 5), ...some({ locale: ["zh", "ja", "en"] }, 70), ...some({ instructions: ["Be kind", " Be brief ", "$LONG"] }, chance(20) ? 100 : 0), ...some({ turnInstructions: ["Only this time"] }, 10),
  ...(chance(18) ? { files: FILES.filter(() => chance(40)).map(name => `$DIR/${name}`) } : {}),
  ...some({ committed: [{ model: "b/two" }, { model: "a/one", effort: "persistent" }, { effort: "high" }, { effort: "xhigh" }, {}], override: [{ model: "b/two" }, { effort: "off" }, { effort: "persistent" }, { model: "a/one", effort: "high" }, { effort: "low" }] }, 12),
  ...(chance(8) ? { silent: true } : {}), ...(chance(8) ? { unattended: true } : {}),
});

type Step = Json;
const plan = (apart: boolean): Step[] => {
  const steps: Step[] = [];
  for (let turn = 0, turns = 2 + random(3); turn < turns; turn++) {
    const { text: words } = steps[steps.push({ send: sent() }) - 1]!.send;
    for (let count = random(14); count > 0; count--) {
      steps.push({ frame: frame(apart) });
      if (chance(4)) steps.push({ tasks: true });
      if (chance(4)) steps.push({ stopTask: pick(CHILDREN) });
      if (chance(3)) steps.push({ steer: pick([" focus ", "", "faster"]), answer: pick([{ result: { outcome: "injected" } }, { result: { outcome: "promptRequired" } }, { result: { outcome: "odd" } }, { error: { code: -32601, message: "Method not found" } }, { error: { code: -32603, message: "Internal error", data: { details: "busy" } } }]) });
      if (chance(2)) steps.push({ wait: 310 });
    }
    if (chance(8)) steps.push({ abort: true });
    if (chance(93)) {
      steps.push({ reply: chance(88) ? { result: { stopReason: pick(["end_turn", "end_turn", "end_turn", "end_turn", "max_tokens", "cancelled"]), ...some({ usage: [{ inputTokens: 10, outputTokens: 5, totalTokens: 15 }, { inputTokens: 0, outputTokens: 0, totalTokens: 0 }, { inputTokens: 7, outputTokens: 1, cachedReadTokens: 3, totalTokens: 11 }] }) } }
        : { error: pick([{ code: -32603, message: "Internal error", data: { details: "provider down" } }, { code: -32000, message: "Authentication required" }, ...["No goal is set.", "No active goal to pause.", "No paused goal to resume.", "A goal objective is limited to 4000 characters (got 4001).", "Goal paused: Ship it\nWaiting\nUsage: /goal <objective>"].map(told => ({ code: -32603, message: `Internal error: ${told}`, data: { service: "command" } }))]) } });
    } else steps.push({ stderr: "fatal: gone\n" }, { exit: 1 });
    // The engine answers a command before its work has ended; then the adapter looks every 200 ms.
    if (words === "/review now") for (let busy = steps.at(-1)!.busy = random(3); busy >= 0; busy--) {
      if (chance(60)) steps.push({ frame: frame(apart) });
      if (chance(6)) steps.push({ abort: true });
      steps.push({ wait: 200 });
    }
    for (let count = chance(45) ? 0 : random(9); count > 0; count--) {
      steps.push({ frame: frame(apart) });
      if (chance(12)) steps.push({ stopTask: pick(CHILDREN) });
      if (chance(15)) steps.push({ wait: pick([310, 730]) });
    }
    steps.push({ tasks: true });
    if (chance(60)) steps.push({ wait: 3100 }, { tasks: true });
  }
  return steps;
};

// ---- The engine --------------------------------------------------------------------
class Child extends EventEmitter {
  readonly stdin = new PassThrough();
  readonly stdout = new PassThrough();
  readonly stderr = new PassThrough();
  exitCode: number | null = null;
  constructor(readonly pid: number, onLine: (child: Child, message: Json) => void) {
    super();
    let input = "";
    this.stdin.setEncoding("utf8").on("data", (data: string) => {
      const lines = (input + data).split("\n");
      input = lines.pop()!;
      for (const line of lines) onLine(this, JSON.parse(line));
    });
  }
  send(message: unknown) { if (this.exitCode === null) this.stdout.write(`${JSON.stringify(message)}\n`); }
  exit(code: number) {
    if (this.exitCode !== null) return;
    this.exitCode = code;
    this.stdin.destroy();
    this.emit("exit", code, null);
    this.stdout.end(); this.stderr.end();
    this.emit("close", code, null);
  }
}

async function record(index: number): Promise<Json> {
  const dir = tempDir();
  const inDir = <T>(value: T): T => JSON.parse(JSON.stringify(value).split("$DIR").join(dir).split("$LONG").join("long ".repeat(3300)));
  // Long texts are only counted.
  const outDir = (value: unknown) => value === undefined ? undefined
    : JSON.parse(JSON.stringify(value).split(dir).join("$DIR").replace(/(?:long ?){100,}|a{100,}/g, run => `{${run.length} of ${run.slice(0, 4)}}`));
  writeFileSync(path.join(dir, "picture.png"), Buffer.from([0x89, 0x50, 0x4e, 0x47]));
  writeFileSync(path.join(dir, "LOUD.PNG"), "p");
  writeFileSync(path.join(dir, "notes with space é.txt"), "héllo\n");
  writeFileSync(path.join(dir, "data.bin"), Buffer.from([1, 0, 2]));
  writeFileSync(path.join(dir, "cut.txt"), `${"a".repeat(4095)}é`);
  writeFileSync(path.join(dir, "config.json"), JSON.stringify({ engine: "opencode", approvalMode: index % 7 === 6 ? "bypass" : "normal" }));
  const setup = {
    bypass: index % 7 === 6,
    initialize: { protocolVersion: 1, agentCapabilities: { ...(index % 2 ? { _meta: { "opencode/child-session-updates": true } } : {}), sessionCapabilities: { close: {}, resume: {} }, promptCapabilities: { image: index % 3 !== 2, embeddedContext: index % 4 !== 3 } }, ...(index % 9 === 8 ? { _meta: { steering: { supported: false } } } : {}) },
    // What `session/new` offers, and whether a change is answered with the new state.
    options: index % 10 === 9 ? [] : options("a/one", "default", "build"), confirms: index % 5 !== 4,
    // Follows the answer that opened the session.
    commands: { method: "session/update", params: { sessionId: "ses_main", update: { sessionUpdate: "available_commands_update", availableCommands: COMMANDS } } },
  };
  const children: Child[] = [];
  let events: unknown[] = [], wire: unknown[] = [], asked: unknown[] = [], prompts: Array<{ child: Child; id: number }> = [], steerAnswer: Json | undefined, turnCount = 0, busy = 0, commanded = false;
  let current = JSON.parse(JSON.stringify(setup.options)) as Json[];
  const onLine = (child: Child, message: Json) => {
    wire.push(outDir({ ...message, jsonrpc: undefined }));
    if (message.id === undefined || message.method === undefined) return;
    const reply = (result: unknown) => {
      child.send({ jsonrpc: "2.0", id: message.id, result });
      if (message.method === "session/new" || message.method === "session/resume") child.send({ jsonrpc: "2.0", ...setup.commands });
    };
    switch (message.method) {
      case "initialize": return reply(setup.initialize);
      case "session/new": return reply({ sessionId: "ses_main", configOptions: current });
      case "session/resume": return reply({ configOptions: current });
      case "session/prompt": return void prompts.push({ child, id: message.id });
      case "_session/steering":
        if (message.params.prompt[0].type === "image") return busy-- > 0 ? child.send({ jsonrpc: "2.0", id: message.id, error: { code: -32602, message: "Invalid params: image content has no data or uri" } }) : reply({ outcome: "promptRequired" });
        return child.send({ jsonrpc: "2.0", id: message.id, ...steerAnswer });
      case "session/set_config_option":
        current = current.map(option => option.id === message.params.configId ? { ...option, currentValue: message.params.value } : option);
        return reply(setup.confirms ? { configOptions: current } : {});
      default: return reply({});
    }
  };
  const adapter = new OpenCodeAcpAdapter("fake-opencode", {
    workspacePath: dir, configPath: path.join(dir, "config.json"), mcpServers: [], idleSweepIntervalMs: 0, childEnv: {},
    spawnFn: () => { const child = new Child(900 + children.length, onLine); children.push(child); return child as any; },
    killProcessTreeFn: pid => { wire.push({ kill: pid }); children.find(child => child.pid === pid)?.exit(0); },
  });
  const steps: Json[] = [], names = new Map<string, string>();
  // Handles are random: named in the order they show up, with the fields of every object sorted.
  const named = (value: unknown) => JSON.parse(JSON.stringify(sorted(value)).replace(/oc_sub_[0-9a-f]{20}/g, id => names.get(id) ?? names.set(id, `task${names.size + 1}`).get(id)!));
  let sessionId = `tarobot-${index}-test`, abort = new AbortController(), endings: unknown[] = [];
  const describe = (error: any) => ({ error: error.name, message: error.message, ...(failedTurnUsage(error) ? { usage: failedTurnUsage(error) } : {}), ...(error.reason ? { reason: error.reason } : {}) });

  const act = async (step: Step): Promise<Json | undefined> => {
    if (step.send) {
      const { text: words, authoredText, locale, instructions, turnInstructions, files, committed, override, silent, unattended } = inDir(step.send) as Json;
      const turn = ++turnCount, decisions: Json[] = [];
      step.decisions = decisions;
      abort = new AbortController();
      const input: any = {
        text: words, authoredText, locale, instructions, turnInstructions, files: files ?? [], committedConfig: committed, engineOverride: override, abortSignal: abort.signal,
        ...(silent ? {} : { onEngineEvent: (event: unknown) => { events.push([turn, event]); } }),
        ...(unattended ? {} : { onApprovalRequest: async (request: any) => {
          asked.push(outDir({ ...request, abortSignal: undefined }));
          const decision = decide(request);
          decisions.push(decision);
          if (decision.kind === "throws") throw new Error("no");
          if (decision.kind === "waits") return await new Promise(() => undefined);
          return decision.kind === "deny" ? { behavior: "deny" } : { behavior: "allow", scope: decision.kind, ...(decision.answers ? { updatedInput: { answers: decision.answers } } : {}) };
        } }),
        onEngineInputCommitted: () => { events.push([turn, "committed"]); },
      };
      adapter.sendUserMessage(sessionId, input).then(answer => { endings.push([turn, answer]); if (answer.sessionId) sessionId = answer.sessionId; }, error => { endings.push([turn, describe(error)]); });
    } else if (step.frame) {
      const child = children.at(-1);
      if (step.frame.raw !== undefined) child?.send(step.frame.raw);
      else child?.send({ jsonrpc: "2.0", ...(step.frame.method === "session/update" || step.frame.method.endsWith("/child_update") ? {} : { id: `ask${steps.length}` }), ...step.frame });
    } else if (step.reply) {
      const prompt = prompts.shift();
      busy = step.busy ?? 0;
      commanded ||= step.busy !== undefined;
      prompt?.child.send({ jsonrpc: "2.0", id: prompt.id, ...step.reply });
    } else if (step.wait) {
      // After a command the adapter looks again and again, each time after the last answer.
      const slice = commanded ? 10 : step.wait;
      for (let past = 0; past < step.wait; past += slice) { mock.timers.tick(slice); if (commanded) await settle(); }
    }
    else if (step.abort) abort.abort();
    else if (step.stderr) children.at(-1)?.stderr.write(step.stderr);
    else if (step.exit !== undefined) { prompts = []; children.at(-1)?.exit(step.exit); }
    else if (step.steer !== undefined) {
      steerAnswer = step.answer;
      const outcomes: unknown[] = [];
      const taken = await adapter.steerActiveTurn(sessionId, { text: step.steer, throwOnError: true, onOutcome: (outcome, meta) => { outcomes.push([outcome, meta?.live ?? null]); } }).catch(describe);
      return { taken, outcomes };
    } else if (step.stopTask) {
      const worker = (adapter as any).workers.get(sessionId), child = worker?.subagents.get(step.stopTask);
      return { stopped: await adapter.stopTask(sessionId, { taskId: child?.taskId ?? "unknown" }) };
    } else if (step.tasks) {
      const { tasks } = await adapter.listTasks(sessionId);
      const label = (id: string | undefined) => tasks.find(task => task.id === id)?.label ?? null;
      const lines = tasks.map(task => [task.label, task.kind, task.mode, task.status, task.canStop, task.progress ?? null, label(task.parentId), task.owner]);
      return { tasks: lines.map(line => JSON.stringify(line)).sort().map(line => JSON.parse(line)), pending: adapter.hasPendingNativeWork(), context: await adapter.getContextUsage(sessionId, undefined, { passive: true } as any) ?? null, commands: adapter.advertisedCommands().map(command => [command.name, command.description]) };
    }
    return undefined;
  };
  for (const step of plan(index % 2 === 1)) {
    const before = prompts.length + endings.length;
    const result = await act(step);
    await settle();
    // Attached files are read from the disk.
    for (let round = 0; step.send && prompts.length + endings.length === before && round < 2000; round++) await new Promise(resolve => realTimeout(resolve, 1));
    await settle();
    // No two steps happen in the same millisecond.
    mock.timers.tick(1);
    // Each receiver has its own order; between two of them there is none.
    const byTurn: Json = {};
    for (const [turn, event] of events as Array<[number, unknown]>) (byTurn[turn] ??= []).push(event);
    steps.push({ ...step, then: named({ ...(result ? { result } : {}), ...(events.length ? { events: outDir(byTurn) } : {}), ...(wire.length ? { wire } : {}), ...(asked.length ? { asked } : {}), ...(endings.length ? { endings: outDir(endings) } : {}) }) });
    events = []; wire = []; asked = []; endings = [];
  }
  const stopping = adapter.destroy();
  await settle();
  mock.timers.tick(20_000);
  await settle();
  await stopping;
  const byTurn: Json = {};
  for (const [turn, event] of events as Array<[number, unknown]>) (byTurn[turn] ??= []).push(event);
  steps.push({ destroy: true, then: named({ events: outDir(byTurn), wire, endings: outDir(endings) }) });
  rmSync(dir, { recursive: true, force: true });
  return { setup, steps };
}

mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: 1_766_600_000_000 });
console.error = console.warn = () => undefined;
const scenarios: Json[] = [];
for (let index = 0; index < SCENARIOS; index++) {
  reseed(77_000 + index * 7919);
  scenarios.push(await record(index));
}
save("opencode-turns", scenarios);
process.exit(0);
