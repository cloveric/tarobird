#!/usr/bin/env node
// A scripted agent of tests/custom-acp-agents.test.ts.
const fs = require("node:fs");
const readline = require("node:readline");
const stateFile = process.argv[2];
let newCalls = 0;
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: 1, agentCapabilities: { loadSession: true } } }) + "\n");
  } else if (msg.method === "session/load") {
    const mode = fs.readFileSync(stateFile, "utf8").trim();
    if (mode === "transient") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32603, message: "temporary storage unavailable" } }) + "\n");
    } else if (mode === "method-not-found") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32601, message: "Method not found" } }) + "\n");
    } else if (mode === "missing-path") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32002, message: "Resource not found", data: { path: "/tmp/missing-cwd" } } }) + "\n");
    } else if (mode === "cancelled-same-session") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32800, message: "Request cancelled", data: { sessionId: msg.params.sessionId } } }) + "\n");
    } else if (mode === "missing-other-session") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32002, message: "Resource not found", data: { resourceType: "session", sessionId: "separate" } } }) + "\n");
    } else if (mode === "empty-envelope-load") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id }) + "\n");
    } else if (mode === "missing") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32002, message: "Resource not found", data: { sessionId: msg.params.sessionId } } }) + "\n");
    } else {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { sessionId: msg.params.sessionId } }) + "\n");
    }
  } else if (msg.method === "session/new") {
    newCalls += 1;
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { sessionId: "fresh_" + newCalls } }) + "\n");
  } else if (msg.method === "session/prompt") {
    const mode = fs.readFileSync(stateFile, "utf8").trim();
    if (mode === "empty-envelope-prompt") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id }) + "\n");
      return;
    }
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0",
      method: "session/update",
      params: { sessionId: msg.params.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "sid=" + msg.params.sessionId + ";newCalls=" + newCalls } } },
    }) + "\n");
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } }) + "\n");
  }
});
