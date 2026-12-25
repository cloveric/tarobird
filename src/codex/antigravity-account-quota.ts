import { createHmac } from "node:crypto";
import { StringDecoder } from "node:string_decoder";
import { ENGINE_QUOTA_REFRESH_MS, type QuotaReason } from "../client-protocol/engine-quota.js";
import {
  antigravityQuotaArgs,
  parseAntigravityQuota,
  withAntigravityModelIds,
  QuotaReadError,
  unavailableQuota,
} from "./account-quota.js";
import {
  AdapterQuotaCache,
  type AdapterQuotaScope,
  type EngineQuotaReadOptions,
  type EngineQuotaReadResult,
} from "./adapter-account-quota.js";
import { probeAntigravityLocalServerQuota, type AntigravityLocalProbeDeps } from "./antigravity-local-server.js";
import { applyAntigravityChildEnv } from "./antigravity-acp-support.js";
import { killProcessTree } from "./process-tree.js";

export type AntigravityQuotaSpawnOptions = {
  stdio: ["pipe", "pipe", "pipe"];
  shell?: boolean;
  env?: NodeJS.ProcessEnv;
  cwd?: string;
  windowsHide?: boolean;
};

export type AntigravityQuotaChildLike = {
  pid?: number;
  stdin?: {
    end(chunk?: string): void;
    on?(event: "error", listener: (error: Error) => void): void;
  };
  stdout?: { on(event: "data", listener: (chunk: Buffer | string) => void): void };
  stderr?: { on(event: "data", listener: (chunk: Buffer | string) => void): void };
  kill?: (signal?: string) => void;
  once(event: "error", listener: (error: Error) => void): void;
  once(event: "close", listener: (code: number | null, signal?: NodeJS.Signals | null) => void): void;
};

export type AntigravityQuotaSpawn = (
  command: string,
  args: string[],
  options: AntigravityQuotaSpawnOptions,
) => AntigravityQuotaChildLike;

const MAX_STDOUT_BYTES = 256 * 1024;
const MAX_STDERR_BYTES = 16 * 1024;
const LOGIN_REQUIRED_PATTERN = /Authentication required|Please visit the URL to log in/i;
const UNIFIED_SIGNED_IN = /^Signed in as ([\w.+-]{1,128}@[a-z\d.-]{1,253}\.[a-z]{2,63}) \(Google OAuth\)\.[ \t\r]*$/im;
// A marker can survive a keyring-only account switch. Compare the CLI identity privately.
const unifiedAccounts = new WeakMap<AdapterQuotaCache, { revision: string; fingerprint: string }>();
/** The last model list, for a reading that cannot wait for the next one. */
const lastCatalogs = new WeakMap<AdapterQuotaCache, readonly { id: string; label?: string }[]>();

function supportsUnifiedQuota(versionOutput: string): boolean {
  // Require a stable version known to have login --status. Older binaries
  // could dispatch a positional subcommand as a prompt.
  const version = /^(?:(?:agy|Antigravity CLI) )?v?(\d+)\.(\d+)\.(\d+)(?:\+[\w.-]+)?$/i.exec(versionOutput.trim());
  if (!version) return false;
  const major = Number(version[1]), minor = Number(version[2]), patch = Number(version[3]);
  return [major, minor, patch].every(Number.isSafeInteger)
    && (major > 1 || (major === 1 && (minor > 5 || (minor === 5 && patch >= 30))));
}

const RATE_LIMITED_PATTERN = /429 Too Many Requests|\bRESOURCE_EXHAUSTED\b/i;

type OwnedRead = { abort: AbortController; closed: Promise<void> };
const owned = new WeakMap<AdapterQuotaCache, Set<OwnedRead>>();

export async function cancelOwnedAntigravityQuotaReads(cache: AdapterQuotaCache): Promise<void> {
  const reads = [...(owned.get(cache) ?? [])];
  if (reads.length === 0) return;
  for (const read of reads) read.abort.abort();
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    await Promise.race([
      Promise.all(reads.map(read => read.closed)),
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => reject(new Error("quota_process_close_timeout")), 2000);
      }),
    ]);
  } finally {
    if (timer) clearTimeout(timer);
  }
}

function buildQuotaInvocation(command: string, args: string[]): { command: string; args: string[]; shell?: boolean } {
  const trimmed = command.trim();
  const normalized = trimmed.length >= 2 && trimmed.startsWith("\"") && trimmed.endsWith("\"")
    ? trimmed.slice(1, -1)
    : trimmed;
  if (process.platform === "win32") return { command: normalized, args, shell: false };
  if (/\.(cmd|bat)$/i.test(normalized)) {
    return { command: process.env.ComSpec ?? "cmd.exe", args: ["/d", "/s", "/c", normalized, ...args] };
  }
  if (/\.ps1$/i.test(normalized)) {
    return { command: "pwsh", args: ["-NoProfile", "-File", normalized, ...args] };
  }
  return { command: normalized, args, shell: false };
}

function stopChild(child: AntigravityQuotaChildLike): Promise<void> {
  if (child.pid) return killProcessTree(child.pid, { graceMs: 300 });
  try { child.kill?.("SIGTERM"); } catch { /* already gone */ }
  return Promise.resolve();
}

type RunResult = {
  code: number | null;
  stdout: string;
  stderr: string;
  overflow: boolean;
  loginRequired: boolean;
  didClose: boolean;
  didStop: boolean;
  errorCode?: string;
};

async function runBoundedQuotaCommand(input: {
  executable: string;
  args: string[];
  cwd: string;
  env: NodeJS.ProcessEnv;
  spawn: AntigravityQuotaSpawn;
  signal: AbortSignal;
  detectInteractiveLogin?: boolean;
}): Promise<RunResult> {
  if (input.signal.aborted) {
    return { code: null, stdout: "", stderr: "", overflow: false, loginRequired: false, didClose: true, didStop: true };
  }
  const invocation = buildQuotaInvocation(input.executable, input.args);
  let child: AntigravityQuotaChildLike;
  try {
    child = input.spawn(invocation.command, invocation.args, {
      stdio: ["pipe", "pipe", "pipe"],
      shell: invocation.shell,
      env: applyAntigravityChildEnv(input.env),
      cwd: input.cwd,
      windowsHide: true,
    });
  } catch (error) {
    const code = error && typeof error === "object" && "code" in error ? String(error.code) : undefined;
    return { code: null, stdout: "", stderr: "", overflow: false, loginRequired: false, didClose: true, didStop: true, errorCode: code };
  }

  let stdout = "";
  let stderr = "";
  let stdoutBytes = 0;
  let stderrBytes = 0;
  let overflow = false;
  let loginRequired = false;
  let didClose = false;
  let didStop = true;
  let exitCode: number | null = null;
  let errorCode: string | undefined;
  const stdoutDecoder = new StringDecoder("utf8");
  const stderrDecoder = new StringDecoder("utf8");

  let stopping: Promise<void> | undefined;
  // Only the first call stops the child; a later one (more stderr, the abort) must not undo a finished stop.
  const terminate = () => {
    if (!stopping) { didStop = false; stopping = stopChild(child).then(() => { didStop = true; }); }
    return stopping;
  };

  const closed = new Promise<void>(resolve => {
    const finish = () => {
      if (didClose) return;
      didClose = true;
      resolve();
    };
    child.once("error", error => {
      errorCode = error && typeof error === "object" && "code" in error ? String(error.code) : "error";
      finish();
    });
    child.once("close", code => {
      stdout += stdoutDecoder.end();
      stderr += stderrDecoder.end();
      exitCode = code;
      finish();
    });
  });

  const onAbort = () => { void terminate(); };
  input.signal.addEventListener("abort", onAbort, { once: true });

  child.stdout?.on("data", chunk => {
    const text = typeof chunk === "string" ? chunk : stdoutDecoder.write(chunk);
    const size = Buffer.byteLength(text, "utf8");
    if (stdoutBytes + size > MAX_STDOUT_BYTES) {
      overflow = true;
      void terminate();
      return;
    }
    stdoutBytes += size;
    stdout += text;
  });

  child.stderr?.on("data", chunk => {
    const text = typeof chunk === "string" ? chunk : stderrDecoder.write(chunk);
    const size = Buffer.byteLength(text, "utf8");
    if (stderrBytes + size <= MAX_STDERR_BYTES) {
      stderrBytes += size;
      stderr += text;
    }
    // Unauthenticated `agy -p /usage` prints an OAuth URL on stderr and blocks waiting for browser auth.
    // Kill immediately so the read never hangs or exposes the URL.
    if (input.detectInteractiveLogin && LOGIN_REQUIRED_PATTERN.test(stderr)) {
      loginRequired = true;
      void terminate();
    }
  });

  child.stdin?.on?.("error", () => undefined);
  try { child.stdin?.end(); } catch { /* ignore */ }

  // Waiting for the stop and the close after an abort shares one 2 s allowance (three separate ones added up to
  // 6 s), so a read ends within its limit plus 2 s and the Hub, which waits longer, gets this answer.
  let closeTimer: ReturnType<typeof setTimeout> | undefined;
  let allowance: Promise<void> | undefined;
  const allow = () => allowance ??= new Promise<void>(resolve => { closeTimer = setTimeout(resolve, 2000); });
  let onSignal: (() => void) | undefined;
  try {
    if (input.signal.aborted) void terminate();
    await Promise.race([closed, input.signal.aborted ? allow() : new Promise<void>(resolve => {
      onSignal = () => { void allow().then(resolve); };
      input.signal.addEventListener("abort", onSignal, { once: true });
    })]);
    if (stopping) await Promise.race([stopping, allow()]);
    if (!didClose) await Promise.race([closed, allow()]);
  } finally {
    if (closeTimer) clearTimeout(closeTimer);
    if (onSignal) input.signal.removeEventListener("abort", onSignal);
    input.signal.removeEventListener("abort", onAbort);
  }

  return { code: exitCode, stdout, stderr, overflow, loginRequired, didClose, didStop, errorCode };
}

/** Optional enrichment must finish before the quota timeout, even after a slow usage read.
 * A list that comes too late or not at all leaves the last one: without model
 * ids the App cannot tell which group the Bot's model uses. */
async function catalogFor(
  cache: AdapterQuotaCache,
  read: (() => Promise<readonly { id: string; label?: string }[]>) | undefined,
  signal: AbortSignal,
  remainingMs: number,
): Promise<readonly { id: string; label?: string }[]> {
  const last = () => lastCatalogs.get(cache) ?? [];
  // A cold model list can take several seconds. Reserve time to recheck the account and publish.
  const budgetMs = Math.min(7_000, Math.floor(remainingMs) - 250);
  if (!read || signal.aborted || budgetMs <= 0) return last();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let onAbort: (() => void) | undefined;
  try {
    const deadline = new Promise<void>(resolve => {
      onAbort = resolve;
      timer = setTimeout(onAbort, budgetMs);
      signal.addEventListener("abort", onAbort, { once: true });
    });
    const reading = Promise.resolve().then(read).then(models => { if (models.length) lastCatalogs.set(cache, models); }, () => undefined);
    await Promise.race([reading, deadline]);
    return last();
  } finally {
    if (timer) clearTimeout(timer);
    if (onAbort) signal.removeEventListener("abort", onAbort);
  }
}

/** Reads the shared print/ACP adapter cache or the native quota. Legacy reads
 * prefer the owned loopback service. Unified login uses a fresh CLI account
 * check because a running worker may still be attached to the previous account. */
export async function readOwnedAntigravityQuota(input: {
  executable: string;
  cwd: string;
  env: NodeJS.ProcessEnv;
  spawn: AntigravityQuotaSpawn;
  cache: AdapterQuotaCache;
  scope: AdapterQuotaScope;
  options: EngineQuotaReadOptions;
  captureScope: () => AdapterQuotaScope;
  preferredPids?: readonly number[];
  isPreferredPidLive?: (pid: number) => boolean;
  localProbe?: boolean | Partial<AntigravityLocalProbeDeps>;
  /** `agy models` (cached by the caller). Used only to add model ids to each group; never required. */
  modelCatalog?: () => Promise<readonly { id: string; label?: string }[]>;
  now?: () => number;
}): Promise<EngineQuotaReadResult> {
  const unified = input.scope.antigravityUnified === true;
  const cached = input.cache.response(input.scope, input.options);
  if (cached && (!unified || !cached.snapshot.observedAt)) return cached;
  if (owned.get(input.cache)?.size) return input.cache.failure(input.scope, unified ? "scope_unverifiable" : "timeout");
  const now = input.now ?? Date.now;
  const timeoutMs = Math.max(1, Math.min(ENGINE_QUOTA_REFRESH_MS, input.options.timeoutMs ?? ENGINE_QUOTA_REFRESH_MS));
  const deadline = performance.now() + timeoutMs;
  const abort = new AbortController();
  let timedOut = false;
  let closedResolve!: () => void;
  const closed = new Promise<void>(resolve => { closedResolve = resolve; });
  const entry: OwnedRead = { abort, closed };
  const reads = owned.get(input.cache) ?? new Set<OwnedRead>();
  owned.set(input.cache, reads);
  reads.add(entry);
  void closed.then(() => reads.delete(entry));

  const cancel = () => abort.abort();
  input.options.signal?.addEventListener("abort", cancel, { once: true });
  const timer = setTimeout(() => { timedOut = true; abort.abort(); }, timeoutMs);

  const previous = unifiedAccounts.get(input.cache);
  const remembered = unified && previous?.revision === input.scope.revision ? previous.fingerprint : undefined;

  const fail = (reason: QuotaReason): EngineQuotaReadResult => {
    let after = input.captureScope();
    if (after.revision !== input.scope.revision) return input.cache.failure(after, "auth_changed");
    if (unified) {
      if (remembered) {
        input.cache.invalidateUnifiedAntigravity();
        after = input.captureScope();
      } else input.cache.invalidate();
      unifiedAccounts.delete(input.cache);
    }
    return input.cache.store(after, { snapshot: unavailableQuota("antigravity", reason, now(), after.authMode) });
  };

  const publish = async (snapshot: ReturnType<typeof parseAntigravityQuota>) => {
    const catalog = await catalogFor(input.cache, unified ? undefined : input.modelCatalog, abort.signal, deadline - performance.now());
    if (abort.signal.aborted) return fail(timedOut ? "timeout" : "cancelled");
    const after = input.captureScope();
    if (after.revision !== input.scope.revision) return input.cache.failure(after, "auth_changed");
    return input.cache.store(after, { snapshot: withAntigravityModelIds(snapshot, catalog) });
  };

  const verifyUnifiedAccount = async (): Promise<string> => {
    const status = await runBoundedQuotaCommand({
      executable: input.executable, args: ["login", "--status"], cwd: input.cwd, env: input.env,
      spawn: input.spawn, signal: abort.signal, detectInteractiveLogin: true,
    });
    if (abort.signal.aborted) throw new QuotaReadError(timedOut ? "timeout" : "cancelled");
    if (!status.didClose || !status.didStop) throw new QuotaReadError("native_error");
    if (status.errorCode === "ENOENT") throw new QuotaReadError("cli_unavailable");
    if (status.errorCode || status.overflow) throw new QuotaReadError("native_unverified");
    if (status.loginRequired || status.code === 1) throw new QuotaReadError("login_required");
    const identity = status.code === 0 ? UNIFIED_SIGNED_IN.exec(status.stdout)?.[1] : undefined;
    if (!identity) throw new QuotaReadError("scope_unverifiable");
    return createHmac("sha256", input.cache.proofKey).update(identity).digest("hex");
  };

  try {
    if (!unified && input.localProbe && input.preferredPids?.length) {
      const localDeps = typeof input.localProbe === "object" ? input.localProbe : undefined;
      // Leave time for the one-shot CLI if Windows ownership lookup or its
      // loopback listeners are slow. Expiring the probe does not cancel /usage.
      const localSignal = (localDeps?.platform ?? process.platform) === "win32"
        ? AbortSignal.any([abort.signal, AbortSignal.timeout(Math.min(5_000, Math.ceil(timeoutMs / 2)))])
        : abort.signal;
      const localSnapshot = await probeAntigravityLocalServerQuota({
        preferredPids: input.preferredPids,
        isPreferredPidLive: input.isPreferredPidLive,
        signal: localSignal,
        now,
        deps: localDeps,
      });
      if (abort.signal.aborted) return fail(timedOut ? "timeout" : "cancelled");
      const afterLocal = input.captureScope();
      if (afterLocal.revision !== input.scope.revision) return input.cache.failure(afterLocal, "auth_changed");
      if (localSnapshot) {
        return await publish(localSnapshot);
      }
    }

    const versionRun = await runBoundedQuotaCommand({
      executable: input.executable,
      args: ["--version"],
      cwd: input.cwd,
      env: input.env,
      spawn: input.spawn,
      signal: abort.signal,
    });
    if (abort.signal.aborted) return fail(timedOut ? "timeout" : "cancelled");
    if (!versionRun.didClose || !versionRun.didStop) return fail("native_error");
    if (versionRun.errorCode === "ENOENT") return fail("cli_unavailable");
    const args = unified
      ? supportsUnifiedQuota(versionRun.stdout) ? ["usage", "--json"] : undefined
      : antigravityQuotaArgs(versionRun.stdout);
    if (versionRun.errorCode || versionRun.overflow || versionRun.code !== 0 || !args) {
      return fail("native_unverified");
    }
    const before = input.captureScope();
    if (before.revision !== input.scope.revision) return input.cache.failure(before, "auth_changed");

    const unifiedAccount = unified ? await verifyUnifiedAccount() : undefined;
    if (unifiedAccount) {
      const afterStatus = input.captureScope();
      if (afterStatus.revision !== input.scope.revision) return input.cache.failure(afterStatus, "auth_changed");
      if (remembered && remembered !== unifiedAccount) return fail("auth_changed");
      if (cached) return remembered ? cached : fail("scope_unverifiable");
    }

    const usageRun = await runBoundedQuotaCommand({
      executable: input.executable,
      args,
      cwd: input.cwd,
      env: input.env,
      spawn: input.spawn,
      signal: abort.signal,
      detectInteractiveLogin: true,
    });
    if (usageRun.loginRequired) {
      if (!usageRun.didClose || !usageRun.didStop) return fail("native_error");
      return fail("login_required");
    }
    if (abort.signal.aborted) return fail(timedOut ? "timeout" : "cancelled");
    if (!usageRun.didClose || !usageRun.didStop) return fail("native_error");
    if (usageRun.errorCode === "ENOENT") return fail("cli_unavailable");
    if (usageRun.overflow) return fail("invalid_response");
    if (usageRun.code !== 0) {
      if (LOGIN_REQUIRED_PATTERN.test(usageRun.stderr)) return fail("login_required");
      if (RATE_LIMITED_PATTERN.test(usageRun.stderr)) return fail("rate_limited");
      return fail("native_error");
    }

    const after = input.captureScope();
    if (after.revision !== input.scope.revision) return input.cache.failure(after, "auth_changed");

    let parsed: unknown;
    try {
      parsed = JSON.parse(usageRun.stdout);
    } catch {
      return fail("invalid_response");
    }
    const snapshot = parseAntigravityQuota(parsed, now());
    if (!unifiedAccount) return await publish(snapshot);
    const confirmedAccount = await verifyUnifiedAccount();
    if (confirmedAccount !== unifiedAccount) return fail("auth_changed");
    const result = await publish(snapshot);
    if (result.snapshot.observedAt) unifiedAccounts.set(input.cache, { revision: result.revision, fingerprint: unifiedAccount });
    return result;
  } catch (error) {
    if (error instanceof QuotaReadError) return fail(error.reason);
    throw error;
  } finally {
    clearTimeout(timer);
    input.options.signal?.removeEventListener("abort", cancel);
    closedResolve();
  }
}
