import { lstat, mkdir, mkdtemp, readdir, readFile, rm, stat, symlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

import { withFailedTurnUsage, type AdapterUsage } from "./adapter.js";
import { observeEngineProcessExit } from "./engine-session-restart.js";
import type { KimiChildProcess, SpawnKimi } from "./kimi-acp-adapter.js";

/**
 * A conversation title is one non-interactive prompt (`kimi --prompt`) with an
 * agent that has no tools, in a Kimi home made for it and deleted afterwards.
 * Kimi always stores a session; here that session goes away with the home.
 *
 * The home holds links to the owner's `config.toml`, sign-in folders and
 * device files, so Kimi finds the same models and sign-in. Nothing in them is
 * read or copied here, and Kimi's refresh lock (`oauth/`) stays the owner's
 * own. There is no `mcp.json`, plugin, skill or AGENTS.md in it.
 *
 * Run against Kimi 2.11.0 with a loopback model and an owner home with an MCP
 * server, a skill and AGENTS.md files: the request had no tools and none of
 * their text, no MCP server started and the owner's home was unchanged.
 */
const SYSTEM = "You write a short title for a conversation from the excerpts you are given. You have no tools. Answer with the requested JSON only.";
const AGENT_FILE = `---\nname: conversation-title\ndescription: Writes a conversation title\ntools: []\n---\n${SYSTEM}\n`;
/** Linked by name. The two folders are linked even when absent, so Kimi can never keep a sign-in or lock of its own here. */
const LINKED_FOLDERS = ["credentials", "oauth"], LINKED_FILES = ["config.toml", "device_id", "region"];
const PREFIX = "tarobot-kimi-title-";
/** The first version this was verified on. An older one might read `tools: []` as every tool. */
const MINIMUM_VERSION = [2, 11, 0] as const;
const VERSION_TIMEOUT_MS = 5_000;
const EXIT_WAIT_MS = 2_000;
const STALE_MS = 60 * 60_000;
const MAX_OUTPUT_CHARS = 256 * 1024;

/** `unsupported`: this Kimi or its setup can never write a title this way, so asking again will not help. */
export class KimiTitleError extends Error {
  constructor(message: "unsupported" | "failed") { super(message); this.name = "KimiTitleError"; }
}

export interface KimiTitleOptions {
  /** The command line of the Bot's Kimi for these arguments. */
  invocation: (args: string[]) => { command: string; args: string[]; shell?: boolean };
  env: NodeJS.ProcessEnv;
  /** The home the Bot's own Kimi uses. */
  home: string;
  /** A model alias from the owner's configuration. Absent: Kimi's default. */
  model?: string;
  signal?: AbortSignal;
  spawnFn: SpawnKimi;
  killProcessTreeFn: (pid: number | undefined) => void | Promise<void>;
  temporaryRoot?: string;
}
export interface KimiTitleHome {
  /** One question, one answer. A second call is refused. */
  ask(text: string, signal: AbortSignal): Promise<{ text: string; usage?: AdapterUsage }>;
  /** Ends the process and deletes the home. Idempotent. */
  dispose(): Promise<void>;
}

export function kimiTitleVersionSupported(output: string): boolean {
  const found = /(?:^|\s)v?(\d+)\.(\d+)\.(\d+)(-)?/.exec(output);
  if (!found) return false;
  for (const [index, minimum] of MINIMUM_VERSION.entries()) {
    const part = Number(found[index + 1]);
    if (part !== minimum) return part > minimum;
  }
  return !found[4];
}

type Run = { code: number | null; output: string };
function run(child: KimiChildProcess, input: string | undefined, signal: AbortSignal): Promise<Run> {
  return new Promise((resolve, reject) => {
    let output = "";
    const failed = () => reject(new KimiTitleError("failed"));
    if (signal.aborted) { failed(); return; }
    signal.addEventListener("abort", failed, { once: true });
    child.once("error", failed);
    child.once("close", code => resolve({ code, output }));
    child.stderr?.on("data", () => undefined);
    child.stdout?.on("data", (chunk: Uint8Array | string) => {
      output += typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("utf8");
      if (output.length > MAX_OUTPUT_CHARS) failed();
    });
    child.stdin?.on?.("error", () => undefined);
    child.stdin?.end?.(input ?? "");
  });
}

export async function probeKimiTitleVersion(options: Pick<KimiTitleOptions, "invocation" | "env" | "spawnFn" | "killProcessTreeFn">): Promise<boolean> {
  const invocation = options.invocation(["--version"]);
  const child = options.spawnFn(invocation.command, invocation.args, { stdio: ["pipe", "pipe", "pipe"], shell: invocation.shell, env: options.env, windowsHide: true });
  try {
    const { code, output } = await run(child, undefined, AbortSignal.timeout(VERSION_TIMEOUT_MS));
    return code === 0 && kimiTitleVersionSupported(output);
  } catch {
    await options.killProcessTreeFn(child.pid);
    return false;
  }
}

function records(text: string): Record<string, unknown>[] {
  return text.split("\n").flatMap(line => {
    try {
      const value: unknown = JSON.parse(line);
      return typeof value === "object" && value !== null && !Array.isArray(value) ? [value as Record<string, unknown>] : [];
    } catch { return []; }
  });
}

/** Kimi's own record of the one session in this home: what it was offered and what it used. */
async function readRecord(home: string): Promise<{ offeredTools: boolean; usage?: AdapterUsage }> {
  const root = path.join(home, "sessions");
  const files = (await readdir(root, { recursive: true }).catch(() => [] as string[])).filter(file => path.basename(file) === "wire.jsonl");
  let offeredTools = false, usage: AdapterUsage | undefined;
  for (const file of files) for (const record of records(await readFile(path.join(root, file), "utf8").catch(() => ""))) {
    if (record.type === "llm.tools_snapshot" && !(Array.isArray(record.tools) && record.tools.length === 0)) offeredTools = true;
    if (record.type !== "usage.record") continue;
    const used = record.usage as Record<string, unknown> | undefined;
    const count = (key: string) => typeof used?.[key] === "number" && Number.isFinite(used[key]) ? used[key] : 0;
    usage = {
      inputTokens: (usage?.inputTokens ?? 0) + count("inputOther"), outputTokens: (usage?.outputTokens ?? 0) + count("output"),
      cachedTokens: (usage?.cachedTokens ?? 0) + count("inputCacheRead") + count("inputCacheCreation"),
    };
  }
  return { offeredTools, ...(usage ? { usage } : {}) };
}

/** A worker that was killed could not delete its home. Only this user's old folders with this name are touched. */
async function sweepStale(root: string): Promise<void> {
  for (const name of await readdir(root).catch(() => [] as string[])) {
    if (!name.startsWith(PREFIX)) continue;
    const target = path.join(root, name), info = await lstat(target).catch(() => undefined);
    if (!info?.isDirectory() || Date.now() - info.mtimeMs < STALE_MS || (process.getuid && info.uid !== process.getuid())) continue;
    await rm(target, { recursive: true, force: true }).catch(() => undefined);
  }
}

/** Prepares the home. No process is started and no excerpt is written until `ask`. */
export async function openKimiTitle(options: KimiTitleOptions): Promise<KimiTitleHome> {
  options.signal?.throwIfAborted();
  const temporaryRoot = options.temporaryRoot ?? os.tmpdir();
  await sweepStale(temporaryRoot);
  // mkdtemp creates the folder for this user only.
  const root = await mkdtemp(path.join(temporaryRoot, PREFIX));
  const home = path.join(root, "home"), cwd = path.join(root, "cwd"), skills = path.join(root, "skills"), agent = path.join(root, "agent.md");
  const remove = () => rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  let child: KimiChildProcess | undefined, disposal: Promise<void> | undefined, asked = false;
  const dispose = () => disposal ??= (async () => {
    if (child) {
      const exited = observeEngineProcessExit(child);
      await options.killProcessTreeFn(child.pid);
      await Promise.race([exited, sleep(EXIT_WAIT_MS, undefined, { ref: false })]);
    }
    await remove();
  })();
  try {
    for (const folder of [home, cwd, skills]) await mkdir(folder, { mode: 0o700 });
    await writeFile(agent, AGENT_FILE, { mode: 0o600 });
    for (const name of LINKED_FOLDERS) await symlink(path.join(options.home, name), path.join(home, name), process.platform === "win32" ? "junction" : "dir");
    for (const name of LINKED_FILES) {
      const source = path.join(options.home, name);
      if (await stat(source).then(info => info.isFile(), () => false)) await symlink(source, path.join(home, name), "file");
    }
    options.signal?.throwIfAborted();
  } catch (error) {
    await dispose();
    if (options.signal?.aborted) throw error;
    // Windows without the right to create file links. The files are not copied instead.
    throw new KimiTitleError((error as NodeJS.ErrnoException).code === "EPERM" ? "unsupported" : "failed");
  }
  return {
    dispose,
    async ask(text, signal) {
      if (asked || disposal) throw new KimiTitleError("failed");
      asked = true;
      signal.throwIfAborted();
      const invocation = options.invocation([
        "--agent-file", agent, "--skills-dir", skills, "--output-format", "stream-json",
        ...(options.model ? [`--model=${options.model}`] : []), "--prompt", "--stdin",
      ]);
      child = options.spawnFn(invocation.command, invocation.args, {
        stdio: ["pipe", "pipe", "pipe"], shell: invocation.shell, cwd, windowsHide: true,
        env: {
          ...options.env, KIMI_CODE_HOME: home,
          // One request: no retry, no second step, and nothing that outlives it.
          KIMI_LOOP_MAX_ATTEMPTS_PER_STEP: "1", KIMI_LOOP_MAX_STEPS_PER_TURN: "1", KIMI_DISABLE_CRON: "1",
          KIMI_CODE_NO_AUTO_UPDATE: "1", KIMI_CODE_MODEL_CATALOG_REFRESH_ON_START: "0",
        },
      });
      let usage: AdapterUsage | undefined;
      try {
        const { code, output } = await run(child, text, signal);
        const record = await readRecord(home);
        usage = record.usage;
        if (record.offeredTools) throw new KimiTitleError("unsupported");
        const messages = records(output).filter(message => message.role !== "meta");
        const [reply] = messages;
        if (code !== 0 || messages.length !== 1 || reply?.role !== "assistant" || typeof reply.content !== "string" ||
            (Array.isArray(reply.tool_calls) && reply.tool_calls.length)) throw new KimiTitleError("failed");
        return { text: reply.content, ...(usage ? { usage } : {}) };
      } catch (error) {
        usage ??= (await readRecord(home)).usage;
        await dispose();
        throw withFailedTurnUsage(signal.aborted ? (signal.reason instanceof Error ? signal.reason : new Error("Aborted"))
          : error instanceof KimiTitleError ? error : new KimiTitleError("failed"), usage);
      }
    },
  };
}
