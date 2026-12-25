import { spawn, type ChildProcess } from "node:child_process";
import { once } from "node:events";
import { afterEach, describe, expect, it, vi } from "vitest";

import { EngineChildren } from "../src/codex/engine-children.js";

const engines: ChildProcess[] = [], shells: number[] = [];
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
afterEach(() => {
  vi.useRealTimers();
  for (const engine of engines.splice(0)) engine.kill("SIGKILL");
  for (const pid of shells.splice(0)) if (alive(pid)) process.kill(pid, "SIGKILL");
});

/** An engine with one command, in a process group of its own as Claude runs it. */
async function engineWithCommand(): Promise<{ engine: ChildProcess; shell: number }> {
  const engine = spawn(process.execPath, ["-e", `
    const shell = require("node:child_process").spawn("/bin/sh", ["-c", "sleep 60; true"], { detached: true, stdio: "ignore" });
    console.log(shell.pid); setInterval(() => {}, 1000);`], { stdio: ["ignore", "pipe", "inherit"] });
  engines.push(engine);
  const [data] = await once(engine.stdout!, "data") as [Buffer];
  const shell = Number(String(data));
  shells.push(shell);
  return { engine, shell };
}

describe.skipIf(process.platform === "win32")("what an engine started", () => {
  it.each([[true, false], [false, true]])("after a death nobody asked for (%s) its command goes on: %s", async (died, goesOn) => {
    const { engine, shell } = await engineWithCommand(), other = await engineWithCommand();
    const children = new EngineChildren(engine.pid);
    children.started("command", false);
    await new Promise(resolve => setTimeout(resolve, 1_500));
    engine.kill("SIGKILL");
    await once(engine, "exit");
    expect(alive(shell)).toBe(true);
    await children.end(died);
    expect(alive(shell)).toBe(goesOn);
    expect(alive(other.shell)).toBe(true);
  });

  function scripted(...listings: string[]) {
    vi.useFakeTimers();
    const execFileFn = vi.fn((_command: string, _args: string[], _options: object, done: (error: Error | null, stdout: string) => void) => { done(null, listings.shift() ?? ""); });
    const killTree = vi.fn(async (_pid: number) => {});
    return { execFileFn, killTree, children: new EngineChildren(100, { execFileFn: execFileFn as never, killTree, platform: "darwin" }) };
  }
  const start = "Fri Dec 25 18:55:41 2026";

  it("ends only its own children, and none whose number went to another process", async () => {
    const { children, killTree } = scripted(
      `  100     1  100 ${start}\n  200   100  200 ${start}\n  201   200  200 ${start}\n  202   100  202 ${start}\n  300     1  300 ${start}\n`,
      `  200     1  200 ${start}\n  201   200  200 ${start}\n  202     1  202 Fri Dec 25 19:00:00 2026\n  300     1  300 ${start}\n`);
    children.started("a", false);
    await vi.advanceTimersByTimeAsync(500);
    await children.end(true);
    expect(killTree.mock.calls).toEqual([[200]]);
  });

  it("finds the commands of an engine that a launcher started in its own process group", async () => {
    const { children, killTree } = scripted(
      `  90     1  90 ${start}\n  100    90  90 ${start}\n  101   100  90 ${start}\n  200   101  200 ${start}\n  201   200  201 ${start}\n`,
      `  90     1  90 ${start}\n  200     1  200 ${start}\n  201   200  201 ${start}\n`);
    children.started("a", false);
    await vi.advanceTimersByTimeAsync(500);
    await children.end(true);
    expect(killTree.mock.calls).toEqual([[200]]);
  });

  it("looks a moment after a start, not for a command that is over by then, and again for the next in line", async () => {
    const { children, execFileFn } = scripted();
    children.started("quick", false);
    children.finished("quick");
    await vi.advanceTimersByTimeAsync(1_000);
    expect(execFileFn).toHaveBeenCalledTimes(0);
    children.started("background", true);
    children.finished("background");
    await vi.advanceTimersByTimeAsync(1_000);
    expect(execFileFn).toHaveBeenCalledTimes(1);
    children.started("first", false);
    children.started("second", false);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(execFileFn).toHaveBeenCalledTimes(3);
    children.finished("first");
    await vi.advanceTimersByTimeAsync(2_000);
    expect(execFileFn).toHaveBeenCalledTimes(4);
    children.finished("second");
    await children.end(false);
    await vi.advanceTimersByTimeAsync(2_000);
    expect(execFileFn).toHaveBeenCalledTimes(4);
  });
});
