#!/usr/bin/env node
// A scripted agent of tests/custom-acp-agents.test.ts.
const readline = require("node:readline");
function writeSplitUtf8(obj, needle) {
  const buf = Buffer.from(JSON.stringify(obj) + "\n", "utf8");
  const idx = buf.indexOf(Buffer.from(needle, "utf8"));
  if (idx > 0) {
    // Split RIGHT AFTER the first UTF-8 byte of a multi-byte character!
    process.stdout.write(buf.subarray(0, idx + 1));
    setTimeout(() => {
      process.stdout.write(buf.subarray(idx + 1));
    }, 15);
  } else {
    process.stdout.write(buf);
  }
}
readline.createInterface({ input: process.stdin }).on("line", (line) => {
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    writeSplitUtf8({
      jsonrpc: "2.0",
      id: msg.id,
      result: { protocolVersion: 1, agentInfo: { name: "utf8-agent", title: "中文探针🚀" }, agentCapabilities: {} },
    }, "探");
  } else if (msg.method === "session/new") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { sessionId: "utf8_s1" } }) + "\n");
  } else if (msg.method === "session/prompt") {
    writeSplitUtf8({
      jsonrpc: "2.0",
      method: "session/update",
      params: { sessionId: msg.params.sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "前缀你好🚀🎉" } } },
    }, "你");
    setTimeout(() => {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { stopReason: "end_turn" } }) + "\n");
    }, 45);
  }
});
