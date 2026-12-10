import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  EngineSteeringRejectedError,
  EngineTurnCancelledError,
  failedTurnUsage,
  type EngineApprovalRequest,
  type EngineStreamEvent,
} from "../src/codex/adapter.js";
import {
  buildOpenCodeConfigContent,
  OpenCodeAcpAdapter,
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
            sessionCapabilities: { close: {}, delete: {}, fork: {}, list: {}, resume: {} },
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

    if (method === "session/load") {
      const s = getSession(params.sessionId);
      if (!s || s.deleted) {
        send({ jsonrpc: "2.0", id, error: { code: -32002, message: "session not found" } });
        return;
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
      send({ jsonrpc: "2.0", id, result: { configOptions: buildConfigOptions(s) } });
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
      const forked = { ...src, sessionId: forkedId, cwd: params.cwd || src.cwd };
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
      const imageBlocks = (params.prompt ?? []).filter((b) => b.type === "image");
      const resourceBlocks = (params.prompt ?? []).filter((b) => b.type === "resource");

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
  it("builds bypass allow-all and normal granular permission config while preserving user keys", () => {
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
});
