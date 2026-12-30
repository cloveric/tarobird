import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { trySpawnPtyScript } from "../src/hub/host-terminal.js";
import { spawnNativeTerminal, terminalEnvironment } from "../src/hub/native-terminal.js";

describe("terminal shell locale", () => {
  afterEach(() => vi.unstubAllEnvs());

  it("fills in UTF-8 on macOS only when no locale is set", () => {
    expect(terminalEnvironment({ HOME: "/h" }, "darwin")).toEqual({ HOME: "/h", TERM: "xterm-256color", COLORTERM: "truecolor", LC_CTYPE: "en_US.UTF-8" });
    for (const own of [{ LANG: "ja_JP.UTF-8" }, { LC_ALL: "C" }, { LC_CTYPE: "UTF-8" }]) {
      expect(terminalEnvironment(own, "darwin")).toEqual({ ...own, TERM: "xterm-256color", COLORTERM: "truecolor" });
    }
    for (const platform of ["linux", "win32"] as const) expect(terminalEnvironment({}, platform)).not.toHaveProperty("LC_CTYPE");
  });

  it.runIf(process.platform === "darwin")("echoes a command typed in Chinese on both macOS terminal backends", async () => {
    const home = await mkdtemp(path.join(os.tmpdir(), "terminal-locale-"));
    for (const name of ["LANG", "LC_ALL", "LC_CTYPE"]) vi.stubEnv(name, undefined);
    vi.stubEnv("HOME", home);
    vi.stubEnv("ZDOTDIR", home);
    vi.stubEnv("SHELL", "/bin/zsh");
    try {
      const handles = [
        await spawnNativeTerminal({ command: "/bin/zsh", args: ["-i"], label: "zsh", cwd: home, cols: 80, rows: 24 }),
        await trySpawnPtyScript(home, 80, 24),
      ].filter((handle) => handle !== undefined);
      expect(handles.length).toBeGreaterThan(0);
      for (const handle of handles) {
        let output = "";
        handle.onData((data) => { output += data; });
        await expect.poll(() => output, { timeout: 8000 }).toContain("%");
        handle.write("true 中文命令\r");
        await expect.poll(() => output, { timeout: 8000 }).toContain("中文命令");
        await handle.kill();
      }
    } finally {
      await rm(home, { recursive: true, force: true, maxRetries: 5 });
    }
  }, 30_000);
});
