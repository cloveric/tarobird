#!/usr/bin/env node
// A stand-in for `pi --mode rpc`, shaped after tests/helpers/pi-fake-rpc.ts. It
// loads the real bridge extension the way Pi does (`-e <file>`), so approvals,
// instructions and App tools take the way they take in Pi. See fake-codex.mjs.
import { appendFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";
import { appCalls, grow, log, logStart, plainAnswer, scenarioOf, tableText, thoughts, wait, words } from "./fake-kit.mjs";

const args = process.argv.slice(2), flag = name => args.includes(name) ? args[args.indexOf(name) + 1] : undefined;
if (args.includes("--version")) { console.log("1.6.0"); process.exit(0); }
logStart();
if (flag("--mode") !== "rpc") { console.error(`unsupported ${args[0]}`); process.exit(2); }

const send = value => process.stdout.write(JSON.stringify(value) + "\n");
const model = (provider, id, reasoning) => ({ id, name: id, provider, api: "openai-completions", baseUrl: "http://127.0.0.1:1/v1", reasoning, input: ["text", "image"], contextWindow: 32000, maxTokens: 4096, cost: { input: 1, output: 2, cacheRead: 0.1, cacheWrite: 0 } });
const models = [model("fixture", "one", true), model("fixture", "two", false)];
const usage = { input: 1200, output: 300, cacheRead: 400, cacheWrite: 0, totalTokens: 1900, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0.01 } };

// Sessions are files, as in Pi: the first line names the session.
let sessionFile = flag("--session"), entries = [], sessionId = flag("--session-id") ?? "fixture-session";
if (sessionFile && existsSync(sessionFile)) {
  const [header, ...rest] = readFileSync(sessionFile, "utf8").trim().split("\n").map(line => JSON.parse(line));
  sessionId = header.id; entries = rest;
}
const fileFor = id => path.join(flag("--session-dir") ?? path.join(process.env.HOME, ".pi"), `2026-01-01T00-00-00-000Z_${id}.jsonl`);
const saves = !args.includes("--no-session");
if (saves) sessionFile ??= fileFor(sessionId);
const write = () => {
  if (!saves || !entries.some(entry => entry.message?.role === "assistant")) return;
  const fresh = !existsSync(sessionFile);
  if (fresh) { mkdirSync(path.dirname(sessionFile), { recursive: true }); appendFileSync(sessionFile, JSON.stringify({ type: "session", version: 3, id: sessionId, timestamp: "2026-01-01T00:00:00.000Z", cwd: process.cwd() }) + "\n"); }
  for (const entry of fresh ? entries : entries.slice(-1)) appendFileSync(sessionFile, JSON.stringify(entry) + "\n");
};
const append = entry => { entries.push({ id: `e${entries.length + 1}`, parentId: entries.at(-1)?.id ?? null, timestamp: "2026-01-01T00:00:00.000Z", ...entry }); write(); };

const state = { model: models[0], thinkingLevel: "medium", isStreaming: false, isCompacting: false, steeringMode: "one-at-a-time", followUpMode: "one-at-a-time", autoCompactionEnabled: true };
const levels = () => state.model.reasoning ? ["off", "minimal", "low", "medium", "high"] : ["off"];
const queue = { steering: [], followUp: [] }, dialogs = new Map();
let run, call = 0, dialog = 0;

// The part of Pi's extension interface that the bridge uses.
const handlers = new Map(), tools = new Map(), commands = new Map(), extensionPath = flag("-e");
let active = ["read", "bash", "edit", "write"];
const builtin = active.map(name => ({ name, description: `Pi's ${name}`, exposure: "direct", sourceInfo: { path: `builtin:${name}`, source: "builtin", scope: "temporary", origin: "top-level" } }));
const own = { path: extensionPath, source: "cli", scope: "temporary", origin: "top-level" };
const api = {
  on: (event, handler) => handlers.set(event, handler),
  registerTool(definition) { log({ registered: definition.name }); if (!tools.has(definition.name)) active.push(definition.name); tools.set(definition.name, definition); },
  registerCommand: (name, definition) => commands.set(name, definition),
  getAllTools: () => [...builtin, ...[...tools.values()].map(tool => ({ name: tool.name, description: tool.description, exposure: "direct", sourceInfo: own }))],
  getCommands: () => [...commands.keys()].map(name => ({ name, source: "extension", sourceInfo: own })),
  getActiveTools: () => [...active],
  setActiveTools: names => { active = [...names]; },
  setLabel: (entryId, label) => log({ label: [entryId, label ?? null] }),
  getSettings: () => ({ defaultProvider: "fixture", compaction: { enabled: true } }),
  registerMcpServer: (name, config) => log({ mcpServer: name, config }),
  unregisterMcpServer: name => log({ removedMcpServer: name }),
};
const context = { navigateTree: async (id, options) => { log({ navigate: id, options }); return { cancelled: false }; }, reload: async () => log({ reload: true }), fork: async (id, options) => { log({ fork: id, options }); return { cancelled: true }; } };

async function prompt(text) {
  run = { aborted: false, controller: new AbortController() };
  const current = run;
  state.isStreaming = true;
  const user = content => { append({ type: "message", message: { role: "user", content } }); send({ type: "message_start", message: { role: "user", content } }); send({ type: "message_end", message: { role: "user", content } }); };
  const before = await handlers.get("before_agent_start")?.({ systemPrompt: "Pi's own instructions." });
  log({ systemPrompt: before?.systemPrompt ?? null });
  send({ type: "agent_start" }); send({ type: "turn_start" });
  user(text);
  const say = async (answer, { delay = 8, thinking, error } = {}) => {
    if (current.aborted) return;
    send({ type: "message_start", message: { role: "assistant", content: [], stopReason: "pending" } });
    const update = assistantMessageEvent => send({ type: "message_update", usage, assistantMessageEvent });
    if (thinking) { update({ type: "thinking_start", contentIndex: 0 }); for (const delta of thinking) update({ type: "thinking_delta", contentIndex: 0, delta }); update({ type: "thinking_end", contentIndex: 0, content: thinking.join("") }); }
    update({ type: "text_start", contentIndex: 0 });
    for (const word of words(answer)) { if (current.aborted) return; update({ type: "text_delta", contentIndex: 0, delta: word }); if (delay) await wait(delay); }
    update({ type: "text_end", contentIndex: 0, content: answer });
    const message = { role: "assistant", content: [{ type: "text", text: answer }], provider: state.model.provider, model: state.model.id, usage, stopReason: error ? "error" : "stop", ...(error ? { errorMessage: error } : {}), thinkingLevel: state.thinkingLevel };
    send({ type: "message_end", message }); append({ type: "message", message }); send({ type: "turn_end", message, toolResults: [] });
  };
  const tool = async (toolName, input, output, isError = false) => {
    const toolCallId = `call_${++call}`;
    send({ type: "tool_execution_start", toolCallId, toolName, args: input });
    const blocked = await handlers.get("tool_call")?.({ toolName, toolCallId, input }, { signal: current.controller.signal });
    if (blocked) log({ blocked });
    if (toolName === "bash" && !blocked) await grow(output, sofar => send({ type: "tool_execution_update", toolCallId, toolName, args: input, partialResult: { content: [{ type: "text", text: sofar }] } })); else await wait(15);
    if (current.aborted) return false;
    // Pi runs a tool of an extension itself.
    const app = blocked?.block ? undefined : await tools.get(toolName)?.execute(toolCallId, input, current.controller.signal, undefined, context);
    if (app) { log({ app: toolName, result: app }); output = app.content[0].text; isError = !!app.isError; }
    const answer = blocked?.block ? blocked.reason : output;
    send({ type: "tool_execution_end", toolCallId, toolName, result: { content: [{ type: "text", text: answer }], ...(toolName === "bash" && !blocked ? { structuredContent: { output, truncated: false, exit_code: isError ? 1 : 0 } } : {}) }, isError: isError || !!blocked, durationMs: 5 });
    return !blocked;
  };
  const scenario = scenarioOf(text);
  switch (scenario) {
    case "tools": {
      await tool("bash", { command: "ls -la" }, "total 0\nnotes.md\n");
      await tool("bash", { command: "cat missing.txt" }, "cat: missing.txt: No such file or directory\n", true);
      await tool("edit", { path: path.join(process.cwd(), "notes.md"), edits: [{ oldText: "one\n", newText: "one\ntwo\n" }] }, "Edited");
      await say(tableText, { thinking: thoughts });
      break;
    }
    case "app-tool": for (const [name, input] of appCalls()) await tool(name, input, "No such tool", true); await say("Used the App."); break;
    case "approve": await say(await tool("bash", { command: "rm -rf build" }, "removed\n") ? "Build folder removed." : "Left the build folder alone."); break;
    case "ask": {
      const id = `dialog-${++dialog}`;
      send({ type: "extension_ui_request", id, method: "select", title: "Which colour?", options: ["Blue", "Red"] });
      const answer = await new Promise(resolve => dialogs.set(id, resolve));
      await say(`You chose ${JSON.stringify(answer.value ?? null)}.`);
      break;
    }
    case "slow":
      await say("Working on it.");
      for (let step = 0; step < 200 && !current.aborted && !queue.steering.length; step++) await wait(50);
      if (current.aborted) break;
      if (queue.steering.length) {
        const steered = queue.steering.shift();
        send({ type: "queue_update", steering: [...queue.steering], followUp: [...queue.followUp] });
        send({ type: "turn_start" }); user(steered);
        await say(`Steered: ${steered.split("\n").at(-1)}`);
      } else await say("Finished the slow work.");
      break;
    case "fail": await say("Starting.", { error: "The model is overloaded." }); break;
    case "crash":
      await say("About to crash.");
      console.error("fixture crash");
      process.exit(7);
    // eslint-disable-next-line no-fallthrough
    default: await say(plainAnswer(scenario, text) ?? "", { delay: scenario === "long" ? 0 : 8 });
  }
  if (current.aborted) return;
  run = undefined; state.isStreaming = false;
  send({ type: "agent_end", messages: [], willRetry: false }); send({ type: "agent_settled", aborted: false });
}

async function answer(command) {
  switch (command.type) {
    case "get_state": return { ...state, ...(saves ? { sessionFile } : {}), sessionId, messageCount: entries.length, pendingMessageCount: queue.steering.length + queue.followUp.length };
    case "get_available_models": return { models };
    case "get_available_thinking_levels": return { levels: levels() };
    case "set_model": {
      const found = models.find(entry => entry.provider === command.provider && entry.id === command.modelId);
      if (!found) throw new Error(`Model not found: ${command.provider}/${command.modelId}`);
      state.model = found;
      if (!levels().includes(state.thinkingLevel)) { state.thinkingLevel = "off"; send({ type: "thinking_level_changed", level: "off" }); }
      return found;
    }
    case "set_thinking_level": {
      const next = levels().includes(command.level) ? command.level : levels().at(-1);
      if (next !== state.thinkingLevel) { state.thinkingLevel = next; send({ type: "thinking_level_changed", level: next }); }
      return undefined;
    }
    case "steer": case "follow_up": {
      queue[command.type === "steer" ? "steering" : "followUp"].push(command.message);
      send({ type: "queue_update", steering: [...queue.steering], followUp: [...queue.followUp] });
      return { disposition: "queued" };
    }
    case "clear_queue": { const cleared = { steering: queue.steering.splice(0), followUp: queue.followUp.splice(0) }; send({ type: "queue_update", steering: [], followUp: [] }); return cleared; }
    case "abort":
      if (run) {
        run.aborted = true; run.controller.abort(); run = undefined; state.isStreaming = false;
        send({ type: "message_end", message: { role: "assistant", content: [], stopReason: "aborted", errorMessage: "Request was aborted" } });
        send({ type: "agent_end", messages: [], willRetry: false }); send({ type: "agent_settled", aborted: true });
      }
      return undefined;
    case "get_session_stats": return { sessionId, userMessages: 1, assistantMessages: 1, toolCalls: 0, toolResults: 0, totalMessages: entries.length, tokens: { input: 1200, output: 300, cacheRead: 400, cacheWrite: 0, total: 1900 }, cost: 0.01, contextUsage: { tokens: 1500, contextWindow: 32000, percent: 4.7 } };
    case "get_commands": return { commands: [...api.getCommands(), { name: "review", description: "Review the changes", source: "prompt", sourceInfo: { path: "/fixture/prompts/review.md", source: "local", scope: "user", origin: "top-level" } }] };
    case "get_entries": return { entries, leafId: entries.at(-1)?.id ?? null };
    case "get_tree": return { tree: entries.reduceRight((children, entry) => [{ entry, children }], []), leafId: entries.at(-1)?.id ?? null };
    case "get_fork_messages": return { messages: entries.filter(entry => entry.message?.role === "user").map(entry => ({ entryId: entry.id, text: entry.message.content })) };
    case "get_messages": return { messages: entries.flatMap(entry => entry.message ? [entry.message] : []) };
    case "get_last_assistant_text": { const last = entries.findLast(entry => entry.message?.role === "assistant"); return last ? { text: last.message.content[0].text } : {}; }
    case "set_session_name": state.sessionName = command.name; send({ type: "session_info_changed", name: command.name }); return undefined;
    case "fork": case "clone": case "new_session": {
      const at = entries.findIndex(entry => entry.id === command.entryId);
      if (command.type === "fork" && at < 0) throw new Error("Invalid entry ID for forking");
      const text = command.type === "fork" ? entries[at].message?.content : undefined;
      entries = entries.slice(0, command.type === "fork" ? at : command.type === "clone" ? entries.length : 0);
      sessionId = `11111111-0000-4000-8000-${String(process.pid).padStart(12, "0")}`; sessionFile = fileFor(sessionId); write();
      return { ...(text === undefined ? {} : { text }), cancelled: false };
    }
    case "compact": {
      const result = { summary: "A short summary.", firstKeptEntryId: entries.at(-1)?.id, tokensBefore: 1500, estimatedTokensAfter: 200 };
      send({ type: "compaction_start", reason: "manual" }); await wait(30);
      send({ type: "compaction_end", reason: "manual", result, aborted: false, willRetry: false });
      return result;
    }
    case "set_steering_mode": state.steeringMode = command.mode; return undefined;
    case "set_follow_up_mode": state.followUpMode = command.mode; return undefined;
    case "set_auto_compaction": state.autoCompactionEnabled = command.enabled; return undefined;
    case "set_auto_retry": case "abort_retry": case "abort_bash": return undefined;
  }
  throw new Error(`unsupported fixture command ${command.type}`);
}

// Pi reads commands only once its extensions are loaded.
if (extensionPath) {
  const loaded = await import(pathToFileURL(extensionPath).href);
  await loaded.default(api);
  const trust = await handlers.get("project_trust")?.({ cwd: process.cwd() });
  log({ trust });
  handlers.get("session_start")?.({ reason: "startup" }, { isProjectTrusted: () => trust?.trusted !== "no" });
}
createInterface({ input: process.stdin }).on("line", async line => {
  const command = JSON.parse(line);
  if (command.type === "extension_ui_response") { log({ answer: command }); dialogs.get(command.id)?.(command); dialogs.delete(command.id); return; }
  log(command.id === undefined ? command : { ...command, id: "<id>" });
  const reply = extra => send({ id: command.id, type: "response", command: command.type, ...extra });
  try {
    if (command.type === "prompt") {
      const [, name, rest] = /^\/([\w-]+)\s*(.*)$/su.exec(command.message) ?? [];
      if (commands.has(name)) { await commands.get(name).handler(rest, context); return reply({ success: true, data: { disposition: "handled" } }); }
      if (state.isStreaming) {
        if (!command.streamingBehavior) throw new Error("Agent is already processing. Specify streamingBehavior ('steer' or 'followUp') to queue the message.");
        return reply({ success: true, data: await answer({ type: command.streamingBehavior === "followUp" ? "follow_up" : "steer", message: command.message }) });
      }
      reply({ success: true, data: { disposition: "started" } });
      return await prompt(command.message);
    }
    const data = await answer(command);
    reply({ success: true, ...(data === undefined ? {} : { data }) });
  } catch (error) { reply({ success: false, error: error.message }); }
}).on("close", () => process.exit(0));
