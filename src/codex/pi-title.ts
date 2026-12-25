import { withFailedTurnUsage, type AdapterUsage } from "./adapter.js";
import { PiRpcClient, PiRpcCommandError, type PiLaunchSpec, type PiSpawn } from "./pi-rpc-client.js";
import type { PiAssistantMessage, PiSessionEvent } from "./pi-rpc-protocol.js";
import { addPiUsage, isPiAssistantMessage, piMessageText } from "./pi-turn-mapper.js";

/**
 * A conversation title is one question to the model in a Pi process of its
 * own. Everything Pi could load or offer is switched off: tools, extensions
 * (and the tools, commands and providers they register), MCP servers, skills,
 * prompt templates, context files and project-local files. Nothing is saved.
 *
 * Pi rejects an option it does not know and exits, so a version that lacks one
 * of these cannot start this process. Run against Pi 1.5.2 and 1.11.0 with a
 * loopback model and owner settings that widen the tool set (`defaultTools`, a
 * global extension that registers and activates a tool, an MCP server, a
 * skill, context files): the request carried no tools and only this system
 * prompt, no extension or MCP server started, and the agent directory was left
 * as it was. Without these options the same settings offered three tools.
 */
export const PI_TITLE_ARGS: readonly string[] = [
  "--no-session", "--no-tools", "--no-extensions", "--no-mcp", "--no-skills",
  "--no-prompt-templates", "--no-context-files", "--no-approve",
];
const SYSTEM = "You write a short title for a conversation from the excerpts you are given. You have no tools. Answer with the requested JSON only.";
/** The process is new each time; the caller's own deadline is the shorter one. */
const STARTUP_TIMEOUT_MS = 10_000;
const COMMAND_TIMEOUT_MS = 5_000;

/** `unsupported`: this process or model can never write a title, so asking again will not help. */
export class PiTitleError extends Error {
  constructor(message: "unsupported" | "failed") { super(message); this.name = "PiTitleError"; }
}

export interface PiTitleOptions {
  launch: PiLaunchSpec;
  cwd: string;
  env: NodeJS.ProcessEnv;
  /** The conversation's model. Absent: the model a new Pi process starts with. */
  model?: { provider: string; modelId: string };
  signal?: AbortSignal;
  spawnFn?: PiSpawn;
  killProcessTreeFn?: (pid: number | undefined) => void | Promise<void>;
}
export interface PiTitleProcess {
  /** One question, one answer. A second call is refused. */
  ask(text: string, signal: AbortSignal): Promise<{ text: string; usage?: AdapterUsage }>;
  /** Ends the process, whatever it is doing. Idempotent. */
  dispose(): Promise<void>;
}

type End = Extract<PiSessionEvent, { type: "agent_end" }> | "tool" | "retry";
const toolEvent = (event: PiSessionEvent): boolean =>
  event.type === "tool_execution_start" || event.type === "tool_execution_update" || event.type === "tool_execution_end" ||
  event.type === "bash_execution_update" ||
  (event.type === "message_update" && /^toolcall_/.test(event.assistantMessageEvent.type)) ||
  (event.type === "turn_end" && event.toolResults.length > 0);
const failure = (error: unknown) => error instanceof PiTitleError ? error : new PiTitleError("failed");

/**
 * Starts the process and proves it is bare before any excerpt is written to
 * it. The model has not been asked anything when this returns.
 */
export async function openPiTitle(options: PiTitleOptions): Promise<PiTitleProcess> {
  options.signal?.throwIfAborted();
  let settle!: (end: End) => void;
  const settled = new Promise<End>(resolve => { settle = resolve; });
  let client: PiRpcClient | undefined, disposal: Promise<void> | undefined, asked = false;
  // Every model reply of this process, as Pi reports each one when it ends.
  const replies: PiAssistantMessage[] = [];
  const stop = () => client?.terminate();
  // The caller may wait for the process to be gone, so the orderly stop is bounded and awaited.
  const dispose = () => disposal ??= (async () => { await client?.close({ graceMs: 300 }).catch(() => {}); })();
  try {
    client = await PiRpcClient.start({
      launch: options.launch, cwd: options.cwd, env: options.env,
      args: [...PI_TITLE_ARGS, "--system-prompt", SYSTEM],
      startupTimeoutMs: STARTUP_TIMEOUT_MS,
      ...(options.signal ? { signal: options.signal } : {}),
      ...(options.spawnFn ? { spawnFn: options.spawnFn } : {}),
      ...(options.killProcessTreeFn ? { killProcessTreeFn: options.killProcessTreeFn } : {}),
      onSpawned: started => { client = started; },
      // Nothing may be loaded that could ask; a dialog that still appears consents to nothing.
      onExtensionUi: (request, peer) => {
        if (request.method === "select" || request.method === "confirm" || request.method === "input" || request.method === "editor") {
          peer.respondExtensionUi({ type: "extension_ui_response", id: request.id, cancelled: true });
        }
      },
      onEvent: event => {
        // No tool exists in this process. Anything that looks like one ends it at once.
        if (toolEvent(event)) { settle("tool"); stop(); return; }
        // One attempt only: a retry would outlive the caller's deadline.
        if (event.type === "auto_retry_start") { settle("retry"); stop(); return; }
        if (event.type === "message_end" && isPiAssistantMessage(event.message)) replies.push(event.message);
        if (event.type === "agent_end") settle(event);
      },
    });
    const request = { signal: options.signal, timeoutMs: COMMAND_TIMEOUT_MS };
    // The process's own account that nothing extra was loaded: with extensions, MCP,
    // skills and prompt templates off, Pi has no command to list.
    const { commands } = await client.request({ type: "get_commands" }, request);
    if (!Array.isArray(commands) || commands.length) throw new PiTitleError("unsupported");
    if (options.model) {
      // Extensions are off, so a model that only an extension provides is not there.
      // Over RPC this selects the model for this process alone; Pi's settings file is not written.
      await client.request({ type: "set_model", ...options.model }, request).catch(error => {
        throw error instanceof PiRpcCommandError ? new PiTitleError("unsupported") : error;
      });
    }
    await client.request({ type: "set_thinking_level", level: "off" }, request);
    options.signal?.throwIfAborted();
  } catch (error) {
    stop();
    await dispose();
    if (options.signal?.aborted) throw options.signal.reason instanceof Error ? options.signal.reason : new Error("Aborted");
    throw failure(error);
  }
  const peer = client;
  return {
    dispose,
    async ask(text, signal) {
      if (asked || disposal) throw new PiTitleError("failed");
      asked = true;
      signal.throwIfAborted();
      signal.addEventListener("abort", stop, { once: true });
      let usage: AdapterUsage | undefined;
      try {
        const exited = peer.exited.then(() => { throw new PiTitleError("failed"); });
        exited.catch(() => {});
        await peer.request({ type: "prompt", message: text }, { signal });
        const end = await Promise.race([settled, exited]).finally(() => {
          // Whatever the model was paid for is reported, also when the answer is then refused.
          for (const reply of replies) usage = addPiUsage(usage, reply.usage);
        });
        if (end === "tool" || end === "retry") throw new PiTitleError("failed");
        signal.throwIfAborted();
        const last = replies.at(-1);
        if (end.willRetry || replies.length !== 1 || !last || last.stopReason !== "stop" ||
            last.content.some(part => part.type === "toolCall")) throw new PiTitleError("failed");
        return { text: piMessageText(last), ...(usage ? { usage } : {}) };
      } catch (error) {
        stop();
        throw withFailedTurnUsage(signal.aborted ? (signal.reason instanceof Error ? signal.reason : new Error("Aborted")) : failure(error), usage);
      } finally {
        signal.removeEventListener("abort", stop);
      }
    },
  };
}
