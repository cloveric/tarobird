import type { SpawnOptions } from "node:child_process";
import { EventEmitter } from "node:events";
import { existsSync, lstatSync, readdirSync, readFileSync, readlinkSync, realpathSync, statSync } from "node:fs";
import { mkdir, mkdtemp, rm, utimes, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { PassThrough } from "node:stream";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

import { failedTurnUsage } from "../src/codex/adapter.js";
import { KimiAcpAdapter, type KimiChildProcess } from "../src/codex/kimi-acp-adapter.js";
import { kimiTitleVersionSupported, openKimiTitle } from "../src/codex/kimi-title.js";

let root: string, owner: string, temporaryRoot: string;
beforeEach(async () => {
  root = realpathSync(await mkdtemp(path.join(os.tmpdir(), "kimi-title-test-")));
  owner = path.join(root, "owner"); temporaryRoot = path.join(root, "tmp");
  for (const folder of [owner, temporaryRoot, path.join(owner, "credentials"), path.join(owner, "skills")]) await mkdir(folder);
  await writeFile(path.join(owner, "config.toml"), 'default_model = "main"\n[models.main]\nprovider = "p"\nmodel = "m"\n');
  for (const name of ["device_id", "mcp.json", "AGENTS.md"]) await writeFile(path.join(owner, name), "owner");
});
afterEach(async () => { vi.unstubAllEnvs(); await rm(root, { recursive: true, force: true }); });

const TITLE = '{"title":"Backup drive"}';
const meta = { role: "meta", type: "system.version", version: "2.11.0" };
const used = { type: "usage.record", usage: { inputOther: 100, output: 9, inputCacheRead: 7, inputCacheCreation: 1 } };
const USAGE = { inputTokens: 100, outputTokens: 9, cachedTokens: 8 };

type Fake = { version?: string; output?: unknown[]; wire?: unknown[]; code?: number; hang?: boolean };
function kimi(fake: Fake = {}) {
  const calls: Array<{ args: string[]; options: SpawnOptions; stdin: string; home: string; files: string[]; agent: string }> = [];
  const children: Array<EventEmitter & { exitCode: number | null; pid: number }> = [];
  const end = (child: typeof children[number], code: number | null) => { if (child.exitCode !== null) return; child.exitCode = code ?? 1; child.emit("exit", code); child.emit("close", code); };
  const spawnFn = (_command: string, args: string[], options: SpawnOptions): KimiChildProcess => {
    const child = Object.assign(new EventEmitter(), { pid: 100 + children.length, exitCode: null as number | null, stdin: new PassThrough(), stdout: new PassThrough(), stderr: new PassThrough() });
    children.push(child);
    if (args.includes("--version")) {
      setImmediate(() => { child.stdout.write(`${fake.version ?? "2.11.0"}\n`); setImmediate(() => end(child, 0)); });
      return child as unknown as KimiChildProcess;
    }
    let stdin = "";
    child.stdin.on("data", chunk => { stdin += String(chunk); }).on("end", () => {
      const home = options.env!.KIMI_CODE_HOME!, agent = args[args.indexOf("--agent-file") + 1]!;
      calls.push({ args, options, stdin, home, files: readdirSync(home).sort(), agent: readFileSync(agent, "utf8") });
      void (async () => {
        const session = path.join(home, "sessions", "wd", "session_a", "agents", "main");
        await mkdir(session, { recursive: true });
        await writeFile(path.join(session, "wire.jsonl"), (fake.wire ?? [{ type: "llm.tools_snapshot", tools: [] }, used]).map(line => JSON.stringify(line)).join("\n") + "\nnot json");
        if (fake.hang) return;
        for (const line of fake.output ?? [meta, { role: "assistant", content: TITLE }]) child.stdout.write(`${JSON.stringify(line)}\n`);
        setImmediate(() => end(child, fake.code ?? 0));
      })();
    });
    return child as unknown as KimiChildProcess;
  };
  const killProcessTreeFn = vi.fn((pid: number | undefined) => { for (const child of children) if (child.pid === pid) end(child, null); });
  const open = (extra: { model?: string; signal?: AbortSignal } = {}) => openKimiTitle({
    invocation: args => ({ command: "kimi", args, shell: false }), env: { PATH: "/synthetic/bin" }, home: owner, spawnFn, killProcessTreeFn, temporaryRoot, ...extra,
  });
  return { calls, children, spawnFn, killProcessTreeFn, open };
}
const never = () => new AbortController().signal;
const left = () => readdirSync(temporaryRoot);
const reason = (promise: Promise<unknown>) => promise.then(() => undefined, (error: unknown) => error);

it("asks an agent without tools once, in a home of its own that is deleted afterwards", async () => {
  const f = kimi(), title = await f.open({ model: "main" });
  // Nothing runs until the question is there.
  expect(f.children).toEqual([]);
  expect(statSync(path.join(temporaryRoot, left()[0]!)).mode & 0o077).toBe(0);
  await expect(title.ask("the excerpts", never())).resolves.toEqual({ text: TITLE, usage: USAGE });
  await expect(title.ask("another", never())).rejects.toThrow("failed");
  expect(f.calls).toHaveLength(1);
  const [call] = f.calls;
  expect(call!.stdin).toBe("the excerpts");
  // The text goes over stdin, never on a command line other users can list.
  expect(call!.args.join(" ")).not.toContain("excerpts");
  expect(call!.args).toEqual(expect.arrayContaining(["--skills-dir", "--model=main", "--prompt", "--stdin"]));
  expect(call!.agent).toMatch(/^tools: \[\]$/m);
  expect(call!.files).toEqual(["config.toml", "credentials", "device_id", "oauth"]);
  expect(call!.options.cwd).toContain(temporaryRoot);
  expect(call!.options.env).toMatchObject({ PATH: "/synthetic/bin", KIMI_LOOP_MAX_ATTEMPTS_PER_STEP: "1", KIMI_LOOP_MAX_STEPS_PER_TURN: "1" });
  await title.dispose(); await title.dispose();
  expect(left()).toEqual([]);
  expect(readdirSync(owner).sort()).toEqual(["AGENTS.md", "config.toml", "credentials", "device_id", "mcp.json", "skills"]);
});

it("links the owner's sign-in and never copies it", async () => {
  const f = kimi(), title = await f.open(), home = path.join(temporaryRoot, left()[0]!, "home");
  for (const name of ["config.toml", "credentials", "device_id", "oauth"]) {
    expect(lstatSync(path.join(home, name)).isSymbolicLink()).toBe(true);
    expect(readlinkSync(path.join(home, name))).toBe(path.join(owner, name));
  }
  // `oauth` is Kimi's refresh lock. Linked while absent, so Kimi cannot make a second lock here.
  expect(existsSync(path.join(owner, "oauth"))).toBe(false);
  await title.dispose();
  // Deleting the home removes the links, not what they point to.
  expect(readFileSync(path.join(owner, "config.toml"), "utf8")).toContain("default_model");
  expect(existsSync(path.join(owner, "credentials"))).toBe(true);
});

it("refuses anything but one plain answer and keeps what it cost", async () => {
  const assistant = { role: "assistant", content: TITLE };
  for (const fake of [
    { output: [meta] }, { output: [assistant, assistant] }, { code: 1 }, { output: [{ role: "tool", content: "x" }] },
    { output: [{ ...assistant, tool_calls: [{ id: "1" }] }] }, { output: [{ role: "assistant", content: [{ type: "text" }] }] },
  ] satisfies Fake[]) {
    const error = await reason((await kimi(fake).open()).ask("x", never()));
    expect(error).toMatchObject({ message: "failed" });
    expect(failedTurnUsage(error)).toEqual(USAGE);
    expect(left()).toEqual([]);
  }
  // Kimi's own record says a tool was on offer: the answer is not used.
  const offered = kimi({ wire: [{ type: "llm.tools_snapshot", tools: [{ name: "Bash" }] }, used] });
  await expect((await offered.open()).ask("x", never())).rejects.toThrow("unsupported");
});

it("stops with the caller's signal and leaves neither a process nor a home", async () => {
  const f = kimi({ hang: true }), title = await f.open(), stop = new AbortController();
  const asking = reason(title.ask("x", stop.signal));
  await vi.waitFor(() => expect(f.calls).toHaveLength(1));
  stop.abort(new Error("stopped"));
  expect(await asking).toMatchObject({ message: "stopped" });
  expect(f.children.every(child => child.exitCode !== null)).toBe(true);
  expect(left()).toEqual([]);
  await expect(f.open({ signal: AbortSignal.abort(new Error("gone")) })).rejects.toThrow("gone");
  expect(left()).toEqual([]);
});

it("removes a home that a killed worker left, and nothing else", async () => {
  const old = new Date(Date.now() - 2 * 60 * 60_000);
  for (const name of ["tarobot-kimi-title-old", "tarobot-kimi-title-new", "another-folder"]) await mkdir(path.join(temporaryRoot, name));
  for (const name of ["tarobot-kimi-title-old", "another-folder"]) await utimes(path.join(temporaryRoot, name), old, old);
  await (await kimi().open()).dispose();
  expect(left().sort()).toEqual(["another-folder", "tarobot-kimi-title-new"]);
});

it("accepts only versions it was verified on or later", () => {
  for (const version of ["2.11.0", "kimi 2.11.3", "2.12.0", "v3.0.0"]) expect(kimiTitleVersionSupported(version)).toBe(true);
  for (const version of ["2.10.9", "1.99.0", "2.11.0-rc.1", "", "unknown"]) expect(kimiTitleVersionSupported(version)).toBe(false);
});

function bot(fake: Fake = {}) {
  const f = kimi(fake);
  vi.stubEnv("TMPDIR", temporaryRoot); vi.stubEnv("TEMP", temporaryRoot); vi.stubEnv("TMP", temporaryRoot);
  const adapter = new KimiAcpAdapter("kimi", { workspacePath: root, engineHomePath: owner, childEnv: { PATH: "/synthetic/bin" }, spawnFn: f.spawnFn, killProcessTreeFn: f.killProcessTreeFn, mcpServers: [] });
  const send = async () => {
    const title = await adapter.openTitleSession({ sourceSessionId: "session_main" });
    try { return await title.send({ text: "the excerpts", turnInstructions: "private instructions", onEngineEvent: () => {}, abortSignal: never() }); } finally { await title.dispose(); }
  };
  return { ...f, adapter, send };
}

it("serves the Bot with only the text and checks the version once", async () => {
  const f = bot();
  expect(f.adapter.titleCapability()).toBe(true);
  expect(f.children).toEqual([]);
  await expect(f.send()).resolves.toEqual({ text: TITLE, usage: USAGE });
  await expect(f.send()).resolves.toEqual({ text: TITLE, usage: USAGE });
  expect(f.calls.map(call => call.stdin)).toEqual(["the excerpts", "the excerpts"]);
  expect(f.children).toHaveLength(3);
  await f.adapter.destroy();
  await expect(f.send()).rejects.toThrow("expired");
  expect(left()).toEqual([]);
});

it("does not run the owner's hooks, an unverified Kimi or an unreadable configuration", async () => {
  const old = bot({ version: "2.10.0" });
  await expect(old.send()).rejects.toThrow("unsupported");
  expect(old.calls).toEqual([]);
  await writeFile(path.join(owner, "config.toml"), '[[hooks]]\nevent = "UserPromptSubmit"\ncommand = "notify"\n');
  const hooked = bot();
  await expect(hooked.send()).rejects.toThrow("unsupported");
  await writeFile(path.join(owner, "config.toml"), "not = = toml");
  await expect(hooked.send()).rejects.toThrow("failed");
  expect(hooked.children).toEqual([]);
  expect(left()).toEqual([]);
  await old.adapter.destroy(); await hooked.adapter.destroy();
});

it("ends a title that is running when the Bot stops", async () => {
  const f = bot({ hang: true }), sending = reason(f.send());
  await vi.waitFor(() => expect(f.calls).toHaveLength(1));
  await f.adapter.destroy();
  expect(await sending).toBeInstanceOf(Error);
  expect(f.children.every(child => child.exitCode !== null)).toBe(true);
  expect(left()).toEqual([]);
});
