import { mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { expect, it } from "vitest";
import { failedTurnUsage } from "../src/codex/adapter.js";
import { CustomAcpAdapter } from "../src/codex/custom-acp-adapter.js";

/** Each prompt text is the JSON of what the agent answers: the session's total cost, then the result or an error. */
const agent = `
const readline = require("node:readline");
const send = value => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...value }) + "\\n");
readline.createInterface({ input: process.stdin }).on("line", line => {
  const msg = JSON.parse(line);
  if (msg.method === "initialize") send({ id: msg.id, result: { protocolVersion: 1, agentCapabilities: {} } });
  else if (msg.method === "session/new") send({ id: msg.id, result: { sessionId: "s1" } });
  else if (msg.method === "session/prompt") {
    const script = JSON.parse(msg.params.prompt[0].text);
    if (script.cost) send({ method: "session/update", params: { sessionId: "s1", update: { sessionUpdate: "usage_update", used: 1, size: 2, cost: script.cost } } });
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
    const cancelled = await turn({ result: { stopReason: "cancelled", usage } }).catch((error: unknown) => error);
    expect(failedTurnUsage(cancelled)).toEqual(counts);
    const failed = await turn({ cost: { amount: 1, currency: "USD" }, error: { code: -32000, message: "provider failed" } }).catch((error: unknown) => error);
    expect(failedTurnUsage(failed)).toEqual({ inputTokens: 0, outputTokens: 0, costUsd: 0.25 });
  } finally {
    await adapter.destroy();
    await rm(root, { recursive: true, force: true });
  }
});
