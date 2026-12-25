/**
 * Records what happens between an adapter and the outside while the original
 * tests run: every input (calls, engine output, answers of callbacks, aborts,
 * file changes, passing time) and every output (spawns, writes to stdin, kills,
 * callback calls, results), in order. The Rust tests feed the same inputs to
 * the port and compare the outputs.
 */
import { mkdirSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { expect, onTestFinished, vi } from "vitest";

import { failedTurnUsage } from "../../../src/codex/adapter.js";

type Json = unknown;
type Item = Record<string, Json>;

const nextTurn = setImmediate, nextTick = queueMicrotask;
const baseEnv = { ...process.env };
const tmpRoots = [...new Set([os.tmpdir(), process.env.TMPDIR ?? os.tmpdir()])].sort((a, b) => b.length - a.length);

/** Paths of the recording machine never enter the file. */
function anonymous(text: string): string {
  let result = text;
  // The home may be a temporary folder itself.
  if (baseEnv.HOME) result = result.replaceAll(baseEnv.HOME, "<HOME>");
  for (const root of tmpRoots) result = result.replaceAll(root, "<TMP>");
  result = result.replaceAll(process.cwd(), "<CWD>");
  return shortened(result);
}

/** Long runs of the same few characters, as in tests of size limits. */
function shortened(text: string): string {
  return text.replace(/([\s\S]{1,16}?)\1{199,}/g, (run, part: string) => `<RUN ${JSON.stringify(part)} ${run.length / part.length}>`);
}

class Run {
  readonly items: Item[] = [];
  private turn = 0;
  private loggedTurn = 0;
  private isWaiting = false;
  private tick = 0;
  private loggedTick = 0;
  private isTicking = false;
  private last: [number, number] = [Date.now(), performance.now()];
  private readonly files = new Map<string, string>();
  private readonly watched = new Set<string>();
  private ids = 0;
  private readonly signals = new Map<AbortSignal, number>();
  private readonly functions = new Map<Function, Function>();
  private readonly copies = new Map<object, object>();
  readonly children = new WeakMap<object, number>();
  spawns = 0;

  constructor(readonly file: string, readonly name: string) {}

  id(): number { return ++this.ids; }

  log(item: Item): void {
    if ("in" in item && item.in !== "file") this.checkFiles();
    const now: [number, number] = [Date.now(), performance.now()];
    const elapsed = Math.floor(Math.max(0, now[0] - this.last[0], now[1] - this.last[1]));
    if (elapsed > 0 || now[0] < this.last[0] || now[1] < this.last[1]) this.last = now;
    // On the real clock no timer runs between two items of the same turn.
    const isSameRun = this.turn === this.loggedTurn && this.tick === this.loggedTick;
    if (elapsed > 0 && (!isSameRun || vi.isFakeTimers())) item.ms = elapsed;
    // Work of the original that needed another turn of the event loop had it.
    if (this.turn !== this.loggedTurn) item.turn = 1;
    this.loggedTurn = this.turn;
    if (!this.isWaiting) { this.isWaiting = true; nextTurn(() => { this.isWaiting = false; this.turn++; }); }
    // Or at least a turn of the microtask queue.
    if (this.tick !== this.loggedTick) item.tick = 1;
    this.loggedTick = this.tick;
    if (!this.isTicking) { this.isTicking = true; nextTick(() => { this.isTicking = false; this.tick++; }); }
    this.items.push(item);
  }

  watch(directory: string | undefined): void {
    if (directory && tmpRoots.some(root => directory.startsWith(root + path.sep)) && !this.watched.has(directory)) this.watched.add(directory);
  }

  private checkFiles(): void {
    const seen = new Set<string>();
    const visit = (directory: string, depth: number) => {
      let names: string[] = [];
      try { names = readdirSync(directory); } catch { return; }
      for (const name of names) {
        const file = path.join(directory, name);
        try {
          const info = statSync(file);
          if (info.isDirectory()) { if (depth < 4) visit(file, depth + 1); continue; }
          if (!info.isFile() || info.size > 1024 * 1024) continue;
          seen.add(file);
          const text = readFileSync(file, "utf8");
          if (this.files.get(file) === text) continue;
          this.files.set(file, text);
          this.log({ in: "file", path: anonymous(file), text: anonymous(text) });
        } catch { /* Changed under us; the next look sees it. */ }
      }
    };
    for (const directory of this.watched) visit(directory, 0);
    for (const file of [...this.files.keys()]) if (!seen.has(file)) { this.files.delete(file); this.log({ in: "file", path: anonymous(file) }); }
  }

  /** `[as JSON, what to pass on]`. Functions in a passed value are replaced by recording ones. */
  take(value: unknown, name: string, isOurs: boolean): [Json, unknown] {
    if (value === undefined) return [undefined, undefined];
    if (typeof value === "string") return [anonymous(value), value];
    if (typeof value === "function") {
      const live = this.wrap(value as Function, name, isOurs);
      return [{ $fn: (live as { recordedId?: number }).recordedId }, live];
    }
    if (typeof value !== "object" || value === null) return [typeof value === "bigint" ? String(value) : value, value];
    if (value instanceof AbortSignal) return [this.signal(value, isOurs), value];
    if (value instanceof Error) return [this.error(value), value];
    if (value instanceof Uint8Array) return [{ $bytes: Buffer.from(value).toString("hex") }, value];
    if (Array.isArray(value)) {
      const parts = value.map((entry, index) => this.take(entry, `${name}.${index}`, isOurs));
      const changed = parts.some(([, live], index) => live !== value[index]);
      return [parts.map(([json]) => json ?? null), changed ? parts.map(([, live]) => live) : value];
    }
    const json: Record<string, Json> = {}, copy: Record<string, unknown> = {};
    let changed = false;
    for (const key of Object.keys(value)) {
      const original = (value as Record<string, unknown>)[key];
      const [entry, live] = this.take(original, name ? `${name}.${key}` : key, isOurs);
      if (entry !== undefined) json[key] = entry;
      copy[key] = live;
      changed ||= live !== original;
    }
    if (!changed) return [json, value];
    const known = this.copies.get(value) ?? copy;
    this.copies.set(value, known);
    return [json, known];
  }

  private signal(signal: AbortSignal, isOurs: boolean): Json {
    let id = this.signals.get(signal);
    if (id === undefined) {
      id = this.id();
      this.signals.set(signal, id);
      if (signal.aborted) return { $signal: id, reason: this.error(signal.reason) };
      signal.addEventListener("abort", () => this.log({ [isOurs ? "out" : "in"]: "abort", signal: id, reason: this.error(signal.reason) }), { once: true });
    }
    return { $signal: id };
  }

  error(error: unknown): Json {
    if (!(error instanceof Error)) return { text: anonymous(String(error)) };
    const code = (error as { code?: unknown }).code, usage = failedTurnUsage(error);
    const details = Object.fromEntries(Object.entries(error).filter(([key, value]) => !["name", "code"].includes(key) && ["string", "number", "boolean"].includes(typeof value)));
    // What the bridge may still call after a retryable failure.
    const receipt = (error as { retry?: Record<string, unknown> }).retry;
    if (receipt && typeof receipt === "object") Object.assign(receipt, this.take(receipt, "retry", true)[1]);
    const retry = receipt && this.take(receipt, "retry", true)[0];
    return { name: error.name, message: anonymous(error.message), ...(retry ? { retry } : {}), ...(code === undefined ? {} : { code }), ...(usage ? { usage } : {}), ...(Object.keys(details).length ? { details } : {}) };
  }

  /** `isOurs`: a function the adapter made, called by the test. */
  private wrap(original: Function, name: string, isOurs: boolean): Function {
    const known = this.functions.get(original);
    if (known) return known;
    const run = this, id = this.id();
    const recording = function (this: unknown, ...args: unknown[]) {
      const call = run.id();
      const taken = args.map(argument => run.take(argument, "", !isOurs));
      const json = taken.map(([entry]) => entry ?? null), live = taken.map(([, entry]) => entry);
      const item: Item = isOurs ? { in: "invoke", fn: id, name, op: call, args: json } : { out: "call", fn: id, name, call, args: json };
      run.log(item);
      const settle = (kind: string, value?: unknown): unknown => {
        const [entry, passed] = kind === "value" ? run.take(value, isOurs ? name : `${name}()`, isOurs) : [run.error(value), value];
        run.log(isOurs ? { out: "result", op: call, [kind]: entry } : { in: "answer", call, [kind]: entry });
        return passed;
      };
      let result: unknown;
      try { result = original.apply(this, live); } catch (error) { settle("error", error); throw error; }
      if (!(result instanceof Promise)) return settle("value", result);
      item.pending = 1;
      return result.then(value => settle("value", value), error => { settle("error", error); throw error; });
    };
    Object.assign(recording, { recordedId: id });
    this.functions.set(original, recording);
    this.functions.set(recording, recording);
    return recording;
  }

  env(env: NodeJS.ProcessEnv | undefined): Json {
    const entries = Object.entries(env ?? {}).filter(([key, value]) => value !== undefined && (key === "HOME" || baseEnv[key] !== value));
    return Object.fromEntries(entries.map(([key, value]) => [key, anonymous(value!)]));
  }

  /** Listens before the adapter does. */
  child(child: any): number {
    const id = ++this.spawns;
    this.children.set(child, id);
    const listen = (target: any, event: string, report: (...args: any[]) => Item) => (target?.on ?? target?.once)?.call(target, event, (...args: any[]) => this.log(report(...args)));
    const text = (chunk: any): Item => typeof chunk === "string" || !Buffer.isBuffer(chunk) ? { text: anonymous(String(chunk)) }
      : Buffer.from(chunk.toString("utf8")).equals(chunk) ? { text: anonymous(chunk.toString("utf8")) } : { hex: shortened(chunk.toString("hex")) };
    listen(child.stdout, "data", chunk => ({ in: "stdout", child: id, ...text(chunk) }));
    listen(child.stderr, "data", chunk => ({ in: "stderr", child: id, ...text(chunk) }));
    listen(child.stdin, "error", error => ({ in: "stdin-error", child: id, error: this.error(error) }));
    listen(child, "error", error => ({ in: "child-error", child: id, error: this.error(error) }));
    listen(child, "close", (code, signal) => ({ in: "close", child: id, code: code ?? null, ...(signal ? { signal } : {}) }));
    if (child.recordedBy === this) return id;
    child.recordedBy = this;
    const run = this, { kill } = child, { write, end } = child.stdin ?? {};
    const current = () => run.children.get(child);
    if (write) child.stdin.write = function (chunk: unknown, callback?: (error?: Error | null) => void) {
      const at = current();
      run.log({ out: "write", child: at, text: anonymous(String(chunk)) });
      return write.call(this, chunk, callback && ((error?: Error | null) => { if (error) run.log({ in: "write-error", child: at, error: run.error(error) }); callback(error); }));
    };
    if (end) child.stdin.end = function (chunk?: unknown) { run.log({ out: "end", child: current(), ...(chunk === undefined ? {} : { text: anonymous(String(chunk)) }) });
      try { return end.call(this, chunk); } catch (error) { run.log({ in: "end-error", child: current(), error: run.error(error) }); throw error; }
    };
    if (kill) child.kill = function (signal?: string) { run.log({ out: "kill", child: current(), signal: signal ?? "SIGTERM" }); return kill.call(this, signal); };
    return id;
  }

  spawn(original: Function): Function {
    const run = this;
    return function (this: unknown, command: string, args: string[], options: any) {
      let child: any, failure: unknown;
      try { child = original.call(this, command, args, options); } catch (error) { failure = error; }
      const item: Item = { out: "spawn", command: anonymous(command), args: args.map(anonymous), cwd: options?.cwd && anonymous(options.cwd), env: run.env(options?.env) };
      if (failure) { run.log({ ...item, error: run.error(failure) }); throw failure; }
      run.log({ ...item, child: run.spawns + 1, ...(child.pid ? { pid: true } : {}) });
      run.child(child);
      return child;
    };
  }

  save(): void {
    const directory = process.env.TB_RECORD_DIR;
    if (!directory || this.items.length === 0) return;
    const folder = path.join(directory, this.file);
    mkdirSync(folder, { recursive: true });
    writeFileSync(path.join(folder, `${String(readdirSync(folder).length).padStart(3, "0")}.json`), JSON.stringify({ file: this.file, name: this.name, items: this.items }));
  }
}

let current: Run | undefined;
function currentRun(): Run {
  const state = expect.getState(), name = state.currentTestName ?? "", file = path.basename(state.testPath ?? "").replace(/\.test\.ts$/, "");
  if (current && current.name === name && current.file === file) return current;
  const run = current = new Run(file, name);
  onTestFinished(() => { run.save(); if (current === run) current = undefined; });
  return run;
}

const recordedMethods = new Set([
  "getAccountQuota", "createSession", "sendUserMessage", "steerActiveTurn", "stopBackgroundWork", "validateExternalSession", "getContextUsage", "getThreadGoal",
  "setThreadGoal", "updateThreadGoal", "watchThreadGoal", "clearThreadGoal", "getHistoryPreview", "getHistoryState", "forkHistory", "rewindHistory", "sideCapability",
  "openSideSession", "getSpeedState", "supportsSessionSteering", "hasPendingNativeWork", "destroy", "isIdle",
]);

/** The adapter's class, whose instances record what others do with them. */
export function recorded<T extends new (...args: any[]) => object>(kind: string, original: T, describe: (args: any[]) => Record<string, unknown>, spawnIndexes: number[], optionsIndex: number): T {
  return new Proxy(original, {
    construct(target, args) {
      const run = currentRun(), live = [...args], adapter = run.id();
      const description = describe(args);
      for (const key of ["cwd", "configPath", "instructionsPath", "engineHomePath"]) {
        const value = description[key];
        if (typeof value === "string") run.watch(key.endsWith("Path") && key !== "engineHomePath" ? path.dirname(value) : value);
      }
      for (const index of spawnIndexes) if (typeof live[index] === "function") live[index] = run.spawn(live[index]);
      const { options, ...plain } = description;
      const [optionJson, liveOptions] = run.take(options ?? {}, "options", false);
      if (options !== undefined) live[optionsIndex] = liveOptions;
      const instance = Reflect.construct(target, live) as any;
      const env = instance.childEnv as NodeJS.ProcessEnv;
      for (const home of [env.CODEX_HOME, env.HOME && path.join(env.HOME, ".codex")]) run.watch(home);
      run.log({ in: "new", adapter, kind, ...(run.take(plain, "", false)[0] as object), env: run.env(env), options: optionJson });
      return new Proxy(instance, {
        get(object, property) {
          const value = Reflect.get(object, property, object);
          if (typeof property === "string" && typeof value === "function" && !recordedMethods.has(property)) run.log({ in: "private", name: property });
          // Tests put a goal pursuit in place by hand.
          if (property === "goalWatchers") return new Proxy(value as Map<string, unknown>, { get(map, name) {
            if (name === "set") return (thread: string, watcher: unknown) => { run.log({ in: "goal", adapter, thread }); map.set(thread, watcher); };
            const entry = Reflect.get(map, name, map);
            return typeof entry === "function" ? entry.bind(map) : entry;
          } });
          if (typeof property !== "string" || typeof value !== "function" || !recordedMethods.has(property)) return typeof value === "function" && !("mock" in value) ? value.bind(object) : value;
          return (...given: unknown[]) => {
            for (const input of given) if (input && typeof input === "object" && typeof (input as any).workspaceOverride === "string") run.watch((input as any).workspaceOverride);
            const op = run.id(), taken = given.map(argument => run.take(argument, "", false));
            run.log({ in: "call", adapter, op, method: property, args: taken.map(([entry]) => entry ?? null) });
            const finish = (result: string, outcome: unknown): unknown => {
              const [entry, passed] = result === "value" ? run.take(outcome, "", true) : [run.error(outcome), outcome];
              run.log({ out: "result", op, [result]: entry });
              return passed;
            };
            let result: unknown;
            try { result = value.apply(object, taken.map(([, entry]) => entry)); } catch (error) { finish("error", error); throw error; }
            if (!(result instanceof Promise)) return finish("value", result);
            return result.then(outcome => finish("value", outcome), error => { finish("error", error); throw error; });
          };
        },
        set(object, property, value) { run.log({ in: "private", name: `${String(property)}=` }); return Reflect.set(object, property, value, object); },
        defineProperty(object, property, descriptor) { run.log({ in: "private", name: `${String(property)}=` }); return Reflect.defineProperty(object, property, descriptor); },
      });
    },
  });
}
