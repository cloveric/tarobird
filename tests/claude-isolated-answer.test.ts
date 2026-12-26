import { EventEmitter } from "node:events";
import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { ISOLATED_PAYLOAD_BYTES } from "../src/client-protocol/isolated-answer.js";
import { failedTurnUsage, type IsolatedAnswerInput, type IsolatedAnswerResult } from "../src/codex/adapter.js";
import { claudeIsolatedAnswerArgs, isolatedChildEnv, isolatedPrompt, runClaudeIsolatedAnswer } from "../src/codex/claude-isolated-answer.js";
import { ClaudeStreamAdapter } from "../src/codex/claude-stream-adapter.js";
import { gatewayIsolatedAnswers, ISOLATED_CHAT_INSTRUCTIONS, parseIsolatedResult } from "../src/gateway/isolated-answer.js";

const roots: string[] = [];
afterEach(async () => { for (const root of roots.splice(0)) await rm(root, { recursive: true, force: true }); });

class FakeChild extends EventEmitter {
  stdout = new EventEmitter(); stderr = new EventEmitter(); written = "";
  stdin = { end: (chunk: string) => { this.written += chunk; }, on: () => undefined };
  json(...frames: object[]) { for (const frame of frames) this.stdout.emit("data", `${JSON.stringify(frame)}\n`); }
}
const init = { type: "system", subtype: "init", tools: [], mcp_servers: [] };
const success = (result: string) => ({ type: "result", subtype: "success", is_error: false, result, usage: { input_tokens: 5, output_tokens: 7, cache_read_input_tokens: 3, cache_creation_input_tokens: 8 }, total_cost_usd: 0.01 });

function start(options: { signal?: AbortSignal; timeoutMs?: number; input?: unknown } = {}) {
  const child = new FakeChild(), spawned: Array<{ args: string[]; cwd: string; env: NodeJS.ProcessEnv }> = [];
  const answer = runClaudeIsolatedAnswer({
    instructions: "Be brief.", input: options.input ?? { message: "hi" }, abortSignal: options.signal ?? new AbortController().signal, timeoutMs: options.timeoutMs,
    env: { PATH: "/bin", HOME: "/srv/x", TAROBOT_GATEWAY_TOKEN: "secret", TAROBIRD_X: "1" }, model: "sonnet",
    spawn: (args, spawnOptions) => { spawned.push({ args, ...spawnOptions }); return child as never; },
  });
  answer.catch(() => undefined);
  const ready = async () => { while (!spawned.length) await new Promise((resolve) => setTimeout(resolve, 1)); return spawned[0]!; };
  return { child, answer, ready };
}

describe("a Claude answer without tools, files or context", () => {
  it("starts a separate process with everything switched off and Host secrets removed", async () => {
    const run = start(), { args, cwd, env } = await run.ready();
    for (const flag of ["--safe-mode", "--restricted", "--strict-mcp-config", "--disable-slash-commands", "--no-session-persistence", "--no-chrome"]) expect(args).toContain(flag);
    for (const [flag, value] of [["--tools", ""], ["--setting-sources", ""], ["--permission-mode", "dontAsk"], ["--system-prompt", "Be brief."], ["--model", "sonnet"]]) expect(args[args.indexOf(flag!) + 1]).toBe(value);
    expect(args.join(" ")).not.toMatch(/bypass|dangerously|--resume|--continue|--session-id|--add-dir|--mcp-config /);
    expect(env).toEqual({ PATH: "/bin", HOME: "/srv/x" });
    expect(await stat(cwd)).toBeTruthy();
    run.child.json(init, { type: "assistant", message: { content: [{ type: "thinking" }, { type: "text", text: "好" }] } }, success("好"));
    run.child.emit("close", 0);
    await expect(run.answer).resolves.toEqual({ text: "好", usage: { inputTokens: 5, outputTokens: 7, cachedTokens: 11, costUsd: 0.01 } });
    // Its empty working folder is gone afterwards.
    await expect(stat(cwd)).rejects.toThrow();
  });

  it("keeps a reported cost on failure without trusting missing or invalid token counters", async () => {
    for (const usage of [undefined, { input_tokens: 0.5, output_tokens: 2 ** 53, cache_read_input_tokens: Number.MAX_SAFE_INTEGER, cache_creation_input_tokens: 1 }]) {
      const run = start();
      await run.ready();
      run.child.json(init, { type: "result", subtype: "error", is_error: true, total_cost_usd: 0.25, usage });
      run.child.emit("close", 1);
      const error = await run.answer.catch(error => error);
      expect(failedTurnUsage(error)).toEqual({ inputTokens: 0, outputTokens: 0, cachedTokens: 0, costUsd: 0.25 });
    }
  });

  it("leaves the CLI no @file or /command to expand", async () => {
    const run = start({ input: { message: "/compact 看看 @CLAUDE.md 和 a@b.com" } });
    await run.ready();
    expect(run.child.written).not.toContain("@");
    expect(run.child.written[0]).toBe("{");
    expect(JSON.parse(run.child.written)).toEqual({ message: "/compact 看看 @CLAUDE.md 和 a@b.com" });
    expect(isolatedPrompt({ a: "\\@" })).toBe('{"a":"\\\\\\u0040"}');
    expect(JSON.parse(isolatedPrompt({ a: "\\@" }))).toEqual({ a: "\\@" });
    run.child.emit("close", 1);
  });

  it.each([
    ["a tool", [{ ...init, tools: ["Read"] }]],
    ["an MCP server", [{ ...init, mcp_servers: [{ name: "x" }] }]],
    ["no report of its tools", [{ type: "system", subtype: "init" }]],
    ["an answer before that report", [success("好")]],
    ["a tool call", [init, { type: "assistant", message: { content: [{ type: "tool_use", name: "Bash" }] } }]],
    ["a permission question", [init, { type: "control_request", request: {} }]],
  ])("refuses the answer after %s", async (_name, frames) => {
    const run = start();
    await run.ready();
    run.child.json(...frames, success("好"));
    run.child.emit("close", 0);
    await expect(run.answer).rejects.toMatchObject({ code: "isolation_failed" });
  });

  it("never falls back when the CLI is too old for these options", async () => {
    const run = start();
    await run.ready();
    run.child.stderr.emit("data", "error: unknown option '--restricted'\n"); run.child.emit("close", 1);
    await expect(run.answer).rejects.toMatchObject({ code: "engine_outdated" });
  });

  it("ends when cancelled, out of time or already cancelled", async () => {
    const controller = new AbortController(), run = start({ signal: controller.signal });
    await run.ready();
    controller.abort(); run.child.json(init, success("迟到")); run.child.emit("close", 0);
    await expect(run.answer).rejects.toMatchObject({ code: "cancelled" });
    const slow = start({ timeoutMs: 10 });
    await slow.ready();
    setTimeout(() => slow.child.emit("close", null), 40);
    await expect(slow.answer).rejects.toMatchObject({ code: "timeout" });
    await expect(start({ signal: AbortSignal.abort() }).answer).rejects.toMatchObject({ code: "cancelled" });
  });

  it("does not take part in the Bot's own session, workspace or access mode", async () => {
    const spawned: Array<{ args: string[]; cwd?: string }> = [], child = new FakeChild();
    const adapter = new ClaudeStreamAdapter("claude", { workspacePath: "/work", childEnv: { PATH: "/bin" }, spawnFn: ((_command: string, args: string[], options: { cwd?: string }) => { spawned.push({ args, cwd: options.cwd }); return child; }) as never });
    const answer = adapter.answerIsolated({ instructions: "x", input: { message: "hi" }, abortSignal: new AbortController().signal });
    while (!spawned.length) await new Promise((resolve) => setTimeout(resolve, 1));
    expect(spawned[0]!.cwd).not.toBe("/work");
    expect(spawned[0]!.args).toEqual(expect.arrayContaining(claudeIsolatedAnswerArgs({ instructions: "x" }).slice(0, 8)));
    child.json(init, success("好")); child.emit("close", 0);
    await expect(answer).resolves.toMatchObject({ text: "好" });
    adapter.destroy?.();
  });

  it("removes only the Host's own variables", () => {
    expect(isolatedChildEnv({ tarobot_x: "1", TAROCUB_Y: "1", LARK_APP: "1", CODEX_TELEGRAM_Z: "1", ANTHROPIC_API_KEY: "k", Path: "p" })).toEqual({ ANTHROPIC_API_KEY: "k", Path: "p" });
  });
});

describe("the answer's form", () => {
  const request = { files: [{ id: "f1", name: "a.md", bytes: 1 }], canSave: true };
  it("tells a reply, files to open, a document and an outside request apart", () => {
    expect(parseIsolatedResult("直接回答", request)).toEqual({ type: "reply", text: "直接回答" });
    expect(parseIsolatedResult('{"type":"reply"}\n第一行\n"引号" {x}', request)).toEqual({ type: "reply", text: '第一行\n"引号" {x}' });
    expect(parseIsolatedResult('```json\n{"type":"open","files":["f1"]}\n```', request)).toEqual({ type: "open", files: ["f1"] });
    expect(parseIsolatedResult('{"type":"document","title":"周报","summary":"好了"}\n# 周报\n\n正文', request)).toEqual({ type: "document", title: "周报", summary: "好了", body: "# 周报\n\n正文" });
    expect(parseIsolatedResult('{"type":"outside"}', request)).toEqual({ type: "outside" });
  });
  it("refuses anything else, so no document lands in the chat by mistake", () => {
    for (const output of ["", '{"type":"document","title":"周报"\n正文', '{"type":"document","title":"周报","summary":"好了"}', '{"type":"open","files":["f2"]}', '{"type":"open","files":["../a"]}', '{"type":"run","command":"rm"}', '{"type":"reply"}', "{坏的}\n正文"]) {
      expect(parseIsolatedResult(output, request), output).toBeUndefined();
    }
    expect(parseIsolatedResult('{"type":"open","files":["f1"]}', { ...request, opened: [] })).toBeUndefined();
    expect(parseIsolatedResult('{"type":"document","title":"周报","summary":"好了"}\n正文', { ...request, canSave: false })).toBeUndefined();
    expect(ISOLATED_CHAT_INSTRUCTIONS).not.toMatch(/[\r\n]/);
  });
});

describe("answering for the Host", () => {
  const id = (index: number) => `00000000-0000-4000-8000-${String(index).padStart(12, "0")}`;
  async function worker(answer: (input: IsolatedAnswerInput) => Promise<IsolatedAnswerResult>, config: object = {}) {
    const stateDir = await mkdtemp(path.join(os.tmpdir(), "tarobird-isolated-")); roots.push(stateDir);
    const { writeFile } = await import("node:fs/promises");
    await writeFile(path.join(stateDir, "config.json"), JSON.stringify({ engine: "claude", ...config }), { mode: 0o600 });
    const state = { unavailable: false };
    return { stateDir, state, answers: gatewayIsolatedAnswers({ stateDir, botId: "claude-1", bridge: { answerIsolated: answer }, unavailable: () => state.unavailable }) };
  }
  const ask = (index: number, extra: object = {}) => ({ requestId: id(index), message: "私密问题", earlier: [], canSave: false, ...extra });

  it("returns a checked result, counts its cost and records no content", async () => {
    const seen: unknown[] = [];
    const w = await worker(async (input) => { seen.push(input.input); return { text: "私密回答", usage: { inputTokens: 1, outputTokens: 2, cachedTokens: 0, costUsd: 0.5 } }; });
    expect(await w.answers.answer(ask(1))).toEqual({ ok: true, result: { type: "reply", text: "私密回答" } });
    expect(seen).toEqual([{ message: "私密问题", earlier: [], canSave: false }]);
    const { readdir } = await import("node:fs/promises");
    const stored = (await Promise.all((await readdir(w.stateDir, { recursive: true, withFileTypes: true })).filter((entry) => entry.isFile()).map((entry) => readFile(path.join(entry.parentPath, entry.name), "utf8")))).join("\n");
    expect(stored).toContain("isolated-answer");
    expect(stored).toContain("0.5");
    expect(stored).not.toMatch(/私密/);
  });

  it("keeps to the Bot's budget and to one frame", async () => {
    let calls = 0;
    const w = await worker(async () => { calls++; return { text: "好", usage: { inputTokens: 1, outputTokens: 1, cachedTokens: 0, costUsd: 5 } }; }, { budgetUsd: 1 });
    await w.answers.answer(ask(1));
    expect(await w.answers.answer(ask(2))).toEqual({ ok: false, error: "budget" });
    expect(calls).toBe(1);
    const big = Array.from({ length: 5 }, (_, index) => ({ id: `f${index + 1}`, name: `${index}.md`, text: "字".repeat(66_000) }));
    expect(big.reduce((sum, file) => sum + Buffer.byteLength(file.text), 0)).toBeGreaterThan(ISOLATED_PAYLOAD_BYTES);
    expect(await w.answers.answer(ask(3, { opened: big }))).toMatchObject({ ok: false });
    expect(calls).toBe(1);
  });

  it("reports only a fixed reason for a failure", async () => {
    const w = await worker(async () => { throw new Error("Not logged in · Please run /login in /srv/private-place"); });
    expect(await w.answers.answer(ask(1))).toEqual({ ok: false, error: "auth" });
    w.state.unavailable = true;
    expect(await w.answers.answer(ask(2))).toEqual({ ok: false, error: "unavailable" });
  });

  it("stops one answer when asked to and all of them when the Bot stops", async () => {
    const w = await worker((input) => new Promise((_resolve, reject) => input.abortSignal.addEventListener("abort", () => reject(new Error("stopped")), { once: true })));
    const first = w.answers.answer(ask(1)), second = w.answers.answer(ask(2));
    expect(await w.answers.answer(ask(3))).toEqual({ ok: false, error: "busy" });
    expect(w.answers.cancel({ requestId: id(1) })).toEqual({ cancelled: true });
    expect(await first).toEqual({ ok: false, error: "cancelled" });
    w.answers.shutdown();
    expect(await second).toEqual({ ok: false, error: "cancelled" });
    expect(w.answers.cancel({ requestId: id(1) })).toEqual({ cancelled: false });
  });
});
