import { setTimeout as sleep } from "node:timers/promises";

import { withFailedTurnUsage, type AdapterUsage } from "./adapter.js";
import { OmpRpcClient, OmpRpcCommandError, type OmpLaunchSpec, type OmpSpawn } from "./omp-rpc-client.js";
import type { OmpSessionEvent } from "./omp-rpc-protocol.js";
import type { PiAssistantMessage, PiMessage } from "./pi-rpc-protocol.js";
import { addPiUsage, isPiAssistantMessage, piMessageText } from "./pi-turn-mapper.js";

/**
 * A conversation title is one question to the model in an OMP process of its
 * own, with everything OMP could load or offer switched off: tools, MCP
 * servers, extensions, skills, rules, context files and its own title writer.
 * Nothing is saved.
 *
 * The native side question (`/btw`) is not used. Since OMP 19.8.2 it can run
 * `read`, `grep` and `glob`, it sends the whole conversation, and the question
 * stays in the conversation's `/btw` history.
 *
 * OMP refuses an option it does not know and exits, so a version that lacks
 * one of these cannot start this process.
 */
export const OMP_TITLE_ARGS: readonly string[] = [
  "--no-session", "--no-tools", "--no-extensions", "--no-skills", "--no-rules", "--no-context-files", "--no-title", "--no-lsp",
  // Not `off`: for a model it does not know, OMP first sends the provider test questions to find out how to switch thinking off.
  "--thinking=low",
];
const SYSTEM = "You write a short title for a conversation from the excerpts you are given. You have no tools. Answer with the requested JSON only.";
/** The process is new each time; the caller's own deadline is the shorter one. */
const STARTUP_TIMEOUT_MS = 10_000;
const EXIT_WAIT_MS = 2_000;

/** `unsupported`: this process or model can never write a title, so asking again will not help. */
export class OmpTitleError extends Error {
  constructor(message: "unsupported" | "failed") { super(message); this.name = "OmpTitleError"; }
}

export interface OmpTitleOptions {
  launch: OmpLaunchSpec;
  cwd: string;
  env: NodeJS.ProcessEnv;
  /** The conversation's model. Absent: the model a new OMP process starts with. */
  model?: { provider: string; modelId: string };
  signal?: AbortSignal;
  spawnFn?: OmpSpawn;
  killProcessTreeFn?: (pid: number | undefined) => void | Promise<void>;
}
export interface OmpTitleProcess {
  /** One question, one answer. A second call is refused. */
  ask(text: string, signal: AbortSignal): Promise<{ text: string; usage?: AdapterUsage }>;
  /** Ends the process, whatever it is doing. Idempotent. */
  dispose(): Promise<void>;
}

const reasonOf = (signal: AbortSignal) => signal.reason instanceof Error ? signal.reason : new Error("Aborted");
const toolEvent = (event: OmpSessionEvent): boolean => event.type.startsWith("tool_") ||
  (event.type === "message_update" && /^toolcall_/.test(String((event.assistantMessageEvent as { type?: unknown } | undefined)?.type)));

/** Starts the process and selects the model. The model has not been asked anything when this returns. */
export async function openOmpTitle(options: OmpTitleOptions): Promise<OmpTitleProcess> {
  options.signal?.throwIfAborted();
  let settle!: (end: "done" | "refused") => void;
  const settled = new Promise<"done" | "refused">(resolve => { settle = resolve; });
  let client: OmpRpcClient | undefined, disposal: Promise<void> | undefined, asked = false;
  const replies: PiAssistantMessage[] = [];
  const stop = () => client?.terminate();
  // Nothing in this process is worth an orderly end, and a new message may be waiting.
  const dispose = () => disposal ??= (async () => {
    stop();
    if (client) await Promise.race([client.exited, sleep(EXIT_WAIT_MS, undefined, { ref: false })]);
  })();
  try {
    client = await OmpRpcClient.start({
      launch: options.launch, cwd: options.cwd, env: options.env, mode: "rpc",
      args: [...OMP_TITLE_ARGS, "--system-prompt", SYSTEM],
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      ...(options.signal ? { signal: options.signal } : {}),
      ...(options.spawnFn ? { spawnFn: options.spawnFn } : {}),
      ...(options.killProcessTreeFn ? { killProcessTreeFn: options.killProcessTreeFn } : {}),
      onEvent: event => {
        // No tool exists in this process. Anything that looks like one ends it at once,
        // and so does a retry or a switch to another model: one attempt only.
        if (toolEvent(event) || event.type === "auto_retry_start" || event.type === "retry_fallback_applied") { settle("refused"); stop(); return; }
        const message = event.type === "message_end" ? event.message as PiMessage | undefined : undefined;
        if (isPiAssistantMessage(message)) replies.push(message);
        if (event.type === "agent_end") settle("done");
      },
    });
    options.signal?.throwIfAborted();
    // By provider and id: OMP's `--model` option also accepts a similar name.
    const started = client;
    if (options.model) await started.setModel(options.model.provider, options.model.modelId, "low").catch(error => {
      // OMP answered that it does not have this model, for example because an extension provides it.
      throw error instanceof OmpRpcCommandError && error.code !== "timeout" && started.alive ? new OmpTitleError("unsupported") : error;
    });
    options.signal?.throwIfAborted();
  } catch (error) {
    await dispose();
    if (options.signal?.aborted) throw reasonOf(options.signal);
    throw error instanceof OmpTitleError ? error : new OmpTitleError("failed");
  }
  const peer = client;
  return {
    dispose,
    async ask(text, signal) {
      if (asked || disposal) throw new OmpTitleError("failed");
      asked = true;
      signal.throwIfAborted();
      signal.addEventListener("abort", stop, { once: true });
      let usage: AdapterUsage | undefined;
      try {
        const exited = peer.exited.then(() => "refused" as const);
        await peer.prompt(text);
        const end = await Promise.race([settled, exited]);
        signal.throwIfAborted();
        const [reply] = replies;
        if (end !== "done" || replies.length !== 1 || !reply || reply.stopReason !== "stop" ||
            reply.content.some(part => part.type === "toolCall")) throw new OmpTitleError("failed");
        usage = addPiUsage(undefined, reply.usage);
        return { text: piMessageText(reply), ...(usage ? { usage } : {}) };
      } catch (error) {
        stop();
        // Whatever the model was paid for is reported, also when the answer is refused.
        for (const reply of replies) usage = addPiUsage(usage, reply.usage);
        throw withFailedTurnUsage(signal.aborted ? reasonOf(signal) : error instanceof OmpTitleError ? error : new OmpTitleError("failed"), usage);
      } finally {
        signal.removeEventListener("abort", stop);
      }
    },
  };
}
