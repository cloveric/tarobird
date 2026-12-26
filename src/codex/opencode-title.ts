import { randomBytes } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";

import { observeEngineProcessExit } from "./engine-session-restart.js";
import { postLoopbackJson } from "./loopback-json.js";
import type { OpenCodeAcpChildProcess, SpawnOpenCodeAcp } from "./opencode-acp-adapter.js";

/**
 * A conversation title is one stateless text generation in an OpenCode server
 * of its own (`opencode serve`), reachable on 127.0.0.1 with a password made
 * for it. OpenCode's text route takes a prompt and a model. It has no session,
 * and a request to it cannot carry tools.
 *
 * Run against OpenCode 2.6.7 with a loopback model and an owner configuration
 * with a plugin, an MCP server, AGENTS.md files and a skill: the request held
 * the one user message and nothing else. The route uses the owner's global
 * configuration and ignores the workspace's. Starting it loads the owner's
 * plugins and MCP servers, as every OpenCode start does; plugins can supply
 * the model's sign-in, so they are not switched off.
 */
export const OPENCODE_TITLE_ARGS: readonly string[] = ["serve", "--hostname", "127.0.0.1", "--port", "0"];
const ROUTE = "/api/experimental/generate/text";
const LISTENING = /^(?:opencode )?server listening on http:\/\/127\.0\.0\.1:(\d{1,5})\/?$/;
const STARTUP_TIMEOUT_MS = 10_000;
/** The route's configuration loads on first use; until then it knows no model. */
const CATALOG_TIMEOUT_MS = 6_000;
const CATALOG_RETRY_MS = 100;
const EXIT_WAIT_MS = 1_500;

/** `unsupported`: this OpenCode has no such route, so asking again will not help. */
export class OpenCodeTitleError extends Error {
  constructor(message: "unsupported" | "failed") { super(message); this.name = "OpenCodeTitleError"; }
}

export interface OpenCodeTitleOptions {
  executable: string;
  cwd: string;
  env: NodeJS.ProcessEnv;
  /** `provider/model`. Absent: OpenCode's own default. */
  model?: string;
  signal?: AbortSignal;
  spawnFn: SpawnOpenCodeAcp;
  killProcessTreeFn: (pid: number | undefined, options?: { graceMs: number }) => void | Promise<void>;
}
export interface OpenCodeTitleServer {
  /** One question, one answer. A second call is refused. */
  ask(text: string, signal: AbortSignal): Promise<{ text: string }>;
  /** Ends the server, whatever it is doing. Idempotent. */
  dispose(): Promise<void>;
}

function modelRef(model: string | undefined): { providerID: string; id: string } | undefined {
  const slash = model?.indexOf("/") ?? -1;
  return model && slash > 0 && slash < model.length - 1 ? { providerID: model.slice(0, slash), id: model.slice(slash + 1) } : undefined;
}

function parse(text: string): Record<string, unknown> | undefined {
  try {
    const value: unknown = JSON.parse(text);
    return typeof value === "object" && value !== null ? value as Record<string, unknown> : undefined;
  } catch { return undefined; }
}

function listeningPort(child: OpenCodeAcpChildProcess, signal: AbortSignal): Promise<number> {
  return new Promise((resolve, reject) => {
    let line = "", skipping = false, found = false;
    const fail = () => reject(new OpenCodeTitleError("failed"));
    if (signal.aborted) return fail();
    signal.addEventListener("abort", fail, { once: true });
    child.once("error", fail);
    void observeEngineProcessExit(child).then(fail);
    child.stderr?.on("data", () => undefined);
    // Keep reading after the port is known: an unread pipe would block the server.
    child.stdout?.on("data", chunk => {
      if (found) return;
      // Bound the unfinished line, not the length of the startup log.
      for (const char of String(chunk)) {
        if (char === "\r" || char === "\n") {
          const port = skipping ? 0 : Number(LISTENING.exec(line.trim())?.[1]);
          line = "";
          skipping = false;
          if (port > 0 && port <= 65_535) {
            found = true;
            resolve(port);
            return;
          }
        } else if (line.length < 256) line += char;
        else skipping = true;
      }
    });
  });
}

/**
 * Starts the server and proves it has the text route before any excerpt is
 * written to it. The model has not been asked anything when this returns.
 */
export async function openOpenCodeTitle(options: OpenCodeTitleOptions): Promise<OpenCodeTitleServer> {
  options.signal?.throwIfAborted();
  const password = randomBytes(24).toString("hex");
  const child = options.spawnFn(options.executable, [...OPENCODE_TITLE_ARGS], {
    cwd: options.cwd,
    // The server refuses every request without it, also from this machine.
    env: { ...options.env, OPENCODE_PASSWORD: password, OPENCODE_SERVER_PASSWORD: password, OPENCODE_SERVER_USERNAME: "opencode" },
    stdio: ["pipe", "pipe", "pipe"],
    windowsHide: true,
  });
  const exited = observeEngineProcessExit(child), closed = new AbortController();
  child.once("error", () => closed.abort());
  void exited.then(() => closed.abort());
  let disposal: Promise<void> | undefined, asked = false;
  const dispose = () => disposal ??= (async () => {
    closed.abort();
    try { child.stdin?.end?.(); } catch { /* already gone */ }
    await options.killProcessTreeFn(child.pid, { graceMs: 500 });
    await Promise.race([exited, sleep(EXIT_WAIT_MS, undefined, { ref: false })]);
  })();
  const headers = { authorization: `Basic ${Buffer.from(`opencode:${password}`).toString("base64")}` };
  let port: number;
  try {
    const starting = AbortSignal.any([closed.signal, AbortSignal.timeout(STARTUP_TIMEOUT_MS), ...(options.signal ? [options.signal] : [])]);
    port = await listeningPort(child, starting);
    // An empty request: the route names the field it misses. Anything else is another API.
    const probe = await postLoopbackJson({ port, path: ROUTE, body: {}, headers, signal: starting });
    if (probe.status !== 400 || parse(probe.text)?._tag !== "InvalidRequestError" || !probe.text.includes("prompt")) throw new OpenCodeTitleError("unsupported");
  } catch (error) {
    await dispose();
    if (options.signal?.aborted) throw options.signal.reason instanceof Error ? options.signal.reason : new Error("Aborted");
    throw error instanceof OpenCodeTitleError ? error : new OpenCodeTitleError("failed");
  }
  const model = modelRef(options.model);
  return {
    dispose,
    async ask(text, signal) {
      if (asked || disposal) throw new OpenCodeTitleError("failed");
      asked = true;
      const active = AbortSignal.any([signal, closed.signal]), catalogDeadline = Date.now() + CATALOG_TIMEOUT_MS;
      try {
        for (;;) {
          const reply = await postLoopbackJson({ port, path: ROUTE, body: { prompt: text, ...(model ? { model } : {}) }, headers, signal: active });
          const body = parse(reply.text);
          if (reply.status === 200) {
            const answer = (body?.data as { text?: unknown } | undefined)?.text;
            if (typeof answer !== "string") throw new OpenCodeTitleError("failed");
            return { text: answer };
          }
          // Refused before any model was called: the catalog is still loading. A provider's
          // own failure has another tag, and the question is then not asked again.
          const loading = (reply.status === 404 && (body?._tag === "ModelNotFoundError" || body?._tag === "ProviderNotFoundError")) ||
            (!model && reply.status === 503 && body?._tag === "ServiceUnavailableError");
          if (!loading || Date.now() >= catalogDeadline) throw new OpenCodeTitleError("failed");
          await sleep(CATALOG_RETRY_MS, undefined, { signal: active });
        }
      } catch (error) {
        if (signal.aborted) throw signal.reason instanceof Error ? signal.reason : new Error("Aborted");
        throw error instanceof OpenCodeTitleError ? error : new OpenCodeTitleError("failed");
      }
    },
  };
}
