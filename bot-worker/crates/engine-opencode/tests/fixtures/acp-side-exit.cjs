#!/usr/bin/env node
// Ends while a program it started still holds its output open.
const { spawn } = require("node:child_process");
const reply = (id, result) => process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", id, result })}\n`);
require("node:readline").createInterface({ input: process.stdin }).on("line", line => {
  const { id, method } = JSON.parse(line);
  if (method === "initialize") reply(id, { protocolVersion: 1, agentCapabilities: { sessionCapabilities: { fork: {}, delete: {} } } });
  if (method === "session/fork") reply(id, { sessionId: "ses_side", configOptions: [{ type: "select", id: "mode", name: "Mode",
    category: "mode", currentValue: "build", options: [{ value: "build", name: "Build" }, { value: "plan", name: "Plan" }] }] });
  if (method === "session/set_config_option") {
    spawn("/bin/sleep", ["3"], { stdio: ["ignore", "inherit", "inherit"] });
    process.exit(1);
  }
});
