#!/usr/bin/env node
// A stand-in for every engine that speaks the Agent Client Protocol: Kimi Code
// (`kimi acp`), OpenCode (`opencode acp`), Antigravity (`agy acp`) and an agent
// of the owner's own. It answers as the one whose name it was copied to; `agy`
// loads it from fake-antigravity.mjs. See fake-codex.mjs.
import { appendFileSync, existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { createInterface } from "node:readline";
import { engine, folder, grow, log, logStart, plainAnswer, scenarioOf, tableText, thoughts, wait, words } from "./fake-kit.mjs";

const args = process.argv.slice(2);
const versions = { kimi: "2.7.0", opencode: "2.5.1", antigravity: "1.5.24", "custom-acp": "0.1.0" };
if (args.includes("--version")) { console.log(versions[engine]); process.exit(0); }
logStart();
if (!args.includes("acp")) { console.error(`unsupported ${args[0]}`); process.exit(2); }

const send = value => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...value }) + "\n");
const select = (id, category, currentValue, values) => ({ id, name: id, category, type: "select", currentValue, options: values.map(value => ({ value, name: value })) });
const options = {
  kimi: () => [select("model", "model", "kimi-fixture", ["kimi-fixture", "kimi-other"]), select("thinking", "thought_level", "high", ["low", "high", "max"]), select("mode", "mode", "default", ["default", "yolo", "auto"])],
  opencode: () => [select("model", "model", "fixture/one", ["fixture/one", "fixture/two"]), select("mode", "mode", "build", ["build", "plan"]), select("effort", "thought_level", "default", ["default", "low", "high"])],
  antigravity: () => [select("model", "model", "gemini-4-neon", ["gemini-4-neon", "gemini-4-argon"]), select("thought_level", "thought_level", "high", ["low", "medium", "high"]), select("mode", "mode", "default", ["default", "plan"])],
}[engine] ?? (() => undefined);
const sessions = new Map(), waiting = new Map();
let nextSession = 0, nextRequest = 1000;

function ask(method, params) {
  const id = nextRequest++;
  send({ id, method, params });
  return new Promise(resolve => waiting.set(id, resolve));
}
function session(id) {
  if (!sessions.has(id)) sessions.set(id, { id, options: options(), prompts: [], call: 0 });
  return sessions.get(id);
}
/** Sessions outlive the program, and one was made without the worker. */
const saved = path.join(folder, `${engine}.sessions`);
const save = id => appendFileSync(saved, id + "\n");
const listed = () => ["22222222-0000-4000-8000-000000000001", ...existsSync(saved) ? readFileSync(saved, "utf8").trim().split("\n") : []]
  .map((sessionId, index) => ({ sessionId, cwd: process.cwd(), title: `Fixture ${index}`, updatedAt: new Date(Date.UTC(2026, 11, 10, 10, index)).toISOString() }));
const described = current => ({ ...(current.options ? { configOptions: current.options } : {}), ...(engine === "antigravity" ? { modes: { currentModeId: "default", availableModes: [{ id: "default", name: "Default" }, { id: "plan", name: "Plan" }] } } : {}) });

async function prompt(current, blocks) {
  const text = blocks.flatMap(block => block.type === "text" ? [block.text] : []).join("\n");
  const run = { cancelled: false }; current.prompts.push(run);
  const update = value => send({ method: "session/update", params: { sessionId: current.id, update: value } });
  const say = async (answer, step = 8) => { for (const word of step ? words(answer) : engine === "custom-acp" ? [answer] : answer.split(/(?<=\n)/u)) { if (run.cancelled) return; update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: word } }); if (step) await wait(step); } };
  const content = output => [{ type: "content", content: { type: "text", text: output } }];
  const tool = async (title, kind, rawInput, output, failed, more = {}) => {
    const toolCallId = `call_${++current.call}`;
    update({ sessionUpdate: "tool_call", toolCallId, title, name: title, kind, status: "in_progress", rawInput });
    if (kind === "execute") await grow(output, sofar => update({ sessionUpdate: "tool_call_update", toolCallId, status: "in_progress", content: content(sofar) })); else await wait(15);
    update({ sessionUpdate: "tool_call_update", toolCallId, status: failed ? "failed" : "completed", content: content(output), rawOutput: { output, exitCode: failed ? 1 : 0 }, ...more });
  };
  const scenario = scenarioOf(text);
  switch (scenario) {
    case "tools": {
      for (const text of thoughts) update({ sessionUpdate: "agent_thought_chunk", content: { type: "text", text } });
      update({ sessionUpdate: "plan", entries: [{ content: "Read", priority: "medium", status: "completed" }, { content: "Write", priority: "medium", status: "in_progress" }] });
      await tool("bash", "execute", { command: "ls -la" }, "total 0\nnotes.md\n");
      await tool("bash", "execute", { command: "cat missing.txt" }, "cat: missing.txt: No such file or directory\n", true);
      const file = path.join(process.cwd(), "notes.md");
      await tool("edit", "edit", { path: file, old_string: "one\n", new_string: "one\ntwo\n" }, "Edited", false, { content: [{ type: "diff", path: file, oldText: "one\n", newText: "one\ntwo\n" }], locations: [{ path: file }] });
      await say(tableText);
      break;
    }
    case "approve": {
      const toolCallId = `call_${++current.call}`, rawInput = { command: "rm -rf build" };
      update({ sessionUpdate: "tool_call", toolCallId, title: "bash", name: "bash", kind: "execute", status: "pending", rawInput });
      const answer = await ask("session/request_permission", { sessionId: current.id, toolCall: { toolCallId, title: "bash", name: "bash", kind: "execute", status: "pending", rawInput },
        options: [{ optionId: "once", name: "Allow once", kind: "allow_once" }, { optionId: "always", name: "Always allow bash", kind: "allow_always" }, { optionId: "reject", name: "Reject", kind: "reject_once" }] });
      const allowed = /^(?:once|always)$/u.test(answer?.outcome?.optionId ?? "");
      update({ sessionUpdate: "tool_call_update", toolCallId, status: allowed ? "completed" : "failed", content: content(allowed ? "removed\n" : "Rejected by the user") });
      await say(allowed ? "Build folder removed." : "Left the build folder alone.");
      break;
    }
    case "ask": {
      // Each engine names the field for an answer of one's own in its own way;
      // Kimi Code has none, but shows the question as a tool first.
      const agy = engine === "antigravity", key = agy ? "q1" : "q0", own = agy ? "q1_other" : "q0_custom", toolCallId = `call_${++current.call}`;
      const colours = [{ const: "Blue", title: "Blue", description: "Calm" }, { const: "Red", title: "Red", description: "Loud" }];
      if (engine === "kimi") update({ sessionUpdate: "tool_call", toolCallId, title: "AskUserQuestion", kind: "other", status: "pending", rawInput: { questions: [{ question: "Which colour?", header: "Colour", options: colours.map(({ title, description }) => ({ label: title, description })) }] } });
      const answer = await ask("elicitation/create", { sessionId: current.id, ...(engine === "kimi" ? { toolCallId } : {}), mode: "form", message: "Which colour?", requestedSchema: { type: "object", required: agy ? [] : [key], properties: {
        [key]: { type: "string", title: agy ? "Which colour?" : "Colour", ...(agy ? {} : { description: "Which colour?" }), oneOf: colours },
        ...(engine === "kimi" ? {} : { [own]: { type: "string", title: "Other", ...(agy ? { description: "Optional free-form answer to: Which colour?" } : {}) } }) } } });
      if (engine === "kimi") update({ sessionUpdate: "tool_call_update", toolCallId, status: "completed", content: content(JSON.stringify(answer?.content ?? null)) });
      await say(`You chose ${JSON.stringify(answer?.content ?? answer?.action ?? answer ?? null)}.`);
      break;
    }
    case "slow":
      // An own agent's chunks each become a paragraph of the card, so the
      // scenarios that wait for this sentence would never find it in pieces.
      await say("Working on it.", engine === "custom-acp" ? 0 : 8);
      for (let step = 0; step < 200 && !run.cancelled && !run.next && !run.steered; step++) await wait(50);
      if (run.cancelled) return { stopReason: "cancelled" };
      // `agy` hands the turn to the newer prompt and returns this one at once.
      if (run.next) return { stopReason: "end_turn" };
      await say(run.steered ? `Steered: ${run.steered}` : "Finished the slow work.");
      break;
    case "fail":
      await say("Starting.");
      throw new Error("The model is overloaded.");
    case "crash":
      await say("About to crash.");
      console.error("fixture crash");
      process.exit(7);
    // eslint-disable-next-line no-fallthrough
    default:
      await say(plainAnswer(scenario, text) ?? "", scenario === "long" ? 0 : 8);
  }
  update({ sessionUpdate: "usage_update", used: 1500, size: 200000, cost: { amount: 0.01, currency: "USD" } });
  return { stopReason: run.cancelled ? "cancelled" : "end_turn", usage: { totalTokens: 1500, inputTokens: 1200, outputTokens: 300, cachedReadTokens: 400 } };
}

async function answer(method, params) {
  const current = params?.sessionId ? session(params.sessionId) : undefined;
  switch (method) {
    case "initialize": return {
      protocolVersion: 1, agentInfo: { name: "fixture", version: versions[engine] }, authMethods: [],
      agentCapabilities: { loadSession: true, promptCapabilities: { image: true, embeddedContext: true }, sessionCapabilities: { list: {}, close: {}, delete: {}, fork: {}, ...(engine === "kimi" ? {} : { resume: {} }) } },
      ...(engine === "opencode" ? { _meta: { steering: { supported: true } } } : {}),
    };
    case "session/new": {
      const id = `00000000-0000-4000-8000-${String(process.pid % 1e6).padStart(6, "0")}${String(++nextSession).padStart(6, "0")}`;
      save(id);
      return { sessionId: id, ...described(session(id)) };
    }
    case "session/load": case "session/resume": return described(current);
    case "session/fork": { const id = `11111111-0000-4000-8000-${String(process.pid % 1e6).padStart(6, "0")}${String(++nextSession).padStart(6, "0")}`; return { sessionId: id, ...described(session(id)) }; }
    case "session/list": return { sessions: listed() };
    case "session/set_config_option": {
      const option = current.options?.find(entry => entry.id === params.configId);
      if (!option?.options.some(entry => entry.value === params.value)) throw new Error(`Invalid value: ${params.value}`);
      current.options = current.options.map(entry => entry === option ? { ...entry, currentValue: params.value } : entry);
      return { configOptions: current.options };
    }
    case "session/set_mode": case "session/set_model": case "session/close": case "session/delete": return {};
    case "session/prompt": { const last = current.prompts.at(-1); if (last && !last.done) last.next = true; const at = current.prompts.length; try { return await prompt(current, params.prompt); } finally { current.prompts[at].done = true; } }
    case "_session/steering": {
      const active = current.prompts.at(-1);
      if (engine !== "opencode") break;
      if (!active || active.done) return { outcome: "promptRequired", reason: "noRunningTurn" };
      active.steered = params.prompt.map(part => part.text ?? "").join("\n").split("\n").at(-1);
      return { outcome: "injected" };
    }
    case "session/cancel": for (const run of current.prompts) run.cancelled = true; return {};
  }
  throw Object.assign(new Error(`unsupported fixture method ${method}`), { code: -32601 });
}

createInterface({ input: process.stdin }).on("line", async line => {
  const frame = JSON.parse(line);
  if (frame.method === undefined) { const answer = frame.result ?? { error: frame.error }; log({ answer }); waiting.get(frame.id)?.(answer); waiting.delete(frame.id); return; }
  log({ method: frame.method, params: frame.params });
  try { const result = await answer(frame.method, frame.params); if (frame.id !== undefined) send({ id: frame.id, result }); }
  catch (error) { if (frame.id !== undefined) send({ id: frame.id, error: { code: error.code ?? -32603, message: error.message } }); }
}).on("close", () => process.exit(0));
