import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, it } from "vitest";
import { ProcessCodexAdapter } from "../src/codex/process-adapter.js";

let root = "";
afterEach(async () => { await rm(root, { recursive: true, force: true }); });

/** Takes a moment to end, as Codex does while it releases the thread. */
const APP_SERVER = `#!/bin/sh
echo $$ >> "$CODEX_HOME/starts"
trap 'sleep 0.4; exit 0' TERM
while :; do
  read -r line || { sleep 0.05; continue; }
  id=\${line#*\\"id\\":}; id=\${id%%,*}
  case "$line" in
    *'"method":"initialize"'*) echo "{\\"id\\":$id,\\"result\\":{}}";;
    *'"method":"thread/goal/get"'*) echo "{\\"id\\":$id,\\"result\\":{\\"goal\\":null}}";;
    *'"method":"thread/goal/clear"'*) echo "{\\"id\\":$id,\\"result\\":{\\"cleared\\":false}}";;
    *'"id":'*) echo "{\\"id\\":$id,\\"result\\":{\\"thread\\":{\\"id\\":\\"thread-1\\"}}}";;
  esac
done
`;
const isAlive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };

// `codex exec resume` is refused while another process still has the thread
// ("already has an active writer"): every message after the first one failed.
it.skipIf(process.platform === "win32")("answers a goal check only when its app-server is gone", async () => {
  root = await mkdtemp(path.join(os.tmpdir(), "process-goal-"));
  const executable = path.join(root, "fixture-codex");
  await mkdir(path.join(root, "home"));
  await writeFile(executable, APP_SERVER); await chmod(executable, 0o755);
  const adapter = new ProcessCodexAdapter(executable, { PATH: "/usr/bin:/bin", HOME: root, CODEX_HOME: path.join(root, "home") }, undefined, undefined, undefined, undefined, root);
  expect((await adapter.getThreadGoal("thread-1")).goal).toBeNull();
  expect((await adapter.clearThreadGoal("thread-1")).cleared).toBe(false);
  const starts = (await readFile(path.join(root, "home", "starts"), "utf8")).trim().split("\n").map(Number);
  expect(starts).toHaveLength(2);
  expect(starts.map(isAlive)).toEqual([false, false]);
});
