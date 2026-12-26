import { spawn, type ChildProcess } from "node:child_process";
import { StringDecoder } from "node:string_decoder";
import type { CustomAgentCapabilities } from "../client-protocol/custom-agents.js";
import {
  SUPPORTED_ACP_PROTOCOL_VERSION,
  createUtf8LineDecoder,
  isValidAcpJsonRpcResponse,
  parseAcpInitializeCapabilities,
} from "../runtime/custom-acp-agents.js";
import { resolveEngineExecutable } from "../runtime/engine-process.js";
import { readValidatedConfigFile } from "../state/instance-config.js";
import { resolveApprovalModeForEngine, type ApprovalMode } from "../state/approval-mode.js";
import { hostT } from "../locales/index.js";
import type { Locale } from "../runtime/locale.js";
import { acpToolChanges, extractDiffsFromContent, extractLocationPath, extractTextFromContent, type AcpToolReceipt } from "./acp-tool-content.js";
import { EngineChildren } from "./engine-children.js";
import { killProcessTree } from "./process-tree.js";
import { prependPrivateTurnInstructions } from "./turn-instructions.js";
import {
  EngineStartError,
  EngineTurnCancelledError,
  lastErrorLine,
  type CodexAdapter,
  type CodexAdapterResponse,
  type CodexSessionHandle,
  type CodexUserMessageInput,
  type EngineApprovalDecision,
  type EngineApprovalRequest,
  type EngineStreamEvent,
  withFailedTurnUsage,
  type AdapterUsage,
} from "./adapter.js";
import { readAcpUsage } from "./adapter-usage.js";
import { ENGINE_DEFAULT_TURN_TIMEOUT_MS, formatTimeoutMinutes } from "./engine-timeouts.js";

export type CustomAcpAgentRuntimeSpec = {
  id: string;
  name: string;
  executable: string;
  args: string[];
  cwd?: string;
  capabilities?: CustomAgentCapabilities | null;
};

const INITIALIZE_TIMEOUT_MS = 15_000;

type PendingRpc = {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  timer?: ReturnType<typeof setTimeout>;
};

type ActiveTurn = {
  acpSessionId: string;
  text: string;
  onProgress?: (partialText: string) => void;
  onEngineEvent?: (event: EngineStreamEvent) => void | Promise<void>;
  onApprovalRequest?: (request: EngineApprovalRequest) => Promise<EngineApprovalDecision>;
  approvalMode: ApprovalMode;
  abortSignal?: AbortSignal;
  /** The session's cost before this turn; unknown for a session that this process did not start. */
  costBefore?: number;
  latestCost?: number;
  locale?: Locale;
  /** The owner has declined an action. */
  declined?: boolean;
  /** Running tool calls; their parts come with different updates. */
  tools: Map<string, ToolCall>;
};

/** `announced`: the input it was last shown with, as JSON. */
type ToolCall = AcpToolReceipt & { kind?: string; announced?: string };

export class AcpRpcError extends Error {
  readonly code?: number;
  readonly data?: unknown;
  readonly isTimeout: boolean;

  constructor(message: string, options: { code?: number; data?: unknown; isTimeout?: boolean } = {}) {
    super(message);
    this.name = "AcpRpcError";
    this.code = options.code;
    this.data = options.data;
    this.isTimeout = options.isTimeout === true;
  }
}

function noteToolUpdate(tool: ToolCall, update: Record<string, unknown>): void {
  const told = (key: "name" | "title" | "kind") => (typeof update[key] === "string" && update[key].trim()) || undefined;
  tool.name = told("name") ?? tool.name ?? told("title") ?? told("kind") ?? "tool";
  tool.kind = told("kind") ?? tool.kind;
  if (update.rawInput !== undefined) tool.rawInput = update.rawInput;
  if (typeof update.status === "string") tool.status = update.status;
  tool.locationPath = extractLocationPath(update.locations) ?? tool.locationPath;
  tool.output = extractTextFromContent(update.content) || tool.output;
  const diffs = extractDiffsFromContent(update.content, tool.locationPath);
  if (diffs.length > 0) tool.diffs = diffs;
}

function isUnrecoverableMissingSessionError(error: unknown, sessionId: string): boolean {
  if (!(error instanceof AcpRpcError)) return false;
  if (error.isTimeout) return false;
  // Standard JSON-RPC errors (-32700..-32603) and ACP auth (-32000) / request-cancelled (-32800)
  // MUST preserve the bound session rather than silently rebinding to a fresh session.
  if (
    error.code === -32700
    || error.code === -32600
    || error.code === -32601
    || error.code === -32602
    || error.code === -32603
    || error.code === -32000
    || error.code === -32800
  ) {
    return false;
  }
  const msg = error.message || "";
  if (/\b(cancel(?:led|ed)?|abort(?:ed)?|unauthori[sz]ed|unauthenticated|forbidden|auth|token|timeout|timed\s+out|unavailable|storage|database|busy|temporary|transient|rate\s*limit|internal\s+error|method\s+not\s+found|file\s+not\s+found|path\s+not\s+found|directory\s+not\s+found|enoent)\b/i.test(msg)) {
    return false;
  }
  if (error.data && typeof error.data === "object" && !Array.isArray(error.data)) {
    const rec = error.data as Record<string, unknown>;
    // If error.data identifies a DIFFERENT session/resource ID, never rebind the requested session!
    const dataSessionIds = [rec.sessionId, rec.session_id, rec.resourceId]
      .filter((v): v is string => typeof v === "string" && v.trim().length > 0)
      .map((v) => v.trim());
    if (dataSessionIds.some((id) => id !== sessionId)) {
      return false;
    }
    if (typeof rec.uri === "string" && rec.uri.startsWith("session://") && rec.uri !== `session://${sessionId}`) {
      return false;
    }
    // If error.data points to a missing filesystem path/file/cwd rather than a session, preserve the bound session!
    const hasNonSessionPath = ["path", "file", "filePath", "cwd", "dir", "directory"].some(
      (key) => typeof rec[key] === "string" && String(rec[key]).trim().length > 0,
    );
    if (hasNonSessionPath) return false;
    if (typeof rec.uri === "string" && (rec.uri.startsWith("file://") || rec.uri.startsWith("/"))) {
      return false;
    }
    if (typeof rec.resourceType === "string" && rec.resourceType.toLowerCase() !== "session") {
      return false;
    }
    if (typeof rec.resource === "string" && rec.resource.toLowerCase() !== "session" && rec.resource !== sessionId) {
      return false;
    }
    // Only treat -32002 (Resource not found) with matching session identity/type as missing session.
    if (
      error.code === -32002
      && (
        rec.sessionId === sessionId
        || rec.session_id === sessionId
        || rec.resourceId === sessionId
        || rec.uri === sessionId
        || rec.uri === `session://${sessionId}`
        || (dataSessionIds.length === 0 && (rec.resourceType === "session" || rec.resource === "session"))
      )
    ) {
      return true;
    }
  }
  // Never match bare "not found" (which conflates file/method/resource errors); require explicit session wording.
  return /\b(session\s+not\s+found|unknown\s+session|no\s+such\s+session|session\s+does\s+not\s+exist|session\s+expired|missing\s+session)\b/i.test(msg);
}

/**
 * Host-local generic ACP stdio adapter (#339).
 * Speaks JSON-RPC 2.0 NDJSON over stdio (`initialize`, `session/new`,
 * `session/load`, `session/prompt`, `session/update`, `session/cancel`,
 * `session/request_permission`) without requiring a built-in engine adapter.
 */
export class CustomAcpAdapter implements CodexAdapter {
  private child: ChildProcess | null = null;
  private children?: EngineChildren;
  private stdoutDecoder = createUtf8LineDecoder();
  private stderrDecoder = new StringDecoder("utf8");
  private stderrTail = "";
  private nextRpcId = 1;
  private readonly pendingRpcs = new Map<number, PendingRpc>();
  private initialized: Promise<CustomAgentCapabilities> | null = null;
  private liveCapabilities: CustomAgentCapabilities | null = null;
  private readonly liveSessions = new Map<string, string>();
  /** The latest cumulative USD cost per ACP session, as the running agent process reported it. */
  private readonly sessionCosts = new Map<string, number>();
  private readonly appliedSessionModels = new Map<string, string>();
  private readonly activeTurns = new Map<string, ActiveTurn>();
  private destroyed = false;

  constructor(
    private readonly agent: CustomAcpAgentRuntimeSpec,
    private readonly options: {
      childEnv?: NodeJS.ProcessEnv;
      configPath?: string;
      workspacePath?: string;
      turnTimeoutMs?: number;
    } = {},
  ) {
    this.liveCapabilities = agent.capabilities ?? null;
  }

  async createSession(chatId: number): Promise<CodexSessionHandle> {
    return { sessionId: `tarobot-${chatId}` };
  }

  private resolveEnv(): NodeJS.ProcessEnv {
    return this.options.childEnv ?? process.env;
  }

  private async loadTurnConfig(): Promise<{ approvalMode: ApprovalMode; model?: string }> {
    if (!this.options.configPath) return { approvalMode: "normal" };
    try {
      const cfg = await readValidatedConfigFile(this.options.configPath, { forExecution: true });
      return { approvalMode: resolveApprovalModeForEngine("custom-acp", cfg.approvalMode), model: typeof cfg.model === "string" ? cfg.model : undefined };
    } catch {
      return { approvalMode: "normal" };
    }
  }

  private sendRaw(payload: Record<string, unknown>): void {
    const child = this.child;
    if (!child || !child.stdin || child.killed) {
      throw new Error(`Custom ACP agent "${this.agent.name}" is not running.`);
    }
    child.stdin.write(JSON.stringify(payload) + "\n");
  }

  private sendRpc(method: string, params: Record<string, unknown>, timeoutMs: number | null): Promise<unknown> {
    const id = this.nextRpcId++;
    return new Promise((resolve, reject) => {
      let timer: ReturnType<typeof setTimeout> | undefined;
      if (timeoutMs !== null && timeoutMs > 0) {
        timer = setTimeout(() => {
          this.pendingRpcs.delete(id);
          reject(new AcpRpcError(`Custom ACP agent "${this.agent.name}" timed out on ${method}.`, { isTimeout: true }));
        }, timeoutMs);
        timer.unref();
      }
      this.pendingRpcs.set(id, { resolve, reject, timer });
      try {
        this.sendRaw({ jsonrpc: "2.0", id, method, params });
      } catch (error) {
        if (timer) clearTimeout(timer);
        this.pendingRpcs.delete(id);
        reject(error instanceof Error ? error : new Error(String(error)));
      }
    });
  }

  private failAllPending(error: Error): void {
    for (const [id, pending] of this.pendingRpcs) {
      if (pending.timer) clearTimeout(pending.timer);
      pending.reject(error);
      this.pendingRpcs.delete(id);
    }
  }

  private resetProcess(): void {
    this.child = null;
    this.initialized = null;
    this.liveCapabilities = null;
    this.stdoutDecoder = createUtf8LineDecoder();
    this.stderrDecoder = new StringDecoder("utf8");
    this.liveSessions.clear();
    this.sessionCosts.clear();
    this.appliedSessionModels.clear();
    this.activeTurns.clear();
  }

  private async ensureReady(cwd: string): Promise<CustomAgentCapabilities> {
    if (this.destroyed) throw new Error("Custom ACP adapter has been closed.");
    if (this.initialized && this.child && !this.child.killed && this.child.exitCode === null) {
      return this.initialized;
    }

    const env = this.resolveEnv();
    const resolved = resolveEngineExecutable(this.agent.executable, env);
    if (!resolved) {
      throw new EngineStartError(`Custom ACP agent "${this.agent.name}" executable not found: ${this.agent.executable}`, this.agent.name, "missing", this.agent.executable);
    }
    const spawnCwd = this.agent.cwd || cwd || this.options.workspacePath || process.cwd();
    const child = spawn(resolved, this.agent.args, {
      stdio: ["pipe", "pipe", "pipe"],
      shell: false,
      env,
      cwd: spawnCwd,
      windowsHide: true,
    });
    this.child = child;
    const children = this.children = new EngineChildren(child.pid);
    this.stdoutDecoder = createUtf8LineDecoder();
    this.stderrDecoder = new StringDecoder("utf8");
    this.stderrTail = "";
    let ready = false;

    // A write to an agent that has just died fails; its exit is what counts.
    child.stdin?.on("error", () => undefined);
    child.stderr?.on("data", (chunk: Buffer | string) => {
      const decoded = typeof chunk === "string" ? chunk : this.stderrDecoder.write(chunk);
      this.stderrTail = (this.stderrTail + decoded).slice(-2048);
    });
    child.stderr?.on("end", () => {
      const tail = this.stderrDecoder.end();
      if (tail) this.stderrTail = (this.stderrTail + tail).slice(-2048);
    });
    child.stdout?.on("data", (chunk: Buffer | string) => {
      this.handleStdoutLines(this.stdoutDecoder.push(chunk));
    });
    child.stdout?.on("end", () => {
      this.handleStdoutLines(this.stdoutDecoder.flush());
    });
    child.once("error", (error) => {
      const err = new EngineStartError(`Custom ACP agent "${this.agent.name}" failed to start: ${error.message}`, this.agent.name, "failed", error.message);
      this.failAllPending(err);
      if (this.child === child) this.resetProcess();
    });
    // Whoever ends the agent on purpose has let go of it before.
    child.once("exit", (code) => { void children.end(this.child === child && code !== 0); });
    child.once("close", (code, signal) => {
      const tail = this.stderrTail.trim() ? ` (${this.stderrTail.trim().slice(-240)})` : "";
      const message = `Custom ACP agent "${this.agent.name}" exited (code=${code ?? "null"}, signal=${signal ?? "null"})${tail}`;
      const err = ready ? new Error(message) : new EngineStartError(message, this.agent.name, "failed", lastErrorLine(this.stderrTail));
      this.failAllPending(err);
      if (this.child === child) this.resetProcess();
    });

    this.initialized = this.sendRpc("initialize", {
      protocolVersion: SUPPORTED_ACP_PROTOCOL_VERSION,
      clientCapabilities: { fs: { readTextFile: false, writeTextFile: false }, terminal: false },
      clientInfo: { name: "tarobird", version: "1.7.0" },
    }, INITIALIZE_TIMEOUT_MS).then((res) => {
      if (!res || typeof res !== "object" || Array.isArray(res)) {
        throw new Error(`Custom ACP agent "${this.agent.name}" returned an invalid initialize response.`);
      }
      const caps = parseAcpInitializeCapabilities(res as Record<string, unknown>);
      if (!caps) {
        throw new Error(`Custom ACP agent "${this.agent.name}" returned an unsupported ACP protocolVersion (only ACP v${SUPPORTED_ACP_PROTOCOL_VERSION} is supported).`);
      }
      this.liveCapabilities = caps;
      ready = true;
      return caps;
    }).catch((error) => {
      if (this.child === child) this.resetProcess();
      if (child.pid) void killProcessTree(child.pid, { graceMs: 150 }).catch(() => undefined);
      if (!(error instanceof AcpRpcError)) throw error;
      throw error.isTimeout
        ? new EngineStartError(error.message, this.agent.name, "silent", String(INITIALIZE_TIMEOUT_MS / 1000))
        : new EngineStartError(error.message, this.agent.name, "failed", error.message);
    });

    return this.initialized;
  }

  private handleStdoutLines(lines: string[]): void {
    for (const line of lines) {
      let msg: Record<string, unknown>;
      try {
        const parsed = JSON.parse(line);
        if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) continue;
        msg = parsed as Record<string, unknown>;
      } catch {
        continue;
      }

      // Response to one of our outgoing RPC calls
      if (typeof msg.id === "number" && !("method" in msg)) {
        const pending = this.pendingRpcs.get(msg.id);
        if (!pending) continue;
        this.pendingRpcs.delete(msg.id);
        if (pending.timer) clearTimeout(pending.timer);
        if (!isValidAcpJsonRpcResponse(msg)) {
          pending.reject(new AcpRpcError(`Custom ACP agent "${this.agent.name}" returned an invalid JSON-RPC 2.0 response envelope (must contain either result or a valid error).`));
          continue;
        }
        if ("error" in msg) {
          const errRec = msg.error as Record<string, unknown>;
          const errMsg = String(errRec.message);
          const code = errRec.code as number;
          pending.reject(new AcpRpcError(errMsg, { code, data: errRec.data }));
        } else {
          pending.resolve(msg.result);
        }
        continue;
      }

      if (msg.jsonrpc !== "2.0") continue;

      // Inbound server-initiated request (e.g. session/request_permission)
      if ("id" in msg && typeof msg.method === "string") {
        void this.handleInboundRequest(msg.id as string | number, msg.method, (msg.params ?? {}) as Record<string, unknown>);
        continue;
      }

      // Notification (e.g. session/update)
      if (typeof msg.method === "string") {
        this.handleNotification(msg.method, (msg.params ?? {}) as Record<string, unknown>);
      }
    }
  }

  private handleNotification(method: string, params: Record<string, unknown>): void {
    if (method !== "session/update") return;
    const sessionId = typeof params.sessionId === "string" ? params.sessionId : "";
    const update = (params.update && typeof params.update === "object" ? params.update : {}) as Record<string, unknown>;
    const kind = typeof update.sessionUpdate === "string" ? update.sessionUpdate : "";
    if (kind === "usage_update") {
      const cost = update.cost as { amount?: unknown; currency?: unknown } | undefined;
      if (typeof cost?.amount === "number" && Number.isFinite(cost.amount) && cost.amount >= 0 && cost.currency === "USD") {
        const high = Math.max(this.sessionCosts.get(sessionId) ?? 0, cost.amount);
        this.sessionCosts.set(sessionId, high);
        const turn = this.activeTurns.get(sessionId);
        if (turn) {
          turn.costBefore ??= high;
          turn.latestCost = high;
        }
      }
      return;
    }
    const turn = this.activeTurns.get(sessionId);
    if (!turn) return;

    const extractText = (): string => {
      if (typeof update.text === "string") return update.text;
      const content = update.content;
      if (content && typeof content === "object" && typeof (content as Record<string, unknown>).text === "string") {
        return String((content as Record<string, unknown>).text);
      }
      if (Array.isArray(content)) {
        return content
          .map((block) => (block && typeof block === "object" && typeof (block as Record<string, unknown>).text === "string"
            ? String((block as Record<string, unknown>).text)
            : ""))
          .join("");
      }
      return "";
    };

    const toolId = typeof update.toolCallId === "string" ? update.toolCallId : "";
    const tool = turn.tools.get(toolId) ?? {};
    const status = typeof update.status === "string" ? update.status : "";
    const ended = status === "completed" || status === "failed";
    if (kind === "tool_call" || kind === "tool_call_update") {
      const before = tool.status ?? "pending";
      noteToolUpdate(tool, update);
      turn.tools.set(toolId, tool);
      const moved = (tool.status ?? "pending") !== before;
      if (ended) this.children?.finished(`${sessionId}/${toolId}`);
      else if (kind === "tool_call" || moved) this.commandStarted(sessionId, toolId, tool);
      // An agent may begin with a stub and send the input later: the call is shown again with it.
      const input = tool.rawInput ?? update.locations;
      if (kind === "tool_call" || input != null && tool.announced !== undefined && (moved || tool.announced === "{}") && JSON.stringify(input) !== tool.announced) {
        tool.announced = JSON.stringify(input ?? {});
        void turn.onEngineEvent?.({
          type: "tool_use",
          toolName: tool.name!,
          toolInput: input ?? {},
          toolUseId: typeof update.toolCallId === "string" ? update.toolCallId : undefined,
          sessionId,
        });
      }
    }

    if (kind === "agent_message_chunk") {
      const delta = extractText();
      if (delta) {
        turn.text += delta;
        turn.onProgress?.(turn.text);
        void turn.onEngineEvent?.({ type: "assistant_text", text: delta, delta: true, sessionId });
      }
    } else if (kind === "agent_thought_chunk") {
      const thought = extractText();
      if (thought) {
        void turn.onEngineEvent?.({ type: "thinking", text: thought, delta: true, sessionId });
      }
    } else if (kind === "tool_call_update" && ended) {
      const raw = update.rawOutput;
      const rawText = typeof raw === "string" ? raw : (raw as { output?: unknown } | null | undefined)?.output;
      // `content` is what an agent shows of a result, `rawOutput` is its own record of it.
      const output = extractTextFromContent(update.content) || extractText()
        || (typeof rawText === "string" ? rawText : tool.output || (raw == null ? "" : JSON.stringify(raw)));
      const changes = status === "completed" ? acpToolChanges(tool) : [];
      turn.tools.delete(toolId);
      void turn.onEngineEvent?.({
        type: "tool_result",
        toolName: tool.name!,
        toolUseId: typeof update.toolCallId === "string" ? update.toolCallId : undefined,
        output: output || status,
        isError: status === "failed",
        ...(changes.length > 0 ? { changes } : {}),
        sessionId,
      });
    }
  }

  /** The agent runs a tool, or may run it now. Only a shell command leaves a process behind. */
  private commandStarted(sessionId: string, toolId: string, tool: { kind?: unknown; rawInput?: unknown }): void {
    const input = (tool.rawInput ?? {}) as Record<string, unknown>;
    if (tool.kind !== "execute" && typeof input.command !== "string") return;
    this.children?.started(`${sessionId}/${toolId}`, input.background === true || input.run_in_background === true);
  }

  private async handleInboundRequest(id: string | number, method: string, params: Record<string, unknown>): Promise<void> {
    if (method !== "session/request_permission") {
      try {
        this.sendRaw({ jsonrpc: "2.0", id, error: { code: -32601, message: `Unsupported client method: ${method}` } });
      } catch {}
      return;
    }

    const sessionId = typeof params.sessionId === "string" ? params.sessionId : "";
    const turn = this.activeTurns.get(sessionId);
    const options = Array.isArray(params.options)
      ? params.options.filter((o): o is Record<string, unknown> => Boolean(o && typeof o === "object"))
      : [];
    // Strict exact-kind lookup: never widen an owner's one-time approval to
    // allow_always and never fall back to unknown option kinds.
    const validKindOptions = (kind: string): Record<string, unknown>[] =>
      options.filter((opt) => opt.kind === kind && typeof opt.optionId === "string" && opt.optionId.length > 0);
    const allowOnceOptions = validKindOptions("allow_once");
    const allowAlwaysOptions = validKindOptions("allow_always");
    const rejectOnceOptions = validKindOptions("reject_once");
    const rejectAlwaysOptions = validKindOptions("reject_always");
    const allowOnceId = allowOnceOptions[0]?.optionId as string | undefined;
    // Only expose persistent `allow_always` when the Agent offers ONE unambiguous
    // persistent option with a non-empty descriptive name so the approval card
    // can show the exact option name and scope. If multiple persistent options
    // exist or no name is provided, omit the persistent option instead of
    // silently picking the first one (#339).
    const uniqueAllowAlways = allowAlwaysOptions.length === 1
      && typeof allowAlwaysOptions[0]?.name === "string"
      && String(allowAlwaysOptions[0].name).trim().length > 0
      ? allowAlwaysOptions[0]
      : undefined;
    const allowAlwaysId = uniqueAllowAlways?.optionId as string | undefined;
    const rejectOnceId = rejectOnceOptions[0]?.optionId as string | undefined;
    const rejectAlwaysId = rejectAlwaysOptions[0]?.optionId as string | undefined;
    const denyOutcome = (): Record<string, unknown> => {
      const rejectId = rejectOnceId ?? rejectAlwaysId;
      return rejectId ? { outcome: "selected", optionId: rejectId } : { outcome: "cancelled" };
    };

    const toolCall = (params.toolCall && typeof params.toolCall === "object" ? params.toolCall : {}) as Record<string, unknown>;
    let outcome: Record<string, unknown>;
    if (!turn) {
      outcome = denyOutcome();
    } else if (turn.approvalMode === "bypass") {
      const bypassId = allowOnceId ?? (allowAlwaysOptions[0]?.optionId as string | undefined);
      outcome = bypassId ? { outcome: "selected", optionId: bypassId } : { outcome: "cancelled" };
    } else if (turn.onApprovalRequest) {
      const approvalScopes: EngineApprovalRequest["approvalScopes"] = {
        ...(allowOnceId ? { once: "once" as const } : {}),
        ...(allowAlwaysId ? { session: "always" as const } : {}),
      };
      if (!allowOnceId && !allowAlwaysId) {
        // No unambiguous positive ACP option kind was offered: fail closed without presenting a misleading approval card.
        outcome = denyOutcome();
      } else {
        const toolName = typeof toolCall.title === "string" && toolCall.title.trim()
          ? toolCall.title.trim()
          : typeof toolCall.kind === "string" ? toolCall.kind : this.agent.name;
        const baseInput = toolCall.rawInput ?? toolCall;
        // Surface the exact Agent-provided persistent option name & scope inside
        // toolInput (rendered verbatim on the approval card) so the owner always
        // sees what ACP `allow_always` actually grants before approving.
        const toolInput = uniqueAllowAlways
          ? {
              ...(baseInput && typeof baseInput === "object" && !Array.isArray(baseInput)
                ? (baseInput as Record<string, unknown>)
                : { input: baseInput }),
              acpPersistentPermission: {
                optionId: allowAlwaysId,
                name: String(uniqueAllowAlways.name).trim(),
                kind: "allow_always",
              },
            }
          : baseInput;
        try {
          const decision = await turn.onApprovalRequest({
            engine: "custom-acp",
            toolName,
            toolInput,
            sessionId,
            abortSignal: turn.abortSignal,
            permissionSuggestions: options,
            approvalScopes,
          });
          if (decision.behavior === "allow") {
            // Owner "session" scope maps ONLY to the unique named ACP allow_always;
            // owner "once" scope MUST ONLY pick allow_once (never escalate to allow_always).
            const selectedAllowId = decision.scope === "session"
              ? (allowAlwaysId ?? allowOnceId)
              : allowOnceId;
            outcome = selectedAllowId
              ? { outcome: "selected", optionId: selectedAllowId }
              : denyOutcome();
          } else {
            turn.declined = true;
            outcome = denyOutcome();
          }
        } catch {
          outcome = { outcome: "cancelled" };
        }
      }
    } else {
      // Fail closed when normal mode has no interactive owner approval handler.
      outcome = denyOutcome();
    }

    if (turn && [...allowOnceOptions, ...allowAlwaysOptions].some((opt) => opt.optionId === outcome.optionId)) {
      const toolId = String(toolCall.toolCallId ?? "");
      this.commandStarted(sessionId, toolId, { ...turn.tools.get(toolId), ...toolCall });
    }
    try {
      this.sendRaw({ jsonrpc: "2.0", id, result: { outcome } });
    } catch {}
  }

  private async resolveAcpSession(sessionId: string, cwd: string, caps: CustomAgentCapabilities): Promise<string> {
    const existing = this.liveSessions.get(sessionId);
    if (existing) return existing;

    const isPlaceholder = !sessionId || sessionId.startsWith("tarobot-") || sessionId.startsWith("telegram-");
    if (!isPlaceholder && caps.loadSession) {
      try {
        await this.sendRpc("session/load", { sessionId, cwd, mcpServers: [] }, 15_000);
        this.liveSessions.set(sessionId, sessionId);
        return sessionId;
      } catch (error) {
        // Only fall back to session/new when the agent explicitly reports that the
        // session itself does not exist; preserve the bound session on -32601,
        // non-session -32002 (e.g. missing path), -32603, storage/auth/timeout errors.
        if (!isUnrecoverableMissingSessionError(error, sessionId)) {
          throw error;
        }
      }
    }

    const created = await this.sendRpc("session/new", { cwd, mcpServers: [] }, 15_000) as Record<string, unknown> | undefined;
    const acpSessionId = created && typeof created.sessionId === "string" && created.sessionId.trim()
      ? created.sessionId.trim()
      : "";
    if (!acpSessionId) {
      throw new Error(`Custom ACP agent "${this.agent.name}" did not return a sessionId from session/new.`);
    }
    this.liveSessions.set(sessionId, acpSessionId);
    this.liveSessions.set(acpSessionId, acpSessionId);
    this.sessionCosts.set(acpSessionId, 0);
    return acpSessionId;
  }

  /** What the agent reported for this turn. Its provider is unknown, so a missing amount is never estimated. */
  private turnUsage(turn: ActiveTurn, response?: Record<string, unknown>): AdapterUsage | undefined {
    const usage = readAcpUsage(response?.usage)?.usage, cost = turn.latestCost;
    // The reported cost is that of the whole session.
    const costUsd = cost !== undefined && turn.costBefore !== undefined && cost > turn.costBefore ? cost - turn.costBefore : undefined;
    return costUsd === undefined ? usage : { inputTokens: 0, outputTokens: 0, ...usage, costUsd };
  }

  async sendUserMessage(sessionId: string, input: CodexUserMessageInput): Promise<CodexAdapterResponse> {
    const cwd = input.workspaceOverride || this.options.workspacePath || this.agent.cwd || process.cwd();
    const caps = await this.ensureReady(cwd);
    const { approvalMode, model } = await this.loadTurnConfig();
    const acpSessionId = await this.resolveAcpSession(sessionId, cwd, caps);
    const desiredModel = (input.committedConfig?.model ?? model ?? "").trim();
    if (desiredModel && caps.modelSelection && this.appliedSessionModels.get(acpSessionId) !== desiredModel) {
      await this.sendRpc("session/set_model", { sessionId: acpSessionId, modelId: desiredModel }, 15_000);
      this.appliedSessionModels.set(acpSessionId, desiredModel);
    }
    await input.onEngineEvent?.({ type: "session", sessionId: acpSessionId });

    const parts: string[] = [];
    if (input.instructions) {
      parts.push(`[System Instructions]\n${input.instructions}\n[End Instructions]`);
    }
    parts.push(prependPrivateTurnInstructions(input.text, input.turnInstructions));
    for (const file of input.files) {
      parts.push(`Attachment: ${file}`);
    }
    const promptText = parts.join("\n");

    const turn: ActiveTurn = {
      acpSessionId,
      text: "",
      onProgress: input.onProgress,
      onEngineEvent: input.onEngineEvent,
      onApprovalRequest: input.onApprovalRequest,
      approvalMode,
      abortSignal: input.abortSignal,
      costBefore: this.sessionCosts.get(acpSessionId),
      locale: input.locale,
      tools: new Map(),
    };
    this.activeTurns.set(acpSessionId, turn);

    let aborted = false;
    const cancel = () => {
      try {
        this.sendRaw({ jsonrpc: "2.0", method: "session/cancel", params: { sessionId: acpSessionId } });
      } catch {}
    };
    const onAbort = () => {
      aborted = true;
      cancel();
    };
    if (input.abortSignal) {
      if (input.abortSignal.aborted) {
        this.activeTurns.delete(acpSessionId);
        throw new EngineTurnCancelledError("Turn cancelled before prompt dispatch.");
      }
      input.abortSignal.addEventListener("abort", onAbort, { once: true });
    }

    try {
      const timeoutMs = input.disableRuntimeTimeout ? null : (this.options.turnTimeoutMs ?? ENGINE_DEFAULT_TURN_TIMEOUT_MS);
      const response = await this.sendRpc("session/prompt", {
        sessionId: acpSessionId,
        prompt: [{ type: "text", text: promptText }],
      }, timeoutMs).catch((error: unknown) => {
        const usage = this.turnUsage(turn);
        if (!(error instanceof AcpRpcError && error.isTimeout)) throw withFailedTurnUsage(error, usage);
        cancel();
        throw withFailedTurnUsage(new Error(`Custom ACP turn timed out after ${formatTimeoutMinutes(timeoutMs!)}`), usage);
      }) as Record<string, unknown> | undefined;

      const usage = this.turnUsage(turn, response);
      if (!aborted && response?.stopReason === "cancelled" && turn.declined) {
        // An agent may end the turn when an action is declined. That is the owner's choice, not a stop.
        const note = hostT(turn.locale ?? "en", "已拒绝执行该操作，{0} 已停止本轮。", this.agent.name);
        return {
          ...(usage ? { usage } : {}),
          text: turn.text.trim() ? `${turn.text.trimEnd()}\n\n${note}` : note,
          sessionId: acpSessionId !== sessionId ? acpSessionId : undefined,
        };
      }
      if (aborted || response?.stopReason === "cancelled") {
        throw withFailedTurnUsage(new EngineTurnCancelledError("Custom ACP turn cancelled."), usage);
      }
      const fallbackText = response && typeof response.text === "string" ? response.text : "";
      const finalText = (turn.text || fallbackText).trim()
        || hostT(turn.locale ?? "en", "{0} 已完成这次请求，没有文字回复。", this.agent.name);
      return {
        text: finalText,
        sessionId: acpSessionId !== sessionId ? acpSessionId : undefined,
        ...(usage ? { usage } : {}),
      };
    } finally {
      input.abortSignal?.removeEventListener("abort", onAbort);
      for (const id of turn.tools.keys()) this.children?.finished(`${acpSessionId}/${id}`);
      if (this.activeTurns.get(acpSessionId) === turn) {
        this.activeTurns.delete(acpSessionId);
      }
    }
  }

  async destroy(): Promise<void> {
    this.destroyed = true;
    const child = this.child;
    this.failAllPending(new Error("Custom ACP adapter destroyed."));
    this.resetProcess();
    if (child?.pid) {
      await killProcessTree(child.pid, { graceMs: 150 }).catch(() => undefined);
    } else {
      try { child?.kill(); } catch {}
    }
  }
}
