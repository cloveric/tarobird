// Runs the original's own tests with a recorder around ClaudeStreamAdapter and
// collects what went in and out in claude-adapter.json.
// One test of bridge-shared-session counts abort listeners and fails, because the
// recorder has one of its own; a failed test still leaves its record.
// Run: node bot-worker/vectors/claude-adapter.mjs
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

const here = import.meta.dirname, root = path.resolve(here, "../..");
const TESTS = ["claude-app-mcp", "claude-history", "claude-isolated-answer", "claude-native-drain", "claude-native-goal", "claude-review-input",
  "claude-review-roundtrip", "claude-session-usage", "claude-side-session", "claude-stream-adapter-native-control", "claude-stream-adapter-native-input",
  "claude-stream-adapter-retry", "claude-stream-adapter", "claude-turn-recovery", "adapter-account-quota", "speed-modes", "engine-audit3-fixes",
  "native-search-mcp", "engine-config-safety", "claude-review-core", "core-claude-native-goal", "claude-resume-workspace", "fork-stale-block",
  "bridge-shared-session"];
// A small synthetic environment: nothing of the person who records may get into
// the file, and no engine CLI of this computer can be found.
const directory = mkdtempSync(path.join(os.tmpdir(), "claude-record-"));
const programs = path.join(directory, "programs");
mkdirSync(programs);
// For the tests' own scripts.
symlinkSync(process.execPath, path.join(programs, "node"));
try {
  const only = process.argv.slice(2);
  const files = (only.length ? only : TESTS).map(name => `tests/${name}.test.ts`);
  spawnSync(process.execPath, [path.join(root, "node_modules/vitest/vitest.mjs"), "run", "--config", path.join(here, "claude-adapter.vitest.ts"), ...files],
    { cwd: root, stdio: "inherit", env: { PATH: programs, HOME: directory, TMPDIR: os.tmpdir(), LANG: "en_US.UTF-8", SHELL: "/bin/sh", CLAUDE_RECORD_DIR: directory } });
  const records = readdirSync(directory).filter(file => file.endsWith(".test.ts.json")).sort();
  if (!records.length) throw new Error("Nothing was recorded.");
  const cases = records.flatMap(file => JSON.parse(readFileSync(path.join(directory, file), "utf8")));
  const text = `[\n${cases.map(item => JSON.stringify(item)).join(",\n")}\n]\n`;
  // The account name counts in a path only: that of a build machine is a common word.
  const user = os.userInfo().username, own = [os.homedir(), `/Users/${user}`, `/home/${user}`, ...Object.entries(process.env).filter(([key, value]) => /KEY|TOKEN|SECRET|PASS|AUTH|CRED|SESSION/i.test(key) && value && value.length >= 8).map(([, value]) => value)];
  if (own.some(value => text.includes(JSON.stringify(value).slice(1, -1)))) throw new Error("The recording contains values of this computer; not written.");
  const target = only.length ? path.join(os.tmpdir(), "claude-adapter-partial.json") : path.join(here, "claude-adapter.json");
  writeFileSync(target, text);
  console.log(`${cases.length} adapters, ${cases.filter(item => item.skipped).length} not recorded -> ${target}`);
} finally {
  rmSync(directory, { recursive: true, force: true });
}
