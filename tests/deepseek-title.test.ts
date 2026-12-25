import { PassThrough } from "node:stream";
import { afterEach, expect, it, vi } from "vitest";

import { failedTurnUsage } from "../src/codex/adapter.js";
import { connectDeepSeekAppPlugin } from "../src/codex/deepseek-app-plugin.js";
import { DeepSeekAppTools } from "../src/codex/deepseek-app-tools.js";
import { DeepSeekHarnessAdapter, type DeepSeekHarnessGateway } from "../src/codex/deepseek-harness-adapter.js";
import { writeDeepSeekTitle, type DeepSeekLlm, type DeepSeekTitleReply } from "../src/codex/deepseek-title.js";
import { bridgeCanWriteTitle } from "../src/gateway/conversation-title.js";

const closers: Array<() => unknown> = [];
afterEach(async () => { for (const close of closers.splice(0).reverse()) await close(); });

const ROUTE = { provider: "deepseek", model: "chat" };
const USAGE = { type: "usage", usage: { inputTokens: 100, outputTokens: 9, cacheReadTokens: 7, cacheWriteTokens: 1 } };
const USED = { inputTokens: 100, outputTokens: 9, cachedTokens: 8 };
const answer = (text: string) => [{ type: "block-start", blockType: "text" }, { type: "text-delta", text }, USAGE, { type: "finish", reason: { kind: "stop" } }];

function fakeLlm(chunks: () => Iterable<Record<string, unknown>> | AsyncIterable<Record<string, unknown>> = () => answer('{"title":"Backup drive"}')) {
  const configs: Record<string, unknown>[] = [], requests: Record<string, unknown>[] = [];
  const llm: DeepSeekLlm = { prepareCall: async (config, _signal, configure) => {
    configs.push(config);
    const { provider, model, ...controls } = config;
    return {
      config: { provider, model, ...configure(controls, { reasoning: { efforts: [{ id: "off" }, { id: "high" }] } }) },
      stream: options => { requests.push(options); return (async function* () { yield* chunks() as AsyncIterable<never>; })(); },
    };
  } };
  return { llm, configs, requests };
}

it("asks the model once, with no tools, no session and the least reasoning", async () => {
  const { llm, requests } = fakeLlm(), signal = new AbortController().signal;
  await expect(writeDeepSeekTitle(llm, { text: "the excerpts", route: ROUTE }, signal)).resolves.toEqual({ outcome: "written", text: '{"title":"Backup drive"}', usage: USED });
  expect(requests).toHaveLength(1);
  // `tools` is how a Harness request offers tools; `sessionId` is how it is tied to a session.
  expect(Object.keys(requests[0]!).sort()).toEqual(["maxTokens", "messages", "model", "provider", "purpose", "reasoningEffort", "signal", "system"]);
  expect(requests[0]).toMatchObject({ ...ROUTE, purpose: "session-title", reasoningEffort: "off", messages: [{ role: "user", content: [{ type: "text", text: "the excerpts" }] }] });
});

it("refuses anything but one finished text answer and keeps what it cost", async () => {
  const signal = new AbortController().signal, ask = (chunks: Record<string, unknown>[]) => writeDeepSeekTitle(fakeLlm(() => chunks).llm, { text: "x", route: ROUTE }, signal);
  await expect(ask([USAGE, { type: "tool-call-delta", name: "bash" }, ...answer("late")])).resolves.toEqual({ outcome: "failed", usage: USED });
  await expect(ask([{ type: "block-start", blockType: "tool-call" }])).resolves.toEqual({ outcome: "failed" });
  for (const kind of ["max-tokens", "tool-calls", "error", "aborted"]) {
    await expect(ask([{ type: "text-delta", text: "cut" }, USAGE, { type: "finish", reason: { kind } }])).resolves.toEqual({ outcome: "failed", usage: USED });
  }
  await expect(ask([{ type: "text-delta", text: "no finish" }])).resolves.toEqual({ outcome: "failed" });
  await expect(ask([{ type: "text-delta", text: "x".repeat(20_000) }])).resolves.toEqual({ outcome: "failed" });
  await expect(writeDeepSeekTitle({ prepareCall: async () => { throw new Error("private-provider-detail"); } }, { text: "x", route: ROUTE }, signal)).resolves.toEqual({ outcome: "failed" });
  await expect(writeDeepSeekTitle(undefined, { text: "x", route: ROUTE }, signal)).resolves.toEqual({ outcome: "unsupported" });
  await expect(writeDeepSeekTitle({}, { text: "x", route: ROUTE }, signal)).resolves.toEqual({ outcome: "unsupported" });
  const unrouted = fakeLlm();
  await expect(writeDeepSeekTitle(unrouted.llm, { text: "x", route: undefined }, signal)).resolves.toEqual({ outcome: "failed" });
  expect(unrouted.configs).toEqual([]);
});

async function harness(llm: DeepSeekLlm | undefined, header: unknown = { config: { provider: "deepseek", model: "conversation-model" } }) {
  const up = new PassThrough(), down = new PassThrough();
  const events = [{ type: "request/header", seq: 0, data: { header } }, { type: "turn/end", seq: 1, data: {} }];
  // No `append`: a title that tried to write to the session would throw.
  const agent = { id: "loaded", status: "idle", session: { snapshotEvents: () => events } };
  const close = await connectDeepSeekAppPlugin({
    agents: { get: (id: string) => id === "loaded" ? agent : undefined },
    get: (name: string) => name === "llm" ? llm : undefined, on: () => () => {}, effect: () => {},
  } as unknown as Parameters<typeof connectDeepSeekAppPlugin>[0], down, up);
  const tools = new DeepSeekAppTools(up, down);
  closers.push(() => { tools.close(); return close(); });
  return tools;
}

it("uses the loaded conversation's own model, and the given one for a conversation that is not loaded", async () => {
  const { llm, configs } = fakeLlm(), tools = await harness(llm), signal = new AbortController().signal;
  await expect(tools.writeTitle({ sessionId: "loaded", text: "x", route: ROUTE }, signal)).resolves.toMatchObject({ outcome: "written" });
  await expect(tools.writeTitle({ sessionId: "stored", text: "x", route: ROUTE }, signal)).resolves.toMatchObject({ outcome: "written" });
  await expect(tools.writeTitle({ sessionId: "stored", text: "x" }, signal)).resolves.toEqual({ outcome: "failed" });
  expect(configs).toMatchObject([{ provider: "deepseek", model: "conversation-model" }, ROUTE]);
  await expect((await harness(undefined)).writeTitle({ sessionId: "loaded", text: "x" }, signal)).resolves.toEqual({ outcome: "unsupported" });
});

it("ends the model call inside the Harness when the caller stops waiting", async () => {
  let running: AbortSignal | undefined;
  const llm: DeepSeekLlm = { prepareCall: async (config, signal) => ({ config, stream: () => (async function* () {
    running = signal; await new Promise<void>(resolve => signal.addEventListener("abort", () => resolve(), { once: true }));
    signal.throwIfAborted();
  })() }) };
  const tools = await harness(llm), stop = new AbortController();
  const pending = expect(tools.writeTitle({ sessionId: "loaded", text: "x" }, stop.signal)).rejects.toThrow();
  await vi.waitFor(() => expect(running).toBeDefined());
  stop.abort(); await pending;
  await vi.waitFor(() => expect(running!.aborted).toBe(true));
});

function adapterWith(writeTitle: DeepSeekHarnessGateway["writeTitle"] | undefined, model?: { provider: string; model: string }) {
  const methods: string[] = [];
  const gateway: DeepSeekHarnessGateway = {
    connect: async () => {}, close: async () => {}, respond: async () => ({ accepted: true }), respondError: async () => ({ accepted: true }),
    request: async method => { methods.push(method); return method === "host.describe" ? { provider: "deepseek", model: "host-default" } : {}; },
    ...(writeTitle ? { writeTitle } : {}),
  };
  const adapter = new DeepSeekHarnessAdapter({ gateway, workspacePath: "/workspace", permissionPreset: "workspace-write", ...(model ? { model } : {}) });
  closers.push(() => adapter.destroy());
  return { adapter, methods };
}
const turn = (text = "the excerpts", abortSignal = new AbortController().signal) => ({ text, abortSignal, onEngineEvent: () => {}, turnInstructions: "private instructions" });
const bridgeOf = (adapter: DeepSeekHarnessAdapter) => ({ titleSessionSupported: () => adapter.titleCapability(), openTitleSession: async () => ({}) }) as unknown as Parameters<typeof bridgeCanWriteTitle>[0];

it("sends only the text, asks once and touches no session", async () => {
  const write = vi.fn(async (): Promise<DeepSeekTitleReply> => ({ outcome: "written", text: '{"title":"T"}', usage: USED }));
  const { adapter, methods } = adapterWith(write);
  expect(bridgeCanWriteTitle(bridgeOf(adapter))).toBe(true);
  const title = await adapter.openTitleSession({ sourceSessionId: "session-a" });
  expect(write).not.toHaveBeenCalled();
  await expect(title.send(turn())).resolves.toEqual({ text: '{"title":"T"}', usage: USED });
  expect(write).toHaveBeenCalledWith({ sessionId: "session-a", text: "the excerpts", route: { provider: "deepseek", model: "host-default" } }, expect.any(AbortSignal));
  await expect(title.send(turn("another"))).rejects.toThrow("failed");
  expect(write).toHaveBeenCalledTimes(1);
  expect(methods.filter(method => method.startsWith("session"))).toEqual([]);

  const chosen = adapterWith(write, { provider: "deepseek", model: "bot-model" });
  await (await chosen.adapter.openTitleSession({ sourceSessionId: "session-b" })).send(turn());
  expect(write).toHaveBeenLastCalledWith(expect.objectContaining({ route: { provider: "deepseek", model: "bot-model" } }), expect.any(AbortSignal));
  expect(chosen.methods).toEqual([]);
});

it("reports a Harness without the call as unsupported and a failed call with its usage", async () => {
  const missing = adapterWith(undefined).adapter;
  expect(missing.titleCapability()).toBe(false);
  await expect(missing.openTitleSession({ sourceSessionId: "s" })).rejects.toThrow("unsupported");
  const unsupported = await adapterWith(async () => ({ outcome: "unsupported" })).adapter.openTitleSession({ sourceSessionId: "s" });
  await expect(unsupported.send(turn())).rejects.toThrow("unsupported");
  const failed = await adapterWith(async () => ({ outcome: "failed", usage: USED })).adapter.openTitleSession({ sourceSessionId: "s" });
  const error = await failed.send(turn()).then(() => undefined, (reason: unknown) => reason);
  expect(error).toMatchObject({ message: "failed" });
  expect(failedTurnUsage(error)).toEqual(USED);
});

it("is ended by dispose, by the turn's signal and by the adapter going away", async () => {
  const signals: AbortSignal[] = [];
  const { adapter } = adapterWith((_input, signal) => new Promise((_resolve, reject) => { signals.push(signal); signal.addEventListener("abort", () => reject(new Error("cancelled")), { once: true }); }));
  const stop = new AbortController(), open = () => adapter.openTitleSession({ sourceSessionId: "s" });
  const first = await open(), second = await open(), third = await open();
  const ended = [first.send(turn()), second.send(turn("x", stop.signal)), third.send(turn())].map(sent => expect(sent).rejects.toThrow("cancelled"));
  await first.dispose(); stop.abort(); await adapter.destroy();
  await Promise.all(ended);
  expect(signals.map(signal => signal.aborted)).toEqual([true, true, true]);
  await expect(first.send(turn())).rejects.toThrow("failed");
  await expect(open()).rejects.toThrow();
});
