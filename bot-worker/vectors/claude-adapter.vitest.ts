// Records the original's tests of the Claude adapter for
// bot-worker/crates/engine-claude/src/tests/replay.rs.
// Run: node bot-worker/vectors/claude-adapter.mjs
import path from "node:path";
import { defineConfig } from "vitest/config";

const root = path.resolve(import.meta.dirname, "../..");
const recorder = path.join(import.meta.dirname, "claude-adapter-recorder.ts");

export default defineConfig({
  root,
  plugins: [{
    name: "record-claude-adapter",
    enforce: "pre",
    transform(code: string, id: string) {
      if (!id.split("?")[0]!.endsWith("/src/codex/claude-stream-adapter.ts")) return;
      return `import * as __rec from ${JSON.stringify(recorder)};\n` + code
        .replace("export class ClaudeStreamAdapter implements", "class ClaudeStreamAdapterOriginal implements")
        .replace(/(?<!function )\bkillProcessTree\((?=(?:worker|existing|child|this)\b)/g, "__rec.kill(killProcessTree, (this as any).__recorder)(")
        + "\nexport const ClaudeStreamAdapter = __rec.wrap(ClaudeStreamAdapterOriginal);\nexport type ClaudeStreamAdapter = ClaudeStreamAdapterOriginal;\n";
    },
  }],
  test: {
    setupFiles: ["./tests/setup-instance-env.ts", "./tests/setup-tmpdir.ts", "./tests/setup-gateway-guard.ts"],
    cache: false,
    testTimeout: 60_000,
  },
});
