/** The recording side of `pi-calls.config.ts`. */
import { mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { afterAll, expect } from "vitest";

// No engine CLI can be found from here on.
process.env.PATH = "/var/empty";

type Call = { name: string; [key: string]: unknown };
const calls: Call[] = [];

/** As JSON has it, with bytes and errors kept recognisable; functions have no recorded form. */
export function plain(value: unknown): unknown {
  const text = JSON.stringify(value, (_key, item) => {
    if (item?.type === "Buffer" && Array.isArray(item.data)) return { $base64: Buffer.from(item.data).toString("base64") };
    if (item instanceof Uint8Array) return { $base64: Buffer.from(item).toString("base64") };
    if (item instanceof AbortSignal) return undefined;
    return item;
  });
  return text === undefined ? null : JSON.parse(text);
}

const failure = (error: unknown) => {
  const { name, message, reason, allowed, operation, command, kind, provider } = error as Error & Record<string, unknown>;
  return plain({ name, message, reason, allowed, operation, command, kind, provider });
};

/** A result, or what was thrown. */
function record(name: string, args: unknown[], work: () => unknown): unknown {
  let call: Call;
  try { call = { name, args: plain(args) }; } catch { return work(); /* nested deeper than JSON can be written */ }
  calls.push(call);
  try {
    const result = work();
    call.result = plain(result);
    return result;
  } catch (error) {
    call.error = failure(error);
    throw error;
  }
}

/** Every member of `target` called through here is written to `log` with its answer, in the order of the calls. */
function traced<T extends object>(target: T, log: Call[]): T {
  return new Proxy(target, {
    get(object, key) {
      const member = Reflect.get(object, key) as unknown;
      if (typeof member !== "function") return member;
      return (...args: unknown[]) => traceOne(String(key), member.bind(object) as (...args: unknown[]) => unknown, args, log);
    },
  });
}

function traceOne(name: string, member: (...args: unknown[]) => unknown, args: unknown[], log: Call[]): unknown {
  const entry: Call = { name, args: plain(args) };
  log.push(entry);
  const output = args.find((arg): arg is { onOutput: (chunk: string) => void } => typeof (arg as { onOutput?: unknown } | undefined)?.onOutput === "function");
  if (output) {
    const chunks: string[] = [], onOutput = output.onOutput;
    entry.chunks = chunks;
    args = args.map(arg => arg === output ? { ...output, onOutput: (chunk: string) => { chunks.push(chunk); onOutput(chunk); } } : arg);
  }
  const settle = (result: unknown) => { entry.result = plain(result); return result; };
  const fail = (error: unknown): never => { entry.error = failure(error); throw error; };
  let result: unknown;
  try { result = member(...args); } catch (error) { return fail(error); }
  return result instanceof Promise ? result.then(settle, fail) : settle(result);
}

type Context = { controls: object; ask?: Function; approveBash?: Function; readNativeSettings?: Function; abortSignal?: AbortSignal };

async function command(real: (text: string, context: Context) => Promise<unknown>, text: string, context: Context): Promise<unknown> {
  const { controls, ask, approveBash, readNativeSettings, abortSignal, ...rest } = context;
  const log: Call[] = [];
  const call: Call = { name: "runPiNativeCommand", text, context: plain(rest), can: { ask: Boolean(ask), approveBash: Boolean(approveBash), readNativeSettings: Boolean(readNativeSettings) }, log };
  calls.push(call);
  const stopped = abortSignal?.aborted;
  if (stopped) call.stopped = true;
  const through = (name: string, member?: Function) => member ? { [name]: (...args: unknown[]) => traceOne(name, member as (...args: unknown[]) => unknown, args, log) } : {};
  const result = await real(text, { ...context, controls: traced(controls, log), ...through("ask", ask), ...through("approveBash", approveBash), ...through("readNativeSettings", readNativeSettings) });
  call.result = plain(result);
  // A stop that came in between has a moment of its own, which the recorded calls do not show.
  if (Boolean(abortSignal?.aborted) !== Boolean(stopped)) call.stoppedMeanwhile = true;
  return result;
}

/* eslint-disable @typescript-eslint/no-explicit-any */
export function wrap(name: string, real: any): any {
  if (name === "runPiNativeCommand") return (text: string, context: Context) => command(real, text, context);
  if (name === "PiTurnMapper") return class extends real {
    private readonly steps: unknown[] = [];
    constructor(sessionId: string) { super(sessionId); calls.push({ name, sessionId, steps: this.steps }); }
    apply(event: unknown): unknown {
      const out = super.apply(event);
      const { currentText, finalText, usage, lastAssistant, runStarted, settled, hasOpenTools } = this as Record<string, unknown>;
      this.steps.push(plain({ event, out, state: { currentText, finalText, usage, lastAssistant: Boolean(lastAssistant), runStarted, settled, hasOpenTools } }));
      return out;
    }
  };
  return (...args: unknown[]) => record(name, args, () => real(...args));
}

afterAll(() => {
  const file = path.basename(expect.getState().testPath!, ".test.ts"), dir = process.env.PI_CALLS_DIR!;
  mkdirSync(dir, { recursive: true });
  writeFileSync(path.join(dir, `${file}.json`), JSON.stringify(calls));
});
