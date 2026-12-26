import type { SpawnOptions } from "node:child_process";
import { EventEmitter } from "node:events";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { PassThrough } from "node:stream";
import { afterEach, expect, it, vi } from "vitest";

import { failedTurnUsage } from "../src/codex/adapter.js";
import { AntigravityAcpAdapter, type AgyAcpChildProcess } from "../src/codex/antigravity-acp-adapter.js";
import { antigravityTitleModel, openAntigravityTitle } from "../src/codex/antigravity-title.js";

const cleanup: Array<() => void> = [];
afterEach(() => { for (const close of cleanup.splice(0)) close(); });

const TITLE = '{"title":"Backup drive"}';
const catalog = {
  defaultAgentModelId: "gemini-4-neon-high",
  models: {
    "gemini-4-neon-high": { model: "M_NEON_HIGH" }, "gemini-4-neon-low": { model: "M_NEON_LOW" },
    "gemini-3.1-flash-lite": { model: "M_LITE" }, "gpt-oss-120b-medium": { model: "M_OSS" }, broken: {},
  },
};
// agy sends counts as strings.
const usage = { inputTokens: "60", outputTokens: "39", thinkingOutputTokens: "30", cacheReadTokens: "40", cacheWriteTokens: "0" };
const USAGE = { inputTokens: 60, outputTokens: 39, cachedTokens: 40, estimatedCostUsd: 0.000771 };

type Reply = { status?: number; body?: unknown; hang?: boolean };
type Fake = { models?: Reply[]; answer?: Reply; silent?: boolean };
function agy(fake: Fake = {}) {
  const calls: Array<{ method: string; headers: http.IncomingHttpHeaders; body: Record<string, unknown> }> = [];
  const spawned: Array<{ args: string[]; options: SpawnOptions; stdin: string }> = [];
  const children: Array<EventEmitter & { pid: number; exitCode: number | null }> = [];
  const models = [...fake.models ?? []];
  const server = http.createServer((request, response) => {
    let text = "";
    request.on("data", chunk => { text += String(chunk); }).on("end", () => {
      const method = request.url!.split("/").at(-1)!;
      calls.push({ method, headers: request.headers, body: JSON.parse(text) as Record<string, unknown> });
      const reply: Reply = method === "GetAvailableModels" ? models.shift() ?? { body: { response: catalog } }
        : fake.answer ?? { body: { response: TITLE, stopReason: "STOP_REASON_STOP_PATTERN", usage } };
      if (reply.hang) return;
      response.writeHead(reply.status ?? 200).end(typeof reply.body === "string" ? reply.body : JSON.stringify(reply.body ?? {}));
    });
  });
  const listening = new Promise<number>(resolve => server.listen(0, "127.0.0.1", () => resolve((server.address() as AddressInfo).port)));
  cleanup.push(() => { server.closeAllConnections(); server.close(); });
  const end = (child: typeof children[number]) => { if (child.exitCode !== null) return; child.exitCode = 0; child.emit("exit", 0); child.emit("close", 0); };
  const spawnFn = (_command: string, args: string[], options: SpawnOptions): AgyAcpChildProcess => {
    const child = Object.assign(new EventEmitter(), { pid: 100 + children.length, exitCode: null as number | null, stdin: new PassThrough(), stdout: new PassThrough(), stderr: new PassThrough() });
    const record = { args, options, stdin: "" };
    child.stdin.on("data", chunk => { record.stdin += String(chunk); });
    children.push(child); spawned.push(record);
    return child as unknown as AgyAcpChildProcess;
  };
  const killProcessTreeFn = vi.fn((pid: number | undefined) => { for (const child of children) if (child.pid === pid) end(child); });
  let looks = 0;
  // The port appears a moment after agy was asked for its sessions.
  const listListeners = vi.fn(async (pid: number) => fake.silent || pid !== children.at(-1)?.pid || !spawned.at(-1)!.stdin.includes("session/list") || ++looks < 2
    ? [] : [{ host: "::1" as const, port: 1 }, { host: "127.0.0.1" as const, port: await listening }]);
  const open = (extra: { model?: string; effort?: string; signal?: AbortSignal } = {}) => openAntigravityTitle({
    invocation: { command: "agy", args: ["acp"] }, env: { PATH: "/synthetic/bin" }, cwd: "/synthetic/workspace", spawnFn, killProcessTreeFn, listListeners, ...extra,
  });
  return { calls, spawned, children, spawnFn, killProcessTreeFn, listListeners, open, end };
}
const never = () => new AbortController().signal;
const reason = (promise: Promise<unknown>) => promise.then(() => undefined, (error: unknown) => error);
const alive = (f: ReturnType<typeof agy>) => f.children.filter(child => child.exitCode === null).length;

it("asks the model once, with a system prompt and one message, in a process of its own", async () => {
  const f = agy(), title = await f.open({ model: "gemini-4-neon", effort: "high" });
  // Nothing of the conversation was written, and no model was asked, before the question.
  expect(f.calls.map(call => call.method)).toEqual(["GetAvailableModels"]);
  await expect(title.ask("the excerpts", never())).resolves.toEqual({ text: TITLE, usage: USAGE });
  await expect(title.ask("another", never())).rejects.toThrow("failed");
  expect(f.calls.map(call => call.method)).toEqual(["GetAvailableModels", "GetModelResponse"]);
  expect(f.calls[1]!.body).toEqual({
    model: "M_NEON_LOW", systemPrompt: expect.stringContaining("no tools"),
    messages: [{ role: "GET_MODEL_RESPONSE_MESSAGE_ROLE_USER", text: "the excerpts" }],
  });
  const [{ options, stdin }] = f.spawned as [typeof f.spawned[number]];
  expect(options.cwd).toBe("/synthetic/workspace");
  expect(stdin.trim().split("\n").map(line => (JSON.parse(line) as { method: string }).method)).toEqual(["initialize", "session/list"]);
  // The token is new for every process and guards every request.
  const token = options.env!.ANTIGRAVITY_SERVER_CSRF_TOKEN;
  expect(token).toMatch(/^[0-9a-f]{48}$/);
  expect(f.calls.every(call => call.headers["x-antigravity-csrf-token"] === token)).toBe(true);
  await title.dispose(); await title.dispose();
  expect(f.killProcessTreeFn).toHaveBeenCalledTimes(1);
  await (await f.open()).dispose();
  expect(f.spawned[1]!.options.env!.ANTIGRAVITY_SERVER_CSRF_TOKEN).not.toBe(token);
});

it("uses the conversation's model at its lowest listed level and never another model", () => {
  for (const [model, effort, expected] of [
    [undefined, undefined, "M_NEON_LOW"], ["gemini-4-neon-high", undefined, "M_NEON_LOW"], ["gemini-4-neon", "high", "M_NEON_LOW"],
    ["gemini-3.1-flash-lite", undefined, "M_LITE"], ["gpt-oss-120b-medium", undefined, "M_OSS"], ["gpt-oss-120b", "medium", "M_OSS"],
    ["retired-model-high", undefined, undefined], ["broken", undefined, undefined], ["toString", undefined, undefined],
  ] as const) expect(antigravityTitleModel(catalog, model, effort), model).toBe(expected);
  for (const value of [undefined, {}, { models: [] }, { models: catalog.models }]) expect(antigravityTitleModel(value)).toBeUndefined();
});

it("repeats only the model list while agy signs in", async () => {
  const f = agy({ models: [{ status: 500, body: { code: "unknown" } }, { status: 401, body: { code: "unauthenticated", message: "not signed in" } }] });
  const title = await f.open();
  await title.ask("x", never());
  expect(f.calls.map(call => call.method)).toEqual(["GetAvailableModels", "GetAvailableModels", "GetAvailableModels", "GetModelResponse"]);
  await title.dispose();
});

it("says unsupported for an agy without the call or the token, and failed for an unknown model", async () => {
  for (const [fake, extra, message] of [
    [{ models: [{ status: 404, body: "404 page not found" }] }, {}, "unsupported"],
    [{ models: [{ status: 401, body: { message: "unauthenticated: invalid CSRF token" } }] }, {}, "unsupported"],
    [{}, { model: "retired-model" }, "failed"],
  ] as const) {
    const f = agy(fake as unknown as Fake);
    await expect(f.open(extra)).rejects.toThrow(message);
    expect(f.calls).toHaveLength(1);
    expect(alive(f)).toBe(0);
  }
  const f = agy({ answer: { status: 404, body: "404 page not found" } }), title = await f.open();
  await expect(title.ask("x", never())).rejects.toThrow("unsupported");
  await title.dispose();
});

it("does not repeat a failed question and keeps what it cost", async () => {
  for (const [answer, cost] of [
    [{ status: 500, body: { code: "unknown", message: "Error 429" } }, undefined],
    [{ body: { stopReason: "STOP_REASON_STOP_PATTERN", usage } }, USAGE],
    [{ body: { response: TITLE, toolCalls: [{ id: "1" }], usage } }, USAGE],
    [{ body: "not json" }, undefined],
  ] as const) {
    const f = agy({ answer }), title = await f.open(), error = await reason(title.ask("x", never()));
    expect(error).toMatchObject({ message: "failed" });
    expect(failedTurnUsage(error)).toEqual(cost);
    expect(f.calls.filter(call => call.method === "GetModelResponse")).toHaveLength(1);
    await title.dispose();
  }
});

it("ends the process on cancellation, a crash and a start that never listens", async () => {
  const slow = agy({ answer: { hang: true } }), title = await slow.open(), stop = new AbortController();
  const asking = reason(title.ask("x", stop.signal));
  await vi.waitFor(() => expect(slow.calls).toHaveLength(2));
  stop.abort(new Error("stopped"));
  expect(await asking).toMatchObject({ message: "stopped" });
  await title.dispose();
  expect(alive(slow)).toBe(0);

  const crashed = agy({ answer: { hang: true } }), second = await crashed.open(), waiting = reason(second.ask("x", never()));
  await vi.waitFor(() => expect(crashed.calls).toHaveLength(2));
  crashed.end(crashed.children[0]!);
  expect(await waiting).toMatchObject({ message: "failed" });
  await second.dispose();

  const silent = agy({ silent: true }), quit = new AbortController(), opening = reason(silent.open({ signal: quit.signal }));
  await vi.waitFor(() => expect(silent.listListeners.mock.calls.length).toBeGreaterThan(1));
  quit.abort(new Error("gone"));
  expect(await opening).toMatchObject({ message: "gone" });
  expect(alive(silent)).toBe(0);
  await expect(silent.open({ signal: quit.signal })).rejects.toThrow("gone");
  expect(silent.children).toHaveLength(1);
});

function bot(fake: Fake = {}) {
  const f = agy(fake), workspacePath = process.cwd();
  const adapter = new AntigravityAcpAdapter("agy", { workspacePath, childEnv: { PATH: "/synthetic/bin" }, spawnFn: f.spawnFn, killProcessTreeFn: f.killProcessTreeFn, titleListenersFn: f.listListeners });
  return { ...f, adapter, workspacePath };
}

it("serves the Bot with only the text, in the conversation's workspace", async () => {
  const f = bot();
  expect(f.adapter.titleCapability()).toBe(true);
  expect(f.children).toEqual([]);
  const title = await f.adapter.openTitleSession({ sourceSessionId: "session_main" });
  await expect(title.send({ text: "the excerpts", turnInstructions: "private instructions", onEngineEvent: () => {}, abortSignal: never() })).resolves.toEqual({ text: TITLE, usage: USAGE });
  expect(JSON.stringify(f.calls)).not.toContain("private instructions");
  expect(f.spawned[0]!.args).toEqual(["acp", "--add-dir", f.workspacePath]);
  expect(f.spawned[0]!.options.cwd).toBe(f.workspacePath);
  await title.dispose();
  expect(alive(f)).toBe(0);
  await f.adapter.destroy();
  await expect(f.adapter.openTitleSession({ sourceSessionId: "session_main" })).rejects.toThrow("expired");
  expect(f.children).toHaveLength(1);
});

it("ends a title that is starting or running when the Bot stops", async () => {
  const starting = bot({ silent: true }), opening = reason(starting.adapter.openTitleSession({ sourceSessionId: "session_main" }));
  await vi.waitFor(() => expect(starting.children).toHaveLength(1));
  await starting.adapter.destroy();
  expect(await opening).toBeInstanceOf(Error);
  expect(alive(starting)).toBe(0);

  const running = bot({ answer: { hang: true } }), title = await running.adapter.openTitleSession({ sourceSessionId: "session_main" });
  const sending = reason(title.send({ text: "x", onEngineEvent: () => {}, abortSignal: never() }));
  await vi.waitFor(() => expect(running.calls).toHaveLength(2));
  await running.adapter.destroy();
  expect(await sending).toBeInstanceOf(Error);
  expect(alive(running)).toBe(0);
});
