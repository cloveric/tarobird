// Setup file of deepseek-adapter.config.ts: puts a recorder between the tests
// and the adapter. A recording is one list in the order things happened:
//   what comes in: `new`, `call`, `abort`, `frame`, `disconnect`, `reconnect`,
//     `answer`, `done` (of an event), `decision`, `activity`, `file`
//   what goes out: `ask` (the gateway), `event`, `progress`, `approval`,
//     `captured`, `return`, `handled` (of a frame), `state` (the goal file)
// with the time since the start of the test in milliseconds. Outside of fake
// timers that time stands still except when a timer fires, and then it is the
// time the timer was due, so that a slow computer changes nothing.
import { appendFileSync, existsSync, readdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, vi } from "vitest";
import { bindTaskEventSink, engineTaskInput, taskEventInput } from "../../src/runtime/task-input.js";
import { failedTurnUsage } from "../../src/codex/adapter.js";

const BASE = 1_800_000_000_000;
const state = vi.hoisted(() => ({ uuid: 0, renamed: (_from: string, _to: string) => {} }));

vi.mock("node:crypto", async (original) => {
  const real = await original<typeof import("node:crypto")>();
  const randomUUID = () => `00000000-0000-4000-8000-${String(++state.uuid).padStart(12, "0")}`;
  return { ...real, randomUUID, default: { ...real, randomUUID } };
});
vi.mock("node:fs/promises", async (original) => {
  const real = await original<typeof import("node:fs/promises")>();
  const rename: typeof real.rename = async (from, to) => { state.renamed(String(from), String(to)); return real.rename(from, to); };
  // At once, or the virtual time of a recording would depend on the disk.
  const directory: any = async (place: string) => realpathSync(place);
  return { ...real, rename, realpath: directory, default: { ...real, rename, realpath: directory } };
});
vi.mock("../../src/codex/deepseek-harness-adapter.js", async (original) => {
  const real = await original<typeof import("../../src/codex/deepseek-harness-adapter.js")>();
  class DeepSeekHarnessAdapter {
    constructor(options: any) { return record(real.DeepSeekHarnessAdapter as any, options); }
  }
  return { ...real, DeepSeekHarnessAdapter };
});

type Entry = Record<string, unknown> & { k: string };
let entries: Entry[] = [];
let adapters = 0, calls = 0, questions = 0, events = 0, signals = 0, frames = 0, disorder = 0, job = 0, nextJob = false;
let known = new WeakMap<AbortSignal, number>();
let directories = new Set<string>();
let written = new Map<string, string | null>();
let statePaths = new Set<string>();
const temporary = os.tmpdir();

// --- time ---
const RealDate = globalThis.Date, realSetTimeout = globalThis.setTimeout, realRandom = Math.random;
let virtual = 0, elapsed = 0, lastDate: DateConstructor | undefined, lastNow = 0;
class RecordedDate extends RealDate {
  constructor(...input: any[]) { if (input.length) super(...input as [any]); else super(BASE + virtual); }
  static override now() { return BASE + virtual; }
}
const recordedSetTimeout = ((callback: (...args: any[]) => void, delay = 0, ...args: any[]) => {
  const due = virtual + Math.max(1, Number(delay) || 0);
  return realSetTimeout((...given: any[]) => {
    if (due < virtual) disorder++;
    virtual = Math.max(virtual, due);
    callback(...given);
  }, delay, ...args);
}) as typeof setTimeout;
Object.assign(recordedSetTimeout, realSetTimeout);
globalThis.Date = RecordedDate as DateConstructor;
globalThis.setTimeout = recordedSetTimeout;
function now(): number {
  const current = globalThis.Date;
  if (current !== lastDate) { lastDate = current; lastNow = current.now(); }
  const at = current.now();
  if (at > lastNow) elapsed += at - lastNow;
  lastNow = at;
  return elapsed;
}

// --- values ---
const short = (text: string) => text.replaceAll(`/private${temporary}`, "<tmp>").replaceAll(temporary, "<tmp>");
function plain(value: unknown): any {
  const text = JSON.stringify(value, (_key, item) => {
    if (typeof item === "function") return undefined;
    // The native event leaves out a flag that is off.
    if (_key === "delta" && item === false) return undefined;
    if (item instanceof AbortSignal) return undefined;
    if (item instanceof Error) return problem(item);
    if (typeof item === "string") return short(item);
    return item;
  });
  return text === undefined ? undefined : JSON.parse(text);
}
function problem(error: any): any {
  if (!(error instanceof Error) && !(error && typeof error === "object" && "name" in error && "message" in error)) return { name: "", message: short(String(error)) };
  const receipt = (error as any).retry, usage = failedTurnUsage(error);
  return {
    name: error.name, message: short(error.message),
    ...plain({ code: error instanceof DOMException ? undefined : (error as any).code, reason: (error as any).reason, method: (error as any).method, details: (error as any).details }),
    ...(receipt ? { receipt: plain(receipt) } : {}), ...(usage ? { usage: plain(usage) } : {}),
  };
}
function add(k: string, more: Record<string, unknown>): Entry {
  const entry = { k, t: now(), m: job, ...more };
  // Entries of the same job follow each other without anything in between.
  if (!nextJob) { nextJob = true; queueMicrotask(() => { job++; nextJob = false; }); }
  entries.push(entry);
  return entry;
}
const thenable = (value: any): value is Promise<unknown> => typeof value?.then === "function";

/** The adapter replaces its goal file. */
state.renamed = (from, to) => {
  if (!statePaths.has(to)) return;
  const content = readFileSync(from).toString("base64");
  written.set(to, content);
  add("state", { path: short(to), content });
};

/** The files a test prepares: everything in the temporary directories its options name. */
function files(): void {
  const seen = new Set<string>();
  const walk = (place: string) => {
    if (!existsSync(place)) return;
    const info = statSync(place);
    if (info.isDirectory()) {
      seen.add(place);
      if (!written.has(place)) { written.set(place, null); add("file", { path: short(place), directory: true }); }
      for (const name of readdirSync(place).sort()) walk(path.join(place, name));
    } else if (info.isFile() && info.size < 1_000_000) {
      seen.add(place);
      const content = readFileSync(place).toString("base64");
      if (written.get(place) === content) return;
      written.set(place, content);
      add("file", { path: short(place), content });
    }
  };
  for (const directory of [...directories]) walk(directory);
  for (const place of [...written.keys()]) if (!seen.has(place)) { written.delete(place); add("file", { path: short(place), gone: true }); }
}
function follow(place: unknown): void {
  if (typeof place !== "string" || !place.startsWith(temporary)) return;
  directories.add(path.join(temporary, path.relative(temporary, place).split(path.sep)[0]!));
}
function signalId(signal: AbortSignal | undefined): any {
  if (!signal) return undefined;
  let id = known.get(signal);
  if (id === undefined) {
    known.set(signal, id = ++signals);
    if (signal.aborted) return { id, aborted: problem(signal.reason) };
    const own = id;
    signal.addEventListener("abort", () => add("abort", { signal: own, reason: problem(signal.reason) }), { once: true });
  }
  return { id };
}
/** Runs a callback of the test and notes when what it returned is over. */
function answered(id: number, k: string, entry: Entry, run: () => any, describe: (value: any) => Record<string, unknown>): any {
  let value: any;
  try { value = run(); } catch (error) { entry.how = "throw"; entry.error = problem(error); throw error; }
  if (!thenable(value)) { entry.how = "sync"; Object.assign(entry, describe(value)); return value; }
  entry.how = "wait";
  return value.then(
    (result: any) => { add(k, { id, ...describe(result) }); return result; },
    (error: any) => { add(k, { id, error: problem(error) }); throw error; },
  );
}
const eventSink = (sink: any, from: Record<string, unknown>) => sink && bindTaskEventSink(((event: unknown) => {
  const id = ++events;
  return answered(id, "done", add("event", { id, ...from, event: plain(event) }), () => sink(event), () => ({}));
}) as any, taskEventInput(sink)!);
const approver = (handler: any, from: Record<string, unknown>) => handler && ((request: any) => {
  const id = ++events;
  return answered(id, "decision", add("approval", { id, ...from, request: plain(request) }), () => handler(request), value => ({ value: plain(value) }));
});

// --- adapter ---
const KEPT = ["createSession", "sendUserMessage", "getAccountQuota", "steerActiveTurn", "supportsSessionSteering", "listTasks", "stopTask", "stopBackgroundWork",
  "validateExternalSession", "listExternalSessions", "getContextUsage", "getThreadGoal", "setThreadGoal", "watchThreadGoal", "clearThreadGoal",
  "getHistoryPreview", "getHistoryState", "forkHistory", "destroy", "configureSession", "ensureGoalStateLoaded"];
const ASKED: Record<string, (args: any[]) => unknown> = {
  request: ([method, payload]) => ({ method, payload }),
  connect: () => ({}), close: () => ({}), desktopIsIdle: () => ({}),
  respond: ([rpcId, value]) => ({ rpcId, value }), respondError: ([rpcId, error]) => ({ rpcId, error }),
  cancelPrompt: ([sessionId, sourceRpcId, keepGoal]) => ({ sessionId, sourceRpcId, keepGoal }),
  steerPrompt: ([input]) => input, pauseGoalForBudget: ([input]) => input,
  installAppTools: ([{ sessionId, sourceRpcId }]) => ({ sessionId, sourceRpcId }),
};

function record(Real: new (options: any) => any, options: any): any {
  const a = ++adapters;
  const { gateway, sharedHome, childEnv, ...rest } = options;
  for (const place of [options.configPath, options.goalStatePath, sharedHome, childEnv?.HOME, childEnv?.DSH_HOME]) follow(place);
  files();
  const holds = () => gateway.holdsDesktopInstallation === true;
  let held = holds();
  const checkHolds = () => { if (holds() !== held) { held = !held; add("holds", { a, held }); } };
  add("new", {
    a, options: plain(rest), holds: held,
    sharedHome: typeof sharedHome === "function" ? { ask: true } : plain(sharedHome), childEnv: plain(childEnv),
    office: gateway.officeToolTimeoutMs ?? null,
    can: Object.keys(ASKED).filter(name => typeof gateway[name] === "function"),
  });
  if (options.goalStatePath) statePaths.add(options.goalStatePath);
  const handlers = (given: any) => ({
    onMuxFrame: frame(given.onMuxFrame, "mux"), onHostFrame: frame(given.onHostFrame, "host"),
    onDisconnect: given.onDisconnect && ((error: any) => { checkHolds(); add("disconnect", { a, error: problem(error) }); return given.onDisconnect(error); }),
    onReconnect: given.onReconnect && ((reason: any) => {
      checkHolds();
      const id = ++frames; add("reconnect", { a, id, reason: plain(reason) });
      return handled(id, given.onReconnect(reason));
    }),
  });
  const handled = (id: number, result: any) => thenable(result)
    ? result.then((value: any) => { add("handled", { id }); return value; }, (error: any) => { add("handled", { id, error: problem(error) }); throw error; }) : result;
  const frame = (handler: any, channel: string) => (value: any) => {
    checkHolds();
    const id = ++frames; add("frame", { a, id, channel, rpcId: value.rpcId, payload: plain(value.payload) });
    return handled(id, handler(value));
  };
  const wrapped = new Proxy(gateway, {
    get(target, name: string) {
      const value = target[name];
      if (typeof value !== "function" || !ASKED[name]) return value;
      return (...args: any[]) => {
        const id = ++questions, payload = plain(ASKED[name]!(args));
        const signal: AbortSignal | undefined = name === "request" ? args[2] : undefined;
        const by = signal && (known.get(signal) ?? "own"); // Whose signal stops the request.
        const entry = add("ask", { a, id, method: name === "request" ? payload.method : `@${name}`, payload: name === "request" ? payload.payload : payload, ...(by ? { by } : {}) });
        if (name === "connect") args[0] = handlers(args[0]);
        if (name === "installAppTools" && args[0].onActivity) {
          const active = args[0].onActivity;
          args[0] = { ...args[0], onActivity: () => { add("activity", { ask: id }); active(); } };
        }
        // A gateway method may read who called it, so it runs on the test's own object.
        const outcome = answered(id, "answer", entry, () => target[name](...args), result => ({ value: plain(result) }));
        return thenable(outcome) ? outcome.then((result: any) => { checkHolds(); return result; }) : outcome;
      };
    },
  });
  const asks = typeof sharedHome === "function" ? () => {
    const id = ++questions;
    return answered(id, "answer", add("ask", { a, id, method: "@sharedHome", payload: {} }), sharedHome, result => ({ value: plain(result) }));
  } : sharedHome;
  const adapter = new Real({ ...options, gateway: wrapped, ...(sharedHome === undefined ? {} : { sharedHome: asks }) });
  return new Proxy(adapter, {
    get(target, name: string) {
      const value = target[name];
      if (value instanceof Map) return new Proxy(value, {
        get(map, key: string) {
          const own = (map as any)[key];
          if (["set", "delete", "clear"].includes(key)) add("poke", { a, name });
          return typeof own === "function" ? own.bind(map) : own;
        },
      });
      if (!KEPT.includes(name)) {
        if (["gateway", "offerHistoryAnchor"].includes(name)) add("poke", { a, name });
        return typeof value === "function" ? value.bind(target) : value;
      }
      return (...args: any[]) => {
        const id = ++calls, from = { call: id };
        files(); checkHolds();
        const last = args.at(-1);
        const input = last && typeof last === "object" ? last : undefined;
        for (const file of input?.files ?? []) follow(file);
        files();
        add("call", {
          a, id, method: name, args: plain(args),
          signal: signalId(input?.abortSignal ?? input?.signal),
          has: input ? Object.keys(input).filter(key => typeof input[key] === "function") : [],
          tools: input?.appPlatformTools ? true : undefined,
          sinkInput: input?.onEngineEvent ? taskEventInput(input.onEngineEvent) : undefined,
        });
        if (input) args[args.length - 1] = {
          ...input,
          ...(input.onEngineEvent ? { onEngineEvent: eventSink(input.onEngineEvent, from) } : {}),
          ...(input.onApprovalRequest ? { onApprovalRequest: approver(input.onApprovalRequest, from) } : {}),
          ...(input.onProgress ? { onProgress: (text: string) => { add("progress", { ...from, text }); return input.onProgress(text); } } : {}),
          ...(input.onTurnConfigCaptured ? { onTurnConfigCaptured: () => { add("captured", from); return input.onTurnConfigCaptured(); } } : {}),
        };
        const ended = (result: any) => ({
          id, value: plain(result),
          ...(name === "listTasks" ? { bound: result.tasks.map((task: any) => engineTaskInput(task) ?? null) } : {}),
        });
        let result: any;
        try { result = value.apply(target, args); } catch (error) { add("return", { id, error: problem(error) }); throw error; }
        if (!thenable(result)) { add("return", ended(result)); return result; }
        return result.then((output: any) => { add("return", ended(output)); return output; }, (error: any) => { add("return", { id, error: problem(error) }); throw error; });
      };
    },
    set(target, name, value) { add("poke", { a, name: String(name) }); target[name as string] = value; return true; },
  });
}

beforeEach(() => {
  entries = []; adapters = calls = questions = events = signals = frames = disorder = 0;
  known = new WeakMap(); directories = new Set(); written = new Map(); statePaths = new Set();
  virtual = elapsed = job = 0; lastDate = undefined; state.uuid = 0;
  let seed = 1;
  Math.random = () => { seed = seed * 48271 % 2147483647; return seed / 2147483647; };
});
afterEach((context) => {
  Math.random = realRandom;
  if (!entries.some(entry => entry.k === "new")) return;
  // What the adapter still writes belongs to the recording.
  files();
  add("end", {});
  const names = []; for (let task: any = context.task; task?.name; task = task.suite) names.unshift(task.name);
  const file = path.basename(context.task.file.name).replace(/\.(test\.)?ts$/, "");
  const line = { file, name: names.filter(name => !name.endsWith(".ts")).join(" > "), failed: context.task.result?.state === "fail", disorder, entries };
  appendFileSync(process.env.TB_DEEPSEEK_RECORDING!, `${JSON.stringify(line)}\n`);
});
