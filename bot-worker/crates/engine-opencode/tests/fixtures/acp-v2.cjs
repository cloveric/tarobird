#!/usr/bin/env node
// A scripted agent of tests/custom-acp-agents.test.ts.
const readline = require("node:readline");
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: 2, agentCapabilities: {} } }) + "\n");
  }
});
