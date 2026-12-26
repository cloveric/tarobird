import { methods, type ClientConnection, type PromptResponse, type SessionNotification } from "@agentclientprotocol/sdk/unstable";
import { SIDE_TOOL_INSTRUCTIONS } from "./side-instructions.js";
import { spawnEngine } from "../runtime/engine-process.js";
import { withFailedTurnUsage, type AdapterUsage, type EngineSideSession } from "./adapter.js";

const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export interface SideConnection {
  connection: ClientConnection;
  call<T>(request: () => Promise<T>, timeoutMs?: number): Promise<T>;
  opened: Set<string>;
}

interface SideOptions {
  source: string;
  workspace: string;
  openSignal?: AbortSignal;
  connect<T>(signal: AbortSignal, run: (native: SideConnection) => Promise<T>, update?: (event: SessionNotification) => void): Promise<T>;
  sameWorkspace(cwd: string): Promise<boolean>;
  usage(result: PromptResponse, configOptions?: unknown): AdapterUsage | undefined;
  clean(args: string[]): Promise<string>;
}

export function agyCleanupCommand(executable: string, cwd: string, env: NodeJS.ProcessEnv, args: string[]): Promise<string> {
  return new Promise((resolve, reject) => {
    const child = spawnEngine(executable, ["conversations", "clean", ...args], {
      env, cwd, windowsHide: true, stdio: ["ignore", "pipe", args[0] === "--help" ? "pipe" : "ignore"], timeout: 5_000, killSignal: "SIGKILL",
    });
    let output = "";
    for (const stream of [child.stdout, child.stderr]) stream?.setEncoding("utf8").on("data", (chunk: string) => {
      if (output.length < 32_768) output += chunk;
    });
    const failed = () => reject(new Error("Antigravity side history operation failed"));
    child.once("error", failed);
    child.once("close", code => code === 0 && output.length < 32_768 ? resolve(output) : failed());
  });
}

// Never allow an empty filter, abbreviated id, or a match on a title to
// authorize removal. Each deletion is checked against the CLI's own preview.
async function removeFork(clean: SideOptions["clean"], id: string): Promise<void> {
  if (!uuid.test(id)) throw new Error("invalid side id");
  const preview = await clean(["--dry-run", id]);
  const rows = preview.split(/\r?\n/).map(line => line.trim().split(/\s+/)[0]).filter(value => uuid.test(value));
  if (!/^Matched 1 conversation\(s\) to delete\b/.test(preview) || rows.length !== 1 || rows[0] !== id) {
    throw new Error("Unable to verify Antigravity side history");
  }
  await clean(["--yes", id]);
}

async function fork(o: SideOptions, native: SideConnection): Promise<string> {
  const agent = native.connection.agent;
  // The native list can include unrelated folders. Reject a recycled session
  // anywhere in the account, even when it is not the current parent.
  const previous = new Set<string>();
  let found = false;
  let cursor: string | undefined;
  for (let page = 0; page < 20; page++) {
    o.openSignal?.throwIfAborted();
    const listed = await native.call(() => agent.request(methods.agent.session.list, cursor ? { cursor } : {}));
    for (const session of listed.sessions) {
      previous.add(session.sessionId.toLowerCase());
      if (session.sessionId === o.source) found = await o.sameWorkspace(session.cwd);
    }
    cursor = listed.nextCursor ?? undefined;
    if (!cursor) break;
  }
  if (cursor || !found) throw new Error("no_main_session");
  o.openSignal?.throwIfAborted();
  // Once submitted, collect the reply even if the user closes the panel, so
  // the temporary id is not lost. Never load or close the source.
  const result = await native.call(() => agent.request(methods.agent.session.fork, {
    sessionId: o.source, cwd: o.workspace, mcpServers: [],
  }));
  const id = result.sessionId;
  if (typeof id !== "string" || !uuid.test(id) || previous.has(id.toLowerCase())) throw new Error("invalid side id");
  native.opened.add(id);
  return id;
}

export async function openAgySide(o: SideOptions): Promise<EngineSideSession> {
  if (!uuid.test(o.source)) throw new Error("no_main_session");
  o.openSignal?.throwIfAborted();
  const help = await o.clean(["--help"]);
  if (!help.includes("--dry-run") || !help.includes("--yes") || !help.includes("[id...]")) throw new Error("unsupported");
  o.openSignal?.throwIfAborted();
  const lifetime = new AbortController();
  let owned: string | undefined;
  let id: string;
  try {
    id = await o.connect(lifetime.signal, async native => owned = await fork(o, native));
    o.openSignal?.throwIfAborted();
  } catch (error) {
    if (owned) await removeFork(o.clean, owned);
    throw error;
  }

  let active: ReturnType<EngineSideSession["send"]> | undefined;
  let closing: Promise<void> | undefined;
  return {
    nativeId: id,
    send(input) {
      if (active || lifetime.signal.aborted || input.attachments?.length) return Promise.reject(new Error(active ? "busy" : "unsupported"));
      const signal = AbortSignal.any([lifetime.signal, input.abortSignal]);
      let answering = false, text = "", configOptions: unknown;
      // One helper per question isolates cancellation, crashes and late events.
      // Only the native fork persists across follow-ups.
      active = o.connect(signal, async native => {
        const agent = native.connection.agent;
        signal.throwIfAborted();
        const loaded = await native.call(() => agent.request(methods.agent.session.resume, { sessionId: id, cwd: o.workspace, mcpServers: [] }));
        if ("sessionId" in loaded && loaded.sessionId !== id) throw new Error("invalid side id");
        native.opened.add(id);
        configOptions = loaded.configOptions;
        await native.call(() => agent.request(methods.agent.session.setMode, { sessionId: id, modeId: "plan" }));
        signal.throwIfAborted();
        const cancel = () => { void agent.notify(methods.agent.session.cancel, { sessionId: id }).catch(() => undefined); };
        signal.addEventListener("abort", cancel, { once: true });
        answering = true;
        try {
          // The shared inherited-tools prompt also allows operations. AGY's
          // native /btw narrows that to answering and inspecting the project.
          const guidance = input.turnInstructions?.replace(SIDE_TOOL_INSTRUCTIONS, "");
          const prompt = [guidance, "This is a temporary /btw question. Parent history is context only. Do not continue parent tasks. Only inspect or search. Do not edit files, run commands, change external state or execute tasks.", input.text].filter(Boolean).join("\n\n");
          const result = await native.call(() => agent.request(methods.agent.session.prompt, { sessionId: id, prompt: [{ type: "text", text: prompt }] }), 0);
          const usage = o.usage(result, configOptions);
          if (signal.aborted) throw withFailedTurnUsage(signal.reason, usage);
          if (result.stopReason !== "end_turn" || !text.trim()) throw withFailedTurnUsage(new Error("Antigravity side answer incomplete"), usage);
          return { text, sessionId: id, usage };
        } finally {
          answering = false;
          signal.removeEventListener("abort", cancel);
        }
      }, ({ sessionId, update }) => {
        if (sessionId !== id || signal.aborted) return;
        if (update.sessionUpdate === "config_option_update") {
          // A model change while the prompt is running makes the price ambiguous.
          configOptions = answering ? undefined : update.configOptions;
        }
        if (!answering || update.sessionUpdate !== "agent_message_chunk" || update.content.type !== "text") return;
        text += update.content.text;
        void input.onEngineEvent({ type: "assistant_text", delta: true, text: update.content.text });
      }).finally(() => { active = undefined; });
      return active;
    },
    dispose() {
      return closing ??= (async () => {
        lifetime.abort();
        await active?.catch(() => undefined);
        await removeFork(o.clean, id);
      })();
    },
  };
}
