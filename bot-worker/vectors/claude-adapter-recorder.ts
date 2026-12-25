// Records what goes into and comes out of every ClaudeStreamAdapter that the
// original's own tests create. Loaded by claude-adapter.vitest.ts.
import { existsSync, lstatSync, readFileSync, readdirSync, readlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, expect, vi } from "vitest";
import { bindTaskEventSink, taskEventInput } from "../../src/runtime/task-input.js";
import { APP_USER_STOP_REASON, TEAMWORK_STOP_REASON } from "../../src/runtime/turn-cancellation.js";

type Json = unknown;
type Step = Record<string, Json>;
const cases: Array<{ rec: Recorder; test: string }> = [];
const realTimeout = globalThis.setTimeout, realImmediate = globalThis.setImmediate;
const BASE_ENV: Record<string, string | undefined> = { ...process.env };

// ---- Time ------------------------------------------------------------------
// `t` is the time of timers, `Date.now()` can be mocked on its own.
let fake = false, last = performance.now(), mono = 0;
const RealDate = Date;
let jump = 0;
const setSystemTime = vi.setSystemTime.bind(vi);
vi.setSystemTime = ((time: never) => {
  const before = new Date().getTime(); const result = setSystemTime(time); jump += new Date().getTime() - before; return result;
}) as typeof vi.setSystemTime;
const realPerformanceNow = performance.now.bind(performance);
const reading = () => vi.isFakeTimers() ? new Date().getTime() - jump : realPerformanceNow();
function now(): number {
  const mode = vi.isFakeTimers(), value = reading();
  if (mode === fake) mono += Math.max(0, value - last);
  fake = mode; last = value;
  return Math.floor(mono);
}
void RealDate;

// ---- Values ----------------------------------------------------------------
const roots = [...new Set([os.tmpdir(), process.env.TMPDIR ?? "/tmp"].map(root => root.replace(/\/$/, "")))];
const clean = (text: string): string => {
  let out = text;
  for (const root of roots) out = out.split(`/private${root}/`).join("$TMP/").split(`${root}/`).join("$TMP/");
  return out.split(process.cwd()).join("$REPO").split(process.execPath).join("$NODE").split(os.homedir()).join("$HOME");
};

/** Never the whole environment, only what differs from the one the adapter was given. */
function envDelta(env: Record<string, string | undefined>, base: Record<string, string | undefined>): Record<string, string | null> {
  const delta: Record<string, string | null> = {};
  for (const key of new Set([...Object.keys(base), ...Object.keys(env)])) if (env[key] !== base[key]) delta[key] = env[key] === undefined ? null : clean(env[key]!);
  return delta;
}

function abortReason(signal: AbortSignal): string {
  if (signal.reason === APP_USER_STOP_REASON) return "app";
  if (signal.reason === TEAMWORK_STOP_REASON) return "teamwork";
  return "other";
}

const receipt = (error: Record<string, unknown>) => {
  const retry = error.receipt ?? error.retry;
  return retry && typeof retry === "object" ? retry : undefined;
};

/** Files of the parts around the adapter, which it never reads. */
const OTHERS = /^(?:session\.json|timeline\.log|audit\.log|usage\.|delivery-obligations|gateway-|file-workflow|known-chats|hub$|\.tarobot-out$|quota-scope\.key$)|-id-map\.json$/;

class Recorder {
  steps: Step[] = [];
  size = 0;
  skipped?: string;
  options: Json;
  private ids = new Map<unknown, number>();
  private wrapped = new WeakMap<object, unknown>();
  private nextId = 0;
  private calls = 0;
  private callbacks = 0;
  private children = 0;
  private date = 0;
  private dateAt = 0;
  private files = new Map<string, string>();
  private late?: number;
  usageLateMs?: () => number;
  fake = false;
  baseEnv = BASE_ENV;
  private macrotask = false;
  private roots = new Set<string>();
  private own = new Set<string>();

  log(step: Step): Step {
    if (this.skipped) return step;
    const t = now(), date = Date.now();
    step.t = t;
    if (vi.isFakeTimers()) this.fake = true;
    // No I/O can have finished since the step before.
    if (this.macrotask) step.q = 1;
    else { this.macrotask = true; realImmediate(() => { this.macrotask = false; }); }
    if (date - this.date !== t - this.dateAt) { step.d = date; this.date = date; this.dateAt = t; }
    this.size += JSON.stringify(step).length;
    if (this.size > 400_000) { this.skipped = "too large"; this.steps = []; }
    this.steps.push(step);
    return step;
  }

  private kills = 0;
  nextKill(): number { return ++this.kills; }

  private id(value: unknown): number {
    let id = this.ids.get(value);
    if (id === undefined) { id = ++this.nextId; this.ids.set(value, id); }
    return id;
  }

  /** What the adapter gives out, as JSON. */
  out(value: unknown, call?: number): Json {
    if (typeof value === "string") return clean(value);
    if (typeof value === "function") return { $fn: 0 };
    if (value === null || typeof value !== "object") return value;
    if (value instanceof AbortSignal) {
      if (call !== undefined && !value.aborted) value.addEventListener("abort", () => { this.log({ o: "sig", n: call }); }, { once: true });
      return { $signal: value.aborted };
    }
    if (value instanceof Error) return this.error(value);
    if (Array.isArray(value)) return value.map(item => this.out(item, call));
    if (value instanceof Set) return [...value].map(item => this.out(item, call));
    if (value instanceof Promise) return { $promise: true };
    const env = (value as { env?: unknown }).env;
    if (env && typeof env === "object") return { ...this.out({ ...value, env: undefined }, call) as object, env: envDelta(env as never, this.baseEnv) };
    return Object.fromEntries(Object.entries(value).filter(([, item]) => item !== undefined).map(([key, item]) => [key, this.out(item, call)]));
  }

  error(error: unknown): Json {
    if (!(error instanceof Error)) return { $error: { name: "throw", message: String(error) } };
    const extra = error as unknown as Record<string, unknown>;
    const fields: Record<string, unknown> = { name: error.name, message: clean(error.message) };
    for (const key of ["code", "reason", "nativeRewind", "requestRejection", "kind"]) if (["string", "boolean"].includes(typeof extra[key])) fields[key] = extra[key];
    const retry = receipt(extra); if (retry) fields.retry = this.out(retry);
    return { $error: fields };
  }

  /** What a test gives the adapter: `[value for the adapter, JSON]`. */
  in(value: unknown): [unknown, Json] {
    if (typeof value === "string") return [value, clean(value)];
    if (typeof value === "function") return this.callback(value as (...args: unknown[]) => unknown);
    if (value === null || typeof value !== "object") return [value, value];
    if (value instanceof AbortSignal) {
      const fresh = !this.ids.has(value), id = this.id(value);
      if (fresh && !value.aborted) value.addEventListener("abort", () => { this.log({ i: "abort", id, reason: abortReason(value) }); }, { once: true });
      return [value, { $signal: id, ...(value.aborted ? { aborted: abortReason(value) } : {}) }];
    }
    if (value instanceof Error) return [value, this.error(value)];
    if (value instanceof Uint8Array) {
      const text = Buffer.from(value).toString("utf8");
      return [value, Buffer.from(text).equals(Buffer.from(value)) ? clean(text) : { $bytes: Buffer.from(value).toString("base64") }];
    }
    const cached = this.wrapped.get(value) as [unknown, Json] | undefined;
    if (cached) return cached;
    if (Array.isArray(value)) {
      const items = value.map(item => this.in(item));
      return [value.some((item, index) => items[index]![0] !== item) ? items.map(item => item[0]) : value, items.map(item => item[1])];
    }
    if (value instanceof Set || value instanceof Map) return [value, [...value]];
    const entries = Object.entries(value).map(([key, item]) => [key, this.in(item)] as const);
    const changed = entries.some(([key, item]) => item[0] !== (value as Record<string, unknown>)[key]);
    const given = changed ? Object.fromEntries(entries.map(([key, item]) => [key, item[0]])) : value;
    const json = Object.fromEntries(entries.filter(([, item]) => item[1] !== undefined).map(([key, item]) => [key, item[1]]));
    if (changed) this.wrapped.set(value, [given, json]);
    return [given, json];
  }

  /** What a test's callback calls on the object it was given. */
  private acting(arg: unknown, n: number): unknown {
    if (!arg || typeof arg !== "object" || !Object.values(arg).some(value => typeof value === "function")) return arg;
    return Object.fromEntries(Object.entries(arg).map(([key, value]) => [key, typeof value !== "function" ? value
      : (...given: unknown[]) => { this.log({ i: "act", n, key }); return value(...given); }]));
  }

  private callback(fn: (...args: unknown[]) => unknown): [unknown, Json] {
    const cached = this.wrapped.get(fn) as [unknown, Json] | undefined;
    if (cached) return cached;
    const id = this.id(fn);
    const wrapper = (...args: unknown[]): unknown => {
      const n = ++this.callbacks;
      const step = this.log({ o: "cb", id, n, a: args.map(arg => this.out(arg, n)) });
      let result: unknown;
      try { result = fn(...args.map(arg => this.acting(arg, n))); } catch (error) { step.x = this.error(error); throw error; }
      if (result && typeof (result as Promise<unknown>).then === "function") {
        step.p = true;
        return (result as Promise<unknown>).then(
          value => { const [given, json] = this.in(value); this.log({ i: "ret", n, ...(json === undefined ? {} : { v: json }) }); return given; },
          error => { this.log({ i: "ret", n, x: this.error(error) }); throw error; },
        );
      }
      const [given, json] = this.in(result);
      if (json !== undefined) step.r = json;
      return given;
    };
    const source = taskEventInput(fn as never);
    if (source) bindTaskEventSink(wrapper as never, source);
    const pair: [unknown, Json] = [wrapper, { $fn: id, ...(source ? { source } : {}) }];
    this.wrapped.set(fn, pair);
    return pair;
  }

  /** Temporary directories named by options and inputs are part of the input. */
  private watch(json: Json): void {
    for (const match of JSON.stringify(json ?? null).matchAll(/\$TMP\/([\w.-]+)/g)) for (const root of roots) if (existsSync(path.join(root, match[1]!))) this.roots.add(path.join(root, match[1]!));
  }

  keep(file: unknown): void { if (typeof file === "string") this.own.add(file); }

  snapshot(): void {
    if (!this.roots.size) return;
    const seen = new Map<string, string>();
    const visit = (file: string) => {
      if (seen.size > 300 || OTHERS.test(path.basename(file)) || (this.own.has(file) && this.files.has(file))) return;
      let entry: ReturnType<typeof lstatSync>;
      try { entry = lstatSync(file)!; } catch { return; }
      if (entry.isSymbolicLink()) seen.set(file, `link ${clean(readlinkSync(file))}`);
      else if (entry.isDirectory()) { seen.set(file, "dir"); for (const name of readdirSync(file).sort()) visit(path.join(file, name)); }
      else if (entry.isFile()) seen.set(file, entry.size > 65_536 ? "big" : `file ${clean(readFileSync(file, "utf8"))}`);
    };
    this.roots.forEach(visit);
    const set = [...seen].filter(([file, value]) => this.files.get(file) !== value), gone = [...this.files.keys()].filter(file => !seen.has(file) && !this.own.has(file));
    for (const [file, value] of set) this.files.set(file, value);
    for (const file of gone) this.files.delete(file);
    if (set.length || gone.length) this.log({ i: "fs", set: set.map(([file, value]) => [clean(file), value]), ...(gone.length ? { gone: gone.map(clean) } : {}) });
  }

  spawn(fn: (...args: unknown[]) => unknown): (command: string, args: string[], options: Record<string, unknown>) => unknown {
    return (command, args, options) => {
      const c = ++this.children, contents: Record<string, string> = {};
      args.forEach((arg, index) => {
        if (["--append-system-prompt-file", "--mcp-config"].includes(args[index - 1] ?? "")) contents[index] = readFileSync(arg, "utf8");
      });
      const step = this.log({ o: "spawn", c, command: clean(command), args: args.map((arg, index) => index in contents ? { $file: clean(contents[index]!) } : clean(arg)),
        cwd: this.out(options.cwd), env: envDelta(options.env as never ?? {}, this.baseEnv) });
      let child: Record<string, unknown>;
      try { child = fn(command, args, options) as never; } catch (error) { step.x = this.error(error); throw error; }
      return this.child(child, c);
    };
  }

  private child(child: Record<string, any>, c: number): unknown {
    const listen = (source: Record<string, any>, name: string) => {
      const seen = new Set<string>();
      const bind = (method: "on" | "once") => (event: string, handler: (...args: unknown[]) => void) => {
        const first = !seen.has(event); seen.add(event);
        const logged = (...args: unknown[]) => {
          if (first) this.snapshot();
          if (first) this.log({ i: name, c, ev: event, a: args.map(arg => this.in(arg)[1] ?? null) });
          handler(...args);
        };
        wrappers.set(handler, logged);
        source[method](event, logged);
      };
      const wrappers = new Map<unknown, unknown>();
      const off = (event: string, handler: unknown) => source.off?.(event, wrappers.get(handler) ?? handler);
      return { on: bind("on"), once: bind("once"), off, removeListener: off };
    };
    const proxy = (target: Record<string, any>, extra: Record<string, unknown>) => new Proxy(target, {
      get: (_, key) => key in extra ? extra[key as string] : typeof target[key as string] === "function" ? target[key as string].bind(target) : target[key as string],
    });
    const stdin = child.stdin as Record<string, any> | undefined;
    const written = (text: unknown) => this.log({ o: "in", c, s: clean(String(text)) });
    const input = stdin && proxy(stdin, {
      ...(typeof stdin.on === "function" ? listen(stdin, "stdin") : { on: undefined }),
      write: (text: unknown, done?: (error?: Error | null) => void) => {
        written(text);
        return stdin.write(text, (error?: Error | null) => { if (error) this.log({ i: "broken", c, x: this.error(error) }); done?.(error); });
      },
      end: (text?: unknown) => { if (text !== undefined) written(text); this.log({ o: "end", c }); return stdin.end?.(text); },
    });
    const out = child.stdout && proxy(child.stdout, listen(child.stdout, "stdout"));
    const err = child.stderr && proxy(child.stderr, listen(child.stderr, "stderr"));
    return proxy(child, { ...listen(child, "child"), stdin: input, stdout: out, stderr: err });
  }

  start(): void { this.watch(this.options); this.snapshot(); }

  /** A call on the adapter or on something it returned. */
  call(target: object, name: string, args: unknown[], on?: number): unknown {
    const given = args.map(arg => this.in(arg));
    if (name === "pruneExpiredBackgroundTasks") {
      const known = [...(target as { workers: Map<string, unknown> }).workers].find(([, worker]) => worker === args[0]);
      given[0] = [args[0], known![0]];
    }
    while (given.length && given.at(-1)![1] === undefined) given.pop();
    const n = ++this.calls;
    this.watch(given.map(item => item[1])); this.snapshot();
    const late = this.usageLateMs?.();
    const step = this.log({ i: "call", n, m: name, a: given.map(item => item[1] ?? null), ...(on ? { on } : {}), ...(late !== this.late && late !== undefined ? { late } : {}) });
    this.late = late;
    let result: unknown;
    try { result = (target as Record<string, any>)[name](...given.map(item => item[0])); } catch (error) { step.x = this.error(error); throw error; }
    if (result && typeof (result as Promise<unknown>).then === "function") {
      const shared = this.wrapped.get(result as object);
      if (shared) { step.same = true; return shared; }
      const outer = (result as Promise<unknown>).then(
        value => {
          if (name === "getOrCreateWorker") { this.log({ o: "ret", n, v: null }); return this.worker(value as object, n); }
          this.log({ o: "ret", n, v: this.returned(value) });
          return name === "openSideSession" ? this.session(value as object, n) : value;
        },
        error => { this.log({ o: "ret", n, x: this.error(error) }); throw error; },
      );
      this.wrapped.set(result as object, outer);
      return outer;
    }
    const json = this.returned(result);
    const before = this.steps.at(-2);
    // Polls that found nothing new say nothing.
    if (this.steps.at(-1) === step && before?.i === "call" && before.m === name && JSON.stringify([before.a, before.r]) === JSON.stringify([step.a, json])) {
      this.steps.splice(-2, 1);
    }
    step.r = json ?? null;
    return result;
  }

  private returned(value: unknown): Json { return value === undefined ? null : this.out(value); }

  /** Tests write into the processes they get. */
  private worker(worker: object, on: number): object {
    return new Proxy(worker, { set: (target, key, value) => {
      this.log({ i: "set", on, key: String(key), v: value && typeof value === "object" ? {} : value ?? null });
      return Reflect.set(target, key, value);
    } });
  }

  private session(session: object, on: number): object {
    return new Proxy(session, { get: (target, key) => key === "send" || key === "dispose"
      ? (...args: unknown[]) => this.call(target, key as string, args, on) : Reflect.get(target, key, target) });
  }
}

const METHODS = new Set(["createSession", "sendUserMessage", "steerActiveTurn", "nativeInputCapability", "backgroundInputTarget", "controlNativeInput", "listTasks",
  "stopTask", "recoverSession", "getContextUsage", "getAccountQuota", "getHistoryPreview", "getHistoryState", "forkHistory", "openSideSession", "answerIsolated",
  "restartSession", "sessionRestartPending", "listRestartTasks", "getSpeedState", "hasPendingNativeWork", "supportsSessionSteering", "isSessionInputBlocked",
  "destroy", "forceStopSession",
  // Private methods that the original's tests call.
  "getOrCreateWorker", "historyBlock", "pruneExpiredBackgroundTasks"]);

let current: Recorder | undefined;
/** Called in place of `killProcessTree` in the adapter's own source. */
export const kill = <T extends (...args: any[]) => unknown>(fn: T, recorder?: Recorder) => ((pid: unknown, options?: { graceMs?: number }) => {
  const rec = recorder ?? current, k = rec?.nextKill();
  rec?.log({ o: "kill", grace: options?.graceMs ?? null });
  const result = fn(pid, options);
  void Promise.resolve(result).then(() => rec?.log({ i: "killed", k }), () => undefined);
  return result;
}) as unknown as T;

export function wrap<T extends new (...args: any[]) => object>(Original: T): T {
  return class {
    constructor(executable: string, options?: Record<string, unknown>) {
      const rec = new Recorder(), { spawnFn, childEnv, ...rest } = options ?? {};
      cases.push({ rec, test: `${path.basename(expect.getState().testPath ?? "")}: ${expect.getState().currentTestName ?? ""}` });
      if (!spawnFn) rec.skipped = "a real process";
      const [given, json] = rec.in(rest);
      const env = childEnv as Record<string, string | undefined> | undefined;
      const inherits = env && Object.keys(BASE_ENV).every(key => ["HOME", "USERPROFILE"].includes(key) || env[key] === BASE_ENV[key]);
      const own = env && Object.fromEntries(Object.entries(env).filter(([key, value]) => value !== undefined && !(inherits && value === BASE_ENV[key])).map(([key, value]) => [key, clean(value!)]));
      rec.options = { executable: clean(executable), ...(json as object), ...(env ? { childEnv: own, ...(inherits ? { inherits } : {}) } : {}),
        ...(existsSync(path.join(process.cwd(), "src/codex/claude-history-native-helper.js")) ? { builtHelper: true } : {}) };
      if (env) rec.baseEnv = env;
      rec.keep(rest.recoveryStatePath); rec.keep(rest.usageStatePath);
      rec.start();
      const previous = current; current = rec;
      const adapter = new Original(executable, { ...(given as object), ...(childEnv ? { childEnv } : {}), ...(spawnFn ? { spawnFn: rec.spawn(spawnFn as never) } : {}) }) as Record<string, unknown>;
      current = previous;
      rec.usageLateMs = () => adapter.usageLateMs as number;
      adapter.__recorder = rec;
      return new Proxy(adapter, {
        get(target, key) {
          if (typeof key !== "string" || !METHODS.has(key) || Object.hasOwn(target, key)) {
            const value = Reflect.get(target, key, target);
            return typeof value === "function" ? value.bind(target) : value;
          }
          return (...args: unknown[]) => rec.call(target, key, args);
        },
      });
    }
  } as unknown as T;
}

afterAll(async () => {
  const directory = process.env.CLAUDE_RECORD_DIR;
  if (!directory || !cases.length) return;
  await new Promise(resolve => realTimeout(resolve, 20));
  const file = path.join(directory, `${path.basename(expect.getState().testPath ?? "unknown")}.json`);
  writeFileSync(file, JSON.stringify(cases.map(({ rec, test }) => rec.skipped ? { test, skipped: rec.skipped } : { test, ...(rec.fake ? { fake: true } : {}), options: rec.options, steps: rec.steps })));
});
