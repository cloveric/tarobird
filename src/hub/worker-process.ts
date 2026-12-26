import { standalonePackage, installedWorker } from "../host-cli/standalone-worker.js";
import { execFile, fork, spawn, type ChildProcess } from "node:child_process";
import { accessSync, constants, existsSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { StringDecoder } from "node:string_decoder";
import { z } from "zod";
import { idSchema } from "../client-protocol/index.js";
import { killProcessTree } from "../codex/process-tree.js";

/** Which program runs a Bot in the background. Both speak the same Hub
 * protocol, use the same files and never run for one Bot at the same time. */
export type WorkerKind = "native" | "node";
/** The native worker exits with this code, before it connects to the Hub, when
 * the Bot needs something only the Node worker offers. */
export const NATIVE_WORKER_UNSUPPORTED = 78;
/** The native worker exits with this code when an earlier worker of the Bot is
 * still alive, for example one that outlives a crashed Hub for some seconds. */
export const NATIVE_WORKER_LOCKED = 73;
/** The computer is short of something for a moment; the program is fine. */
const TRANSIENT_SPAWN_ERRORS = new Set(["EAGAIN", "EMFILE", "ENFILE", "ENOMEM", "ETXTBSY"]);
export const isTransientSpawnError = (error: unknown): boolean => TRANSIENT_SPAWN_ERRORS.has(String((error as NodeJS.ErrnoException | undefined)?.code));
/** One control message per line. They are small; a longer line is a fault. */
const MAX_CONTROL_LINE = 1024 * 1024;

const choiceSchema = z.enum(["native", "node"]);
const workerSettingsSchema = z.object({
  default: choiceSchema.optional(),
  bots: z.record(idSchema, choiceSchema).optional(),
}).strict();

/** `worker-runtime.json` in the Hub's folder lets an operator choose the worker
 * for the host or a single Bot. It is read at every start of a Bot, so a change
 * takes effect with that Bot's next restart. A damaged file means the Node
 * worker: the choice that has always worked. */
export function chosenWorker(hubDirectory: string, botId: string, env: NodeJS.ProcessEnv): WorkerKind {
  const forced = choiceSchema.safeParse(env.TAROBOT_BOT_WORKER?.trim().toLowerCase());
  if (forced.success) return forced.data;
  let text: string;
  try { text = readFileSync(path.join(hubDirectory, "worker-runtime.json"), "utf8"); }
  catch (error) { return (error as NodeJS.ErrnoException).code === "ENOENT" ? "native" : "node"; }
  try {
    const settings = workerSettingsSchema.parse(JSON.parse(text));
    return settings.bots?.[botId] ?? settings.default ?? "native";
  } catch { return "node"; }
}

export function nativeWorkerName(platform: NodeJS.Platform = process.platform): string {
  return platform === "win32" ? "tarobot-worker.exe" : "tarobot-worker";
}

/** The packaged worker lies beside the compiled Hub. `TAROBOT_WORKER_BINARY`
 * points a development Hub at a local build. */
export function findNativeWorker(entrypoint: string, env: NodeJS.ProcessEnv): string | undefined {
  const file = nativeWorkerPath(entrypoint, env);
  try {
    if (!statSync(file).isFile()) return undefined;
    accessSync(file, process.platform === "win32" ? constants.R_OK : constants.X_OK);
    return file;
  } catch { return undefined; }
}
/** Whether this installation is meant to have a native worker. The
 * standalone CLI requires its own verified worker. A checkout may have none. */
export const bringsNativeWorker = (entrypoint: string, env: NodeJS.ProcessEnv): boolean =>
  Boolean(env.TAROBOT_WORKER_BINARY?.trim()) || existsSync(path.dirname(nativeWorkerPath(entrypoint, env)));
function nativeWorkerPath(entrypoint: string, env: NodeJS.ProcessEnv): string {
  const override = env.TAROBOT_WORKER_BINARY?.trim();
  return override ? path.resolve(override) : path.resolve(path.dirname(entrypoint), "..", "native", `${process.platform}-${process.arch}`, nativeWorkerName());
}

/** Gives a program that is not Node the parent side of `fork()`'s channel:
 * `send`, `connected`, `"message"` and `"disconnect"`. Node's own channel has
 * no documented format for other programs and none at all on Windows, so the
 * native worker uses one JSON document per line on standard input and output. */
export function attachControlChannel(child: ChildProcess): ChildProcess {
  const { stdin, stdout } = child;
  // Without file descriptors to spare, spawn() returns a child without pipes
  // and reports the failure as an "error" event.
  let connected = Boolean(stdin && stdout);
  const disconnect = () => {
    if (!connected) return;
    connected = false;
    stdin?.end();
    child.emit("disconnect");
  };
  Object.defineProperty(child, "connected", { configurable: true, enumerable: true, get: () => connected });
  child.send = ((body: unknown, ...rest: unknown[]) => {
    const done = rest.find((value): value is (error: Error | null) => void => typeof value === "function");
    if (!connected || !stdin?.writable) {
      const error = Object.assign(new Error("Channel closed"), { code: "ERR_IPC_CHANNEL_CLOSED" });
      // Like fork(): the callback hears about it, otherwise an "error" event.
      process.nextTick(() => { if (done) done(error); else child.emit("error", error); });
      return false;
    }
    return stdin.write(`${JSON.stringify(body)}\n`, error => done?.(error ?? null));
  }) as ChildProcess["send"];
  child.disconnect = disconnect;
  if (!stdin || !stdout) return child;

  // The last message before an exit can still lie in the pipe when the exit is
  // reported. Callers rely on fork()'s order, so the exit waits for the pipe.
  // The limit covers a pipe kept open by some other process.
  const emit = child.emit.bind(child) as (event: string | symbol, ...args: unknown[]) => boolean;
  let ended = false, release: (() => void) | undefined;
  child.emit = ((event: string | symbol, ...args: unknown[]) => {
    if (event !== "exit" || ended) return emit(event, ...args);
    const timer = setTimeout(() => release?.(), 500);
    release = () => { release = undefined; clearTimeout(timer); ended = true; emit("exit", ...args); };
    return true;
  }) as ChildProcess["emit"];
  const finished = () => { ended = true; disconnect(); release?.(); };

  const decoder = new StringDecoder("utf8");
  let pending = "", skipping = false;
  stdout.on("data", (chunk: Buffer) => {
    pending += decoder.write(chunk);
    for (;;) {
      const end = pending.indexOf("\n");
      if (end < 0) break;
      const line = pending.slice(0, end);
      pending = pending.slice(end + 1);
      if (skipping) { skipping = false; continue; }
      if (!line.trim()) continue;
      let value: unknown;
      try { value = JSON.parse(line); } catch { continue; }
      child.emit("message", value, undefined);
    }
    if (pending.length > MAX_CONTROL_LINE) { pending = ""; skipping = true; }
  });
  stdout.once("end", finished);
  stdout.once("close", finished);
  stdout.on("error", finished);
  // A worker that has gone reports EPIPE here; its exit is handled elsewhere.
  stdin.on("error", disconnect);
  return child;
}

export interface WorkerLaunch {
  entrypoint: string;
  nativeWorker?: string;
  args: string[];
  env: NodeJS.ProcessEnv;
}

/** Every worker leads a process group of its own. `/bg` treats that group as
 * the work of one Bot; in the group of the Hub it would list, and stop, the
 * engines of all other Bots. */
const ownGroup = process.platform !== "win32";
export function startWorker({ entrypoint, nativeWorker, args, env }: WorkerLaunch): ChildProcess {
  if (standalonePackage && nativeWorker !== installedWorker()) throw new Error("standalone_worker_required");
  // The variable tells the worker that its standard streams are the channel; a
  // worker started by hand has no parent to answer to.
  if (nativeWorker) return attachControlChannel(spawn(nativeWorker, args, { env: { ...env, TAROBOT_CONTROL_STDIO: "1" }, detached: ownGroup, windowsHide: true, stdio: ["pipe", "pipe", "pipe"] }));
  return fork(entrypoint, args, { env, detached: ownGroup, execArgv: [], ...{ windowsHide: true }, stdio: ["ignore", "ignore", "pipe", "ipc"] });
}

/** Ends what a killed or crashed worker left in its group: its engine and the
 * commands of that engine would go on working on a turn nobody follows. A
 * worker that stops in order has ended its engine itself, and what still runs
 * then was put into the background on purpose. Windows has no such groups. */
export async function endWorkerLeftovers(pid: number | undefined): Promise<void> {
  if (!pid || !ownGroup) return;
  const listing = await new Promise<string>(resolve => execFile("ps", ["-eo", "pid=,ppid=,pgid="], { maxBuffer: 16 * 1024 * 1024, timeout: 5000 }, (error, stdout) => resolve(error ? "" : stdout)));
  const rows = listing.split("\n").map(line => line.trim().split(/\s+/).map(Number)).filter(row => row.length === 3 && row[2] === pid);
  const members = new Set(rows.map(row => row[0]));
  // Each tree is ended from its root, so commands in groups of their own go too.
  await Promise.all(rows.filter(row => !members.has(row[1]!)).map(row => killProcessTree(row[0], { graceMs: 1000 })));
}
