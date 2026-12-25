// Records what the Kimi adapter does in its own test suite, for
// `crates/engine-kimi/tests/acp_scenarios.rs`:
//   npx tsx bot-worker/vectors/kimi-acp.ts
// Runs the tests of `src/codex/kimi-acp-adapter.ts` with fake Kimi processes
// against the real adapter through `kimi-acp-recorder.ts`.
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { startVitest } from "vitest/node";

const here = path.dirname(fileURLToPath(import.meta.url)), root = path.resolve(here, "../..");
const recorder = path.join(here, "kimi-acp-recorder.ts");
const suites = ["tests/kimi-acp-adapter.test.ts", "tests/kimi-side-session.test.ts", "tests/kimi-history.test.ts"];

if (!process.env.KIMI_RECORD_DIR) {
  // The tests get a home of their own, and no engine is on their PATH.
  const base = realpathSync(mkdtempSync(path.join(os.tmpdir(), "kimi-record-")));
  const home = mkdtempSync(path.join(base, "home-"));
  try {
    spawnSync(process.execPath, [...process.execArgv, fileURLToPath(import.meta.url)], {
      cwd: root, stdio: "inherit", env: { PATH: "/usr/bin:/bin:/usr/sbin:/sbin", HOME: home, TMPDIR: base, KIMI_RECORD_DIR: path.join(base, "log") },
    });
    const attempts = readdirSync(path.join(base, "log")).sort().map((file) => JSON.parse(readFileSync(path.join(base, "log", file), "utf8")));
    const scenarios = attempts.filter((attempt, index) => !attempts.slice(index + 1).some((later) => later.file === attempt.file && later.name === attempt.name));
    for (const scenario of scenarios) {
      let last = scenario.entries[0].t;
      // Only the pauses between entries matter; absolute times go into the texts of files and hooks.
      for (const entry of scenario.entries) {
        const at = entry.t; delete entry.t;
        if (at - last > 2) entry.after = at - last;
        last = at;
        for (const key of ["data", "body"]) if (typeof entry[key] === "string") {
          entry[key] = entry[key].replace(/\b1[789]\d{11}(?:\.\d+)?\b/g, (time: string) => Math.abs(Number(time) - at) < 86_400_000 ? `{now${Number(time) >= at ? "+" : ""}${Math.round(Number(time) - at)}}` : time);
        }
      }
    }
    const kept = scenarios.filter((scenario) => !scenario.skip);
    const failed = kept.filter((scenario) => scenario.state !== "pass");
    if (failed.length) throw new Error(`Failed while recording: ${failed.map((scenario) => scenario.name).join("; ")}`);
    for (const scenario of scenarios) delete scenario.state;
    const text = `[\n${kept.map((scenario) => JSON.stringify(scenario)).join(",\n")}\n]\n`.replace(/([A-Za-z])\1{999,}/g, (run, letter) => `{repeat ${letter} ${run.length}}`);
    for (const own of [os.homedir(), base, root, "tarobot-test-tmp"]) {
      const at = text.indexOf(own);
      if (at >= 0) throw new Error(`A path of this computer is in the recording: ${text.slice(at - 200, at + 100)}`);
    }
    writeFileSync(path.join(here, "kimi-acp.json"), text);
    console.log(`${kept.length} scenarios recorded`);
    for (const scenario of scenarios) if (scenario.skip) console.log(`not recorded (${scenario.skip}): ${scenario.name}`);
  } finally { rmSync(base, { recursive: true, force: true, maxRetries: 5 }); }
} else {
  const vitest = await startVitest("test", suites, { root, watch: false, reporters: ["default"], silent: true, maxWorkers: 2, testTimeout: 30_000, retry: 3, experimental: { fsModuleCache: false } }, {
    cacheDir: path.join(process.env.TMPDIR!, "vite"),
    plugins: [{
      name: "record-kimi", enforce: "pre",
      resolveId(source: string, importer?: string) {
        if (source === "virtual:kimi-recorded-fs") return "\0kimi-recorded-fs";
        if (!importer || !suites.some((suite) => importer.split("?")[0] === path.join(root, suite))) return;
        if (source.endsWith("/codex/kimi-acp-adapter.js")) return recorder;
      },
      // Built-in modules never reach resolveId.
      transform(code: string, id: string) {
        if (suites.some((suite) => id.split("?")[0] === path.join(root, suite))) return code.replace('from "node:fs/promises"', 'from "virtual:kimi-recorded-fs"');
      },
      load(id: string) {
        if (id !== "\0kimi-recorded-fs") return;
        const names = ["appendFile", "mkdir", "mkdtemp", "readFile", "realpath", "rm", "symlink", "writeFile", "stat", "readdir", "access"];
        return names.map((name) => `export const ${name} = (...args) => globalThis.kimiRecordedFs.${name}(...args);`).join("\n");
      },
    }],
  });
  await vitest?.close();
}
