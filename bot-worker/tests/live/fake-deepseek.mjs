#!/usr/bin/env node
// A stand-in for DeepSeek Harness (`dsh web`): calls over HTTP, one WebSocket for
// events and followed sessions, and the App's private pipes on descriptors 3 and
// 4, answered here in place of the App's own plugin. See fake-codex.mjs.
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import http from "node:http";
import { Socket } from "node:net";
import path from "node:path";
import { WebSocketServer } from "ws";
import { appCalls, log, logStart, plainAnswer, scenarioOf, tableText, thoughts, wait, words } from "./fake-kit.mjs";

const args = process.argv.slice(2);
if (args.includes("--version")) { console.log("0.9.0"); process.exit(0); }
logStart();
if (args.includes("--dump-config")) { console.log("- id: office-kit\n  name: \"@deepseek-ai/dsh-office-kit\""); process.exit(0); }
if (args[0] !== "web") { console.error(`unsupported ${args[0]}`); process.exit(2); }

const folder = path.join(process.env.DSH_HOME, "sessions"), token = "fixture-token", cookie = "dsh-session=fixture";
const chosen = { provider: "deepseek-official", model: "deepseek-v4-flash" };
const catalog = {
  default: chosen, failures: [], routableProviders: ["deepseek-official"],
  groups: [{ id: "deepseek-official", name: "DeepSeek", models: [{ id: "deepseek-v4-flash", name: "DeepSeek V4 Flash" }, { id: "deepseek-v4-pro", name: "DeepSeek V4 Pro", reasoning: { efforts: [{ id: "high" }, { id: "max" }] } }] }],
};

const sessions = new Map(), sockets = new Set(), waterfalls = new Map();
let call = 0, goals = 0;
/** Asks the App through the private pipes, as its plugin does for its tools. */
let callApp;
const calls = new Map();
function session(id, cwd = process.cwd()) {
  if (!sessions.has(id)) {
    const file = path.join(folder, `${id}.json`), saved = existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) : {};
    sessions.set(id, { id, cwd, events: [], turn: 0, model: chosen, goal: null, ...saved, prompts: [], revision: 0 });
  }
  return sessions.get(id);
}
const save = ({ id, cwd, events, turn, model, goal }) => { mkdirSync(folder, { recursive: true }); writeFileSync(path.join(folder, `${id}.json`), JSON.stringify({ cwd, events, turn, model, goal })); };
const values = current => ({ modelSelection: { next: current.model }, goal: current.goal, tarocubGoalUsage: { goalId: current.goal?.goal.id ?? null, tokensUsed: current.goal ? 1500 : 0 }, contextPressure: { pressureTokens: 1500, projectedTokens: 1600, contextWindow: 64000 } });
const latest = current => current.events.at(-1)?.seq ?? 0;

/** Sends to every open stream of a kind; `follow` streams belong to a session. */
const publish = (endpoint, value, sessionId) => { for (const socket of sockets) for (const [streamId, stream] of socket.streams) if (stream.endpoint === endpoint && stream.sessionId === sessionId) socket.send(JSON.stringify({ type: "item", streamId, value })); };
function event(current, type, data) {
  const entry = { type, seq: latest(current) + 1, time: 1_800_000_000_000, data };
  current.events.push(entry); save(current);
  publish("session/follow", { type: "event", event: entry }, current.id);
}
const project = current => publish("session/control", { type: "projection", sessionId: current.id, seq: latest(current), changes: Object.entries(values(current)).map(([key, val]) => ({ key, val })) });
/** Asks the App and waits for its `$events/result`. */
function ask(kind, current, request) {
  const eventId = randomUUID();
  publish("$events", { type: "waterfall", event: kind, eventId, agentId: current.id, request });
  return new Promise(resolve => waterfalls.set(eventId, resolve));
}

async function turn(current, input) {
  const turn = ++current.turn, text = input.text;
  let step = 0;
  current.running = input;
  const running = input;
  event(current, "turn/start", { turn });
  event(current, "user/message", { source: input.source, content: [{ type: "text", text }] });
  const say = async (answer, { delay = 8, reasoning } = {}) => {
    if (input.stopped) return;
    const attemptId = `attempt-${turn}-${++step}`; let index = 0;
    const frame = value => publish("session/follow", { type: "assistant-stream", frame: { ...value, attemptId, revision: ++current.revision } }, current.id);
    const chunk = value => frame({ type: "chunk", index: index++, time: 1_800_000_000_000, chunk: value });
    frame({ type: "start", startedAfterSeq: latest(current), turn, step });
    for (const text of reasoning ?? []) chunk({ type: "reasoning-delta", index: 0, text });
    for (const word of words(answer)) { if (input.stopped) { frame({ type: "end", index, outcome: { kind: "abandoned" } }); return; } chunk({ type: "text-delta", index: 1, text: word }); if (delay) await wait(delay); }
    event(current, "assistant/message", { turn, step, message: { role: "assistant", content: [...(reasoning ? [{ type: "reasoning", text: reasoning.join("") }] : []), { type: "text", text: answer }] }, usage: { inputTokens: 1200, outputTokens: 300, cacheReadTokens: 400 } });
    frame({ type: "end", index, outcome: { kind: "committed", eventType: "assistant/message", seq: latest(current) } });
  };
  const tool = async (name, input, output, { isError, meta, approve, app } = {}) => {
    const callId = `call_${++call}`;
    event(current, "tool/call", { turn, step: step + 1, callId, name, arguments: JSON.stringify(input) });
    const outcome = approve ? await ask("approval/request", current, { toolName: name, callId }) : undefined;
    if (approve) log({ approval: outcome });
    // Long enough for the card to show what the tool before this one said.
    await wait(name === "bash" ? 600 : 15);
    if (app && callApp) {
      const { result } = await callApp({ sessionId: current.id, sourceRpcId: running.id, callId, rootCallId: callId, name, arguments: input });
      output = result?.text ?? "No result"; isError = !result || !!result.isError;
    }
    const refused = approve && outcome?.value !== "allowed-once";
    event(current, "tool/result", { turn, step: step + 1, message: { role: "tool", content: [{ type: "tool-result", toolCallId: callId, content: [{ type: "text", text: refused ? "Rejected by the user" : output }], ...(isError || refused ? { isError: true } : {}) }] }, ...(meta ? { meta } : {}) });
    return !refused;
  };
  let reason = { kind: "completed" };
  const scenario = scenarioOf(text);
  switch (scenario) {
    case "tools": {
      await tool("bash", { command: "ls -la" }, "total 0\nnotes.md\n");
      await tool("bash", { command: "cat missing.txt" }, "cat: missing.txt: No such file or directory\n", { isError: true });
      const file = path.join(current.cwd, "notes.md");
      await tool("edit_file", { path: file, old_string: "one\n", new_string: "one\ntwo\n" }, "Edited", { meta: { diffs: [{ path: file, oldText: "one\n", newText: "one\ntwo\n" }] } });
      await say(tableText, { reasoning: thoughts });
      break;
    }
    case "app-tool": for (const [name, input] of appCalls()) await tool(name, input, "No such tool", { isError: true, app: true }); await say("Used the App."); break;
    case "approve": await say(await tool("bash", { command: "rm -rf build" }, "removed\n", { approve: true }) ? "Build folder removed." : "Left the build folder alone."); break;
    case "ask": {
      const answer = await ask("user-questions/request", current, { questions: [{ id: "q", question: "Which colour?", header: "Colour", options: [{ label: "Blue", description: "Calm" }, { label: "Red", description: "Loud" }], multiSelect: false }] });
      log({ answer });
      await say(`You chose ${JSON.stringify(answer?.value ?? null)}.`);
      break;
    }
    case "slow":
      await say("Working on it.");
      for (let step = 0; step < 200 && !input.stopped && !input.steered; step++) await wait(50);
      if (input.steered) event(current, "user/message", { source: { kind: "steer" }, content: [{ type: "text", text: input.steered }] });
      await say(input.steered ? `Steered: ${input.steered.split("\n").at(-1)}` : "Finished the slow work.");
      break;
    case "fail": await say("Starting."); reason = { kind: "error", error: { code: "SERVER", message: "The model is overloaded.", status: 503 } }; break;
    case "crash":
      await say("About to crash.");
      console.error("fixture crash");
      process.exit(7);
    // eslint-disable-next-line no-fallthrough
    default: await say(plainAnswer(scenario, text) ?? "", { delay: scenario === "long" ? 0 : 8 });
  }
  current.running = undefined;
  event(current, "turn/end", { turn, reason: input.stopped ? { kind: "aborted" } : reason });
  project(current);
  const next = current.prompts.shift();
  if (next) void turn(current, next);
}
const stop = current => { if (!current.running) return false; current.running.stopped = true; for (const resolve of waterfalls.values()) resolve(undefined); waterfalls.clear(); return true; };

function answer(endpoint, input) {
  const request = input.request ?? {};
  switch (endpoint) {
    case "models/catalog": return catalog;
    case "settings/describe": return { namespaces: [{ ns: "agent-default-model", value: chosen }] };
    case "account/getBalance": return { status: "ready", value: [{ currency: "CNY", balance: "55.00" }], bonusWallets: [] };
    case "session/list": {
      for (const name of existsSync(folder) ? readdirSync(folder) : []) session(name.slice(0, -5));
      // One was made without the worker.
      const item = (sessionId, cwd, updatedAt, title, more) => ({ sessionId, cwd, updatedAt, running: false, blank: false, projections: { values: { title: { title } } }, ...more });
      return { items: [item("22222222-0000-4000-8000-000000000001", process.cwd(), 1_700_000_000_000, "Older"), ...sessions.values().filter(entry => !entry.id.startsWith("2222"))
        .map(entry => item(entry.id, entry.cwd, 1_800_000_000_000 + latest(entry), "Fixture", { running: !!entry.running, blank: !entry.events.length }))] };
    }
    case "session/create": save(session(request.sessionId, request.cwd)); return { sessionId: request.sessionId };
    case "session/selectModel": {
      const { sessionId, ...model } = request, current = session(sessionId);
      current.model = model; save(current); project(current);
      return { selected: model };
    }
    case "session/prompt": {
      const current = session(request.sessionId), text = request.content.flatMap(part => part.type === "text" ? [part.text] : []).join("\n");
      const entry = { id: request.requestId, text, source: { kind: "user", rpcId: request.requestId } };
      if (current.running) current.prompts.push(entry); else setTimeout(() => void turn(current, entry), 5);
      return { accepted: true };
    }
    case "session/cancel": return { accepted: stop(session(request.sessionId)) };
    case "session/page": return { records: [], hasMore: false };
    case "session/fork": {
      const from = session(request.sessionId), to = session(`11111111-0000-4000-8000-${String(process.pid % 1e6).padStart(6, "0")}${String(sessions.size).padStart(6, "0")}`, from.cwd);
      Object.assign(to, { events: from.events.filter(entry => request.atSeq === undefined || entry.seq <= request.atSeq), turn: from.turn, model: from.model });
      event(to, "session/closed", {});
      return { sessionId: to.id };
    }
    case "commands/execute": return { commandId: `command-${++call}`, result: { kind: "success", text: input.line.startsWith("/compact") ? "Compacted." : "ok" } };
    case "goals/create": {
      const current = session(input.agentId), goal = { id: `goal-${++goals}`, revision: 1, objective: request.objective, phase: "active", maxGoalRounds: request.maxGoalRounds ?? 8 };
      current.goal = { goal, roundsStarted: 1, createdAt: 1_800_000_000_000, updatedAt: 1_800_000_000_000 }; save(current); project(current);
      setTimeout(async () => {
        await turn(current, { id: "goal", text: goal.objective, source: { kind: "goal", goalId: goal.id, round: 1 } });
        if (current.goal?.goal.id === goal.id) { current.goal = { ...current.goal, goal: { ...current.goal.goal, revision: 2, phase: "complete" } }; save(current); project(current); }
      }, 5);
      return { ref: { id: goal.id, revision: 1 } };
    }
    case "goals/clear": { const current = session(input.agentId); current.goal = null; save(current); project(current); return input.ref; }
    case "goals/pause": case "goals/resume": {
      const current = session(input.agentId), goal = { ...current.goal.goal, revision: current.goal.goal.revision + 1, phase: endpoint === "goals/pause" ? "paused" : "active" };
      current.goal = { ...current.goal, goal }; save(current); project(current);
      return { id: goal.id, revision: goal.revision };
    }
    case "$events/result": waterfalls.get(input.eventId)?.(input.outcome); waterfalls.delete(input.eventId); return {};
  }
  throw Object.assign(new Error(`unsupported fixture method ${endpoint}`), { code: "gateway/method-not-found" });
}

const server = http.createServer(async (request, response) => {
  if (request.method === "GET") { response.writeHead(303, { location: "/", "set-cookie": `${cookie}; HttpOnly; Path=/` }).end(); return; }
  if (request.headers.cookie !== cookie) { response.writeHead(401).end(); return; }
  const chunks = []; for await (const chunk of request) chunks.push(chunk);
  const { rpcId, payload } = JSON.parse(Buffer.concat(chunks).toString("utf8")), endpoint = request.url.slice("/api/".length);
  log({ endpoint, args: payload.args });
  let result;
  try { result = { ok: true, value: answer(endpoint, payload.args ?? {}) }; } catch (error) { result = { ok: false, error: { code: error.code ?? "internal", message: error.message } }; }
  response.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ type: "server-response", rpcId, result }));
});
new WebSocketServer({ server, path: "/api/remote.mux" }).on("connection", socket => {
  socket.streams = new Map(); sockets.add(socket);
  socket.on("close", () => sockets.delete(socket));
  socket.on("message", data => {
    const frame = JSON.parse(String(data)), item = value => socket.send(JSON.stringify({ type: "item", streamId: frame.streamId, value }));
    log({ stream: frame.type, endpoint: frame.endpoint, payload: frame.payload });
    if (frame.type !== "open") { socket.streams.delete(frame.streamId); return; }
    const address = frame.payload?.args?.request?.address, current = address && session(address.sessionId ?? address.childSessionId);
    socket.streams.set(frame.streamId, { endpoint: frame.endpoint, sessionId: current?.id });
    if (frame.endpoint === "$events") item({ type: "ready", clientId: "fixture-client" });
    else if (frame.endpoint === "session/control") item({ type: "baseline", value: { jobs: {}, projections: {} } });
    else item({ type: "snapshot", header: { id: current.id, cwd: current.cwd }, cursor: latest(current), records: current.events.slice(-50).map(entry => ({ type: "event", event: entry })), hasMore: current.events.length > 50, projections: { asOfSeq: latest(current), values: values(current) }, assistantStream: { revision: current.revision } });
  });
});

// What the App's plugin inside DeepSeek Harness does with the private pipes, if the settings name it.
if (process.env.TAROCUB_DSH_APP_PIPES && readFileSync(path.join(process.env.DSH_HOME, "cordis.patch.yml"), "utf8").includes("deepseek-app-plugin.js")) {
  const input = new Socket({ fd: 3, readable: true, writable: false }), output = new Socket({ fd: 4, readable: false, writable: true });
  let buffer = "";
  input.on("error", () => {}); output.on("error", () => {});
  callApp = payload => new Promise(resolve => { const id = randomUUID(); calls.set(id, resolve); output.write(JSON.stringify({ v: 1, type: "request", id, method: "call", payload }) + "\n"); });
  input.setEncoding("utf8").on("data", data => {
    buffer += data;
    for (let end = buffer.indexOf("\n"); end >= 0; end = buffer.indexOf("\n")) {
      const frame = JSON.parse(buffer.slice(0, end)); buffer = buffer.slice(end + 1);
      if (frame.type === "response") { const { id: _id, ...told } = frame; log({ app: told }); calls.get(frame.id)?.(frame); calls.delete(frame.id); }
      if (frame.type !== "request") continue;
      log({ pipe: frame.method, payload: frame.payload });
      const current = frame.payload?.sessionId ? session(frame.payload.sessionId) : undefined, id = frame.payload?.sourceRpcId;
      let result;
      if (frame.method === "install") result = { installed: true };
      else if (frame.method === "check-idle") result = ![...sessions.values()].some(entry => entry.running);
      else if (frame.method === "cancel-prompt") {
        const queued = current.prompts.findIndex(entry => entry.id === id);
        if (queued >= 0) { current.prompts.splice(queued, 1); result = { outcome: "removed" }; }
        else result = { outcome: current.running?.id === id && stop(current) ? "cancelled" : "missing" };
      } else if (frame.method === "steer-prompt") {
        const steers = current.running?.id === id;
        if (steers) current.running.steered = frame.payload.text;
        result = { outcome: steers ? "accepted" : "stale" };
      } else result = { outcome: "unsupported" };
      output.write(JSON.stringify({ v: 1, type: "response", id: frame.id, result }) + "\n");
    }
  });
}
server.listen(0, "127.0.0.1", () => console.log(`dsh web: http://127.0.0.1:${server.address().port}/?token=${token}`));
process.on("SIGTERM", () => process.exit(0));
