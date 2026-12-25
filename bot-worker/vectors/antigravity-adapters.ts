// Records what both Antigravity adapters do in the test suites of the original,
// for `crates/engine-antigravity/tests/adapter_scenarios.rs`:
//   npx tsx bot-worker/vectors/antigravity-adapters.ts
// Runs the tests with fake `agy` processes against the real adapters through
// `antigravity-adapters-recorder.ts`.
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import * as fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { startVitest } from "vitest/node";

const here = path.dirname(fileURLToPath(import.meta.url)), root = path.resolve(here, "../..");
const recorder = path.join(here, "antigravity-adapters-recorder.ts");
const suites = ["antigravity-acp-adapter", "antigravity-adapter", "antigravity-runtime-policy", "antigravity-swarm", "antigravity-side", "antigravity-tasks", "antigravity-account-quota",
  "delegated-turn-outcomes", "engine-audit3-fixes", "engine-config-safety", "hub-tasks-swarm-compat", "quota-deepseek-pi-antigravity"].map((name) => `tests/${name}.test.ts`);
const isSuite = (id = "") => suites.some((suite) => id.split("?")[0] === path.join(root, suite));

/** Long runs of one letter as `{repeat x 1000}`. */
function shorten(text: string): string {
  const parts = [];
  let from = 0;
  for (let at = 0; at < text.length;) {
    let end = at + 1;
    while (text[end] === text[at]) end++;
    if (end - at >= 1000 && /[A-Za-z]/.test(text[at]!)) { parts.push(text.slice(from, at), `{repeat ${text[at]} ${end - at}}`); from = end; }
    at = end;
  }
  return parts.join("") + text.slice(from);
}

if (!process.env.AGY_RECORD_DIR) {
  // The tests get a home of their own, and no engine is on their PATH.
  const base = realpathSync(mkdtempSync(path.join(os.tmpdir(), "agy-record-")));
  const home = mkdtempSync(path.join(base, "home-"));
  try {
    spawnSync(process.execPath, [...process.execArgv, fileURLToPath(import.meta.url)], {
      cwd: root, stdio: "inherit", env: { PATH: "/usr/bin:/bin:/usr/sbin:/sbin", HOME: home, TMPDIR: base, AGY_RECORD_DIR: path.join(base, "log") },
    });
    const attempts = readdirSync(path.join(base, "log")).sort().map((file) => JSON.parse(readFileSync(path.join(base, "log", file), "utf8")));
    const scenarios = attempts.filter((attempt, index) => !attempts.slice(index + 1).some((later) => later.file === attempt.file && later.name === attempt.name));
    for (const scenario of scenarios) {
      let last = scenario.entries[0];
      // Only the pauses between entries matter; absolute times go into the texts of files.
      for (const entry of scenario.entries) {
        if (entry.t > last.t && !entry.fake === !last.fake) entry.after = entry.t - last.t;
        if (entry.mtime) entry.mtime -= entry.t;
        if (typeof entry.data === "string") {
          entry.data = entry.data.replace(/\b1[789]\d{11}(?:\.\d+)?\b/g, (time: string) => Math.abs(Number(time) - entry.t) < 86_400_000 * 30 ? `{now${Number(time) >= entry.t ? "+" : ""}${Math.round(Number(time) - entry.t)}}` : time);
        }
        last = { ...entry };
      }
      for (const entry of scenario.entries) { delete entry.t; delete entry.fake; }
    }
    const kept = scenarios.filter((scenario) => !scenario.skip);
    const failed = scenarios.filter((scenario) => scenario.state !== "pass");
    if (failed.length) throw new Error(`Failed while recording: ${failed.map((scenario) => scenario.name).join("; ")}`);
    for (const scenario of scenarios) delete scenario.state;
    const text = `[\n${kept.map((scenario) => shorten(JSON.stringify(scenario))).join(",\n")}\n]\n`;
    for (const own of [os.homedir(), base, root, "tarobot-test-tmp"]) {
      const at = text.indexOf(own);
      if (at >= 0) throw new Error(`A path of this computer is in the recording: ${text.slice(Math.max(0, at - 200), at + 100)}`);
    }
    writeFileSync(path.join(here, "antigravity-adapters.json"), text);
    console.log(`${kept.length} scenarios recorded`);
    for (const scenario of scenarios) if (scenario.skip) console.log(`not recorded (${scenario.skip}): ${scenario.file}: ${scenario.name}`);
  } finally { rmSync(base, { recursive: true, force: true, maxRetries: 5 }); }
} else {
  const vitest = await startVitest("test", suites, { root, watch: false, reporters: ["default"], silent: true, maxWorkers: 2, testTimeout: 30_000, retry: 2, experimental: { fsModuleCache: false } }, {
    cacheDir: path.join(process.env.TMPDIR!, "vite"),
    plugins: [{
      name: "record-antigravity", enforce: "pre",
      resolveId(source: string, importer?: string) {
        if (source.startsWith("virtual:agy-")) return `\0${source}`;
        if (isSuite(importer) && /\/codex\/antigravity-(acp-)?adapter\.js$/.test(source)) return recorder;
        const adapter = importer && path.dirname(importer) === path.join(root, "src/codex") && /\/antigravity-(acp-)?adapter\.ts$/.test(importer.split("?")[0]!);
        if (adapter && source === "./process-tree.js") return "\0virtual:agy-process-tree";
        if (adapter && source === "./antigravity-side.js") return "\0virtual:agy-side";
      },
      // Built-in modules never reach resolveId.
      transform(code: string, id: string) {
        if (isSuite(id)) return code.replace('from "node:fs/promises"', 'from "virtual:agy-fs"').replace('import("node:fs/promises")', 'import("virtual:agy-fs")');
      },
      load(id: string) {
        const wrapped = (file: string, name: string, hook: string) => `import * as real from ${JSON.stringify(path.join(root, "src/codex", file))};
export * from ${JSON.stringify(path.join(root, "src/codex", file))};
export const ${name} = (...args) => globalThis.agyRecorder ? globalThis.agyRecorder.${hook}(real.${name}, args) : real.${name}(...args);`;
        if (id === "\0virtual:agy-process-tree") return wrapped("process-tree.ts", "killProcessTree", "kill");
        if (id === "\0virtual:agy-side") return wrapped("antigravity-side.ts", "agyCleanupCommand", "clean");
        if (id !== "\0virtual:agy-fs") return;
        return Object.keys(fs).filter((name) => name !== "default").map((name) => `export const ${name} = (...args) => globalThis.agyRecordedFs.${name}(...args);`).join("\n");
      },
    }],
  });
  await vitest?.close();
}
