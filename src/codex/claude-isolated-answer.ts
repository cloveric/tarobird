import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { StringDecoder } from "node:string_decoder";
import { withFailedTurnUsage, type AdapterUsage, type IsolatedAnswerInput, type IsolatedAnswerResult } from "./adapter.js";
import { killProcessTree } from "./process-tree.js";

/** One model answer with nothing of this computer in it: no tools, MCP
 * servers, hooks, settings files, memory, instructions, skills, workspace or
 * session. A CLI that does not know one of these options exits instead of
 * running without it, and what the CLI reports about itself is checked before
 * any answer is accepted. */
export type IsolatedAnswerErrorCode = "engine_outdated" | "isolation_failed" | "timeout" | "cancelled" | "failed";
export class IsolatedAnswerError extends Error {
  constructor(readonly code: IsolatedAnswerErrorCode, message: string = code) { super(message); this.name = "IsolatedAnswerError"; }
}

export const ISOLATED_ANSWER_TIMEOUT_MS = 3 * 60_000;
const EXIT_GRACE_MS = 2_000;
const MAX_STDOUT_CHARS = 8 * 1024 * 1024;
const MAX_STDERR_CHARS = 8 * 1024;
const HOST_ENV = /^(?:TAROBOT|TAROBIRD|TAROCUB|CODEX_TELEGRAM|TELEGRAM|LARK)_/i;

export function claudeIsolatedAnswerArgs(input: { instructions: string; model?: string; effort?: string }): string[] {
  return [
    "-p", "--verbose", "--output-format", "stream-json",
    "--safe-mode", "--restricted", "--tools", "", "--strict-mcp-config", "--disable-slash-commands", "--setting-sources", "",
    "--permission-mode", "dontAsk", "--no-chrome", "--no-session-persistence",
    ...(input.effort ? ["--effort", input.effort] : []),
    ...(input.model ? ["--model", input.model] : []),
    "--system-prompt", input.instructions,
  ];
}

/** Claude Code expands `@path` and a leading `/command` in a prompt by itself,
 * even with no tools: the file's content goes to the model. Outside text is
 * therefore only ever passed as JSON, where every `@` is written as an escape.
 * Nothing is lost for the model and nothing is left for the CLI to expand. */
export function isolatedPrompt(value: unknown): string {
  return JSON.stringify(value).replaceAll("@", "\\u0040");
}

export function isolatedChildEnv(env: NodeJS.ProcessEnv): NodeJS.ProcessEnv {
  return Object.fromEntries(Object.entries(env).filter(([name]) => !HOST_ENV.test(name)));
}

type Stream = { on(event: "data", listener: (chunk: Buffer | string) => void): void };
type IsolatedChild = {
  pid?: number;
  stdin?: { end(chunk: string): void; on?(event: "error", listener: (error: Error) => void): void };
  stdout?: Stream;
  stderr?: Stream;
  once(event: "error", listener: (error: Error) => void): void;
  once(event: "close", listener: (code: number | null) => void): void;
};
type Frame = {
  type?: unknown; subtype?: unknown; tools?: unknown; mcp_servers?: unknown; is_error?: unknown; result?: unknown; errors?: unknown;
  message?: { content?: unknown }; total_cost_usd?: unknown;
  usage?: { input_tokens?: unknown; output_tokens?: unknown; cache_read_input_tokens?: unknown; cache_creation_input_tokens?: unknown };
};

const count = (value: unknown) => typeof value === "number" && Number.isSafeInteger(value) && value > 0 ? value : 0;
function frameUsage(frame: Frame): AdapterUsage | undefined {
  const costUsd = typeof frame.total_cost_usd === "number" && Number.isFinite(frame.total_cost_usd) && frame.total_cost_usd >= 0 ? frame.total_cost_usd : undefined;
  const usage = frame.usage && typeof frame.usage === "object" ? frame.usage : undefined;
  if (!usage && costUsd === undefined) return undefined;
  // A single isolated result can report its charge without a token breakdown.
  return {
    inputTokens: count(usage?.input_tokens),
    outputTokens: count(usage?.output_tokens),
    cachedTokens: count(count(usage?.cache_read_input_tokens) + count(usage?.cache_creation_input_tokens)),
    ...(costUsd !== undefined ? { costUsd } : {}),
  };
}
const isEmptyList = (value: unknown) => Array.isArray(value) && value.length === 0;
const PASSIVE_BLOCKS = new Set(["text", "thinking", "redacted_thinking"]);

export async function runClaudeIsolatedAnswer(input: IsolatedAnswerInput & {
  spawn(args: string[], options: { cwd: string; env: NodeJS.ProcessEnv }): IsolatedChild;
  env: NodeJS.ProcessEnv;
  model?: string;
  effort?: string;
  timeoutMs?: number;
}): Promise<IsolatedAnswerResult> {
  if (input.abortSignal.aborted) throw new IsolatedAnswerError("cancelled");
  // A new empty folder each time, so there is no project to discover.
  const cwd = await mkdtemp(path.join(os.tmpdir(), "tarobird-answer-"));
  try {
    if (input.abortSignal.aborted) throw new IsolatedAnswerError("cancelled");
    return await run(input, cwd);
  } finally {
    await rm(cwd, { recursive: true, force: true, maxRetries: 3 }).catch(() => undefined);
  }
}

function run(input: Parameters<typeof runClaudeIsolatedAnswer>[0], cwd: string): Promise<IsolatedAnswerResult> {
  const child = input.spawn(claudeIsolatedAnswerArgs(input), { cwd, env: isolatedChildEnv(input.env) });
  return new Promise((resolve, reject) => {
    let outcome: { result: IsolatedAnswerResult } | { error: Error } | undefined;
    let verified = false, closed = false, buffer = "", received = 0, stderr = "";
    let grace: ReturnType<typeof setTimeout> | undefined;
    const settle = (next: { result: IsolatedAnswerResult } | { error: Error }) => {
      if (outcome) return;
      outcome = next;
      clearTimeout(timer);
      input.abortSignal.removeEventListener("abort", onAbort);
      if (closed) return deliver();
      // A finished answer lets the process leave on its own; anything else ends it now.
      if ("error" in next) void killProcessTree(child.pid);
      grace = setTimeout(() => { void killProcessTree(child.pid); deliver(); }, EXIT_GRACE_MS);
    };
    const deliver = () => {
      if (grace) clearTimeout(grace);
      if (!outcome) return;
      if ("error" in outcome) reject(outcome.error); else resolve(outcome.result);
    };
    const fail = (code: IsolatedAnswerErrorCode, message?: string, usage?: AdapterUsage) =>
      settle({ error: withFailedTurnUsage(new IsolatedAnswerError(code, message), usage) });
    const onAbort = () => fail("cancelled");
    const timer = setTimeout(() => fail("timeout"), input.timeoutMs ?? ISOLATED_ANSWER_TIMEOUT_MS);
    input.abortSignal.addEventListener("abort", onAbort, { once: true });

    const onFrame = (frame: Frame) => {
      if (frame.type === "system" && frame.subtype === "init") {
        verified = isEmptyList(frame.tools) && isEmptyList(frame.mcp_servers);
        if (!verified) fail("isolation_failed");
        return;
      }
      if (frame.type === "control_request") return fail("isolation_failed");
      if (frame.type === "assistant") {
        const content = frame.message?.content;
        const passive = Array.isArray(content) && content.every((block) => PASSIVE_BLOCKS.has((block as { type?: string } | null)?.type ?? ""));
        if (!verified || !passive) fail("isolation_failed");
        return;
      }
      if (frame.type !== "result") return;
      const usage = frameUsage(frame);
      if (frame.subtype === "success" && frame.is_error !== true && typeof frame.result === "string") {
        if (!verified) return fail("isolation_failed", undefined, usage);
        return settle({ result: { text: frame.result, usage } });
      }
      const detail = typeof frame.result === "string" ? frame.result : Array.isArray(frame.errors) ? frame.errors.filter((item) => typeof item === "string").join("; ") : "";
      fail("failed", detail.slice(0, 2_000) || "Claude returned no answer", usage);
    };

    const stdout = new StringDecoder("utf8"), errors = new StringDecoder("utf8");
    child.stdout?.on("data", (chunk) => {
      if (outcome) return;
      const text = typeof chunk === "string" ? chunk : stdout.write(chunk);
      received += text.length;
      if (received > MAX_STDOUT_CHARS) return fail("failed", "Claude output is too large");
      buffer += text;
      for (let newline = buffer.indexOf("\n"); newline !== -1 && !outcome; newline = buffer.indexOf("\n")) {
        const line = buffer.slice(0, newline).trim();
        buffer = buffer.slice(newline + 1);
        if (!line) continue;
        let frame: Frame;
        try { frame = JSON.parse(line) as Frame; } catch { continue; }
        if (frame && typeof frame === "object") onFrame(frame);
      }
    });
    child.stderr?.on("data", (chunk) => { stderr = `${stderr}${typeof chunk === "string" ? chunk : errors.write(chunk)}`.slice(-MAX_STDERR_CHARS); });
    child.stdin?.on?.("error", () => undefined);
    child.once("error", (error) => { closed = true; fail("failed", error.message); deliver(); });
    child.once("close", (code) => {
      closed = true;
      if (outcome) return deliver();
      if (/unknown option|unknown argument|unrecognized (?:option|argument)/i.test(stderr)) fail("engine_outdated");
      else fail("failed", stderr.trim() || `Claude exited with code ${code ?? "unknown"}`);
      deliver();
    });
    child.stdin?.end(isolatedPrompt(input.input));
  });
}
