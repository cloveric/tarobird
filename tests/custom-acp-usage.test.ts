import { mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { expect, it } from "vitest";
import { failedTurnUsage } from "../src/codex/adapter.js";
import { CustomAcpAdapter } from "../src/codex/custom-acp-adapter.js";

/** Each prompt text is the JSON of what the agent answers: the session's total cost, then the result or an error. */
const agent = `
let declined;
const readline = require("node:readline");
const send = value => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...value }) + "\\n");
readline.createInterface({ input: process.stdin }).on("line", line => {
  const msg = JSON.parse(line);
  if (msg.id === "permission" && msg.result) return send({ id: declined, result: { stopReason: "cancelled" } });
  if (msg.method === "initialize") send({ id: msg.id, result: { protocolVersion: 1, agentCapabilities: {} } });
  else if (msg.method === "session/new") send({ id: msg.id, result: { sessionId: "s1" } });
  else if (msg.method === "session/prompt") {
    const script = JSON.parse(msg.params.prompt[0].text);
    if (script.cost) send({ method: "session/update", params: { sessionId: "s1", update: { sessionUpdate: "usage_update", used: 1, size: 2, cost: script.cost } } });
    if (script.exit) { process.exitCode = 1; process.stdin.destroy(); return; }
    if (script.wait) return;
    if (script.ask) {
      declined = msg.id;
      return send({ id: "permission", method: "session/request_permission", params: { sessionId: "s1", toolCall: { title: "shell" },
        options: [{ optionId: "yes", kind: "allow_once" }, { optionId: "no", kind: "reject_once" }] } });
    }
    send(script.error ? { id: msg.id, error: script.error } : { id: msg.id, result: { stopReason: "end_turn", ...script.result } });
  }
});
`;

it("records the tokens and the reported cost of a custom ACP turn, also when it fails or is cancelled", async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), "custom-acp-usage-"));
  const script = path.join(root, "agent.cjs");
  await writeFile(script, agent);
  const adapter = new CustomAcpAdapter({ id: "a", name: "Agent", executable: process.execPath, args: [script] });
  const turn = (value: unknown) => adapter.sendUserMessage("chat", { text: JSON.stringify(value), files: [] });
  const usage = { inputTokens: 10, outputTokens: 5, cachedReadTokens: 4, totalTokens: 19 };
  const counts = { inputTokens: 10, outputTokens: 5, cachedTokens: 4 };
  try {
    expect((await turn({ result: { usage } })).usage).toEqual(counts);
    expect((await turn({})).usage).toBeUndefined();
    // The amount is that of the whole session, so a turn costs the difference.
    expect((await turn({ cost: { amount: 0.25, currency: "USD" }, result: { usage } })).usage).toEqual({ ...counts, costUsd: 0.25 });
    expect((await turn({ cost: { amount: 0.75, currency: "USD" }, result: { usage } })).usage).toEqual({ ...counts, costUsd: 0.5 });
    // An unchanged amount or another currency says nothing about this turn.
    expect((await turn({ cost: { amount: 0.75, currency: "USD" }, result: { usage } })).usage).toEqual(counts);
    expect((await turn({ cost: { amount: 9, currency: "EUR" }, result: { usage } })).usage).toEqual(counts);
    // A late lower frame cannot reopen an interval already charged.
    expect((await turn({ cost: { amount: 0.25, currency: "USD" } })).usage).toBeUndefined();
    const cancelled = await turn({ result: { stopReason: "cancelled", usage } }).catch((error: unknown) => error);
    expect(failedTurnUsage(cancelled)).toEqual(counts);
    const failed = await turn({ cost: { amount: 1, currency: "USD" }, error: { code: -32000, message: "provider failed" } }).catch((error: unknown) => error);
    expect(failedTurnUsage(failed)).toEqual({ inputTokens: 0, outputTokens: 0, costUsd: 0.25 });
    const exited = await turn({ cost: { amount: 1.5, currency: "USD" }, exit: true }).catch(error => error);
    expect(failedTurnUsage(exited)).toEqual({ inputTokens: 0, outputTokens: 0, costUsd: 0.5 });
  } finally {
    await adapter.destroy();
    await rm(root, { recursive: true, force: true });
  }
});

it("keeps costs when the owner declines or the agent times out, without double counting the next turn", async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), "custom-acp-cost-"));
  const script = path.join(root, "agent.cjs");
  await writeFile(script, agent);
  const adapter = new CustomAcpAdapter({ id: "a", name: "Agent", executable: process.execPath, args: [script] }, { turnTimeoutMs: 1_000 });
  const turn = (amount: number, action: Record<string, boolean>) => adapter.sendUserMessage("chat", {
    text: JSON.stringify({ cost: { amount, currency: "USD" }, ...action }), files: [], locale: "zh",
    onApprovalRequest: async () => ({ behavior: "deny" }),
  });
  try {
    const answer = await turn(0.25, { ask: true });
    expect(answer.text).toContain("已拒绝");
    expect(answer.usage?.costUsd).toBe(0.25);
    const timeout = await turn(0.75, { wait: true }).catch((error: unknown) => error);
    expect(timeout).toBeInstanceOf(Error);
    expect((timeout as Error).message).toContain("timed out");
    expect(failedTurnUsage(timeout)?.costUsd).toBe(0.5);
    expect((await turn(1, {})).usage?.costUsd).toBe(0.25);
  } finally {
    await adapter.destroy();
    await rm(root, { recursive: true, force: true });
  }
});
