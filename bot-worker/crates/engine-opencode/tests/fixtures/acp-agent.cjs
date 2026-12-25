#!/usr/bin/env node
// A scripted agent of tests/custom-acp-agents.test.ts.
const readline = require("node:readline");
const fs = require("node:fs");

const args = process.argv.slice(2);
const profileIdx = args.indexOf("--profile");
const profile = profileIdx >= 0 ? args[profileIdx + 1] : "genericagent";
const storeIdx = args.indexOf("--store");
const storeFile = storeIdx >= 0 ? args[storeIdx + 1] : null;
const probeMarkerIdx = args.indexOf("--probe-marker");
if (probeMarkerIdx >= 0) fs.writeFileSync(args[probeMarkerIdx + 1], "started");

if (profile === "non-acp") {
  process.stdout.write("hello world, not json-rpc\n");
  process.exit(0);
}
if (profile === "crash") {
  process.stderr.write("fatal: missing --llm-no dependency\n");
  process.exit(2);
}

const sessions = new Map();
function loadPersisted() {
  if (!storeFile) return;
  try {
    const raw = JSON.parse(fs.readFileSync(storeFile, "utf8"));
    for (const [k, v] of Object.entries(raw)) sessions.set(k, v);
  } catch {}
}
function savePersisted() {
  if (!storeFile) return;
  try {
    fs.writeFileSync(storeFile, JSON.stringify(Object.fromEntries(sessions.entries())), "utf8");
  } catch {}
}
loadPersisted();

let nextSessionNum = 1;
let nextServerReqId = 1000;
const pendingPermission = new Map();
const activePrompts = new Map();

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg;
  try { msg = JSON.parse(trimmed); } catch { return; }

  if (typeof msg.id === "number" && !("method" in msg)) {
    const cb = pendingPermission.get(msg.id);
    if (cb) {
      pendingPermission.delete(msg.id);
      cb(msg.result);
    }
    return;
  }

  const { id, method, params = {} } = msg;
  if (method === "initialize") {
    if (profile === "full") {
      send({
        jsonrpc: "2.0",
        id,
        result: {
          protocolVersion: 1,
          agentInfo: { name: "mock-full-acp", title: "Mock Full ACP", version: "1.2.3" },
          agentCapabilities: {
            loadSession: true,
            permissionCapabilities: { requestPermission: true },
            models: [
              { id: "model-alpha", name: "Model Alpha" },
              { id: "model-beta", name: "Model Beta" },
            ],
            promptCapabilities: { image: false, audio: false, embeddedContext: false },
          },
        },
      });
    } else {
      send({
        jsonrpc: "2.0",
        id,
        result: {
          protocolVersion: 1,
          agentInfo: { name: "genericagent-mock", title: "GenericAgent ACP", version: "0.2.1" },
          agentCapabilities: {
            loadSession: false,
            promptCapabilities: { image: false, audio: false, embeddedContext: false },
          },
        },
      });
    }
    return;
  }

  if (method === "session/new") {
    const sid = "acp_sess_" + (nextSessionNum++);
    sessions.set(sid, { history: [], model: "default" });
    savePersisted();
    send({ jsonrpc: "2.0", id, result: { sessionId: sid } });
    return;
  }

  if (method === "session/load") {
    if (profile !== "full") {
      send({ jsonrpc: "2.0", id, error: { code: -32601, message: "session/load not supported" } });
      return;
    }
    loadPersisted();
    if (!sessions.has(params.sessionId)) {
      send({ jsonrpc: "2.0", id, error: { code: -32004, message: "session not found" } });
      return;
    }
    send({ jsonrpc: "2.0", id, result: { sessionId: params.sessionId } });
    return;
  }

  if (method === "session/set_model") {
    const s = sessions.get(params.sessionId);
    if (s) {
      s.model = params.modelId;
      savePersisted();
    }
    send({ jsonrpc: "2.0", id, result: { ok: true } });
    return;
  }

  if (method === "session/cancel") {
    const active = activePrompts.get(params.sessionId);
    if (active) {
      clearTimeout(active.timer);
      activePrompts.delete(params.sessionId);
      send({ jsonrpc: "2.0", id: active.id, result: { stopReason: "cancelled" } });
    }
    return;
  }

  if (method === "session/prompt") {
    const sid = params.sessionId;
    const s = sessions.get(sid) || { history: [], model: "default" };
    sessions.set(sid, s);
    const text = Array.isArray(params.prompt)
      ? params.prompt.map((b) => (b && typeof b.text === "string" ? b.text : "")).join("\n")
      : "";

    if (text.includes("SLOW_CANCEL")) {
      const timer = setTimeout(() => {
        activePrompts.delete(sid);
        send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
      }, 10_000);
      activePrompts.set(sid, { id, timer });
      return;
    }

    const finishPrompt = (prefix = "") => {
      s.history.push(text);
      savePersisted();
      const first = s.history[0] || "";
      const codeMatch = first.match(/CODE:([A-Z0-9-]+)/);
      const remembered = codeMatch ? codeMatch[1] : "none";
      const reply = prefix + "turn=" + s.history.length + ";model=" + s.model + ";remembered=" + remembered;
      send({
        jsonrpc: "2.0",
        method: "session/update",
        params: {
          sessionId: sid,
          update: { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "planning" } },
        },
      });
      send({
        jsonrpc: "2.0",
        method: "session/update",
        params: {
          sessionId: sid,
          update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: reply } },
        },
      });
      send({ jsonrpc: "2.0", id, result: { stopReason: "end_turn" } });
    };

    if (profile === "full" && text.includes("REQUIRE_TOOL")) {
      const reqId = nextServerReqId++;
      pendingPermission.set(reqId, (res) => {
        const outcome = res && res.outcome ? res.outcome : { outcome: "cancelled" };
        if (outcome.outcome === "selected" && String(outcome.optionId).startsWith("allow")) {
          finishPrompt("approved:" + outcome.optionId + ";");
        } else {
          finishPrompt("denied;");
        }
      });
      send({
        jsonrpc: "2.0",
        id: reqId,
        method: "session/request_permission",
        params: {
          sessionId: sid,
          toolCall: { toolCallId: "tc-1", title: "shell_exec", kind: "execute", rawInput: { cmd: "echo ok" } },
          options: [
            { optionId: "allow_once", kind: "allow_once", name: "Allow once" },
            { optionId: "reject_once", kind: "reject_once", name: "Reject" },
          ],
        },
      });
      return;
    }

    finishPrompt();
  }
});
