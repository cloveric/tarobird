import { spawn, type ChildProcess } from "node:child_process";
import { once } from "node:events";

const engines: ChildProcess[] = [], shells: number[] = [];

export function alive(pid: number): boolean { try { process.kill(pid, 0); return true; } catch { return false; } }

/** A real process with one command, in a process group of its own as Claude runs it. */
export async function engineWithCommand(): Promise<{ engine: ChildProcess; shell: number }> {
  const engine = spawn(process.execPath, ["-e", `
    const shell = require("node:child_process").spawn("/bin/sh", ["-c", "sleep 60; true"], { detached: true, stdio: "ignore" });
    console.log(shell.pid); setInterval(() => {}, 1000);`], { stdio: ["ignore", "pipe", "inherit"] });
  engines.push(engine);
  const [data] = await once(engine.stdout!, "data") as [Buffer];
  const shell = Number(String(data));
  shells.push(shell);
  return { engine, shell };
}

/** For `afterEach`. */
export function endEnginesWithCommand(): void {
  for (const engine of engines.splice(0)) engine.kill("SIGKILL");
  for (const pid of shells.splice(0)) if (alive(pid)) process.kill(pid, "SIGKILL");
}
