// Stands in for both Antigravity adapters while `antigravity-adapters.ts` runs
// their tests: the real adapters run, and everything that crosses their
// boundary is written down in order. `in` entries are what the test did to the
// adapter, `out` entries are what the adapter did.
import { mkdirSync, writeFileSync } from "node:fs";
import * as fs from "node:fs/promises";
import path from "node:path";
import { afterEach, expect, vi } from "vitest";
import { AntigravityAcpAdapter as RealAcp } from "../../src/codex/antigravity-acp-adapter.js";
import { ProcessAntigravityAdapter as RealPrint } from "../../src/codex/antigravity-adapter.js";
import { failedTurnUsage } from "../../src/codex/adapter.js";

export * from "../../src/codex/antigravity-acp-adapter.js";
export { ANTIGRAVITY_PROCESS_INACTIVITY_TIMEOUT_MS, ANTIGRAVITY_PROCESS_TURN_TIMEOUT_MS } from "../../src/codex/antigravity-adapter.js";

type Entry = Record<string, unknown>;
type Fn = (...args: any[]) => any;

const RealDate = Date, realNow = Date.now, realSetTimeout = globalThis.setTimeout;
const outDir = process.env.AGY_RECORD_DIR!;

let log: Entry[] = [], roots: string[] = [], skip: string | undefined;
let fresh = false;
let adapters = 0, calls = 0, callbacks = 0, processes = 0, sides = 0, spies = new Set<unknown>();

const reset = () => { log = []; roots = []; skip = undefined; adapters = calls = callbacks = processes = sides = 0; spies = new Set(); };
const copy = (value: unknown) => value === undefined ? undefined : JSON.parse(JSON.stringify(value));
const thenable = (value: unknown): value is Promise<unknown> => typeof (value as { then?: unknown } | undefined)?.then === "function";
const describeError = (error: unknown) => {
  if (!(error instanceof Error)) return { name: "", message: String(error) };
  const usage = failedTurnUsage(error), { requestRejection, code } = error as { requestRejection?: string; code?: unknown };
  return { name: error.constructor.name, message: error.message, ...(typeof code === "string" ? { code } : {}), ...(requestRejection ? { requestRejection } : {}), ...(usage ? { usage } : {}) };
};
const add = (entry: Entry): Entry => {
  const fakeDate = Date !== RealDate, fakeTimers = globalThis.setTimeout !== realSetTimeout;
  if (fakeDate !== fakeTimers || !fakeDate && Date.now !== realNow) skip ??= "a part of the clock is replaced";
  // Under fake timers the time of the test is what counts.
  entry.t = fakeDate ? Date.now() : realNow.call(RealDate);
  if (fakeDate) entry.fake = true;
  // Nothing else could run since the entry before.
  if (fresh) entry.now = true;
  fresh = true;
  void Promise.resolve().then(() => { fresh = false; });
  log.push(entry);
  return entry;
};
/** What a test left behind must not reach the next one. */
const addLater = () => { const own = log; return (entry: Entry) => { if (log === own) add(entry); }; };

/** Writes down each call of a function the adapter was given, and what it answered. */
function callback(on: string, name: string, fn: Fn): Fn {
  return (...args) => {
    const id = callbacks++, later = addLater();
    const signal = args.map((arg) => arg?.abortSignal).find((signal) => signal instanceof AbortSignal) as AbortSignal | undefined;
    const plain = args.map((arg) => arg?.abortSignal instanceof AbortSignal ? { ...arg, abortSignal: undefined } : arg);
    const entry = add({ out: "cb", id, on, name, args: copy(plain) });
    if (signal) {
      const aborted = () => later({ out: "cbabort", id });
      if (signal.aborted) aborted(); else signal.addEventListener("abort", aborted, { once: true });
    }
    let result: unknown;
    const before = log.length;
    try { result = fn(...args); } catch (error) { entry.sync = { err: describeError(error) }; throw error; }
    // What the callback did to the adapter before it returned.
    if (log.length > before) entry.inside = log.length - before;
    if (!thenable(result)) { entry.sync = { ok: name === "killProcessTreeFn" ? undefined : copy(result) }; return result; }
    return result.then(
      (value) => { later({ in: "ret", id, ok: copy(value) }); return value; },
      (error) => { later({ in: "ret", id, err: describeError(error) }); throw error; },
    );
  };
}

function watchProcess(on: string, given: NodeJS.ProcessEnv | undefined, spawned: Fn): Fn {
  return (command: string, args: string[], options: { cwd?: string; env?: NodeJS.ProcessEnv }) => {
    const id = processes++;
    // The environment is told only where the test chose it.
    const env = given && Object.fromEntries(Object.entries(options.env ?? {}).map(([key, value]) => [key, value === process.env.PATH ? "{PATH}" : value]));
    const entry = add({ out: "spawn", on, process: id, command, args: [...args], cwd: options.cwd, env });
    let child: any;
    try { child = spawned(command, args, options); } catch (error) { entry.err = describeError(error); throw error; }
    entry.pid = child.pid;
    if (spies.has(child)) skip ??= "one process for several starts";
    spies.add(child);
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
    for (const stream of ["stdout", "stderr"]) if (child[stream]?.emit) patch(child[stream], (event, chunk) => event === "data" ? { in: "data", stream, ...written(chunk) }
      : event === "end" ? { in: "end", stream } : undefined);
    patch(child, (event, ...rest) => event === "close" ? { in: "exit", code: rest[0] ?? null, signal: rest[1] ?? null }
      : event === "exit" ? { in: "exited" } : event === "error" ? { in: "error", message: rest[0].message, code: rest[0].code } : undefined);
    if (child.stdin) {
      const { write, end } = child.stdin;
      let rest = "", nested = false;
      const note = (chunk: unknown) => {
        rest += Buffer.from(chunk as string).toString();
        for (let at; (at = rest.indexOf("\n")) >= 0;) {
          let message;
          try { message = JSON.parse(rest.slice(0, at)); } catch { break; }
          rest = rest.slice(at + 1);
          add({ out: "stdin", process: id, message });
        }
      };
      child.stdin.write = function (chunk: unknown, ...more: unknown[]) { if (!nested) note(chunk); return write.call(this, chunk, ...more); };
      child.stdin.end = function (...more: unknown[]) {
        if (typeof more[0] === "string" || more[0] instanceof Uint8Array) note(more[0]);
        if (!child.stdin.recordedEnd) { child.stdin.recordedEnd = true; add({ out: "stdinEnd", process: id, text: rest }); }
        nested = true;
        try { return end.apply(this, more); } finally { nested = false; }
      };
      if (child.stdin.emit) patch(child.stdin, (event, error) => event === "error" ? { in: "stdinError", message: error.message, code: error.code } : undefined);
    }
    if (child.kill) { const kill = child.kill; child.kill = function (signal: unknown) { add({ out: "signal", process: id, signal: signal ?? null }); return kill.call(this, signal); }; }
    return child;
  };
}

function instrumentOptions(on: string, options: any): { recorded: Entry; live: any } {
  const recorded: Entry = {}, live = { ...options };
  for (const [name, value] of Object.entries(options ?? {})) {
    if (value === undefined) continue;
    if (name === "spawnFn" || name === "quotaSpawnFn") { live[name] = watchProcess(name === "spawnFn" ? on : `${on} quota`, options.childEnv, value as Fn); recorded[name] = "callback"; }
    else if (name === "killProcessTreeFn" || name === "supportsSwarmFn") { live[name] = callback(on, name, value as Fn); recorded[name] = "callback"; }
    else if (name === "localQuotaProbe") { if (value) skip ??= "a local quota probe"; else recorded[name] = false; }
    else if (name === "childEnv") recorded[name] = Object.fromEntries(Object.entries(value as object).map(([key, text]) => [key, text === process.env.PATH ? "{PATH}" : text]));
    else recorded[name] = copy(value);
  }
  return { recorded, live };
}

/** Copies plain input fields, wraps its functions and follows its abort signal. */
function instrumentInput(call: number, input: any): { recorded: unknown; live: any } {
  if (typeof input !== "object" || input === null || Array.isArray(input)) return { recorded: input, live: input };
  const recorded: Entry = {}, live: any = { ...input }, later = addLater();
  for (const [name, value] of Object.entries(input)) {
    if (value === undefined) continue;
    if (typeof value === "function") { recorded[name] = "callback"; live[name] = callback(`c${call}`, name, (value as Fn).bind(input)); }
    else if (value instanceof AbortSignal) {
      const reason = () => (value.reason as { message?: string } | undefined)?.message === "Task was stopped by user" ? "app" : "plain";
      recorded[name] = value.aborted ? { aborted: reason() } : "signal";
      value.addEventListener("abort", () => later({ in: "abort", call, reason: reason() }), { once: true });
    } else if (value instanceof Set) recorded[name] = [...value];
    else recorded[name] = copy(value);
  }
  return { recorded, live };
}

function recordedCall(on: string, target: any, method: string): Fn {
  return (...args) => {
    const call = calls++, later = addLater();
    const inputs = args.map((arg) => instrumentInput(call, arg));
    const entry = add({ in: "call", call, on, method, args: inputs.map((input) => input.recorded ?? null) });
    let result: unknown;
    try { result = target[method](...inputs.map((input) => input.live)); } catch (error) { entry.sync = { err: describeError(error) }; throw error; }
    if (!thenable(result)) { entry.sync = { ok: copy(result) }; return result; }
    return result.then(
      (value) => {
        if (method === "openSideSession") {
          const side = `s${sides++}`, { nativeId } = value as { nativeId: string };
          later({ out: "done", call, ok: { side, nativeId } });
          return { nativeId, send: recordedCall(side, value, "send"), dispose: recordedCall(side, value, "dispose") };
        }
        later({ out: "done", call, ok: copy(value) });
        return value;
      },
      (error) => { later({ out: "done", call, err: describeError(error) }); throw error; },
    );
  };
}

const methods = ["createSession", "getHistoryState", "forkHistory", "sideCapability", "openSideSession", "getAccountQuota", "getContextUsage", "supportsSessionSteering", "steerActiveTurn",
  "advertisedCommands", "hasReceivedAdvertisedCommands", "hasPendingNativeWork", "listTasks", "getTaskDetail", "stopBackgroundWork", "restartSession", "sessionRestartPending", "sendUserMessage", "destroy"];

function recorded(on: string, adapter: object): any {
  return new Proxy(adapter, {
    get(real, key) {
      if (typeof key === "string" && methods.includes(key) && key in real) return recordedCall(on, real, key);
      const value = Reflect.get(real, key, real);
      if (key === "workers") skip ??= "a private part of the adapter";
      return typeof value === "function" ? value.bind(real) : value;
    },
  });
}

export const AntigravityAcpAdapter = new Proxy(RealAcp, {
  construct(target, [executable, options]) {
    const on = `a${adapters++}`, { recorded: told, live } = instrumentOptions(on, options);
    if (!options.spawnFn) told.spawns = "real";
    add({ in: "new", runtime: "acp", on, executable, options: told });
    return recorded(on, new target(executable, live));
  },
}) as unknown as typeof RealAcp;

const printOptions = ["childEnv", "spawnFn", "instructionsPath", "configPath", "workspacePath", "turnTimeoutMs", "inactivityTimeoutMs", "idleWorkerTtlMs", "idleSweepIntervalMs", "localQuotaProbe"];

export const ProcessAntigravityAdapter = new Proxy(RealPrint, {
  construct(target, [executable, second, third, ...rest]) {
    const on = `a${adapters++}`;
    const args = typeof second === "function" ? [undefined, second, ...rest] : [second, third, ...rest];
    const { recorded: told, live } = instrumentOptions(on, Object.fromEntries(printOptions.map((name, index) => [name, args[index]])));
    if (!args[1]) told.spawns = "real";
    add({ in: "new", runtime: "print", on, executable, options: told });
    const plain = [executable, live.childEnv, live.spawnFn, ...printOptions.slice(2).map((name) => live[name])] as ConstructorParameters<typeof RealPrint>;
    return recorded(on, new target(...plain));
  },
}) as unknown as typeof RealPrint;

Object.assign(globalThis, {
  agyRecorder: {
    /** What an adapter without a hook of its own does to processes: nothing here, unless the test replaced it. */
    kill: (real: Fn, args: unknown[]) => callback("*", "killProcessTreeFn", (...args) => vi.isMockFunction(real) ? real(...args) : Promise.resolve())(...args),
    clean: (real: Fn, [executable, cwd, env, args]: any[]) => callback("*", "clean", (args) => real(executable, cwd, env, args))(args),
  },
  /** The file calls of the tests, so that a replay can make the same files. */
  agyRecordedFs: {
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
    ...Object.fromEntries(["mkdir", "writeFile", "appendFile", "rm", "symlink", "truncate", "utimes", "chmod"].map((op) => [op, async (target: string, data: unknown, ...rest: unknown[]) => {
      const time = (value: unknown) => value instanceof Date ? value.getTime() : Number(value) * 1000;
      const told = op === "utimes" ? { mtime: time(rest[0]) } : op === "truncate" || op === "chmod" ? { size: data }
        : typeof data === "string" ? { data } : data instanceof Uint8Array ? { base64: Buffer.from(data).toString("base64") } : {};
      add({ in: "fs", op, path: String(target), ...told });
      return (fs as unknown as Record<string, Fn>)[op](target, data, ...rest);
    }])),
  },
});

let written = 0;
afterEach(({ task }) => {
  const entries = log, own = roots;
  if (entries.some((entry) => entry.in === "exited") && !entries.some((entry) => entry.in === "exit")) skip ??= "a process that exits without closing";
  const real = new Set(entries.filter((entry) => entry.in === "new" && (entry.options as Entry).spawns).map((entry) => entry.on));
  if (entries.some((entry) => entry.in === "call" && real.has(entry.on) && ["sendUserMessage", "getAccountQuota"].includes(String(entry.method)))) skip ??= "a real process";
  const reason = skip;
  reset();
  if (!entries.some((entry) => entry.in === "new")) return;
  let text = JSON.stringify(entries);
  // The folders for the logs of `agy` have random names.
  text = text.replace(/"[^"\s]{0,300}?(cctb-agy-(?:log|worker))-\w+/g, '"{$1}');
  own.forEach((root, index) => { text = text.replaceAll(root, `{tmp${index}}`); });
  text = text.replaceAll(process.execPath, "{node}").replaceAll(process.cwd(), "{repo}").replaceAll(process.env.HOME!, "{home}");
  const file = path.basename(expect.getState().testPath!), name = String(written++).padStart(4, "0");
  mkdirSync(outDir, { recursive: true });
  writeFileSync(path.join(outDir, `${file}.${name}.json`), JSON.stringify({
    file, name: expect.getState().currentTestName, state: task.result?.state ?? "pass", ...(reason ? { skip: reason } : {}), entries: JSON.parse(text),
  }));
});
