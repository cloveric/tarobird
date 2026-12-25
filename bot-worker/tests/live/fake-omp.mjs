#!/usr/bin/env node
// A stand-in for oh-my-pi (`omp --mode rpc-ui`), protocol 2, with the answers of
// bot-worker/vectors/omp.ts. It loads the real approval bridge the way OMP does
// (`--extension <file>`). See fake-codex.mjs.
import { appendFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import { appCalls, grow, log, logStart, plainAnswer, scenarioOf, tableText, thoughts, wait, words } from "./fake-kit.mjs";

const args = process.argv.slice(2), flag = name => args.includes(name) ? args[args.indexOf(name) + 1] : undefined;
if (args.includes("--version")) { console.log("omp/17.3.0"); process.exit(0); }
logStart();
if (!flag("--mode")?.startsWith("rpc")) { console.error(`unsupported ${args[0]}`); process.exit(2); }

const send = value => process.stdout.write(JSON.stringify(value) + "\n");
const model = (provider, id, reasoning) => ({ id, name: id, provider, reasoning, input: ["text", "image"], contextWindow: 200000, maxTokens: 16384, ...(reasoning ? { thinking: { efforts: ["low", "medium", "high"] } } : {}) });
const models = [model("fixture", "one", true), model("fixture", "two", false)];
const usage = { input: 1200, output: 300, cacheRead: 400, cacheWrite: 0, totalTokens: 1900, cost: { total: 0.01 } };
const state = {
  model: models[0], thinkingLevel: "medium", isStreaming: false, isCompacting: false, isSettled: true, hasPendingAsyncWork: false, steeringMode: "one-at-a-time", followUpMode: "one-at-a-time", interruptMode: "immediate",
  sessionId: "omp-fixture", autoCompactionEnabled: true, contextUsage: { tokens: 1500, contextWindow: 200000, percent: 0.75 },
};
let entries = [], run, call = 0, dialog = 0, goal = null;
const queue = { steering: [], followUp: [] }, dialogs = new Map(), handlers = new Map(), btw = [], hostTools = new Set();
const queued = () => send({ type: "queue_update", steering: [...queue.steering], followUp: [...queue.followUp] });

// A session is a file whose first line names it.
const open = file => { state.sessionFile = file; entries = existsSync(file) ? readFileSync(file, "utf8").trim().split("\n").slice(1).map(line => JSON.parse(line)) : []; };
const append = entry => {
  entries.push({ id: `e${entries.length + 1}`, parentId: entries.at(-1)?.id ?? null, timestamp: "2026-01-01T00:00:00.000Z", ...entry });
  if (!state.sessionFile) return;
  if (!existsSync(state.sessionFile)) { mkdirSync(path.dirname(state.sessionFile), { recursive: true }); appendFileSync(state.sessionFile, JSON.stringify({ type: "session", id: state.sessionId, timestamp: "2026-01-01T00:00:00.000Z", cwd: process.cwd() }) + "\n"); }
  appendFileSync(state.sessionFile, JSON.stringify(entries.at(-1)) + "\n");
};

async function prompt(id, text) {
  run = { id, aborted: false, controller: new AbortController() };
  const current = run;
  state.isStreaming = true; state.isSettled = false;
  const user = content => { append({ type: "message", message: { role: "user", content } }); send({ type: "message_start", message: { role: "user", content, timestamp: 1000 } }); send({ type: "message_end", message: { role: "user", content, timestamp: 1000 } }); };
  const say = async (answer, { delay = 8, thinking } = {}) => {
    if (current.aborted) return;
    const delta = (type, value) => send({ type: "message_update", assistantMessageEvent: { type, delta: value } });
    send({ type: "message_start", message: { role: "assistant", content: [] } });
    for (const thought of thinking ?? []) delta("thinking_delta", thought);
    for (const word of words(answer)) { if (current.aborted) return; delta("text_delta", word); if (delay) await wait(delay); }
    const message = { role: "assistant", content: [{ type: "text", text: answer }], stopReason: "stop", usage };
    send({ type: "message_end", message }); append({ type: "message", message });
  };
  const tool = async (toolName, input, output, isError = false) => {
    const toolCallId = `call_${++call}`;
    send({ type: "tool_execution_start", toolCallId, toolName, args: input });
    const blocked = await handlers.get("tool_call")?.({ toolName, toolCallId, input }, { signal: current.controller.signal });
    if (blocked) log({ blocked });
    if (toolName === "bash" && !blocked) await grow(output, (_sofar, delta) => send({ type: "tool_stream_update", toolCallId, toolName, delta })); else await wait(15);
    if (current.aborted) return false;
    if (hostTools.has(toolName) && !blocked) {
      const id = `host-${toolCallId}`;
      send({ type: "host_tool_call", id, toolCallId, toolName, arguments: input });
      const app = await new Promise(resolve => dialogs.set(id, resolve));
      output = app.result.content[0].text; isError = !!app.isError;
    }
    send({ type: "tool_execution_end", toolCallId, toolName, result: { content: [{ type: "text", text: blocked?.block ? blocked.reason : output }], ...(toolName === "bash" && !blocked ? { exitCode: isError ? 1 : 0 } : {}) }, isError: isError || !!blocked, durationMs: 5 });
    return !blocked;
  };
  let error;
  send({ type: "agent_start" }); send({ type: "turn_start" });
  user(text);
  const scenario = scenarioOf(text);
  switch (scenario) {
    case "tools": {
      send({ type: "tool_execution_end", toolName: "todo", toolCallId: "todo", result: { details: { storage: "session", phases: [{ name: "Work", tasks: [{ content: "Read", status: "completed" }, { content: "Write", status: "in_progress" }] }] } } });
      await tool("bash", { command: "ls -la" }, "total 0\nnotes.md\n");
      await tool("bash", { command: "cat missing.txt" }, "cat: missing.txt: No such file or directory\n", true);
      await tool("edit", { path: path.join(process.cwd(), "notes.md"), oldText: "one\n", newText: "one\ntwo\n" }, "Edited");
      await say(tableText, { thinking: thoughts });
      break;
    }
    case "app-tool": for (const [name, input] of appCalls()) await tool(name, input, "No such tool", true); await say("Used the App."); break;
    case "approve": await say(await tool("bash", { command: "rm -rf build" }, "removed\n") ? "Build folder removed." : "Left the build folder alone."); break;
    case "ask": {
      const request = `dialog-${++dialog}`;
      send({ type: "extension_ui_request", id: request, method: "ask", questions: [{ id: "q", question: "Which colour?", header: "Colour", options: [{ label: "Blue", description: "Calm" }, { label: "Red", description: "Loud" }] }] });
      const answer = await new Promise(resolve => dialogs.set(request, resolve));
      await say(`You chose ${JSON.stringify(answer.answers ?? null)}.`);
      break;
    }
    case "slow":
      await say("Working on it.");
      for (let step = 0; step < 200 && !current.aborted && !queue.steering.length; step++) await wait(50);
      if (current.aborted) break;
      if (queue.steering.length) {
        const steered = queue.steering.shift(); queued();
        user(steered);
        await say(`Steered: ${steered.split("\n").at(-1)}`);
      } else await say("Finished the slow work.");
      break;
    case "fail": await say("Starting."); error = { message: "The model is overloaded.", provider: "fixture", model: "one", httpStatus: 529, retryable: true }; break;
    case "crash":
      await say("About to crash.");
      console.error("fixture crash");
      process.exit(7);
    // eslint-disable-next-line no-fallthrough
    default: await say(plainAnswer(scenario, text) ?? "", { delay: scenario === "long" ? 0 : 8 });
  }
  if (!current.aborted) finish(error ? "error" : "completed", error);
}
function finish(status, error) {
  const { id } = run;
  run = undefined; state.isStreaming = false; state.isSettled = true;
  send({ type: "turn_end" }); send({ type: "agent_end", isTerminal: true });
  send({ type: "prompt_result", id, agentInvoked: true, status, ...(error ? { error } : {}), sessionSettled: true });
}

async function answer(command) {
  switch (command.type) {
    case "negotiate_protocol": return { protocolVersion: 2 };
    case "get_state": return { ...state, configuredThinkingLevel: state.thinkingLevel, goal, messageCount: entries.length, pendingMessageCount: queue.steering.length + queue.followUp.length };
    case "get_available_models": return { models };
    case "get_available_thinking_levels": return { levels: state.model.reasoning ? ["off", "low", "medium", "high"] : ["off"] };
    case "get_available_commands": return { commands: [{ name: "compact", source: "builtin", description: "Compact the context" }, { name: "review", source: "prompt", description: "Review the changes" }] };
    case "open_session": open(path.join(command.sessionDir, "fixture.jsonl")); return { cancelled: false };
    case "switch_session": open(command.sessionPath); return { cancelled: false };
    case "new_session": open(path.join(path.dirname(state.sessionFile ?? process.cwd()), `fixture-${Date.now()}.jsonl`)); return { cancelled: false };
    case "set_model": {
      const found = models.find(entry => entry.provider === command.provider && entry.id === command.modelId);
      if (!found) throw new Error(`Model not found: ${command.provider}/${command.modelId}`);
      state.model = found;
      return found;
    }
    case "set_thinking_level": state.thinkingLevel = command.level === "inherit" ? "medium" : command.level; return {};
    case "steer": queue.steering.push(command.message); queued(); return {};
    case "follow_up": queue.followUp.push(command.message); queued(); return {};
    case "abort": if (run) { run.aborted = true; run.controller.abort(); finish("aborted"); } return {};
    case "get_entries": return { entries: command.since === undefined ? entries : entries.slice(entries.findIndex(entry => entry.id === command.since) + 1), leafId: entries.at(-1)?.id ?? null };
    case "get_tree": return { tree: entries.reduceRight((children, entry) => [{ entry, children }], []), leafId: entries.at(-1)?.id ?? null };
    case "get_session_stats": return { sessionId: state.sessionId, totalMessages: entries.length, tokens: { input: 1200, output: 300, cacheRead: 400, cacheWrite: 0, total: 1900 }, cost: 0.01, contextUsage: state.contextUsage };
    case "get_subagents": return { subagents: [] };
    case "set_host_tools": hostTools.clear(); for (const { name } of command.tools) hostTools.add(name); return { toolNames: [...hostTools] };
    case "set_subagent_subscription": case "set_ask_dialog": case "set_steering_mode": case "set_follow_up_mode": case "set_interrupt_mode": case "set_fast_mode": case "set_slow_mode": case "set_session_name": case "abort_bash": return {};
    case "compact": send({ type: "manual_compaction_start" }); await wait(30); send({ type: "manual_compaction_end" }); return { summary: "A short summary.", tokensBefore: 1500 };
    case "goal":
      if (command.op === "create") goal = { objective: command.objective, status: "active", tokensUsed: 0, timeUsedSeconds: 0 };
      else if (command.op === "drop") goal = null;
      else if (command.op !== "get" && goal) goal = { ...goal, status: command.op === "pause" ? "paused" : "active" };
      return { goal };
    case "btw": {
      const record = { id: command.recordId ?? `btw-${btw.length + 1}`, question: command.question, answer: "", status: "running", leafId: null, createdAt: Date.now(), updatedAt: Date.now() };
      btw.push(record); send({ type: "btw_record", record });
      setTimeout(() => {
        for (const word of words("A side answer.")) send({ type: "btw_delta", recordId: record.id, delta: word });
        Object.assign(record, { answer: "A side answer.", status: "complete", updatedAt: Date.now() }); send({ type: "btw_record", record });
      }, 30);
      return { record };
    }
    case "btw_cancel": return {};
    case "get_btw_history": return { records: btw };
  }
  throw Object.assign(new Error(`unsupported fixture command ${command.type}`), { code: "unknown_command" });
}

const extensionPath = flag("--extension");
if (extensionPath) {
  const loaded = await import(pathToFileURL(extensionPath).href);
  await loaded.default({
    on: (event, handler) => handlers.set(event, handler),
    getAllTools: () => ["read", "bash", "edit", "write"].map(name => ({ name, description: `OMP's ${name}`, sourceInfo: { path: `builtin:${name}`, source: "builtin" } })),
  });
}
createInterface({ input: process.stdin }).on("line", async line => {
  const command = JSON.parse(line);
  if (command.type === "extension_ui_response" || command.type === "host_tool_result") { log({ answer: command }); dialogs.get(command.id)?.(command); dialogs.delete(command.id); return; }
  log(command.id === undefined ? command : { ...command, id: "<id>" });
  const reply = extra => send({ id: command.id, type: "response", command: command.type, ...extra });
  try {
    if (command.type !== "prompt") return reply({ success: true, data: await answer(command) });
    if (state.isStreaming) {
      if (!command.streamingBehavior) throw Object.assign(new Error("Agent is already processing."), { code: "session_busy" });
      return reply({ success: true, data: await answer({ type: command.streamingBehavior === "followUp" ? "follow_up" : "steer", message: command.message }) });
    }
    reply({ success: true, data: {} });
    await prompt(command.id, command.message);
  } catch (error) { reply({ success: false, error: error.message, ...(error.code ? { code: error.code } : {}) }); }
}).on("close", () => process.exit(0));
send({ type: "ready", protocolVersion: 1, supportedProtocolVersions: [1, 2], maxFrameBytes: 1048576, maxReassembledFrameBytes: 67108864 });
