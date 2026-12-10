import { EventEmitter } from "node:events";
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  EngineIncompleteResponseError,
  EngineSteeringRejectedError,
  EngineTurnCancelledError,
  failedTurnUsage,
  type EngineApprovalRequest,
  type EngineStreamEvent,
} from "../src/codex/adapter.js";
import { classifyCoreTurnTermination } from "../src/core/message-handler.js";
import {
  buildOpenCodeConfigContent,
  OpenCodeAcpAdapter,
  type OpenCodeAcpChildProcess,
} from "../src/codex/opencode-acp-adapter.js";
import type { SteeringApplication } from "../src/client-protocol/steering-outcome.js";

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await mkdtemp(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

const MOCK_ACP_SERVER = `#!${process.execPath}
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";

const STORE_FILE = path.join(path.dirname(process.argv[1]), "mock-sessions.json");
const rl = readline.createInterface({ input: process.stdin });
let nextClientReq = 1;
const pendingClient = new Map();
const activePrompts = new Map();

function readStore() {
  try {
    return JSON.parse(fs.readFileSync(STORE_FILE, "utf8"));
  } catch {
    return { nextSession: 1, sessions: {} };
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
  process.stdout.write(JSON.stringify(msg) + "\\n");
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
  try {
    if (method === "initialize") {
      if (process.env.MOCK_NOISY_STDERR === "1") {
        process.stderr.write("STDERR_NOISE_".repeat(12000) + "\\n");
      }
      if (process.env.MOCK_HANG_INITIALIZE === "1") {
        return;
      }
      const delayMs = Number(process.env.MOCK_START_DELAY_MS || "0");
      if (delayMs > 0) {
        await new Promise((r) => setTimeout(r, delayMs));
      }
      const caps = { close: {}, delete: {}, fork: {}, list: {} };
      if (process.env.MOCK_NO_RESUME !== "1") caps.resume = {};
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
      send({
        jsonrpc: "2.0",
        method: "session/update",
        params: {
          sessionId,
          update: {
            sessionUpdate: "available_commands_update",
            availableCommands: [
              { name: "review", description: "Review pending changes" },
              { name: "init", description: "Initialize project" },
            ],
          },
        },
      });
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
      return;
    }

    if (method === "session/set_config_option") {
      const s = getSession(params.sessionId);
      if (!s) throw new Error("session not found");
      if (params.configId === "model") {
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
      const replyOptions = process.env.MOCK_EMPTY_CONFIG_OPTIONS === "1" ? [] : buildConfigOptions(s);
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
      send({ jsonrpc: "2.0", id, result: {} });
      return;
    }

    if (method === "_session/steering") {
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
      const active = activePrompts.get(params.sessionId);
      if (active) {
        active.cancelled = true;
        active.release?.();
      }
      return;
    }

    if (method === "session/prompt") {
      const s = getSession(params.sessionId);
      const text = (params.prompt ?? []).filter((b) => b.type === "text").map((b) => b.text).join("\\n");
      const firstBlockText = (params.prompt?.[0]?.type === "text" ? params.prompt[0].text : "") || "";
      const imageBlocks = (params.prompt ?? []).filter((b) => b.type === "image");
      const resourceBlocks = (params.prompt ?? []).filter((b) => b.type === "resource");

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

      if (firstBlockText.startsWith("/goal ")) {
        const arg = firstBlockText.slice(6).trim();
        if (arg === "clear") {
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: { sessionId: s.sessionId, update: { sessionUpdate: "session_info_update", _meta: { "opencode/goal": null } } },
          });
        } else if (arg === "pause") {
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: { sessionId: s.sessionId, update: { sessionUpdate: "session_info_update", _meta: { "opencode/goal": { id: "g1", objective: "Ship it", status: "paused", reason: "Paused by the user", rounds: 1, maxRounds: 50 } } } },
          });
        } else if (arg === "resume") {
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: { sessionId: s.sessionId, update: { sessionUpdate: "session_info_update", _meta: { "opencode/goal": { id: "g1", objective: "Ship it", status: "active", rounds: 2, maxRounds: 50 } } } },
          });
        } else {
          send({
            jsonrpc: "2.0",
            method: "session/update",
            params: { sessionId: s.sessionId, update: { sessionUpdate: "session_info_update", _meta: { "opencode/goal": { id: "g1", objective: arg, status: "active", rounds: 0, maxRounds: 50 } } } },
          });
        }
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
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
            update: { sessionUpdate: "tool_call_update", toolCallId: "tc_shell", status: "completed", content: [{ type: "content", content: { type: "text", text: "hi\\n" } }], rawOutput: { metadata: { exit: 0 } } },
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
              content: [{ type: "diff", path: "demo.txt", oldText: "old line\\n", newText: "new line\\n" }],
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
              content: { type: "text", text: \`Done mode=\${s.mode} model=\${s.model} effort=\${s.effort} img=\${imageBlocks.length} res=\${resourceBlocks.length} mcp=\${s.mcpServers.map(m => m.name).join(",")}\` },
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
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: \`perm=\${chosen} cfg=\${s.configEnv}\` } },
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
              content: { type: "text", text: \`elicit=\${JSON.stringify(elicit)}\` },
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
            update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: \`steered=\${state.steered.join("|")}\` } },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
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

      if (text.includes("[ECHO_META]")) {
        send({
          jsonrpc: "2.0",
          method: "session/update",
          params: {
            sessionId: s.sessionId,
            update: {
              sessionUpdate: "agent_message_chunk",
              content: { type: "text", text: \`resumed=\${s.resumedCount || 0} loaded=\${s.loadedCount || 0} mode=\${s.mode} model=\${s.model} effort=\${s.effort}\` },
            },
          },
        });
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
        return;
      }

      send({
        jsonrpc: "2.0",
        method: "session/update",
        params: {
          sessionId: s.sessionId,
          update: {
            sessionUpdate: "agent_message_chunk",
            content: { type: "text", text: \`echo:\${text.trim()} mode=\${s.mode} model=\${s.model} effort=\${s.effort}\` },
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
`;

async function createMockOpenCodeCli(dir: string): Promise<string> {
  const scriptPath = path.join(dir, "mock-opencode-acp.mjs");
  await writeFile(scriptPath, MOCK_ACP_SERVER);
  await chmod(scriptPath, 0o755);
  return scriptPath;
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    await rm(dir, { recursive: true, force: true });
  }
});

describe("buildOpenCodeConfigContent", () => {
  it("builds bypass, normal, and read-only permission config while preserving user keys", () => {
    const bypass = JSON.parse(buildOpenCodeConfigContent("bypass", JSON.stringify({ theme: "dark" })));
    expect(bypass).toEqual({ theme: "dark", permission: "allow" });

    const normal = JSON.parse(buildOpenCodeConfigContent("normal"));
    expect(normal.permission).toMatchObject({
      "*": "ask",
      read: "allow",
      glob: "allow",
      grep: "allow",
      list: "allow",
      question: "allow",
      todowrite: "allow",
      todoread: "allow",
    });

    const readOnly = JSON.parse(buildOpenCodeConfigContent("read-only", JSON.stringify({ theme: "light", permission: "allow" })));
    expect(readOnly).toEqual({
      theme: "light",
      permission: {
        "*": "deny",
        read: "allow",
        glob: "allow",
        grep: "allow",
        list: "allow",
      },
    });
  });
});

describe("OpenCodeAcpAdapter", () => {
  it("streams thinking, tools, unified diffs, plan, usage/cost, attachments, MCP and advertised commands", async () => {
    const dir = await makeTempDir("oc-adapter-1-");
    const cli = await createMockOpenCodeCli(dir);
    const imgPath = path.join(dir, "tiny.png");
    const txtPath = path.join(dir, "note.txt");
    await writeFile(imgPath, Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
    await writeFile(txtPath, "hello attachment");

    const adapter = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [{ name: "cctb_search", command: "node", args: ["search.js"], env: [] }],
    });
    const events: EngineStreamEvent[] = [];
    try {
      const session = await adapter.createSession();
      const res = await adapter.sendUserMessage(session.sessionId, {
        text: "[TOOL_AND_DIFF]",
        files: [imgPath, txtPath],
        engineOverride: { model: "openai/gpt-5.4", effort: "off" },
        onEngineEvent: (ev) => events.push(ev),
      });

      expect(res.sessionId).toBe("ses_1");
      expect(res.text).toContain("mode=build");
      expect(res.text).toContain("model=openai/gpt-5.4");
      expect(res.text).toContain("effort=none");
      expect(res.text).toContain("img=1");
      expect(res.text).toContain("res=1");
      expect(res.text).toContain("mcp=cctb_search");
      expect(res.usage).toMatchObject({
        inputTokens: 800,
        outputTokens: 200,
        cachedTokens: 100,
        costUsd: 0.0125,
      });

      expect(events.some((e) => e.type === "thinking" && e.text.includes("Planning edit"))).toBe(true);
      expect(events.some((e) => e.type === "plan_update" && e.todos[0]?.content === "Edit file")).toBe(true);
      const toolRes = events.find((e) => e.type === "tool_result");
      expect(toolRes && toolRes.type === "tool_result" ? toolRes.changes?.[0]?.diff : "").toContain("-old line");
      expect(toolRes && toolRes.type === "tool_result" ? toolRes.changes?.[0]?.diff : "").toContain("+new line");

      expect(adapter.hasReceivedAdvertisedCommands()).toBe(true);
      expect(adapter.advertisedCommands().map((c) => c.name)).toEqual(["review", "init"]);

      const ctx = await adapter.getContextUsage(res.sessionId);
      expect(ctx).toEqual({ pressureTokens: 12000, contextWindow: 200000 });
    } finally {
      await adapter.destroy();
    }
  });

  it("handles /plan and /build mode switches, /compact compaction events, and invalid model errors", async () => {
    const dir = await makeTempDir("oc-adapter-2-");
    const cli = await createMockOpenCodeCli(dir);
    const adapter = new OpenCodeAcpAdapter(cli, { workspacePath: dir, mcpServers: [] });
    const events: EngineStreamEvent[] = [];
    try {
      const s = await adapter.createSession();
      const r1 = await adapter.sendUserMessage(s.sessionId, { text: "/plan check architecture" });
      expect(r1.text).toContain("mode=plan");

      const r2 = await adapter.sendUserMessage(r1.sessionId, { text: "/build apply fix" });
      expect(r2.text).toContain("mode=build");

      const r3 = await adapter.sendUserMessage(r1.sessionId, {
        text: "/compact",
        onEngineEvent: (ev) => events.push(ev),
      });
      expect(r3.text).toContain("Compacted.");
      expect(events.filter((e) => e.type === "context_compaction").map((e) => e.status)).toEqual(["started", "completed"]);

      await expect(
        adapter.sendUserMessage(r1.sessionId, {
          text: "hello",
          engineOverride: { model: "bad/unknown" },
        }),
      ).rejects.toThrow(/Invalid model selection: bad\/unknown is not available in OpenCode/);
    } finally {
      await adapter.destroy();
    }
  });

  it("routes normal-mode permissions and elicitation AskUserQuestion cards", async () => {
    const dir = await makeTempDir("oc-adapter-3-");
    const cli = await createMockOpenCodeCli(dir);
    const cfgPath = path.join(dir, "config.json");
    await writeFile(cfgPath, JSON.stringify({ engine: "opencode", approvalMode: "normal" }));

    const adapter = new OpenCodeAcpAdapter(cli, { workspacePath: dir, configPath: cfgPath, mcpServers: [] });
    const requests: EngineApprovalRequest[] = [];
    try {
      const s = await adapter.createSession();
      const permRes = await adapter.sendUserMessage(s.sessionId, {
        text: "[PERMISSION]",
        onApprovalRequest: async (req) => {
          requests.push(req);
          return { behavior: "allow", scope: "session" };
        },
      });
      expect(requests[0]).toMatchObject({ engine: "opencode", toolName: "bash" });
      expect(permRes.text).toContain("perm=always");
      expect(permRes.text).toContain('"read":"allow"');

      const qRes = await adapter.sendUserMessage(permRes.sessionId, {
        text: "[QUESTION]",
        onApprovalRequest: async (req) => {
          requests.push(req);
          expect(req.engine).toBe("opencode");
          expect(req.toolName).toBe("AskUserQuestion");
          return {
            behavior: "allow",
            updatedInput: { answers: { "Which color?": "Blue" } },
          };
        },
      });
      expect(qRes.text).toContain('"action":"accept"');
      expect(qRes.text).toContain('"q0":"Blue"');

      const customRes = await adapter.sendUserMessage(permRes.sessionId, {
        text: "[QUESTION]",
        onApprovalRequest: async () => ({
          behavior: "allow",
          updatedInput: { answers: { "Which color?": "Teal" } },
        }),
      });
      expect(customRes.text).toContain('"q0_custom":"Teal"');
    } finally {
      await adapter.destroy();
    }
  });

  it("supports native mid-turn _session/steering, cancellation, and failed-turn usage", async () => {
    const dir = await makeTempDir("oc-adapter-4-");
    const cli = await createMockOpenCodeCli(dir);
    const adapter = new OpenCodeAcpAdapter(cli, { workspacePath: dir, mcpServers: [] });
    try {
      const s = await adapter.createSession();
      const init = await adapter.sendUserMessage(s.sessionId, { text: "warmup" });

      // Idle steering returns promptRequired -> stale rejection when throwOnError=true.
      const idleOutcomes: SteeringApplication[] = [];
      await expect(
        adapter.steerActiveTurn(init.sessionId, {
          text: "too late",
          throwOnError: true,
          onOutcome: (o) => idleOutcomes.push(o),
        }),
      ).rejects.toThrow(EngineSteeringRejectedError);

      // Active-turn steering injects cleanly.
      const liveOutcomes: SteeringApplication[] = [];
      const running = adapter.sendUserMessage(init.sessionId, { text: "[STEER_WAIT]" });
      await new Promise((r) => setTimeout(r, 80));
      const steered = await adapter.steerActiveTurn(init.sessionId, {
        text: "focus on tests",
        throwOnError: true,
        onOutcome: (o) => liveOutcomes.push(o),
      });
      expect(steered).toBe(true);
      expect(liveOutcomes).toEqual([{ status: "applied", via: "fold" }]);
      const done = await running;
      expect(done.text).toContain("steered=focus on tests");

      // Cancellation via abortSignal.
      const ac = new AbortController();
      const cancelling = adapter.sendUserMessage(init.sessionId, {
        text: "[STEER_WAIT]",
        abortSignal: ac.signal,
      });
      await new Promise((r) => setTimeout(r, 80));
      ac.abort();
      await expect(cancelling).rejects.toThrow(EngineTurnCancelledError);

      // Failed turn preserves usage.
      let caught: unknown;
      try {
        await adapter.sendUserMessage(init.sessionId, { text: "[FAIL_WITH_USAGE]" });
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeInstanceOf(Error);
      expect(failedTurnUsage(caught)).toMatchObject({ costUsd: 0.005 });
    } finally {
      await adapter.destroy();
    }
  });

  it("supports external session listing/validation, history fork, /btw side sessions, and restartSession", async () => {
    const dir = await makeTempDir("oc-adapter-5-");
    const cli = await createMockOpenCodeCli(dir);
    const adapter = new OpenCodeAcpAdapter(cli, { workspacePath: dir, mcpServers: [] });
    try {
      const s = await adapter.createSession();
      const first = await adapter.sendUserMessage(s.sessionId, { text: "seed" });

      const listed = await adapter.listExternalSessions({ cwd: dir, limit: 10 });
      expect(listed.some((item) => item.sessionId === first.sessionId)).toBe(true);

      const validated = await adapter.validateExternalSession(first.sessionId, { workspaceOverride: dir });
      expect(validated.sessionId).toBe(first.sessionId);

      const histState = await adapter.getHistoryState(first.sessionId);
      expect(histState).toMatchObject({ fork: { whole: true, anchored: false }, rewind: false });

      const forked = await adapter.forkHistory(first.sessionId, {});
      expect(forked.outcome).toBe("applied");
      expect(forked.outcome === "applied" && forked.sessionId.startsWith("ses_fork_")).toBe(true);

      expect(adapter.sideCapability()).toMatchObject({
        context: "native",
        readOnly: "enforced",
        residue: "deleted-on-close",
      });

      const side = await adapter.openSideSession({
        sourceSessionId: first.sessionId,
        workspaceOverride: dir,
      });
      const sideReply = await side.send({
        text: "side question",
        onEngineEvent: () => undefined,
        abortSignal: new AbortController().signal,
      });
      expect(sideReply.text).toContain("mode=plan");
      await side.dispose();

      const restart = await adapter.restartSession(first.sessionId);
      expect(restart.outcome).toBe("closed");
      expect(adapter.sessionRestartPending(first.sessionId)).toBeUndefined();
    } finally {
      await adapter.destroy();
    }
  });

  it("unwraps native slash commands (/compact, /goal), strips /plan args, tracks goal state, defers pending tool_use, restores default model, and delivers post-turn wakes", async () => {
    const dir = await makeTempDir("oc-adapter-6-");
    const cli = await createMockOpenCodeCli(dir);
    const adapter = new OpenCodeAcpAdapter(cli, { workspacePath: dir, mcpServers: [], wakeQuietMs: 60 });
    expect(adapter.canInterruptHistorySnapshot).toBe(true);
    try {
      const s = await adapter.createSession();

      // 1. Native /compact works on turn 1 even with instructions + turnInstructions (unwrapped in block 0).
      const compactEvents: EngineStreamEvent[] = [];
      const compactRes = await adapter.sendUserMessage(s.sessionId, {
        text: "/compact",
        instructions: "System instructions",
        turnInstructions: "Per-turn instructions",
        onEngineEvent: (e) => { compactEvents.push(e); },
      });
      expect(compactEvents.filter((e) => e.type === "context_compaction").map((e) => e.status)).toEqual(["started", "completed"]);
      const nativeId = compactRes.sessionId!;

      // 2. /plan <args> switches to plan mode and strips leading `/plan ` before sending to OpenCode.
      const planArgs = await adapter.sendUserMessage(nativeId, { text: "/plan inspect architecture" });
      expect(planArgs.text).toContain("mode=plan");
      expect(planArgs.text).toContain("inspect architecture");
      expect(planArgs.text).not.toContain("/plan inspect");

      // Bare /build supports ja locale too.
      const buildJa = await adapter.sendUserMessage(nativeId, { text: "/build", locale: "ja" });
      expect(buildJa.text).toContain("Build");

      // 3. Pending tool_call ({ cwd }) waits until in_progress so real command reaches tool_use.
      const shellEvents: EngineStreamEvent[] = [];
      await adapter.sendUserMessage(nativeId, {
        text: "[PENDING_THEN_COMMAND]",
        onEngineEvent: (e) => { shellEvents.push(e); },
      });
      const toolUses = shellEvents.filter((e) => e.type === "tool_use");
      expect(toolUses).toHaveLength(1);
      expect(toolUses[0]?.toolInput).toMatchObject({ command: "echo hi" });

      // 4. Native /goal lifecycle: set, status, history blocked while active, pause, resume, clear.
      const goalSet = await adapter.sendUserMessage(nativeId, { text: "/goal Ship it", locale: "zh" });
      expect(goalSet.text).toContain("Ship it");
      const goalStatus = await adapter.sendUserMessage(nativeId, { text: "/goal", locale: "zh" });
      expect(goalStatus.text).toContain("Ship it");
      expect(goalStatus.text).toContain("active");
      expect(await adapter.getHistoryState(nativeId)).toMatchObject({ blocked: "goal_active" });
      expect(await adapter.forkHistory(nativeId, {})).toMatchObject({ outcome: "rejected", reason: "goal_active" });
      const goalPause = await adapter.sendUserMessage(nativeId, { text: "/goal pause", locale: "en" });
      expect(goalPause.text).toContain("Paused");
      const goalResume = await adapter.sendUserMessage(nativeId, { text: "/goal resume", locale: "en" });
      expect(goalResume.text).toContain("Resumed");
      const goalClear = await adapter.sendUserMessage(nativeId, { text: "/goal clear", locale: "zh" });
      expect(goalClear.text).toContain("已清除");

      // 5. Clearing model override restores the session's default model on a live worker.
      const customModel = await adapter.sendUserMessage(nativeId, { text: "check1", committedConfig: { model: "anthropic/claude-sonnet-4" } });
      expect(customModel.text).toContain("model=anthropic/claude-sonnet-4");
      const defaultModel = await adapter.sendUserMessage(nativeId, { text: "check2", committedConfig: { model: "" } });
      expect(defaultModel.text).toContain("model=openai/gpt-5.4");

      // 6. Post-turn background subagent wakeups are delivered as task_notification & child updates route via sessionID.
      const wakeEvents: EngineStreamEvent[] = [];
      await adapter.sendUserMessage(nativeId, {
        text: "[SUBAGENT_BG_WAKE]",
        onEngineEvent: (e) => { wakeEvents.push(e); },
      });
      expect(wakeEvents.some((e) => e.type === "tool_progress" && e.toolUseId === "tc_sub" && e.text.includes("child-progress"))).toBe(true);
      await new Promise((r) => setTimeout(r, 250));
      const notif = wakeEvents.find((e) => e.type === "task_notification");
      expect(notif).toMatchObject({ type: "task_notification", status: "completed", origin: "bound" });
      expect(notif?.type === "task_notification" && notif.text).toContain("RESULT_42");
    } finally {
      await adapter.destroy();
    }
  });

  it("prefers session/resume when advertised, ignores session/load history replay, and prevents child-session state clobber", async () => {
    const dir = await makeTempDir("oc-adapter-replay-");
    const cli = await createMockOpenCodeCli(dir);

    // 1. Seed a session and restart it so a fresh worker must re-attach.
    const seedAdapter = new OpenCodeAcpAdapter(cli, { workspacePath: dir, mcpServers: [], wakeQuietMs: 40 });
    let nativeId: string;
    try {
      const s = await seedAdapter.createSession(1);
      const seeded = await seedAdapter.sendUserMessage(s.sessionId, { text: "initial" });
      nativeId = seeded.sessionId!;
    } finally {
      await seedAdapter.destroy();
    }

    // 2. When sessionCapabilities.resume is advertised, adapter uses session/resume (not session/load).
    const resumeAdapter = new OpenCodeAcpAdapter(cli, { workspacePath: dir, mcpServers: [], wakeQuietMs: 40 });
    try {
      const resumed = await resumeAdapter.sendUserMessage(nativeId, { text: "[ECHO_META]" });
      expect(resumed.text).toContain("resumed=1");
      expect(resumed.text).toContain("loaded=0");
    } finally {
      await resumeAdapter.destroy();
    }

    // 3. When session/resume is unavailable and session/load replays historical updates, zero bogus task_notification
    //    is emitted and parent goal / contextUsage are not corrupted.
    const loadAdapter = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [],
      wakeQuietMs: 40,
      childEnv: { ...process.env, MOCK_NO_RESUME: "1", MOCK_REPLAY_ON_LOAD: "1" },
    });
    const events: EngineStreamEvent[] = [];
    try {
      const loaded = await loadAdapter.sendUserMessage(nativeId, {
        text: "[ECHO_META]",
        onEngineEvent: (ev) => { events.push(ev); },
      });
      expect(loaded.text).toContain("loaded=1");
      await new Promise((r) => setTimeout(r, 180));
      expect(events.filter((e) => e.type === "task_notification")).toEqual([]);
      expect(await loadAdapter.getContextUsage(nativeId)).toBeNull();
      const goalStatus = await loadAdapter.sendUserMessage(nativeId, { text: "/goal", locale: "en" });
      expect(goalStatus.text).toContain("No active OpenCode goal");

      // 4. Child-session session_info_update (opencode/goal) and idle usage_update never clobber parent goal or /context.
      await loadAdapter.sendUserMessage(nativeId, { text: "/goal Keep parent goal", locale: "en" });
      await loadAdapter.sendUserMessage(nativeId, { text: "[CHILD_STATE_CLOBBER]" });
      await new Promise((r) => setTimeout(r, 100));
      expect(await loadAdapter.getContextUsage(nativeId)).toEqual({ pressureTokens: 5000, contextWindow: 200000 });
      const parentGoal = await loadAdapter.sendUserMessage(nativeId, { text: "/goal", locale: "en" });
      expect(parentGoal.text).toContain("Keep parent goal");
      expect(parentGoal.text).not.toContain("Child rogue goal");
    } finally {
      await loadAdapter.destroy();
    }
  });

  it("enforces read-only side permissions and blocks normal-mode inherited side permission escalation", async () => {
    const dir = await makeTempDir("oc-adapter-side-sec-");
    const cli = await createMockOpenCodeCli(dir);
    const normalCfg = path.join(dir, "normal.json");
    const bypassCfg = path.join(dir, "bypass.json");
    await writeFile(normalCfg, JSON.stringify({ engine: "opencode", approvalMode: "normal" }));
    await writeFile(bypassCfg, JSON.stringify({ engine: "opencode", approvalMode: "bypass" }));

    const normalAdapter = new OpenCodeAcpAdapter(cli, { workspacePath: dir, configPath: normalCfg, mcpServers: [] });
    const bypassAdapter = new OpenCodeAcpAdapter(cli, { workspacePath: dir, configPath: bypassCfg, mcpServers: [] });
    try {
      // sideCapability in normal mode never advertises toolAccess: "inherited"; bypass mode does when requested.
      expect(normalAdapter.sideCapability({ tools: "inherited" })).toMatchObject({ readOnly: "enforced" });
      expect(normalAdapter.sideCapability({ tools: "inherited" }).toolAccess).toBeUndefined();
      expect(bypassAdapter.sideCapability()).toMatchObject({ readOnly: "enforced" });
      expect(bypassAdapter.sideCapability().toolAccess).toBeUndefined();
      expect(bypassAdapter.sideCapability({ tools: "inherited" })).toMatchObject({
        readOnly: "advisory",
        toolAccess: "inherited",
      });

      const s = await normalAdapter.createSession(2);
      const main = await normalAdapter.sendUserMessage(s.sessionId, { text: "seed" });

      // Read-only side session spawns with explicit read-only OPENCODE_CONFIG_CONTENT (not "allow") and refuses permissions.
      const roSide = await normalAdapter.openSideSession({ sourceSessionId: main.sessionId!, workspaceOverride: dir });
      const roReply = await roSide.send({
        text: "[PERMISSION]",
        onEngineEvent: () => undefined,
        abortSignal: new AbortController().signal,
      });
      expect(roReply.text).toContain("perm=reject");
      expect(roReply.text).toContain('"*":"deny"');
      expect(roReply.text).not.toContain('"permission":"allow"');
      await roSide.dispose();

      // Inherited side session on a normal-mode Bot must NOT auto-approve permission requests.
      const normalInherited = await normalAdapter.openSideSession({
        sourceSessionId: main.sessionId!,
        workspaceOverride: dir,
        tools: "inherited",
      });
      const normalInheritedReply = await normalInherited.send({
        text: "[PERMISSION]",
        onEngineEvent: () => undefined,
        abortSignal: new AbortController().signal,
      });
      expect(normalInheritedReply.text).toContain("perm=reject");
      expect(normalInheritedReply.text).toContain('"*":"ask"');
      await normalInherited.dispose();

      // Inherited side session on a bypass-mode Bot allows permissions as configured.
      const bypassInherited = await bypassAdapter.openSideSession({
        sourceSessionId: main.sessionId!,
        workspaceOverride: dir,
        tools: "inherited",
      });
      const bypassInheritedReply = await bypassInherited.send({
        text: "[PERMISSION]",
        onEngineEvent: () => undefined,
        abortSignal: new AbortController().signal,
      });
      expect(bypassInheritedReply.text).toContain("perm=always");
      expect(bypassInheritedReply.text).toContain('"permission":"allow"');
      await bypassInherited.dispose();
    } finally {
      await normalAdapter.destroy();
      await bypassAdapter.destroy();
    }
  });

  it("classifies total timeout, inactivity timeout, and unrequested cancellation accurately", async () => {
    const dir = await makeTempDir("oc-adapter-timeouts-");
    const cli = await createMockOpenCodeCli(dir);

    const totalAdapter = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [],
      turnTimeoutMs: 120,
      inactivityTimeoutMs: null,
    });
    try {
      const s = await totalAdapter.createSession(3);
      let caught: unknown;
      try {
        await totalAdapter.sendUserMessage(s.sessionId, { text: "[STEER_WAIT]" });
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeInstanceOf(Error);
      expect(caught).not.toBeInstanceOf(EngineTurnCancelledError);
      expect((caught as Error).message).toMatch(/OpenCode turn timed out after 1 minute/i);
      expect(classifyCoreTurnTermination(caught, undefined)).toEqual({ kind: "runtime_limit", minutes: 1 });
    } finally {
      await totalAdapter.destroy();
    }

    const idleAdapter = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [],
      turnTimeoutMs: null,
      inactivityTimeoutMs: 120,
    });
    try {
      const s = await idleAdapter.createSession(4);
      let caught: unknown;
      try {
        await idleAdapter.sendUserMessage(s.sessionId, { text: "[STEER_WAIT]" });
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeInstanceOf(Error);
      expect(caught).not.toBeInstanceOf(EngineTurnCancelledError);
      expect((caught as Error).message).toMatch(/OpenCode turn became inactive after 1 minute/i);
      expect(classifyCoreTurnTermination(caught, undefined)).toEqual({ kind: "idle_timeout", minutes: 1 });

      // Unrequested server-side cancellation must be treated as EngineIncompleteResponseError, not user cancel.
      const unreq = await idleAdapter.createSession(5);
      let unreqErr: unknown;
      try {
        await idleAdapter.sendUserMessage(unreq.sessionId, { text: "[UNREQUESTED_CANCEL]" });
      } catch (err) {
        unreqErr = err;
      }
      expect(unreqErr).toBeInstanceOf(EngineIncompleteResponseError);
      expect(unreqErr).not.toBeInstanceOf(EngineTurnCancelledError);
      expect(classifyCoreTurnTermination(unreqErr, undefined)).toEqual({ kind: "error" });
    } finally {
      await idleAdapter.destroy();
    }
  });

  it("cancels hung startup on destroy() and abortSignal, closes leaked mismatched-launchKey workers, handles stdin EPIPE, and drains stderr", async () => {
    const dir = await makeTempDir("oc-adapter-lifecycle-");
    const ws2 = path.join(dir, "ws2");
    await mkdir(ws2, { recursive: true });
    const cli = await createMockOpenCodeCli(dir);

    // 1. destroy() cancels hung initialize immediately instead of waiting for initializeTimeoutMs.
    const killedOnDestroy: Array<number | undefined> = [];
    const hangDestroy = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [],
      initializeTimeoutMs: 15_000,
      childEnv: { ...process.env, MOCK_HANG_INITIALIZE: "1" },
      killProcessTreeFn: (pid) => { killedOnDestroy.push(pid); },
    });
    const destroyStart = Date.now();
    const pendingDestroy = hangDestroy.sendUserMessage("tarobot-1-hang1", { text: "hi" });
    void pendingDestroy.catch(() => undefined);
    await new Promise((r) => setTimeout(r, 80));
    await hangDestroy.destroy();
    await expect(pendingDestroy).rejects.toThrow();
    expect(Date.now() - destroyStart).toBeLessThan(3_000);
    expect(killedOnDestroy.length).toBeGreaterThanOrEqual(1);

    // 2. abortSignal cancels hung initialize immediately with EngineTurnCancelledError.
    const killedOnAbort: Array<number | undefined> = [];
    const hangAbort = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [],
      initializeTimeoutMs: 15_000,
      childEnv: { ...process.env, MOCK_HANG_INITIALIZE: "1" },
      killProcessTreeFn: (pid) => { killedOnAbort.push(pid); },
    });
    try {
      const ac = new AbortController();
      const abortStart = Date.now();
      const pendingAbort = hangAbort.sendUserMessage("tarobot-1-hang2", { text: "hi", abortSignal: ac.signal });
      await new Promise((r) => setTimeout(r, 80));
      ac.abort();
      await expect(pendingAbort).rejects.toThrow(EngineTurnCancelledError);
      expect(Date.now() - abortStart).toBeLessThan(3_000);
      expect(killedOnAbort.length).toBeGreaterThanOrEqual(1);
    } finally {
      await hangAbort.destroy();
    }

    // 3. Mismatched launchKey while first startWorker is in flight closes the first worker instead of leaking it.
    const closedPids: Array<number | undefined> = [];
    const mismatchAdapter = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [],
      childEnv: { ...process.env, MOCK_START_DELAY_MS: "120" },
      killProcessTreeFn: (pid) => { closedPids.push(pid); },
    });
    try {
      const p1 = mismatchAdapter.sendUserMessage("tarobot-1-mismatch", {
        text: "first",
        workspaceOverride: dir,
      });
      await new Promise((r) => setTimeout(r, 20));
      const p2 = mismatchAdapter.sendUserMessage("tarobot-1-mismatch", {
        text: "second",
        workspaceOverride: ws2,
      });
      await expect(p1).rejects.toThrow(/no longer available|busy/);
      const r2 = await p2;
      expect(r2.text).toContain("echo:second");
      // First worker was closed before replacing with ws2 worker.
      expect(closedPids.length).toBeGreaterThanOrEqual(1);
    } finally {
      await mismatchAdapter.destroy();
    }

    // 3b. reapIdleWorkers skips workers with an active pending post-turn wake.
    const wakeReapAdapter = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [],
      wakeQuietMs: 160,
      idleWorkerTtlMs: 30,
      idleSweepIntervalMs: 25,
    });
    const wakeReapEvents: EngineStreamEvent[] = [];
    try {
      const s = await wakeReapAdapter.createSession(8);
      await wakeReapAdapter.sendUserMessage(s.sessionId, {
        text: "[SUBAGENT_BG_WAKE]",
        onEngineEvent: (e) => { wakeReapEvents.push(e); },
      });
      await new Promise((r) => setTimeout(r, 320));
      const notif = wakeReapEvents.find((e) => e.type === "task_notification");
      expect(notif).toMatchObject({ type: "task_notification", status: "completed", origin: "bound" });
      expect(notif?.type === "task_notification" && notif.text).toContain("RESULT_42");
    } finally {
      await wakeReapAdapter.destroy();
    }

    // 4. Control and side connections drain >128KB stderr without deadlocking.
    const noisyAdapter = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [],
      childEnv: { ...process.env, MOCK_NOISY_STDERR: "1" },
    });
    try {
      const s = await noisyAdapter.createSession(6);
      const seeded = await noisyAdapter.sendUserMessage(s.sessionId, { text: "ok" });
      const listed = await noisyAdapter.listExternalSessions({ cwd: dir });
      expect(listed.some((item) => item.sessionId === seeded.sessionId)).toBe(true);
      const side = await noisyAdapter.openSideSession({ sourceSessionId: seeded.sessionId!, workspaceOverride: dir });
      const sideRes = await side.send({ text: "hi", onEngineEvent: () => undefined, abortSignal: new AbortController().signal });
      expect(sideRes.text).toContain("echo:hi");
      await side.dispose();
    } finally {
      await noisyAdapter.destroy();
    }

    // 5. Async EPIPE error emitted on child.stdin does not crash with unhandled stream error.
    const epipeAdapter = new OpenCodeAcpAdapter("fake-opencode", {
      workspacePath: dir,
      mcpServers: [],
      spawnFn: () => {
        const proc = new EventEmitter();
        const stdout = new EventEmitter();
        const stderr = new EventEmitter();
        const stdin = new EventEmitter();
        const child: OpenCodeAcpChildProcess = {
          pid: 999999,
          stdout: {
            on: (ev, fn) => { stdout.on(ev, fn as (...args: unknown[]) => void); return stdout; },
          },
          stderr: {
            on: (ev, fn) => { stderr.on(ev, fn as (...args: unknown[]) => void); return stderr; },
          },
          stdin: {
            write: (_chunk, cb) => {
              queueMicrotask(() => {
                stdin.emit("error", Object.assign(new Error("write EPIPE"), { code: "EPIPE" }));
                cb?.(null);
              });
              return true;
            },
            end: () => undefined,
            on: (ev, fn) => { stdin.on(ev, fn as (...args: unknown[]) => void); return stdin; },
          },
          once: (ev, fn) => { proc.once(ev, fn as (...args: unknown[]) => void); },
        };
        return child;
      },
      killProcessTreeFn: () => undefined,
    });
    try {
      await expect(epipeAdapter.sendUserMessage("tarobot-1-epipe", { text: "hi" })).rejects.toThrow(/EPIPE/);
      await expect(epipeAdapter.listExternalSessions({ cwd: dir })).rejects.toThrow(/EPIPE/);
    } finally {
      await epipeAdapter.destroy();
    }
  });

  it("preserves configOptions across empty responses and only commits appliedInstructions when prompt sends", async () => {
    const dir = await makeTempDir("oc-adapter-config-");
    const cli = await createMockOpenCodeCli(dir);
    const adapter = new OpenCodeAcpAdapter(cli, {
      workspacePath: dir,
      mcpServers: [],
      childEnv: { ...process.env, MOCK_EMPTY_CONFIG_OPTIONS: "1" },
    });
    try {
      const s = await adapter.createSession(7);
      // 1. Pre-commit failure must NOT mark instructions as applied.
      await expect(adapter.sendUserMessage(s.sessionId, {
        text: "blocked",
        instructions: "KEEP_ME_SYSTEM_RULE",
        assertBeforeInputCommit: () => { throw new Error("blocked-before-commit"); },
      })).rejects.toThrow("blocked-before-commit");

      // Next turn must still include <system_instructions>.
      const r1 = await adapter.sendUserMessage(s.sessionId, {
        text: "hello",
        instructions: "KEEP_ME_SYSTEM_RULE",
      });
      expect(r1.text).toContain("KEEP_ME_SYSTEM_RULE");
      const nativeId = r1.sessionId!;

      // Following turn with same instructions omits them once committed.
      const r2 = await adapter.sendUserMessage(nativeId, {
        text: "hello2",
        instructions: "KEEP_ME_SYSTEM_RULE",
      });
      expect(r2.text).not.toContain("KEEP_ME_SYSTEM_RULE");

      // 2. Switching model/mode/effort when server returns empty configOptions[] must NOT wipe cached options.
      const planRes = await adapter.sendUserMessage(nativeId, { text: "/plan check" });
      expect(planRes.text).toContain("mode=plan");
      const buildRes = await adapter.sendUserMessage(nativeId, { text: "/build apply" });
      expect(buildRes.text).toContain("mode=build");
      const effortRes = await adapter.sendUserMessage(nativeId, {
        text: "think hard",
        engineOverride: { model: "openai/gpt-5.4", effort: "high" },
      });
      expect(effortRes.text).toContain("effort=high");
      const switchedModel = await adapter.sendUserMessage(nativeId, {
        text: "switch",
        engineOverride: { model: "local/plain" },
      });
      expect(switchedModel.text).toContain("model=local/plain");
    } finally {
      await adapter.destroy();
    }
  });
});
