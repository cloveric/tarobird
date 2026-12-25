// An agent that writes files as `opencode acp` 2.6.7 does. Read by tests/custom-acp-agents.test.ts, too.
// node acp-editor.cjs [failure]: ends at once (`crash`), refuses to begin (`refuse`) or dies with its first session (`vanish`).
const failure = process.argv[2];
if (failure === "crash") {
  process.stderr.write("PlatformError: BadResource: FileSystem.makeDirectory (/srv/agent/data/log)\n    at run (/agent.js:2:8604) {\n  [cause]: Error: ENOTDIR: not a directory, mkdir '/srv/agent/data/log'\n}\n");
  process.exit(1);
}
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
const update = (sessionUpdate, rest) => send({ method: "session/update", params: { sessionId: "ses", update: { sessionUpdate, ...rest } } });
const text = (value) => ({ type: "text", text: value });
let prompt, cancelled = false;
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method, params, result } = JSON.parse(line);
  if (method === "initialize") {
    return send(failure === "refuse" ? { id, error: { code: -32603, message: "unable to open database file" } } : { id, result: { protocolVersion: 1, agentCapabilities: {} } });
  }
  if (method === "session/new") {
    send({ id, result: { sessionId: "ses" } });
    if (failure === "vanish") process.kill(process.pid, "SIGKILL");
    return;
  }
  if (id === 900) return send({ id: prompt, result: { stopReason: result.outcome.optionId === "no" ? "cancelled" : "end_turn" } });
  if (method === "session/cancel") cancelled = true;
  if (method !== "session/prompt") return;
  prompt = id;
  const end = (words) => {
    if (words) update("agent_message_chunk", { content: text(words) });
    send({ id, result: { stopReason: "end_turn" } });
  };
  if (params.prompt[0].text.includes("WAIT")) return;
  if (params.prompt[0].text.includes("CANCELLED?")) return end(String(cancelled));
  if (params.prompt[0].text.includes("NOTHING")) return end();
  if (params.prompt[0].text.includes("SLEEP")) {
    const shell = require("node:child_process").spawn("/bin/sh", ["-c", "/bin/sleep 60; true"], { stdio: "ignore" });
    update("tool_call", { toolCallId: "s1", title: "sleep", kind: "execute", status: "in_progress" });
    return update("agent_message_chunk", { content: text(`${process.pid} ${shell.pid}`) });
  }
  if (params.prompt[0].text.includes("DELETE")) {
    update("agent_message_chunk", { content: text("I will delete it.") });
    return send({ id: 900, method: "session/request_permission", params: { sessionId: "ses", toolCall: { title: "shell" }, options: [{ optionId: "yes", kind: "allow_once" }, { optionId: "no", kind: "reject_once" }] } });
  }
  update("agent_thought_chunk", { content: text("think") });
  update("agent_message_chunk", { content: text("44") });
  update("agent_message_chunk", { content: text("18") });
  const call = (toolCallId, title, rawInput, path, end) => {
    update("tool_call", { toolCallId, title, kind: "edit", status: "pending", locations: [], rawInput: {} });
    update("tool_call_update", { toolCallId, title, status: "in_progress", locations: [{ path }], rawInput });
    update("tool_call_update", { toolCallId, status: "completed", locations: [{ path }], rawOutput: { metadata: {} }, ...end });
  };
  call("t1", "write", { path: "/w/new.txt", content: "a\nb" }, "/w/new.txt", { content: [{ type: "content", content: text("Created file successfully: new.txt") }] });
  call("t2", "write", { path: "/w/old.txt", content: "c" }, "/w/old.txt", { content: [{ type: "content", content: text("Wrote file successfully: old.txt") }] });
  call("t3", "edit", { path: "/w/more.txt" }, "/w/more.txt", { content: [{ type: "content", content: text("Edited more.txt") }, { type: "diff", path: "/w/more.txt", oldText: "one\n", newText: "two\n" }] });
  call("t4", "read", { path: "/w/more.txt" }, "/w/more.txt", { content: [{ type: "content", content: text("1: two") }] });
  end();
});
