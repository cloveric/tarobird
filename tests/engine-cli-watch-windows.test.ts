import type { ChildProcess } from "node:child_process";
import { mkdir, mkdtemp, rename, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { inspectEngineCli, type EngineCliSnapshot } from "../src/runtime/engine-cli-fingerprint.js";
import { EngineCliWatcher } from "../src/runtime/engine-cli-watcher.js";

const watched = vi.hoisted(() => [] as string[]);
vi.mock("node:fs", async importOriginal => {
  const fs = await importOriginal<typeof import("node:fs")>();
  return { ...fs, watch: (...args: Parameters<typeof fs.watch>) => { watched.push(String(args[0])); return fs.watch(...args); } };
});

const cleanups: Array<() => Promise<void> | void> = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup(); watched.length = 0; });
const child = { exitCode: null, signalCode: null } as ChildProcess;

/** The files of DeepSeek Desktop that its command shim starts. */
async function installDesktop(root: string, version: string): Promise<string> {
  const bin = path.join(root, "resources", "runtime", "cli", "bin"), shim = path.join(bin, "dsh.cmd");
  await mkdir(bin, { recursive: true });
  await writeFile(path.join(root, "DeepSeek Harness.exe"), version);
  await writeFile(path.join(root, "resources", "app.asar"), version);
  await writeFile(shim, [
    "@echo off",
    "setlocal DisableDelayedExpansion",
    'set "ELECTRON_RUN_AS_NODE=1"',
    '"%~dp0..\\..\\..\\..\\DeepSeek Harness.exe" --expose-internals "%~dp0..\\..\\..\\app.asar\\dsh\\node_modules\\@deepseek-ai\\dsh-desktop-host\\lib\\cli.js" %*',
    "exit /b %errorlevel%",
  ].join("\r\n") + "\r\n", { mode: 0o755 });
  return shim;
}

describe("watching a CLI installation on Windows", () => {
  it("holds no directory watch there and still finds the replaced installation", async () => {
    const parent = await mkdtemp(path.join(os.tmpdir(), "cli-watch-")), root = path.join(parent, "dsh-desktop");
    cleanups.push(() => rm(parent, { recursive: true, force: true }));
    const shim = await installDesktop(root, "one"), updates: EngineCliSnapshot[] = [];
    const watcher = new EngineCliWatcher({
      platform: "win32", pollIntervalMs: 25, settleMs: 50,
      inspect: () => inspectEngineCli("deepseek", { DSH_EXECUTABLE: shim }),
      onUpdateDetected: async ({ current }) => { updates.push(current); return true; },
    });
    cleanups.push(() => watcher.close());
    const before = watcher.track("bot", child, "deepseek", { DSH_EXECUTABLE: shim });
    expect(before.fingerprint).not.toBeNull();
    expect(watched).toEqual([]);

    await rename(root, root + ".old");
    await new Promise(resolve => setTimeout(resolve, 120));
    expect(updates).toEqual([]);
    await installDesktop(root, "two");
    await vi.waitFor(() => expect(updates).toHaveLength(1), 5_000);
    expect(updates[0]!.fingerprint).not.toBe(before.fingerprint);
  });

  it.runIf(process.platform === "win32")("lets DeepSeek Desktop's installer rename the installation directory", async () => {
    const parent = await mkdtemp(path.join(os.tmpdir(), "cli-watch-")), root = path.join(parent, "dsh-desktop");
    cleanups.push(() => rm(parent, { recursive: true, force: true }));
    const shim = await installDesktop(root, "one");
    const watcher = new EngineCliWatcher({ onUpdateDetected: async () => true });
    cleanups.push(() => watcher.close());
    const { watchDirs } = watcher.track("bot", child, "deepseek", { DSH_EXECUTABLE: shim });
    expect(watchDirs).toEqual(expect.arrayContaining([root, path.join(root, "resources"), path.dirname(shim)]));
    await rename(root, root + ".old");
  });
});
