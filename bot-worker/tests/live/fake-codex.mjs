#!/usr/bin/env node
// A stand-in for the Codex CLI: `--version`, and `app-server` with scripted
// turns. Every request it gets is written to `<folder of this file>/codex.log`,
// so a comparison also sees what a worker says to its engine.
import { appendFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createInterface } from "node:readline";
import { grow, thoughts } from "./fake-kit.mjs";
import { play, scripted } from "./fake-script.mjs";

const folder = path.dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const log = entry => appendFileSync(path.join(folder, "codex.log"), JSON.stringify(entry) + "\n");
if (args.includes("--version")) { console.log("codex-cli 0.150.0"); process.exit(0); }
log({ spawn: args, cwd: process.cwd() });
if (!args.includes("app-server")) { console.error("unsupported"); process.exit(2); }

const send = value => process.stdout.write(JSON.stringify(value) + "\n");
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const models = ["gpt-6.3-astra", "gpt-6.3"].map((model, index) => ({
  id: model, model, displayName: model, description: "Fixture model", hidden: false, isDefault: index === 0,
  defaultReasoningEffort: "medium", inputModalities: ["text", "image"], serviceTiers: [{ id: "fast", name: "Fast" }],
  supportedReasoningEfforts: ["low", "medium", "high"].map(reasoningEffort => ({ reasoningEffort, description: reasoningEffort })),
}));
const threads = new Map(), waiting = new Map();
let nextThread = 0, nextTurn = 0, nextServerRequest = 1000;

function ask(method, params) {
  const id = nextServerRequest++;
  send({ id, method, params });
  return new Promise(resolve => waiting.set(id, resolve));
}

async function turn(thread, turnId, text, context) {
  const base = { threadId: thread.id, turnId };
  const note = (method, params) => { if (thread.active === turnId) send({ method, params: { ...base, ...params } }); };
  let item = 0;
  const say = async (words, step = 8) => {
    const id = `${turnId}-item-${++item}`;
    note("item/started", { item: { id, type: "agentMessage", text: "" } });
    for (const word of words.split(/(?<=\s)/u)) { note("item/agentMessage/delta", { itemId: id, delta: word }); await wait(step); }
    note("item/completed", { item: { id, type: "agentMessage", text: words } });
  };
  const run = async (command, output, exitCode = 0, show = async (output, show) => show(output, output)) => {
    const id = `${turnId}-item-${++item}`;
    note("item/started", { item: { id, type: "commandExecution", command, cwd: process.cwd(), status: "inProgress", commandActions: [] } });
    await wait(15);
    await show(output, (_sofar, delta) => note("item/commandExecution/outputDelta", { itemId: id, delta }));
    note("item/completed", { item: { id, type: "commandExecution", command, cwd: process.cwd(), status: exitCode ? "failed" : "completed", aggregatedOutput: output, exitCode, durationMs: 15, commandActions: [] } });
  };
  const finish = (status = "completed", error) => {
    if (thread.active !== turnId) return;
    note("thread/tokenUsage/updated", { tokenUsage: { total: { totalTokens: 1500, inputTokens: 1200, cachedInputTokens: 400, outputTokens: 300, reasoningOutputTokens: 40 }, last: { totalTokens: 1500, inputTokens: 1200, cachedInputTokens: 400, outputTokens: 300, reasoningOutputTokens: 40 }, modelContextWindow: 200000 } });
    send({ method: "turn/completed", params: { threadId: thread.id, turn: { id: turnId, status, items: [], error: error ? { message: error } : null } } });
    thread.active = undefined;
    const own = thread.turns.find(turn => turn.id === turnId); if (own) own.status = status;
  };
  send({ method: "turn/started", params: { threadId: thread.id, turn: { id: turnId, status: "inProgress", items: [] } } });
  const own = scripted(folder, text);
  if (own) {
    await play(own, folder, context, log, {
      say, run, alive: () => thread.active === turnId, act: act,
      tool: (name, input) => ask("item/tool/call", { ...base, callId: `${turnId}-call-${++item}`, tool: name, namespace: null, arguments: input }),
      task: async () => undefined,
    });
    return finish();
  }
  return act(/\[\[([a-z-]+)\]\]/u.exec(text)?.[1] ?? "plain");
  async function act(scenario) { switch (scenario) {
    case "tools":
      for (const delta of thoughts) note("item/reasoning/summaryTextDelta", { itemId: "r1", delta });
      note("turn/plan/updated", { explanation: "Two steps", plan: [{ step: "Read", status: "completed" }, { step: "Write", status: "inProgress" }] });
      await run("ls -la", "total 0\nnotes.md\n", 0, grow);
      await run("cat missing.txt", "cat: missing.txt: No such file or directory\n", 1, grow);
      note("item/started", { item: { id: `${turnId}-edit`, type: "fileChange", status: "inProgress", changes: [{ path: path.join(process.cwd(), "notes.md"), kind: { type: "update" }, diff: "@@ -1 +1,2 @@\n one\n+two\n" }] } });
      note("item/completed", { item: { id: `${turnId}-edit`, type: "fileChange", status: "completed", changes: [{ path: path.join(process.cwd(), "notes.md"), kind: { type: "update" }, diff: "@@ -1 +1,2 @@\n one\n+two\n" }] } });
      note("item/completed", { item: { id: `${turnId}-search`, type: "webSearch", query: "tarobird", action: { type: "search", query: "tarobird" } } });
      await say("Done. The notes have **two** lines now.\n\n| a | b |\n| - | - |\n| 1 | 2 |\n");
      return finish();
    case "approve": {
      const answer = await ask("item/commandExecution/requestApproval", { ...base, itemId: `${turnId}-danger`, command: "rm -rf build", cwd: process.cwd(), reason: "Clean the build folder" });
      log({ approval: answer });
      await say(answer?.decision === "accept" || answer?.decision === "acceptForSession" ? "Build folder removed." : "Left the build folder alone.");
      return finish();
    }
    case "ask": {
      const answer = await ask("item/tool/requestUserInput", { ...base, itemId: `${turnId}-question`, questions: [
        { id: "colour", header: "Colour", question: "Which colour?", isOther: true, isSecret: false, options: [{ label: "Blue", description: "Calm" }, { label: "Red", description: "Loud" }] },
      ] });
      log({ answer });
      await say(`You chose ${JSON.stringify(answer?.answers ?? null)}.`);
      return finish();
    }
    case "slow":
      await say("Working on it.");
      for (let step = 0; step < 200 && thread.active === turnId; step++) { await wait(50); if (thread.steered) { await say(`Steered: ${thread.steered}`); thread.steered = undefined; break; } if (thread.release) { thread.release = false; break; } }
      if (thread.active !== turnId) return;
      await say("Finished the slow work.");
      return finish();
    case "fail":
      await say("Starting.");
      return finish("failed", "The model is overloaded.");
    case "crash":
      await say("About to crash.");
      console.error("fixture crash");
      process.exit(7);
      return;
    case "long":
      await say(Array.from({ length: 700 }, (_, index) => `Line ${index + 1} of a long answer with some 中文 and emoji 🎉.`).join("\n"), 0);
      return finish();
    case "file": {
      const file = path.join(process.cwd(), "report.txt");
      writeFileSync(file, "report\n".repeat(40));
      await say(`Here is the report.\n\n[send-file:${file}]`);
      return finish();
    }
    case "image": {
      const file = path.join(process.cwd(), "dot.png");
      writeFileSync(file, Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64"));
      await say(`A dot:\n\n[send-image:${file}]`);
      return finish();
    }
    case "choice": {
      const block = "```tool-call\n" + JSON.stringify({ name: "send.choice", payload: { question: "Which one?", options: ["First", "Second"] } }) + "\n```";
      await say(`Please choose.\n\n${block}`);
      return finish();
    }
    case "tool-call": {
      const answer = await ask("item/tool/call", { ...base, callId: `${turnId}-call`, tool: "app_capability", namespace: null, arguments: { topic: "widgets" } });
      log({ toolCall: { ...answer, contentItems: answer?.contentItems?.map(entry => ({ ...entry, text: entry.text?.slice(0, 200) })) } });
      await say("Read the guide.");
      return finish();
    }
    default:
      await say(`Echo: ${text.split("\n").filter(line => line && !line.includes(folder.slice(0, -4))).at(-1)?.slice(0, 80)}`);
      return finish();
  } }
}

function result(method, params) {
  const thread = threads.get(params?.threadId);
  switch (method) {
    case "initialize": return { userAgent: "fixture", codexHome: folder, platformFamily: "unix", platformOs: "macos" };
    case "model/list": return { data: models, nextCursor: null };
    case "config/read": return { config: { model: "gpt-6.3-astra", model_reasoning_effort: "medium" }, origins: {} };
    // A scenario may put an account next to this file.
    case "account/read": return existsSync(path.join(folder, "account.json")) ? JSON.parse(readFileSync(path.join(folder, "account.json"), "utf8")).account : { account: null, requiresOpenaiAuth: true };
    case "account/rateLimits/read": return existsSync(path.join(folder, "account.json")) ? JSON.parse(readFileSync(path.join(folder, "account.json"), "utf8")).limits : { rateLimits: null };
    case "thread/start": {
      const id = `00000000-0000-4000-8000-${String(process.pid % 1e6).padStart(6, "0")}${String(++nextThread).padStart(6, "0")}`;
      threads.set(id, { id, turns: [] });
      return { thread: { id, turns: [] }, model: params.model ?? "gpt-6.3-astra", reasoningEffort: "medium", serviceTier: null, cwd: params.cwd };
    }
    case "thread/resume": {
      if (!thread) threads.set(params.threadId, { id: params.threadId, turns: [] });
      return { thread: { id: params.threadId, turns: [] }, model: params.model ?? "gpt-6.3-astra", reasoningEffort: "medium", serviceTier: null, cwd: params.cwd };
    }
    case "thread/read": return { thread: { id: params.threadId, turns: thread?.turns ?? [], status: { type: thread?.active ? "active" : "idle" } } };
    case "thread/turns/list": return { data: thread?.turns ?? [], nextCursor: null };
    case "thread/fork": {
      if (!thread) return undefined;
      const cut = params.beforeTurnId ? thread.turns.findIndex(turn => turn.id === params.beforeTurnId) : params.lastTurnId ? thread.turns.findIndex(turn => turn.id === params.lastTurnId) + 1 : thread.turns.length;
      const id = `00000000-0000-4000-8000-${String(process.pid % 1e6).padStart(6, "0")}${String(++nextThread).padStart(6, "0")}`;
      threads.set(id, { id, turns: thread.turns.slice(0, cut).map(turn => ({ ...turn })) });
      return { thread: { id, ephemeral: params.ephemeral === true, turns: [] }, model: "gpt-6.3-astra", reasoningEffort: "medium", serviceTier: null, cwd: params.cwd };
    }
    case "thread/revert": {
      const cut = thread?.turns.findIndex(turn => turn.id === params.beforeTurnId) ?? -1;
      if (cut < 0) return undefined;
      thread.turns.length = cut;
      return { thread: { id: thread.id, turns: [] } };
    }
    case "thread/inject_items": case "thread/delete": return {};
    case "thread/unsubscribe": return { status: "unsubscribed" };
    case "thread/goal/get": return { goal: null };
    case "thread/goal/clear": return { cleared: false };
    case "turn/start": {
      const id = `turn-${++nextTurn}`, text = params.input.filter(part => part.type === "text").map(part => part.text).join("\n");
      if (!thread) return undefined;
      thread.active = id;
      thread.turns.push({ id, status: "inProgress", items: [] });
      setTimeout(() => void turn(thread, id, text, JSON.stringify(params)), 5);
      return { turn: { id, status: "inProgress", items: [] } };
    }
    case "turn/steer":
      if (!thread?.active) return undefined;
      thread.steered = params.input.filter(part => part.type === "text").map(part => part.text).join("\n").split("\n").at(-1);
      return { turnId: thread.active };
    case "turn/interrupt": {
      const id = thread?.active;
      if (id) { setTimeout(() => send({ method: "turn/completed", params: { threadId: thread.id, turn: { id, status: "interrupted", items: [], error: null } } }), 5); thread.active = undefined; const own = thread.turns.find(turn => turn.id === id); if (own) own.status = "interrupted"; }
      return {};
    }
    default: return undefined;
  }
}

createInterface({ input: process.stdin }).on("line", line => {
  const frame = JSON.parse(line);
  if (frame.method === undefined) { waiting.get(frame.id)?.(frame.result ?? { error: frame.error }); waiting.delete(frame.id); return; }
  log({ method: frame.method, params: frame.params });
  if (frame.id === undefined) return;
  const value = result(frame.method, frame.params);
  send(value === undefined ? { id: frame.id, error: { code: -32601, message: `unsupported fixture method ${frame.method}` } } : value?.refused ? { id: frame.id, error: value.refused } : { id: frame.id, result: value });
}).on("close", () => process.exit(0));
