// Stands in for `src/codex/kimi-acp-adapter.ts` while `kimi-acp.ts` runs the
// adapter's own tests: the real adapter runs, and everything that crosses its
// boundary is written down in order. `in` entries are what the test did to the
// adapter, `out` entries are what the adapter did.
import { createHash } from "node:crypto";
import { mkdirSync, writeFileSync } from "node:fs";
import * as fs from "node:fs/promises";
import path from "node:path";
import { afterEach, expect, vi } from "vitest";
import { KimiAcpAdapter as Real } from "../../src/codex/kimi-acp-adapter.js";
import { failedTurnUsage } from "../../src/codex/adapter.js";

export * from "../../src/codex/kimi-acp-adapter.js";

type Entry = Record<string, unknown>;
type Fn = (...args: any[]) => any;

const RealDate = Date;
const realNow = Date.now;
const realFetch = globalThis.fetch;
const outDir = process.env.KIMI_RECORD_DIR!;
const internal = Real.prototype as unknown as Record<string, Fn>;
const originalCreate = internal.getOrCreateWorker;

let log: Entry[] = [], roots: string[] = [], skip: string | undefined;
let adapters = 0, calls = 0, callbacks = 0, processes = 0, sides = 0;
let hooks = new Map<string, { process: number; token: string }>();

const reset = () => { log = []; roots = []; skip = undefined; adapters = calls = callbacks = processes = sides = 0; hooks = new Map(); };
const copy = (value: unknown) => value === undefined ? undefined : JSON.parse(JSON.stringify(value));
const thenable = (value: unknown): value is Promise<unknown> => typeof (value as { then?: unknown } | undefined)?.then === "function";
const describeError = (error: unknown) => {
  if (!(error instanceof Error)) return { name: "", message: String(error) };
  const usage = failedTurnUsage(error);
  const type = error.constructor.name;
  return { name: type, ...(error.name !== type && error.name !== "Error" ? { called: error.name } : {}), message: error.message, ...(usage ? { usage } : {}) };
};
const add = (entry: Entry): Entry => {
  if (vi.isFakeTimers() || Date !== RealDate || Date.now !== realNow) skip ??= "clock";
  if (internal.getOrCreateWorker !== originalCreate) skip ??= "internals";
  entry.t = realNow.call(RealDate);
  log.push(entry);
  return entry;
};

/** Writes down each call of a function the adapter was given, and what it answered. */
function callback(on: string, name: string, fn: Fn): Fn {
  return (...args) => {
    const id = callbacks++;
    const signal = args.map((arg) => arg?.abortSignal).find((signal) => signal instanceof AbortSignal) as AbortSignal | undefined;
    const plain = args.map((arg) => arg?.abortSignal instanceof AbortSignal ? { ...arg, abortSignal: undefined } : arg);
    const entry = add({ out: "cb", id, on, name, args: copy(plain) });
    if (signal) {
      const aborted = () => add({ out: "cbabort", id, message: (signal.reason as Error | undefined)?.message ?? "" });
      if (signal.aborted) aborted(); else signal.addEventListener("abort", aborted, { once: true });
    }
    let result: unknown;
    const before = log.length;
    try { result = fn(...args); } catch (error) { entry.sync = { err: describeError(error) }; throw error; }
    // What the callback did to the adapter before it returned.
    if (log.length > before) entry.inside = log.length - before;
    if (!thenable(result)) { entry.sync = { ok: name === "killProcessTreeFn" ? undefined : copy(result) }; return result; }
    return result.then(
      (value) => { add({ in: "ret", id, ok: copy(value) }); return value; },
      (error) => { add({ in: "ret", id, err: describeError(error) }); throw error; },
    );
  };
}

function watchProcess(on: string, spawned: Fn): Fn {
  return (command: string, args: string[], options: { cwd?: string; env?: NodeJS.ProcessEnv }) => {
    const id = processes++;
    const env = options.env ?? {};
    const extra = Object.fromEntries(Object.entries(env).filter(([key]) => /KIMI_HOOK/.test(key)).map(([key]) => [key, "set"]));
    const entry = add({ out: "spawn", on, process: id, command, args: [...args], cwd: options.cwd, env: extra });
    let child: any;
    try { child = spawned(command, args, options); } catch (error) { entry.err = describeError(error); throw error; }
    entry.pid = child.pid;
    if (env.TAROCUB_KIMI_HOOK_URL) hooks.set(env.TAROCUB_KIMI_HOOK_URL, { process: id, token: env.TAROCUB_KIMI_HOOK_TOKEN ?? "" });
    const patch = (target: any, what: (event: string, ...rest: any[]) => Entry | undefined) => {
      const emit = target.emit;
      target.emit = function (event: string, ...rest: unknown[]) {
        const seen = what(event, ...rest);
        if (seen) add({ ...seen, process: id });
        return emit.call(this, event, ...rest);
      };
    };
    const written = (chunk: string | Uint8Array): Entry => {
      const bytes = Buffer.from(chunk as string), text = bytes.toString();
      return Buffer.from(text).equals(bytes) ? { text } : { bytes: bytes.toString("base64") };
    };
    for (const stream of ["stdout", "stderr"]) patch(child[stream], (event, chunk) => event === "data" ? { in: "data", stream, ...written(chunk) }
      : event === "end" ? { in: "end", stream } : undefined);
    patch(child, (event, ...rest) => event === "close" ? { in: "exit", code: rest[0] ?? null, signal: rest[1] ?? null }
      : event === "error" ? { in: "error", message: rest[0].message } : undefined);
    const write = child.stdin.write;
    child.stdin.write = function (chunk: unknown, ...rest: unknown[]) {
      for (const line of String(chunk).split("\n")) if (line) add({ out: "stdin", process: id, message: JSON.parse(line) });
      return write.call(this, chunk, ...rest);
    };
    if (child.stdin.emit) patch(child.stdin, (event, error) => event === "error" ? { in: "stdinError", message: error.message } : undefined);
    if (child.kill) { const kill = child.kill; child.kill = function (signal: unknown) { add({ out: "signal", process: id, signal: signal ?? null }); return kill.call(this, signal); }; }
    return child;
  };
}

const callbackOptions = ["killProcessTreeFn", "syncWorkspaceInstructionsFn", "readBackgroundTaskOutputFn", "readBackgroundTaskOwnershipFn", "resolveTaskOriginFn", "readTaskReviewTextFn"];

function instrumentOptions(on: string, options: any): { recorded: Entry; live: any } {
  const recorded: Entry = {}, live = { ...options };
  for (const [name, value] of Object.entries(options ?? {})) {
    if (value === undefined) continue;
    if (name === "spawnFn") live[name] = watchProcess(on, value as Fn);
    else if (name === "startHookRelayFn" || name === "quotaFetchFn") { skip ??= name; }
    else if (callbackOptions.includes(name)) { live[name] = callback(on, name, value as Fn); recorded[name] = "callback"; }
    else if (name === "childEnv") {
      const env = value as NodeJS.ProcessEnv, inherits = env.PATH !== undefined && env.PATH === process.env.PATH;
      recorded[name] = { inherits, set: Object.fromEntries(Object.entries(env).filter(([key, text]) => !inherits || process.env[key] !== text)) };
    } else recorded[name] = copy(value);
  }
  return { recorded, live };
}

/** Copies plain input fields, wraps its functions and follows its abort signal. */
function instrumentInput(call: number, input: any): { recorded: unknown; live: any } {
  if (typeof input !== "object" || input === null || Array.isArray(input)) return { recorded: input, live: input };
  const recorded: Entry = {}, live: any = { ...input };
  for (const [name, value] of Object.entries(input)) {
    if (typeof value === "function") { recorded[name] = "callback"; live[name] = callback(`c${call}`, name, (value as Fn).bind(input)); }
    else if (value instanceof AbortSignal) {
      recorded[name] = value.aborted ? { aborted: describeError(value.reason) } : "signal";
      value.addEventListener("abort", () => add({ in: "abort", call, field: name, reason: describeError(value.reason) }), { once: true });
    } else if (value instanceof Set) recorded[name] = [...value];
    else recorded[name] = copy(value);
  }
  return { recorded, live };
}

function recordedCall(on: string, target: any, method: string): Fn {
  return (...args) => {
    const call = calls++;
    const inputs = args.map((arg) => instrumentInput(call, arg));
    const entry = add({ in: "call", call, on, method, args: inputs.map((input) => input.recorded ?? null) });
    let result: unknown;
    try { result = target[method](...inputs.map((input) => input.live)); } catch (error) { entry.sync = { err: describeError(error) }; throw error; }
    if (!thenable(result)) { entry.sync = { ok: copy(result) }; return result; }
    return result.then(
      (value) => {
        if (method === "openSideSession") {
          const side = `s${sides++}`;
          add({ out: "done", call, ok: { side, nativeId: (value as { nativeId: string }).nativeId } });
          return { nativeId: (value as { nativeId: string }).nativeId, send: recordedCall(side, value, "send"), dispose: recordedCall(side, value, "dispose") };
        }
        add({ out: "done", call, ok: copy(value) });
        return value;
      },
      (error) => { add({ out: "done", call, err: describeError(error) }); throw error; },
    );
  };
}

const methods = ["createSession", "isSessionInputBlocked", "hasPendingNativeWork", "getHistoryState", "forkHistory", "syncDefaultWorkspaceInstructions", "validateExternalSession",
  "listExternalSessions", "sendUserMessage", "sessionRestartPending", "restartSession", "listRestartTasks", "listTasks", "sideCapability", "openSideSession", "getAccountQuota", "destroy"];

export const KimiAcpAdapter = new Proxy(Real, {
  construct(target, [executable, options]) {
    const on = `a${adapters++}`;
    const { recorded, live } = instrumentOptions(on, options);
    add({ in: "new", on, executable, options: recorded });
    const adapter = new target(executable, live);
    return new Proxy(adapter, {
      get(real, key) {
        if (typeof key === "string" && methods.includes(key)) return recordedCall(on, real, key);
        const value = Reflect.get(real, key, real);
        if (typeof key === "string" && ["workers", "removeWorker", "getOrCreateWorker", "pendingWorkers"].includes(key)) skip ??= "internals";
        return typeof value === "function" ? value.bind(real) : value;
      },
    });
  },
}) as unknown as typeof Real;

globalThis.fetch = (async (input: unknown, init?: RequestInit) => {
  const hook = hooks.get(String(input));
  if (!hook) return realFetch(input as string, init);
  const headers = new Headers(init?.headers);
  add({ in: "hook", process: hook.process, authorized: headers.get("x-tarocub-kimi-hook-token") === hook.token, body: String(init?.body) });
  const response = await realFetch(input as string, init);
  add({ out: "hook", process: hook.process, status: response.status });
  return response;
}) as typeof fetch;

/** The file calls of the tests, so that a replay can make the same files. */
(globalThis as { kimiRecordedFs?: unknown }).kimiRecordedFs = {
  ...fs,
  async mkdtemp(prefix: string, ...rest: any[]) {
    const root = await fs.mkdtemp(prefix, ...rest);
    roots.push(root);
    add({ in: "fs", op: "mkdtemp", path: root });
    return root;
  },
  async readFile(file: any, ...rest: any[]) {
    const inside = typeof file === "string" && roots.some((root) => file.startsWith(root));
    try {
      const text = await fs.readFile(file, ...rest);
      if (inside) add({ out: "file", path: file, text: String(text) });
      return text;
    } catch (error) {
      if (inside) add({ out: "file", path: file, missing: true });
      throw error;
    }
  },
  ...Object.fromEntries(["mkdir", "writeFile", "appendFile", "rm", "symlink"].map((op) => [op, async (target: string, data: unknown, ...rest: unknown[]) => {
    add({ in: "fs", op, path: String(target), ...(typeof data === "string" ? { data } : data instanceof Uint8Array ? { base64: Buffer.from(data).toString("base64") } : {}) });
    return (fs as unknown as Record<string, Fn>)[op](target, data, ...rest);
  }])),
};

let written = 0;
afterEach(({ task }) => {
  // Three tests end a real process whose output depends on the time it had.
  const unsteady = /kills an ACP terminal without releasing|kills unreleased ACP terminals|reaps an unreleased noisy ACP terminal/;
  const entries = log, own = roots, reason = skip ?? (unsteady.test(task.name) ? "a real process" : undefined);
  reset();
  if (!entries.length) return;
  let text = JSON.stringify(entries);
  // Kimi names a workspace's directory after the hash of its path.
  text = text.replace(/(wd_[a-z0-9._-]+?_)([0-9a-f]{12})(?![0-9a-z])/g, (bucket, name: string, hash: string) => {
    const known = own.flatMap((root) => [root, `${root}/work`]).find((path) => createHash("sha256").update(path).digest("hex").startsWith(hash));
    return known ? `${name}{hash12 ${known}}` : bucket;
  });
  own.forEach((root, index) => { text = text.replaceAll(root, `{tmp${index}}`); });
  text = text.replaceAll(process.execPath, "{node}").replaceAll(process.cwd(), "{repo}").replaceAll(process.env.HOME!, "{home}");
  const file = path.basename(expect.getState().testPath!);
  mkdirSync(outDir, { recursive: true });
  const name = String(written++).padStart(4, "0");
  writeFileSync(path.join(outDir, `${file}.${name}.json`), JSON.stringify({
    file, name: expect.getState().currentTestName, state: task.result?.state ?? "pass", ...(reason ? { skip: reason } : {}), entries: JSON.parse(text),
  }));
});
