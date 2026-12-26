#!/usr/bin/env node
// The scripted OpenCode of tests/opencode-acp-adapter.test.ts (MOCK_ACP_SERVER).
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";

const STORE_FILE = path.join(path.dirname(process.argv[1]), "mock-sessions.json");
const rl = readline.createInterface({ input: process.stdin });
let nextClientReq = 1;
const pendingClient = new Map();
const activePrompts = new Map();
const commandRuns = new Set();

function readStore() {
  try {
    return JSON.parse(fs.readFileSync(STORE_FILE, "utf8"));
  } catch {
    return { nextSession: 1, sessions: {}, cancelledSessions: [], closedSessions: [] };
  }
}

function writeStore(store) {
  fs.writeFileSync(STORE_FILE, JSON.stringify(store));
}

function getSession(id) {
  return readStore().sessions[id];
}

function saveSession(s) {
  const store = readStore();
  store.sessions[s.sessionId] = s;
  writeStore(store);
}

function allocSessionNumber() {
  const store = readStore();
  const n = store.nextSession++;
  writeStore(store);
  return n;
}

function send(msg) {
  process.stdout.write(JSON.stringify(msg) + "\n");
}

function requestClient(method, params) {
  const id = "srv_" + (nextClientReq++);
  return new Promise((resolve, reject) => {
    pendingClient.set(id, { resolve, reject });
    send({ jsonrpc: "2.0", id, method, params });
  });
}

function buildConfigOptions(s) {
  const effortByModel = {
    "openai/gpt-5.4": [
      { value: "none", name: "none" },
      { value: "low", name: "low" },
      { value: "high", name: "high" },
      { value: "default", name: "default" },
    ],
    "test/long": [{ value: "default" }, { value: "max" }, { value: "persistent" }],
    "local/plain": [],
  };
  const opts = [
    {
      id: "model",
      category: "model",
      currentValue: s.model,
      options: [
        { value: "openai/gpt-5.4", name: "GPT-5.4" },
        { value: "local/plain", name: "Plain" },
      ],
    },
    {
      id: "mode",
      category: "mode",
      currentValue: s.mode,
      options: [
        { value: "build", name: "Build" },
        { value: "plan", name: "Plan" },
      ],
    },
  ];
  const efforts = effortByModel[s.model] ?? [];
  if (efforts.length) {
    opts.push({ id: "effort", category: "thought_level", currentValue: s.effort, options: efforts });
  }
  return opts;
}

let ownCommands = [];
function advertise(sessionId) {
  const availableCommands = [
    { name: "review", description: "Review pending changes" },
    { name: "init", description: "Initialize project" },
    { name: "goal", description: "keep working until an objective is met" },
    { name: "compact", description: "" },
    ...ownCommands,
  ];
  send({ jsonrpc: "2.0", method: "session/update", params: { sessionId, update: { sessionUpdate: "available_commands_update", availableCommands } } });
  if (ownCommands.length) return;
  // The commands of the person's files can follow later.
  setTimeout(() => {
    ownCommands = ["greet", "delegate", "forever", "nosuch"].map((name) => ({ name, description: "" }));
    advertise(sessionId);
  }, 200);
}

rl.on("line", async (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.id !== undefined && !msg.method) {
    const entry = pendingClient.get(msg.id);
    if (entry) {
      pendingClient.delete(msg.id);
      if (msg.error) entry.reject(msg.error);
      else entry.resolve(msg.result);
    }
    return;
  }

  const { id, method, params } = msg;
  if (process.env.MOCK_FOLDER_LOG && /^session\/(new|resume|load)$/.test(method)) fs.appendFileSync(process.env.MOCK_FOLDER_LOG, JSON.stringify([method, params.cwd, params.additionalDirectories ?? null]) + "\n");
  try {
    if (method === "initialize") {
      if (process.env.MOCK_NOISY_STDERR === "1") {
        process.stderr.write("STDERR_NOISE_".repeat(12000) + "\n");
      }
      if (process.env.MOCK_HANG_INITIALIZE === "1") {
        return;
      }
      if (process.env.MOCK_START_FAILURE === "exit") {
        process.stderr.write("PlatformError: PermissionDenied: FileSystem.makeDirectory (/srv/data/opencode/log)\n    at run (/a.js:2:8) {\n  [cause]: Error: EACCES: permission denied, mkdir '/srv/data/opencode'\n}\n");
        process.exit(1);
      }
      if (process.env.MOCK_START_FAILURE === "refuse") throw new Error("unable to open database file");
      const delayMs = Number(process.env.MOCK_START_DELAY_MS || "0");
      if (delayMs > 0) {
        await new Promise((r) => setTimeout(r, delayMs));
      }
      const caps = { close: {}, delete: {}, fork: {}, list: {} };
      if (process.env.MOCK_NO_RESUME !== "1") caps.resume = {};
      if (process.env.MOCK_FOLDER_LOG) caps.additionalDirectories = {};
      send({
        jsonrpc: "2.0",
        id,
        result: {
          protocolVersion: 1,
          agentInfo: { name: "OpenCode", version: "2.5.1" },
          agentCapabilities: {
            loadSession: true,
            promptCapabilities: { image: true, embeddedContext: true },
            mcpCapabilities: { http: true, sse: false },
            sessionCapabilities: caps,
            ...(process.env.MOCK_CHILD_UPDATES === "1" && params.clientCapabilities?._meta?.["opencode/child-session-updates"] ? { _meta: { "opencode/child-session-updates": true } } : {}),
          },
          _meta: { steering: { supported: true } },
        },
      });
      return;
    }

    if (method === "session/new") {
      const sessionId = "ses_" + allocSessionNumber();
      const s = {
        sessionId,
        cwd: params.cwd,
        model: "openai/gpt-5.4",
        effort: "default",
        mode: "build",
        mcpServers: params.mcpServers ?? [],
        configEnv: process.env.OPENCODE_CONFIG_CONTENT ?? "",
        deleted: false,
      };
      saveSession(s);
      send({ jsonrpc: "2.0", id, result: { sessionId, configOptions: buildConfigOptions(s) } });
      advertise(sessionId);
      return;
    }

    if (method === "session/resume") {
      const s = getSession(params.sessionId);
      if (!s || s.deleted) {
        send({ jsonrpc: "2.0", id, error: { code: -32002, message: "session not found" } });
        return;
      }
      s.resumedCount = (s.resumedCount || 0) + 1;
      saveSession(s);
      send({ jsonrpc: "2.0", id, result: { configOptions: buildConfigOptions(s) } });
      advertise(s.sessionId);
      return;
    }

    if (method === "session/load") {
      const s = getSession(params.sessionId);
      if (!s || s.deleted) {
        send({ jsonrpc: "2.0", id, error: { code: -32002, message: "session not found" } });
        return;
      }
      s.loadedCount = (s.loadedCount || 0) + 1;
      saveSession(s);
      if (process.env.MOCK_REPLAY_ON_LOAD === "1") {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call", toolCallId: "hist_tc_1", name: "read", title: "read", status: "in_progress" },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call_update", toolCallId: "hist_tc_1", status: "completed" },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "REPLAYED_PRIOR_TRANSCRIPT_SECRET" } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "session_info_update", _meta: { "opencode/goal": { objective: "Stale replayed goal", status: "active" } } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "usage_update", used: 99999, size: 200000, cost: { amount: 9.99, currency: "USD" } },
          },
        });
      }
      send({ jsonrpc: "2.0", id, result: { configOptions: buildConfigOptions(s) } });
      advertise(s.sessionId);
      return;
    }

    if (method === "session/set_config_option") {
      const s = getSession(params.sessionId);
      if (!s) throw new Error("session not found");
      if (params.configId === "model") {
        if (params.value === "slow/model") {
          fs.writeFileSync(path.join(path.dirname(STORE_FILE), "config-start"), "ready");
          await new Promise(resolve => setTimeout(resolve, 850));
        }
        if (params.value === "bad/unknown") {
          send({ jsonrpc: "2.0", id, error: { code: -32602, message: "Invalid model: bad/unknown not found" } });
          return;
        }
        s.model = params.value;
      } else if (params.configId === "effort") {
        s.effort = params.value;
      } else if (params.configId === "mode") {
        s.mode = params.value;
      }
      saveSession(s);
      const replyOptions = process.env.MOCK_EMPTY_CONFIG_OPTIONS === "1" || params.value === "test/empty" ? [] : buildConfigOptions(s);
      send({ jsonrpc: "2.0", id, result: { configOptions: replyOptions } });
      if (process.env.MOCK_EMPTY_CONFIG_OPTIONS === "1") {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: { sessionId: s.sessionId, update: { sessionUpdate: "config_option_update", configOptions: [] } },
        });
      }
      return;
    }

    if (method === "session/list") {
      const store = readStore();
      const list = Object.values(store.sessions).filter((s) => !s.deleted).map((s) => ({
        sessionId: s.sessionId,
        cwd: s.cwd,
        title: "Session " + s.sessionId,
        updatedAt: "2026-12-10T10:00:00Z",
      }));
      send({ jsonrpc: "2.0", id, result: { sessions: list } });
      return;
    }

    if (method === "session/fork") {
      const src = getSession(params.sessionId);
      if (!src || src.deleted) {
        send({ jsonrpc: "2.0", id, error: { code: -32002, message: "session not found" } });
        return;
      }
      const forkedId = "ses_fork_" + allocSessionNumber();
      const forked = { ...src, sessionId: forkedId, cwd: params.cwd || src.cwd, configEnv: process.env.OPENCODE_CONFIG_CONTENT ?? "" };
      saveSession(forked);
      send({ jsonrpc: "2.0", id, result: { sessionId: forkedId, configOptions: buildConfigOptions(forked) } });
      return;
    }

    if (method === "session/delete") {
      const s = getSession(params.sessionId);
      if (s) {
        s.deleted = true;
        saveSession(s);
      }
      send({ jsonrpc: "2.0", id, result: {} });
      return;
    }

    if (method === "session/close") {
      const store = readStore();
      store.closedSessions = [...(store.closedSessions || []), params.sessionId];
      commandRuns.delete(params.sessionId);
      writeStore(store);
      send({ jsonrpc: "2.0", id, result: {} });
      return;
    }

    if (method === "_session/steering") {
      if (commandRuns.has(params.sessionId) && params.prompt.every((b) => b.type === "image" && !b.data)) {
        send({ jsonrpc: "2.0", id, error: { code: -32602, message: "Invalid params: image content has no data or uri", data: { field: "prompt" } } });
        return;
      }
      const active = activePrompts.get(params.sessionId);
      if (!active) {
        send({ jsonrpc: "2.0", id, result: { outcome: "promptRequired", reason: "noRunningTurn" } });
        return;
      }
      const steerText = (params.prompt ?? []).map((p) => p.text ?? "").join(" ");
      active.steered.push(steerText);
      active.release?.();
      send({ jsonrpc: "2.0", id, result: { outcome: "injected" } });
      return;
    }

    if (method === "session/cancel") {
      const store = readStore();
      store.cancelledSessions = [...(store.cancelledSessions || []), params.sessionId];
      writeStore(store);
      const active = activePrompts.get(params.sessionId);
      if (active) {
        active.cancelled = true;
        active.release?.();
      }
      return;
    }

    if (method === "session/prompt") {
      const s = getSession(params.sessionId);
      const text = (params.prompt ?? []).filter((b) => b.type === "text").map((b) => b.text).join("\n");
      const firstBlockText = (params.prompt?.[0]?.type === "text" ? params.prompt[0].text : "") || "";
      const imageBlocks = (params.prompt ?? []).filter((b) => b.type === "image");
      const resourceBlocks = (params.prompt ?? []).filter((b) => b.type === "resource");

      const notifyUpdate = update => send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: s.sessionId, update } });
      const say = text => notifyUpdate({ sessionUpdate: "agent_message_chunk", content: { type: "text", text } });
      const endPrompt = () => send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
      if (text === "[RESUME_RECEIPT]") {
        notifyUpdate({ sessionUpdate: "tool_call_update", toolCallId: "resume", name: "subagent",
          status: "completed", rawOutput: { metadata: { sessionID: "ses_det_1", status: "running" } } });
        say("resumed"); endPrompt(); return;
      }
      if (text === "[LATE_DELEGATE]" || text === "[REUSE_CHILD]") {
        const late = text === "[LATE_DELEGATE]";
        const update = { sessionUpdate: "tool_call_update", toolCallId: late ? "tc_det" : "tc_new", name: "subagent",
          status: "completed", rawOutput: { metadata: { sessionID: "ses_det_1", status: "running" } },
          content: [{ type: "content", content: { type: "text", text: "The subagent is working in the background (sessionID: ses_det_1)." } }] };
        if (late) {
          say("done"); endPrompt();
          setTimeout(() => { notifyUpdate(update); say("late update delivered"); }, 50);
        } else {
          notifyUpdate({ sessionUpdate: "tool_call", toolCallId: "tc_new", name: "subagent", title: "subagent",
            status: "in_progress", rawInput: { task_id: "ses_det_1" } });
          notifyUpdate(update); say("resumed"); endPrompt();
        }
        return;
      }
      if (text === "[INCOMPLETE_TOOL]") {
        notifyUpdate({ sessionUpdate: "tool_call", toolCallId: "unfinished", title: "read", status: "in_progress", rawInput: { path: "a" } });
        say("done"); endPrompt();
        setTimeout(() => {
          say("Wake text");
          notifyUpdate({ sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "postscript" } });
        }, 70);
        return;
      }
      if (text === "[EMPTY_WAKE]") {
        say("done"); endPrompt();
        setTimeout(() => {
          notifyUpdate({ sessionUpdate: "tool_call_update", name: "subagent", status: "in_progress", toolCallId: "pending-probe" });
          notifyUpdate({ sessionUpdate: "tool_call_update", status: "completed", toolCallId: "unfinished" });
        }, 70);
        return;
      }
      if (text === "[SIDE_OLD]" || text === "[SIDE_NEXT]") {
        const old = text === "[SIDE_OLD]";
        if (old) say("start");
        setTimeout(() => { say(old ? "stale" : "new reply"); endPrompt(); }, old ? 100 : 220);
        return;
      }

      const tellChild = (child, title, rest) => send({ jsonrpc: "2.0", method: "opencode/session/child_update", params: {
        rootSessionId: s.sessionId, childSessionId: child, parentSessionId: s.sessionId, depth: 1, title, ...rest } });
      const childStatus = (child, title, status) => tellChild(child, title, { type: "status", status });
      if (text === "[TWO_CHILDREN]") {
        for (const [call, child, title] of [["tc_a", "ses_a", "Audit A"], ["tc_b", "ses_b", "Audit B"]]) {
          notifyUpdate({ sessionUpdate: "tool_call", toolCallId: call, name: "subagent", title: "subagent", status: "in_progress", rawInput: { agent: "general", description: title } });
          childStatus(child, title, "created");
          notifyUpdate({ sessionUpdate: "tool_call_update", toolCallId: call, status: "completed", rawOutput: { metadata: { sessionID: child, status: "running" } } });
          childStatus(child, title, "running");
        }
        say("started"); endPrompt();
        setTimeout(() => {
          tellChild("ses_a", "Audit A", { type: "update", update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "A1" } } });
          childStatus("ses_a", "Audit A", "completed");
          say("Audit A is done.");
        }, 60);
        setTimeout(() => childStatus("ses_b", "Audit B", "failed"), 700);
        return;
      }
      // As OpenCode 2.6.7: the request of a command is answered before its work has ended.
      if (ownCommands.length && firstBlockText.startsWith("/greet")) {
        commandRuns.add(s.sessionId); endPrompt();
        setTimeout(() => say("Hello "), 120);
        setTimeout(() => { say("there"); commandRuns.delete(s.sessionId); }, 500);
        return;
      }
      if (firstBlockText.startsWith("/delegate")) {
        childStatus("ses_c", "a command", "running"); endPrompt();
        setTimeout(() => { childStatus("ses_c", "a command", "completed"); commandRuns.add(s.sessionId); }, 300);
        setTimeout(() => { say("the child said KIWI"); commandRuns.delete(s.sessionId); }, 600);
        return;
      }
      if (firstBlockText.startsWith("/forever")) {
        childStatus("ses_d", "endless", "running"); commandRuns.add(s.sessionId); endPrompt(); return;
      }
      if (text.includes("[WRITES]")) {
        for (const [call, verb, file, content] of [["w1", "Created", "new.txt", "a\n"], ["w2", "Wrote", "old.txt", "b\n"]]) {
          const locations = [{ path: "/w/" + file }];
          notifyUpdate({ sessionUpdate: "tool_call", toolCallId: call, name: "write", title: "write", kind: "edit", status: "pending", locations: [], rawInput: {} });
          notifyUpdate({ sessionUpdate: "tool_call_update", toolCallId: call, status: "in_progress", title: "write", locations, rawInput: { path: "/w/" + file, content } });
          notifyUpdate({ sessionUpdate: "tool_call_update", toolCallId: call, status: "completed", locations, content: [{ type: "content", content: { type: "text", text: verb + " file successfully: " + file } }], rawOutput: { metadata: { truncated: false } } });
        }
        say("written"); endPrompt(); return;
      }
      if (text.includes("[SHOW_PROMPT]")) {
        say(JSON.stringify(params.prompt)); endPrompt(); return;
      }

      if (firstBlockText === "/compact") {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "session_info_update", _meta: { "opencode/compaction": { status: "started", messageId: "cmp_1" } } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "session_info_update", _meta: { "opencode/compaction": { status: "completed", messageId: "cmp_1" } } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Compacted." } },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      if (/^\/goal(?=\s|$)/.test(firstBlockText)) {
        // As OpenCode 2.6.7: every text block that is not for the assistant alone belongs to the arguments.
        const shared = params.prompt.filter((b) => b.type === "text" && b.annotations?.audience?.join() !== "assistant");
        const arg = shared.map((b) => b.text).join("\n").slice(5).trim();
        fs.appendFileSync(path.join(path.dirname(STORE_FILE), "goals.log"), JSON.stringify(arg) + "\n");
        const goal = s.goal;
        const refuse = (why) => send({ jsonrpc: "2.0", id, error: { code: -32603, message: "Internal error: " + why, data: { service: "command", errorName: "CommandExecutionError" } } });
        const change = (next) => {
          s.goal = next ? { id: "g1", maxRounds: 50, ...next } : null;
          saveSession(s);
          notifyUpdate({ sessionUpdate: "session_info_update", _meta: { "opencode/goal": s.goal } });
          endPrompt();
        };
        if (!arg && process.env.MOCK_GOAL_READ_FAILURE && !s.readFailed) {
          s.readFailed = true;
          saveSession(s);
          return refuse("Goal storage unavailable");
        }
        if (!arg) refuse((goal ? ["Goal " + goal.status + ": " + goal.objective, goal.reason, ""].filter((line) => line !== undefined).join("\n") : "") + "Usage: /goal <objective> | pause | resume | clear");
        else if (arg === "clear") goal ? change(null) : refuse("No goal is set.");
        else if (arg === "pause") goal?.status === "active" ? change({ ...goal, status: "paused", reason: "Paused by the user", rounds: 1 }) : refuse("No active goal to pause.");
        else if (arg === "resume") goal?.status === "paused" ? change({ objective: goal.objective, status: "active", rounds: 2 }) : refuse("No paused goal to resume.");
        else if (arg.length > 4000) refuse("A goal objective is limited to 4000 characters (got " + arg.length + ").");
        else change({ objective: arg, status: "active", rounds: 0 });
        return;
      }

      if (text.includes("[PENDING_THEN_COMMAND]")) {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call", toolCallId: "tc_shell", name: "shell", title: "shell", kind: "execute", status: "pending", rawInput: { cwd: s.cwd } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call_update", toolCallId: "tc_shell", title: "echo hi", kind: "execute", status: "in_progress", rawInput: { command: "echo hi", cwd: s.cwd } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call_update", toolCallId: "tc_shell", status: "completed", content: [{ type: "content", content: { type: "text", text: "hi\n" } }], rawOutput: { metadata: { exit: 0 } } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: { sessionId: s.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "ran shell" } } },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      if (text.includes("[SUBAGENT_BG_WAKE]")) {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call", toolCallId: "tc_sub", name: "subagent", title: "subagent", kind: "think", status: "in_progress", rawInput: { agent: "general", description: "Check status" } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call_update", toolCallId: "tc_sub", status: "completed", content: [{ type: "content", content: { type: "text", text: "The subagent is working in the background (sessionID: ses_child_99)." } }] },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: "ses_child_99",
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "child-progress" } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: { sessionId: s.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "launched" } } },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        setTimeout(() => {
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: { sessionId: s.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Subagent finished with RESULT_42." } } },
          });
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: { sessionId: s.sessionId, update: { sessionUpdate: "usage_update", used: 15000, size: 200000 } },
          });
        }, 40);
        return;
      }

      if (text.includes("[SUBAGENT_BG_PAIR_WAKE]")) {
        const update = (u) => send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: s.sessionId, update: u } });
        for (const [tc, child, title] of [["tc_pa", "ses_pair_a", "Audit A"], ["tc_pb", "ses_pair_b", "Audit B"], ["tc_pc", "ses_pair_c", "Long build"]]) {
          const childMeta = { "opencode/child-session": { id: child, parentID: s.sessionId, depth: 1, title } };
          update({ sessionUpdate: "tool_call", toolCallId: tc, name: "subagent", title: "subagent", status: "in_progress", rawInput: { description: title } });
          update({ sessionUpdate: "tool_call_update", toolCallId: tc, status: "completed", content: [{ type: "content", content: { type: "text", text: "The subagent is working in the background (sessionID: " + child + ")." } }] });
          update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: title + " progress" }, _meta: childMeta });
          if (child === "ses_pair_c") {
            update({ sessionUpdate: "tool_call", toolCallId: "c_build", name: "bash", title: "bash", kind: "execute", status: "in_progress", rawInput: { command: "make" }, _meta: childMeta });
          }
        }
        update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "launched three" } });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        setTimeout(() => {
          update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Both audits finished: all clear." } });
          update({ sessionUpdate: "usage_update", used: 1000, size: 200000 });
        }, 40);
        return;
      }

      if (text.includes("[TOOL_AND_DIFF]")) {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Planning edit..." } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "plan",
              entries: [{ content: "Edit file", status: "in_progress", priority: "medium" }],
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "tool_call",
              toolCallId: "tc_1",
              title: "edit",
              kind: "edit",
              status: "in_progress",
              rawInput: { filePath: "demo.txt" },
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "tool_call_update",
              toolCallId: "tc_1",
              status: "completed",
              content: [{ type: "diff", path: "demo.txt", oldText: "old line\n", newText: "new line\n" }],
              rawOutput: { output: "Edited demo.txt", metadata: { exit: 0 } },
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "usage_update",
              used: 12000,
              size: 200000,
              cost: { amount: 0.0125, currency: "USD" },
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "agent_message_chunk",
              content: { type: "text", text: `Done mode=${s.mode} model=${s.model} effort=${s.effort} img=${imageBlocks.length} res=${resourceBlocks.length} mcp=${s.mcpServers.map(m => m.name).join(",")}` },
            },
          },
        });
        send({
          jsonrpc: "2.0",
          id,
          result: { stopReason: "end_turn", usage: { inputTokens: 800, outputTokens: 200, cachedReadTokens: 100 } },
        });
        return;
      }

      if (text.includes("[PERMISSION]")) {
        const perm = await requestClient("session/request_permission", {
          sessionId: s.sessionId,
          toolCall: { toolCallId: "tc_perm", title: "bash", kind: "execute", rawInput: { command: "echo hi" } },
          options: [
            { optionId: "once", name: "Allow once", kind: "allow_once" },
            { optionId: "always", name: "Always allow", kind: "allow_always" },
            { optionId: "reject", name: "Reject", kind: "reject_once" },
          ],
        });
        const chosen = perm?.outcome?.optionId ?? perm?.outcome?.outcome ?? "none";
        // Like OpenCode, whose turn ends when an action is declined.
        if (chosen === "reject" && text.includes("[ENDS]")) return send({ jsonrpc: "2.0", id, result: { stopReason: "cancelled" } });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: `perm=${chosen} cfg=${s.configEnv}` } },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      if (text.includes("[QUESTION]")) {
        const elicit = await requestClient("elicitation/create", {
          sessionId: s.sessionId,
          mode: "form",
          message: "Pick a color",
          requestedSchema: {
            type: "object",
            required: ["q0"],
            properties: {
              q0: {
                type: "string",
                title: "Color",
                description: "Which color?",
                oneOf: [
                  { const: "Red", title: "Red" },
                  { const: "Blue", title: "Blue" },
                ],
              },
              q0_custom: { type: "string", title: "Custom color" },
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "agent_message_chunk",
              content: { type: "text", text: `elicit=${JSON.stringify(elicit)}` },
            },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      if (text.includes("[STEER_WAIT]")) {
        const state = { steered: [], cancelled: false, release: null };
        activePrompts.set(s.sessionId, state);
        await new Promise((resolve) => {
          state.release = resolve;
          setTimeout(resolve, 4000);
        });
        activePrompts.delete(s.sessionId);
        if (state.cancelled) {
          send({ jsonrpc: "2.0", id, result: { stopReason: "cancelled" } });
          return;
        }
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: `steered=${state.steered.join("|")}` } },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      // A shell command that goes on in the background for so many milliseconds, in a child session with [CHILD].
      const shell = /\[SHELL (\d+)\](\[CHILD\])?/.exec(text);
      if (shell) {
        const command = `wait ${shell[1]}`;
        const running = spawn(process.execPath, ["-e", `setTimeout(() => {}, ${shell[1]})`], { detached: true, stdio: "ignore" });
        const report = (update) => send(shell[2]
          ? { jsonrpc: "2.0", method: "opencode/session/child_update", params: { parentSessionId: s.sessionId, childSessionId: "ses_shell_child", title: "Child", type: "update", update } }
          : { jsonrpc: "2.0", method: "session/update", params: { sessionId: s.sessionId, update } });
        report({ sessionUpdate: "tool_call", toolCallId: "tc_shell", name: "shell", title: "shell", kind: "execute", status: "pending", rawInput: { cwd: s.cwd } });
        report({ sessionUpdate: "tool_call_update", toolCallId: "tc_shell", kind: "execute", title: command, status: "in_progress", rawInput: { command, background: true, cwd: s.cwd } });
        report({
          sessionUpdate: "tool_call_update", toolCallId: "tc_shell", status: "completed",
          content: [{ type: "content", content: { type: "text", text: "Command moved to the background (shell ID: sh_1)." } }],
          rawOutput: { metadata: { status: "running", truncated: false, shellID: "sh_1", pid: running.pid } },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn", usage: { inputTokens: 10, outputTokens: 1 } } });
        return;
      }

      // What the session has cost: in this turn, or [AFTER] it.
      const cost = /\[COST ([\d.]+)\](\[AFTER ([\d.]+)\])?/.exec(text);
      if (cost) {
        const report = (amount) => send({
          jsonrpc: "2.0",
          method: "session/update",
          params: { sessionId: s.sessionId, update: { sessionUpdate: "usage_update", used: 100, size: 200000, cost: { amount: Number(amount), currency: text.includes("[EUR]") ? "EUR" : "USD" } } },
        });
        if (text.includes("[EXIT]")) {
          send({ jsonrpc: "2.0", method: "session/update", params: { sessionId: s.sessionId, update: {
            sessionUpdate: "agent_message_chunk", content: { type: "text", text: "partial" },
          } } });
        }
        report(cost[1]);
        if (text.includes("[EXIT]")) { process.stdout.write("", () => process.exit(1)); return; }
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn", usage: { inputTokens: 10, outputTokens: 1 } } });
        if (cost[3]) setTimeout(report, 50, cost[3]);
        return;
      }

      if (text.includes("[FAIL_WITH_USAGE]")) {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "usage_update", used: 9000, size: 128000, cost: { amount: 0.005, currency: "USD" } },
          },
        });
        send({ jsonrpc: "2.0", id, error: { code: -32000, message: "Upstream provider failure" } });
        return;
      }

      if (text.trim() === "/compact") {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "session_info_update",
              _meta: { "opencode/compaction": { status: "started", messageId: "cmp_1" } },
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "session_info_update",
              _meta: { "opencode/compaction": { status: "completed", messageId: "cmp_1" } },
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Compacted." } },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      if (text.includes("[CHILD_STATE_CLOBBER]")) {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "usage_update", used: 5000, size: 200000, cost: { amount: 0.01, currency: "USD" } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: "ses_child_clobber",
            update: { sessionUpdate: "session_info_update", _meta: { "opencode/goal": { objective: "Child rogue goal", status: "active" } } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "parent-ok" } },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        setTimeout(() => {
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: {
              sessionId: "ses_child_clobber",
              update: { sessionUpdate: "session_info_update", _meta: { "opencode/goal": null } },
            },
          });
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: {
              sessionId: "ses_child_clobber",
              update: { sessionUpdate: "usage_update", used: 88888, size: 200000, cost: { amount: 7.77, currency: "USD" } },
            },
          });
        }, 25);
        return;
      }

      if (text.includes("[UNREQUESTED_CANCEL]")) {
        send({ jsonrpc: "2.0", id, result: { stopReason: "cancelled" } });
        return;
      }

      if (text.includes("[SUBAGENT_SCOPED_LIFECYCLE]")) {
        // 1) Foreground subagent with full thinking + deferred pending tool + diff + recoverable tool failure + text + done
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call", toolCallId: "tc_fg_sub", name: "subagent", title: "subagent", kind: "think", status: "pending", rawInput: {} },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "tool_call_update",
              toolCallId: "tc_fg_sub",
              status: "in_progress",
              title: "subagent",
              rawInput: { agent: "general", description: "Audit auth module" },
            },
          },
        });
        // Real OpenCode v2.5.1 child-session metadata shape (parent sessionId + _meta["opencode/child-session"])
        // arrives BEFORE parent tool_call_update reveals sessionID!
        const childMetaFg = { "opencode/child-session": { id: "ses_fg_1", parentID: s.sessionId, depth: 1, title: "Audit auth module" } };
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Checking auth.ts..." }, _meta: childMetaFg },
          },
        });
        // Child tool 1: pending stub deferred -> in_progress -> failed (recoverable! must NOT close scope!)
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call", toolCallId: "ses_fg_1:c_tool_1", name: "shell", title: "Audit auth module: shell", kind: "execute", status: "pending", rawInput: {}, _meta: childMetaFg },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call_update", toolCallId: "ses_fg_1:c_tool_1", status: "in_progress", title: "Audit auth module: grep token", rawInput: { command: "grep token" }, _meta: childMetaFg },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "tool_call_update",
              toolCallId: "ses_fg_1:c_tool_1",
              status: "failed",
              content: [{ type: "content", content: { type: "text", text: "no matches" } }],
              rawOutput: { metadata: { exit: 1 } },
              _meta: childMetaFg,
            },
          },
        });
        // Child tool 2: edit with diff -> completed
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call", toolCallId: "ses_fg_1:c_tool_2", name: "edit", title: "Audit auth module: edit", kind: "edit", status: "in_progress", locations: [{ path: "auth.ts" }], rawInput: { path: "auth.ts" }, _meta: childMetaFg },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "tool_call_update",
              toolCallId: "ses_fg_1:c_tool_2",
              status: "completed",
              content: [
                { type: "diff", path: "auth.ts", oldText: "const ok = false;\n", newText: "const ok = true;\n" },
                { type: "content", content: { type: "text", text: "patched auth.ts" } },
              ],
              _meta: childMetaFg,
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Auth check passed after retry." }, _meta: childMetaFg },
          },
        });
        // Parent tool completes synchronously (foreground, NOT background) carrying sessionID
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "tool_call_update",
              toolCallId: "tc_fg_sub",
              status: "completed",
              content: [{ type: "content", content: { type: "text", text: "Auth check passed (sessionID: ses_fg_1)." } }],
              rawOutput: { metadata: { sessionID: "ses_fg_1", status: "completed" } },
            },
          },
        });

        // 2) Background subagent + nested grandchild + failing sibling subagent
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call", toolCallId: "tc_bg_sub", name: "subagent", title: "subagent", kind: "think", status: "in_progress", rawInput: { agent: "explore", description: "Index codebase" } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "tool_call_update",
              toolCallId: "tc_bg_sub",
              status: "completed",
              content: [{ type: "content", content: { type: "text", text: "The subagent is working in the background (sessionID: ses_bg_1)." } }],
              rawOutput: { metadata: { sessionID: "ses_bg_1", status: "running", truncated: false } },
            },
          },
        });
        const childMetaGrand = { "opencode/child-session": { id: "ses_grand_1", parentID: "ses_bg_1", depth: 2, title: "Scan packages" } };
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "Nested scan" }, _meta: childMetaGrand },
          },
        });
        // Failing foreground subagent
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call", toolCallId: "tc_err_sub", name: "task", title: "task", kind: "think", status: "in_progress", rawInput: { prompt: "Inspect broken endpoint" } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "tool_call_update",
              toolCallId: "tc_err_sub",
              status: "failed",
              content: [{ type: "content", content: { type: "text", text: "Subagent crashed (sessionID: ses_err_1)" } }],
              rawOutput: { metadata: { sessionID: "ses_err_1" } },
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: { sessionId: s.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Foreground done; background running." } } },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });

        // Post-turn updates from ses_bg_1 AFTER parent prompt returned!
        setTimeout(() => {
          const childMetaBg = { "opencode/child-session": { id: "ses_bg_1", parentID: s.sessionId, depth: 1, title: "Index codebase" } };
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: {
              sessionId: s.sessionId,
              update: { sessionUpdate: "tool_call", toolCallId: "ses_bg_1:bg_t1", name: "grep", title: "Index codebase: grep", status: "in_progress", rawInput: { pattern: "export" }, _meta: childMetaBg },
            },
          });
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: {
              sessionId: s.sessionId,
              update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Post-turn child progress chunk." }, _meta: childMetaBg },
            },
          });
        }, 30);
        return;
      }

      if (text.includes("[SUBAGENT_DETACHED_ONLY]")) {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "tool_call", toolCallId: "tc_det", name: "subagent", title: "subagent", status: "in_progress", rawInput: { description: "Long runner" } },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "tool_call_update",
              toolCallId: "tc_det",
              status: "completed",
              content: [{ type: "content", content: { type: "text", text: "The subagent is working in the background (sessionID: ses_det_1)." } }],
              rawOutput: { metadata: { sessionID: "ses_det_1", status: "running" } },
            },
          },
        });
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: { sessionId: s.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Started long runner." } } },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      if (text.includes("[SUBAGENT_PRUNE_STORM]")) {
        // Spawn 134 completed foreground subagents + 2 still-running background subagents
        for (let i = 1; i <= 134; i++) {
          const cid = "ses_done_" + i;
          const tid = "tc_done_" + i;
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: {
              sessionId: s.sessionId,
              update: { sessionUpdate: "tool_call", toolCallId: tid, name: "subagent", title: "subagent", status: "in_progress", rawInput: { description: "Batch task " + i } },
            },
          });
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: {
              sessionId: s.sessionId,
              update: {
                sessionUpdate: "tool_call_update",
                toolCallId: tid,
                status: "completed",
                content: [{ type: "content", content: { type: "text", text: "done (sessionID: " + cid + ")" } }],
                rawOutput: { metadata: { sessionID: cid, status: "completed" } },
              },
            },
          });
        }
        for (let j = 1; j <= 2; j++) {
          const cid = "ses_live_" + j;
          const tid = "tc_live_" + j;
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: {
              sessionId: s.sessionId,
              update: { sessionUpdate: "tool_call", toolCallId: tid, name: "subagent", title: "subagent", status: "in_progress", rawInput: { description: "Live runner " + j } },
            },
          });
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: {
              sessionId: s.sessionId,
              update: {
                sessionUpdate: "tool_call_update",
                toolCallId: tid,
                status: "completed",
                content: [{ type: "content", content: { type: "text", text: "The subagent is working in the background (sessionID: " + cid + ")." } }],
                rawOutput: { metadata: { sessionID: cid, status: "running" } },
              },
            },
          });
        }
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: { sessionId: s.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Storm complete." } } },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      if (text.includes("[QUERY_CANCEL_LOG]")) {
        const store = readStore();
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "agent_message_chunk",
              content: { type: "text", text: JSON.stringify({ cancelled: store.cancelledSessions || [], closed: store.closedSessions || [] }) },
            },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      if (text.includes("[ECHO_META]")) {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "agent_message_chunk",
              content: { type: "text", text: `resumed=${s.resumedCount || 0} loaded=${s.loadedCount || 0} mode=${s.mode} model=${s.model} effort=${s.effort}` },
            },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      if (text.includes("[AUTO_COMPACT]")) {
        for (const status of ["started", "completed"]) {
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: { sessionId: s.sessionId, update: { sessionUpdate: "session_info_update", _meta: { "opencode/compaction": { status, messageId: "cmp_auto" } } } },
          });
        }
      }

      send({
        jsonrpc: "2.0",
        method: "session/update",
        params: {
          sessionId: s.sessionId,
          update: {
            sessionUpdate: "agent_message_chunk",
            content: { type: "text", text: `echo:${text.trim()} mode=${s.mode} model=${s.model} effort=${s.effort}` },
          },
        },
      });
      send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
      return;
    }

    send({ jsonrpc: "2.0", id, error: { code: -32601, message: "Method not found: " + method } });
  } catch (err) {
    send({ jsonrpc: "2.0", id, error: { code: -32603, message: err instanceof Error ? err.message : String(err) } });
  }
});
