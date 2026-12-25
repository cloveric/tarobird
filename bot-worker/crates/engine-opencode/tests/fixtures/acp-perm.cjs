#!/usr/bin/env node
// A scripted agent of tests/custom-acp-agents.test.ts.
const readline = require("node:readline");
let reqId = 500;
const pending = new Map();
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const msg = JSON.parse(line);
  if (typeof msg.id === "number" && !("method" in msg)) {
    const cb = pending.get(msg.id);
    if (cb) { pending.delete(msg.id); cb(msg.result); }
    return;
  }
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: 1, agentCapabilities: { permissionCapabilities: { requestPermission: true } } } }) + "\n");
  } else if (msg.method === "session/new") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { sessionId: "perm_s1" } }) + "\n");
  } else if (msg.method === "session/prompt") {
    const text = msg.params.prompt[0].text;
    let options;
    if (text.includes("ALWAYS_FIRST")) {
      options = [
        { optionId: "opt_always", name: "Always", kind: "allow_always" },
        { optionId: "opt_once", name: "Once", kind: "allow_once" },
        { optionId: "opt_reject", name: "Reject", kind: "reject_once" },
      ];
    } else if (text.includes("ONLY_ALWAYS")) {
      options = [
        { optionId: "opt_always", name: "Always", kind: "allow_always" },
        { optionId: "opt_reject", name: "Reject", kind: "reject_once" },
      ];
    } else if (text.includes("MULTI_ALWAYS")) {
      options = [
        { optionId: "opt_always_dir", name: "Always in this directory", kind: "allow_always" },
        { optionId: "opt_always_global", name: "Always globally", kind: "allow_always" },
        { optionId: "opt_once", name: "Once", kind: "allow_once" },
        { optionId: "opt_reject", name: "Reject", kind: "reject_once" },
      ];
    } else if (text.includes("ONLY_ONCE")) {
      options = [
        { optionId: "opt_once", name: "Once", kind: "allow_once" },
        { optionId: "opt_reject", name: "Reject", kind: "reject_once" },
      ];
    } else {
      options = [{ optionId: "opt_mystery", name: "Mystery", kind: "unknown_kind" }];
    }
    const pid = reqId++;
    pending.set(pid, (res) => {
      const outcomeStr = res && res.outcome ? (res.outcome.outcome + ":" + (res.outcome.optionId || "none")) : "none";
      process.stdout.write(JSON.stringify({
        jsonrpc: "2.0",
        method: "session/update",
        params: { sessionId: msg.params.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: outcomeStr } } },
      }) + "\n");
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } }) + "\n");
    });
    process.stdout.write(JSON.stringify({
      jsonrpc: "2.0",
      id: pid,
      method: "session/request_permission",
      params: { sessionId: msg.params.sessionId, toolCall: { title: "shell" }, options },
    }) + "\n");
  }
});
