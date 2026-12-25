#!/usr/bin/env node
// A stand-in for Claude Code in stream-json mode, with scripted turns. What it
// is told goes to `<folder of this file>/claude.log`.
import { randomUUID } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline";
import { thoughts } from "./fake-kit.mjs";
import { play, scripted } from "./fake-script.mjs";

const folder = path.dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const log = entry => appendFileSync(path.join(folder, "claude.log"), JSON.stringify(entry) + "\n");
if (args.includes("--version")) { console.log("2.1.300 (Claude Code)"); process.exit(0); }
log({ spawn: args.map(value => value.length > 400 ? `${value.slice(0, 400)}… (${value.length})` : value), cwd: process.cwd() });

// One answer without tools or a session: everything comes on standard input.
if (args.includes("--safe-mode")) {
  const input = readFileSync(0, "utf8"), steps = scripted(folder, input) ?? [{ say: '{"type":"reply"}\nA short answer.' }];
  log({ isolated: input, environment: Object.keys(process.env).filter(name => /^(?:TARO|CLAUDE|ANTHROPIC)/u.test(name)).sort() });
  const print = value => process.stdout.write(JSON.stringify(value) + "\n");
  print({ type: "system", subtype: "init", tools: [], mcp_servers: [] });
  let result = "";
  await play(steps, folder, input, log, { alive: () => true, say: async words => { result = words; print({ type: "assistant", message: { content: [{ type: "text", text: words }] } }); } });
  print({ type: "result", subtype: "success", is_error: false, result, usage: { input_tokens: 50, output_tokens: 10, cache_read_input_tokens: 0 }, total_cost_usd: 0.001 });
  process.exit(0);
}

const send = value => process.stdout.write(JSON.stringify(record(value)) + "\n");
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const resumed = args.indexOf("-r") >= 0 ? args[args.indexOf("-r") + 1] : args.indexOf("--resume") >= 0 ? args[args.indexOf("--resume") + 1] : undefined;
const session = resumed ?? `11111111-0000-4000-8000-${String(process.pid).padStart(12, "0")}`;
// Keeps the conversation where Claude Code keeps it, when a scenario puts
// `transcripts` next to this file. Whoever reads or copies it finds real files.
const transcript = existsSync(path.join(folder, "transcripts")) && path.join(process.env.CLAUDE_CONFIG_DIR ?? path.join(process.env.HOME, ".claude"), "projects", realpathSync(process.cwd()).replace(/[^a-zA-Z0-9]/gu, "-"), `${session}.jsonl`);
let head = transcript && existsSync(transcript) ? readFileSync(transcript, "utf8").trim().split("\n").map(line => JSON.parse(line)).findLast(entry => entry.type === "user" || entry.type === "assistant")?.uuid : null;
function record(value) {
  if (!transcript || value.type !== "user" && value.type !== "assistant" || value.parent_tool_use_id) return value;
  const uuid = value.uuid ?? randomUUID();
  mkdirSync(path.dirname(transcript), { recursive: true });
  appendFileSync(transcript, JSON.stringify({ parentUuid: head, isSidechain: false, userType: "external", cwd: process.cwd(), sessionId: session, version: "2.1.300", type: value.type, message: value.message, uuid, timestamp: new Date().toISOString() }) + "\n");
  head = uuid;
  return { ...value, uuid };
}
const levels = ["low", "medium", "high"];
const models = [
  { value: "default", resolvedModel: "claude-opus-5-6", displayName: "Default (recommended)", description: "Opus 5.6", supportsEffort: true, supportedEffortLevels: levels },
  { value: "sonnet", resolvedModel: "claude-sonnet-5-6", displayName: "Sonnet 5.6", description: "Everyday", supportsEffort: true, supportedEffortLevels: levels },
];
const waiting = new Map();
// The App's tools come from the host as an SDK MCP server over this stream.
const mcp = args.includes("--mcp-config") ? Object.entries(JSON.parse(readFileSync(args[args.indexOf("--mcp-config") + 1], "utf8")).mcpServers ?? {}).find(([, server]) => server.type === "sdk")?.[0] : undefined;
let nextRpc = 0;
function rpc(method, params, notification = false) {
  const request_id = `mcp-${++nextRpc}`;
  send({ type: "control_request", request_id, request: { subtype: "mcp_message", server_name: mcp, message: { jsonrpc: "2.0", ...(notification ? {} : { id: nextRpc }), method, params } } });
  return new Promise(resolve => waiting.set(request_id, resolve));
}
async function connectTools() {
  if (!mcp) return;
  await rpc("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "claude-code", version: "2.1.300" } });
  void rpc("notifications/initialized", {}, true);
  void rpc("tools/list", {});
}
let busy = false, interrupted = false, message = 0;
// A CLI that takes messages into a running turn, when a scenario puts `native` next to this file.
const native = existsSync(path.join(folder, "native")), waitingInputs = [];
let current;
const lifecycle = (uuid, state) => send({ type: "command_lifecycle", session_id: session, command_uuid: uuid, state });
const requesting = (...uuids) => send({ type: "system", subtype: "status", status: "requesting", session_id: session, user_message_uuids: uuids });

const tasks = new Map();
async function turn(entry) {
  const text = entry.notification ?? entry.text ?? entry;
  current = entry.uuid;
  busy = true; interrupted = false;
  const base = { session_id: session, parent_tool_use_id: null };
  if (entry.notification) send({ type: "user", ...base, origin: { kind: "task-notification" }, message: { role: "user", content: text } });
  else record({ type: "user", ...base, uuid: entry.uuid, message: { role: "user", content: text } });
  send({ type: "system", subtype: "init", session_id: session, cwd: process.cwd(), model: "claude-opus-5-6", tools: ["Bash", "Edit"], slash_commands: ["compact"], permissionMode: "default", mcp_servers: [], ...(native ? { capabilities: ["interrupt_receipt_v1", "interrupt_cancel_queued_v1", "interrupt_send_now_v1", "interrupt_requeue_taken_v1", "msg_lifecycle_v1", "request_marker_lists_v1"] } : {}) });
  if (native && current) { lifecycle(current, "started"); requesting(current); }
  const usage = { input_tokens: 900, output_tokens: 200, cache_read_input_tokens: 300, cache_creation_input_tokens: 0 };
  // Such a CLI also names the messages its result answers.
  const answered = native && current ? { user_message_uuids: [current] } : {};
  const content = block => send({ type: "assistant", ...base, message: { id: `msg_${++message}`, role: "assistant", model: "claude-opus-5-6", content: [block], usage } });
  const say = async (words, step = 8) => {
    const partial = args.includes("--include-partial-messages");
    if (partial) {
      send({ type: "stream_event", ...base, event: { type: "message_start", message: { id: `msg_${message + 1}`, role: "assistant", model: "claude-opus-5-6", content: [], usage } } });
      send({ type: "stream_event", ...base, event: { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } } });
      for (const word of words.split(/(?<=\s)/u)) { send({ type: "stream_event", ...base, event: { type: "content_block_delta", index: 0, delta: { type: "text_delta", text: word } } }); await wait(step); }
      send({ type: "stream_event", ...base, event: { type: "content_block_stop", index: 0 } });
    }
    content({ type: "text", text: words });
    if (partial) send({ type: "stream_event", ...base, event: { type: "message_stop" } });
    return words;
  };
  const tool = async (name, input, output, isError = false) => {
    const id = `toolu_${++message}`;
    content({ type: "tool_use", id, name, input });
    // Long enough for the card to show what the tool before this one said.
    await wait(text.includes("[[tools]]") ? 600 : 15);
    send({ type: "user", ...base, message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: output, is_error: isError }] } });
    return id;
  };
  let answer = "";
  const own = scripted(folder, text);
  if (own) await play(own, folder, text, log, {
    alive: () => !interrupted, act: async () => undefined,
    // The next request to the model also carries what has arrived since.
    take: async () => {
      const taken = waitingInputs.splice(0); if (!taken.length) return;
      answered.user_message_uuids?.push(...taken.map(({ uuid }) => uuid));
      for (const { uuid } of taken) lifecycle(uuid, "started");
      requesting(current, ...taken.map(({ uuid }) => uuid));
      log({ taken: taken.map(input => input.text) });
    },
    say: async words => { answer = await say(words); }, run: (command, output, exitCode) => tool("Bash", { command }, output, !!exitCode),
    tool: async (name, input) => {
      const id = `toolu_${++message}`;
      content({ type: "tool_use", id, name: `mcp__${mcp}__${name}`, input });
      const reply = await rpc("tools/call", { name, arguments: input, _meta: { "claudecode/toolUseId": id } });
      const result = reply?.response?.mcp_response?.result;
      send({ type: "user", ...base, message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: result?.content ?? "failed", is_error: !!result?.isError }] } });
      return result ?? reply;
    },
    // Work that goes on after the answer, until the scenario releases it.
    task: async ({ id: task_id, description, until }) => {
      const tool_use_id = `toolu_${++message}`, about = { task_id, tool_use_id, task_type: "local_bash", description };
      content({ type: "tool_use", id: tool_use_id, name: "Bash", input: { command: description, run_in_background: true } });
      send({ type: "system", subtype: "task_started", session_id: session, ...about, is_backgrounded: true });
      send({ type: "user", ...base, message: { role: "user", content: [{ type: "tool_result", tool_use_id, content: `Command running in background with ID: ${task_id}` }] } });
      tasks.set(task_id, { stopped: false });
      void (async () => {
        while (!existsSync(path.join(folder, until)) && !tasks.get(task_id).stopped) await wait(20);
        while (busy) await wait(20);
        const status = tasks.get(task_id).stopped ? "stopped" : "completed";
        tasks.delete(task_id);
        send({ type: "system", subtype: "task_notification", session_id: session, task_id, tool_use_id, status, summary: `${description} ${status}` });
        if (status === "stopped") return;
        queue.push({ notification: `<task-notification><task-id>${task_id}</task-id><status>${status}</status></task-notification>`, task_id }); void pump();
      })();
    },
  });
  const scenario = own ? "scripted" : /\[\[([a-z-]+)\]\]/u.exec(text)?.[1] ?? "plain";
  if (own) { /* played above */ }
  else if (scenario === "tools") {
    const thinking = thoughts.join(""), event = value => send({ type: "stream_event", ...base, event: value }), partial = args.includes("--include-partial-messages");
    if (partial) {
      event({ type: "message_start", message: { id: `msg_${message + 1}`, role: "assistant", model: "claude-opus-5-6", content: [], usage } });
      event({ type: "content_block_start", index: 0, content_block: { type: "thinking", thinking: "", signature: "" } });
      for (const thought of thoughts) event({ type: "content_block_delta", index: 0, delta: { type: "thinking_delta", thinking: thought } });
      event({ type: "content_block_stop", index: 0 });
    }
    content({ type: "thinking", thinking, signature: "x" });
    if (partial) event({ type: "message_stop" });
    await tool("Bash", { command: "ls -la", description: "List files" }, "total 0\nnotes.md\n");
    await tool("Bash", { command: "cat missing.txt" }, "cat: missing.txt: No such file or directory", true);
    await tool("TodoWrite", { todos: [{ content: "Read", status: "completed", activeForm: "Reading" }, { content: "Write", status: "in_progress", activeForm: "Writing" }] }, "ok");
    answer = await say("Done. The notes have **two** lines now.");
  } else if (scenario === "approve") {
    const id = `toolu_${++message}`, request_id = `perm-${message}`;
    content({ type: "tool_use", id, name: "Bash", input: { command: "rm -rf build" } });
    send({ type: "control_request", request_id, request: { subtype: "can_use_tool", tool_name: "Bash", input: { command: "rm -rf build" }, tool_use_id: id, permission_suggestions: [] } });
    const reply = await new Promise(resolve => waiting.set(request_id, resolve));
    log({ permission: reply });
    const allowed = reply?.response?.behavior === "allow";
    send({ type: "user", ...base, message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: allowed ? "" : "denied", is_error: !allowed }] } });
    answer = await say(allowed ? "Build folder removed." : "Left the build folder alone.");
  } else if (scenario === "ask") {
    const id = `toolu_${++message}`, request_id = `perm-${message}`;
    const input = { questions: [{ question: "Which colour?", header: "Colour", multiSelect: false, options: [{ label: "Blue", description: "Calm" }, { label: "Red", description: "Loud" }] }] };
    content({ type: "tool_use", id, name: "AskUserQuestion", input });
    send({ type: "control_request", request_id, request: { subtype: "can_use_tool", tool_name: "AskUserQuestion", input, tool_use_id: id } });
    const reply = await new Promise(resolve => waiting.set(request_id, resolve));
    log({ question: reply });
    send({ type: "user", ...base, message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: "answered" }] } });
    answer = await say(`You chose ${JSON.stringify(reply?.response?.updatedInput?.answers ?? null)}.`);
  } else if (scenario === "tool-call" && mcp) {
    const id = `toolu_${++message}`, name = `mcp__${mcp}__app_capability`, input = { topic: "widgets" };
    content({ type: "tool_use", id, name, input });
    const reply = await rpc("tools/call", { name: "app_capability", arguments: input, _meta: { "claudecode/toolUseId": id } });
    const result = reply?.response?.mcp_response?.result;
    log({ toolCall: JSON.stringify(result ?? reply).slice(0, 400) });
    send({ type: "user", ...base, message: { role: "user", content: [{ type: "tool_result", tool_use_id: id, content: result?.content ?? "failed", is_error: !!result?.isError }] } });
    answer = await say("Read the guide.");
  } else if (["file", "image", "choice"].includes(scenario)) {
    const file = path.join(process.cwd(), scenario === "image" ? "dot.png" : "report.txt");
    writeFileSync(file, scenario === "image" ? Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64") : "report\n".repeat(40));
    answer = await say(scenario === "choice" ? "Please choose.\n\n```tool-call\n" + JSON.stringify({ name: "send.choice", payload: { question: "Which one?", options: ["First", "Second"] } }) + "\n```" : `Here it is.\n\n[send-${scenario}:${file}]`);
  } else if (scenario === "long") {
    answer = await say(Array.from({ length: 700 }, (_, index) => `Line ${index + 1} of a long answer with some 中文 and emoji 🎉.`).join("\n"), 0);
  } else if (scenario === "slow") {
    await say("Working on it.");
    for (let step = 0; step < 200 && !interrupted; step++) await wait(50);
    if (!interrupted) answer = await say("Finished the slow work.");
  } else if (scenario === "fail") {
    send({ type: "result", subtype: "error_during_execution", is_error: true, session_id: session, duration_ms: 10, num_turns: 1, errors: ["The model is overloaded."], usage, total_cost_usd: 0 });
    busy = false; return;
  } else if (scenario === "crash") {
    await say("About to crash."); console.error("fixture crash"); process.exit(7);
  } else answer = await say(`Echo: ${text.split("\n").filter(line => line && !line.includes(folder.slice(0, -4))).at(-1)?.slice(0, 80)}`);
  if (interrupted) send({ type: "result", subtype: "error_during_execution", is_error: true, session_id: session, ...answered, duration_ms: 10, num_turns: 1, errors: ["[ede_diagnostic] interrupted"], usage, total_cost_usd: 0 });
  else send({ type: "result", subtype: "success", ...(entry.notification ? { task_id: entry.task_id, status: "completed", origin: { kind: "task-notification" } } : {}), is_error: false, result: answer, session_id: session, ...answered, duration_ms: 10, duration_api_ms: 9, num_turns: 1, total_cost_usd: 0.01, usage, modelUsage: { "claude-opus-5-6": { inputTokens: 900, outputTokens: 200, cacheReadInputTokens: 300, cacheCreationInputTokens: 0, contextWindow: 200000, costUSD: 0.01 } } });
  if (native && current) lifecycle(current, "completed");
  busy = false;
  // What was not taken into the turn becomes a turn of its own.
  queue.push(...waitingInputs.splice(0));
}

const queue = [], cancelled = new Set();
async function pump() { while (!busy && queue.length) await turn(queue.shift()); }
createInterface({ input: process.stdin }).on("line", line => {
  const frame = JSON.parse(line);
  if (frame.type === "control_response") { const id = frame.response?.request_id, tools = frame.response?.response?.mcp_response?.result?.tools; if (tools) log({ tools }); waiting.get(id)?.(frame.response); waiting.delete(id); return; }
  if (frame.type === "control_request") {
    log({ control: frame.request });
    const reply = response => send({ type: "control_response", response: { subtype: "success", request_id: frame.request_id, response } });
    if (frame.request?.subtype === "initialize") { void connectTools(); return reply({ commands: [{ name: "compact", description: "Compact", argumentHint: "" }], models, unavailable_models: [], output_style: "default" }); }
    if (frame.request?.subtype === "stop_task" && tasks.has(frame.request.task_id)) { tasks.get(frame.request.task_id).stopped = true; return reply({}); }
    // Questions beside the conversation, answered from a rule or with an echo.
    if (frame.request?.subtype === "side_question") {
      const { question } = frame.request, steps = scripted(folder, question) ?? [{ say: `Aside: ${question.split("\n").at(-1).slice(0, 80)}` }];
      let words = "";
      void play(steps, folder, question, log, { alive: () => !cancelled.has(frame.request_id), say: async value => { words = value; } }).then(() => { if (!cancelled.has(frame.request_id)) reply({ response: words }); });
      return;
    }
    if (native && frame.request?.subtype === "interrupt" && frame.request.send_now) return reply({ still_queued: waitingInputs.map(({ uuid }) => uuid), send_now: "delivering" });
    if (native && frame.request?.subtype === "cancel_async_message") {
      const index = waitingInputs.findIndex(({ uuid }) => uuid === frame.request.message_uuid);
      if (index >= 0) { lifecycle(waitingInputs[index].uuid, "cancelled"); waitingInputs.splice(index, 1); }
      return reply({ cancelled: index >= 0 });
    }
    if (frame.request?.subtype === "interrupt" && existsSync(path.join(folder, "deaf"))) return; // a CLI that hangs
    if (frame.request?.subtype === "interrupt") { interrupted = true; return reply({}); }
    if (["set_model", "set_permission_mode", "get_context_usage"].includes(frame.request?.subtype)) return reply({});
    return send({ type: "control_response", response: { subtype: "error", request_id: frame.request_id, error: `Unsupported control request subtype: ${frame.request?.subtype}` } });
  }
  if (frame.type === "control_cancel_request") { log(frame); cancelled.add(frame.request_id); return; }
  if (frame.type !== "user") return;
  log({ user: frame });
  const content = frame.message.content;
  const words = typeof content === "string" ? content : content.filter(part => part.type === "text").map(part => part.text).join("\n");
  if (native && frame.uuid) {
    lifecycle(frame.uuid, "queued");
    if (busy) { waitingInputs.push({ uuid: frame.uuid, text: words }); return; }
    queue.push({ uuid: frame.uuid, text: words });
  } else queue.push(words);
  void pump();
}).on("close", () => process.exit(0));
