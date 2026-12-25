/** Runs the original adapter tests with recording adapters; see `pack.mjs`. */
import { mkdtempSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { defineConfig } from "vitest/config";

const root = path.resolve(import.meta.dirname, "../../..");

const tests = [
  "app-server-adapter", "app-server-adapter-retry", "app-server-audit-fixes", "app-server-goal-missing-thread",
  "app-server-history", "app-server-resume-usage", "app-server-side-session", "codex-agent-states",
  "codex-goal-approvals", "codex-goal-native", "process-adapter", "process-adapter-history", "speed-modes",
  "engine-config-safety", "audit3-review-fixes", "native-search-mcp", "adapter-account-quota",
  "engine-audit3-fixes", "codex-web-citations",
];

// No real engine can be started from here: PATH has only node and the system's own tools.
const programs = mkdtempSync(path.join(tmpdir(), "tb-record-bin-"));
symlinkSync(process.execPath, path.join(programs, "node"));
process.env.PATH = [programs, "/usr/bin", "/bin", "/usr/sbin", "/sbin"].join(path.delimiter);

export default defineConfig({
  root,
  plugins: [{
    name: "record-codex-adapters",
    enforce: "pre",
    resolveId(source: string, importer?: string) {
      const adapter = /codex\/(app-server-adapter|process-adapter)\.js$/.exec(source)?.[1];
      if (adapter && importer?.startsWith(path.join(root, "tests"))) return path.join(import.meta.dirname, `${adapter}.ts`);
      return undefined;
    },
    transform(code: string, id: string) {
      if (!id.endsWith("tests/codex-goal-native.test.ts")) return undefined;
      const start = code.indexOf("function fixture() {"), end = code.indexOf("\n}\n", start) + 3;
      const fixture = path.join(import.meta.dirname, "goal-fixture.ts");
      return `import { fixture } from ${JSON.stringify(fixture)};\n${code.slice(0, start)}${code.slice(end)}`
        // The way to the app-server and back takes more promises.
        .replace("i < 16", "i < 200");
    },
  }],
  test: { include: [...tests.map(name => `tests/${name}.test.ts`), "bot-worker/vectors/engine-codex/scenarios.test.ts"], setupFiles: ["./tests/setup-instance-env.ts", "./tests/setup-tmpdir.ts"], fileParallelism: true, maxWorkers: 4 },
});
