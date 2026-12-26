import { randomBytes } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";

import { antigravityUsage } from "./usage-pricing.js";
import { antigravityPreset } from "../client-protocol/antigravity-presets.js";
import { withFailedTurnUsage, type AdapterUsage } from "./adapter.js";
import type { SpawnAgyAcp } from "./antigravity-acp-adapter.js";
import { listAntigravityListeners, type ListeningEndpoint } from "./antigravity-local-server.js";
import { observeEngineProcessExit } from "./engine-session-restart.js";
import { postLoopbackJson } from "./loopback-json.js";

/**
 * A conversation title is one `GetModelResponse` call to an `agy acp` process
 * of its own: a system prompt, one message and a model. The call has no
 * conversation, and the tools an agent would get are not part of it.
 *
 * agy serves it on 127.0.0.1 and refuses every request without a token. The
 * token is made here and given to this process only. The conversation's own
 * process does not get it, because commands an agent runs inherit its
 * environment. agy opens the port once it is asked to list its sessions.
 *
 * Run against agy 1.6.4 with a loopback model and an owner home with an MCP
 * server, hooks and GEMINI.md: the request held the system prompt and the one
 * message, without tools, and a provider error was not retried. agy starts the
 * owner's MCP servers with the process, as on each of its starts.
 */
const SYSTEM = "You write a short title for a conversation from the excerpts you are given. You have no tools. Answer with the requested JSON only.";
const SERVICE = "/exa.language_server_pb.LanguageServerService/";
const STARTUP_TIMEOUT_MS = 9_000;
const PORT_POLL_MS = 50;
const CATALOG_RETRY_MS = 250;
const EXIT_WAIT_MS = 1_500;

/** `unsupported`: this agy has no such call, so asking again will not help. */
export class AntigravityTitleError extends Error {
  constructor(message: "unsupported" | "failed") { super(message); this.name = "AntigravityTitleError"; }
}

export interface AntigravityTitleOptions {
  /** The command line of the Bot's `agy acp`. */
  invocation: { command: string; args: string[]; shell?: boolean };
  env: NodeJS.ProcessEnv;
  /** The conversation's workspace. agy keeps a small file for each new one it is started in, so a temporary folder would add a file per title. */
  cwd: string;
  /** The conversation's model and thinking level. Absent: agy's default model. */
  model?: string;
  effort?: string;
  signal?: AbortSignal;
  spawnFn: SpawnAgyAcp;
  killProcessTreeFn: (pid: number | undefined, options?: { graceMs: number }) => void | Promise<void>;
  listListeners?: (pid: number, signal: AbortSignal) => Promise<ListeningEndpoint[]>;
}
export interface AntigravityTitleServer {
  /** One question, one answer. A second call is refused. */
  ask(text: string, signal: AbortSignal): Promise<{ text: string; usage?: AdapterUsage }>;
  /** Ends the process, whatever it is doing. Idempotent. */
  dispose(): Promise<void>;
}

type Fields = Record<string, unknown>;
const fields = (value: unknown): Fields | undefined => typeof value === "object" && value !== null && !Array.isArray(value) ? value as Fields : undefined;
function parse(text: string): Fields | undefined {
  try { return fields(JSON.parse(text)); } catch { return undefined; }
}

/**
 * agy's own name for the model. A preset such as `gemini-4-neon-high` is one
 * model at one thinking level; a title uses the same model at its low level
 * when agy lists one. A model agy does not list is not replaced by another.
 */
export function antigravityTitleModel(catalog: unknown, model?: string, effort?: string): string | undefined {
  return selectTitleModel(catalog, model, effort)?.native;
}

function selectTitleModel(catalog: unknown, model?: string, effort?: string): { id: string; native: string } | undefined {
  const list = fields(fields(catalog)?.models), fallback = fields(catalog)?.defaultAgentModelId;
  const chosen = model ?? (typeof fallback === "string" ? fallback : undefined);
  if (!list || !chosen) return undefined;
  // ACP names the family and the level separately; the list has only joined names.
  const family = antigravityPreset(chosen)?.family ?? (Object.hasOwn(list, chosen) ? undefined : chosen);
  for (const id of [...(family ? [`${family}-low`] : []), chosen, ...(effort ? [`${chosen}-${effort}`] : [])]) {
    const name = Object.hasOwn(list, id) ? fields(list[id])?.model : undefined;
    if (typeof name === "string" && name) return { id, native: name };
  }
  return undefined;
}

/** Counts arrive as strings. `inputTokens` leaves out what came from the cache; `outputTokens` includes thinking. */
function readUsage(value: unknown, model: string): AdapterUsage | undefined {
  const usage = fields(value);
  if (!usage) return undefined;
  const count = (key: string) => {
    const raw = usage[key];
    const n = typeof raw === "number" || (typeof raw === "string" && /^\d+$/.test(raw)) ? Number(raw) : NaN;
    return Number.isSafeInteger(n) && n >= 0 ? n : undefined;
  };
  const input = count("inputTokens"), output = count("outputTokens"), read = count("cacheReadTokens"), writes = count("cacheWriteTokens");
  const counts = { inputTokens: input ?? 0, outputTokens: output ?? 0, cachedTokens: (read ?? 0) + (writes ?? 0) };
  if (input === undefined || output === undefined || (usage.cacheReadTokens !== undefined && read === undefined)
    || (usage.cacheWriteTokens !== undefined && writes === undefined)) return counts;
  return antigravityUsage(counts, model, { cacheWrites: writes });
}

/** Starts the process and reads its model list. Nothing of the conversation is written to it before `ask`. */
export async function openAntigravityTitle(options: AntigravityTitleOptions): Promise<AntigravityTitleServer> {
  options.signal?.throwIfAborted();
  const token = randomBytes(24).toString("hex"), listListeners = options.listListeners ?? listAntigravityListeners;
  const child = options.spawnFn(options.invocation.command, options.invocation.args, {
    stdio: ["pipe", "pipe", "pipe"], shell: options.invocation.shell, cwd: options.cwd, windowsHide: true,
    env: { ...options.env, ANTIGRAVITY_SERVER_CSRF_TOKEN: token, AGY_CLI_DISABLE_AUTO_UPDATE: "true" },
  });
  const exited = observeEngineProcessExit(child), closed = new AbortController();
  child.once("error", () => closed.abort());
  void exited.then(() => closed.abort());
  let disposal: Promise<void> | undefined, asked = false;
  const dispose = () => disposal ??= (async () => {
    closed.abort();
    try { child.stdin?.end?.(); } catch { /* already gone */ }
    // agy takes more than a second to end by itself, and a new message may be waiting.
    await options.killProcessTreeFn(child.pid, { graceMs: 250 });
    await Promise.race([exited, sleep(EXIT_WAIT_MS, undefined, { ref: false })]);
  })();
  const call = (port: number, method: string, body: Fields, signal: AbortSignal) => postLoopbackJson({
    port, path: `${SERVICE}${method}`, body, signal,
    headers: { "connect-protocol-version": "1", "x-antigravity-csrf-token": token },
  });

  let port: number, model: { id: string; native: string };
  try {
    const starting = AbortSignal.any([closed.signal, AbortSignal.timeout(STARTUP_TIMEOUT_MS), ...(options.signal ? [options.signal] : [])]);
    // The replies are not needed, but an unread pipe would block agy.
    child.stdout?.on("data", () => undefined);
    child.stderr?.on("data", () => undefined);
    child.stdin?.on?.("error", () => undefined);
    for (const [id, method, params] of [
      [1, "initialize", { protocolVersion: 1, clientInfo: { name: "tarobird", version: "1" }, clientCapabilities: {} }],
      [2, "session/list", {}],
    ] as const) child.stdin?.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    let found: ListeningEndpoint | undefined;
    // Only a port this very process holds is asked, so the token goes nowhere else.
    while (!(found = child.pid ? (await listListeners(child.pid, starting)).find(endpoint => endpoint.host === "127.0.0.1") : undefined)) {
      await sleep(PORT_POLL_MS, undefined, { signal: starting });
    }
    port = found.port;
    let catalog: unknown;
    // Reading the list calls no model, so it is repeated while agy is still signing in.
    while (!catalog) {
      const reply = await call(port, "GetAvailableModels", {}, starting);
      if (reply.status === 404 || (reply.status === 401 && reply.text.includes("CSRF"))) throw new AntigravityTitleError("unsupported");
      catalog = reply.status === 200 ? parse(reply.text)?.response : undefined;
      if (!catalog) await sleep(CATALOG_RETRY_MS, undefined, { signal: starting });
    }
    const chosen = selectTitleModel(catalog, options.model, options.effort);
    if (!chosen) throw new AntigravityTitleError("failed");
    model = chosen;
  } catch (error) {
    await dispose();
    if (options.signal?.aborted) throw options.signal.reason instanceof Error ? options.signal.reason : new Error("Aborted");
    throw error instanceof AntigravityTitleError ? error : new AntigravityTitleError("failed");
  }
  return {
    dispose,
    async ask(text, signal) {
      if (asked || disposal) throw new AntigravityTitleError("failed");
      asked = true;
      let usage: AdapterUsage | undefined;
      try {
        const reply = await call(port, "GetModelResponse", {
          model: model.native, systemPrompt: SYSTEM, messages: [{ role: "GET_MODEL_RESPONSE_MESSAGE_ROLE_USER", text }],
        }, AbortSignal.any([signal, closed.signal]));
        if (reply.status === 404) throw new AntigravityTitleError("unsupported");
        const body = parse(reply.text);
        usage = readUsage(body?.usage, model.id);
        if (reply.status !== 200 || typeof body?.response !== "string" ||
            (Array.isArray(body.toolCalls) && body.toolCalls.length)) throw new AntigravityTitleError("failed");
        return { text: body.response, ...(usage ? { usage } : {}) };
      } catch (error) {
        throw withFailedTurnUsage(signal.aborted ? (signal.reason instanceof Error ? signal.reason : new Error("Aborted"))
          : error instanceof AntigravityTitleError ? error : new AntigravityTitleError("failed"), usage);
      }
    },
  };
}
