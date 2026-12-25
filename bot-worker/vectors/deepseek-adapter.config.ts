// Records every conversation the TypeScript tests hold with the DeepSeek
// adapter, for `engine-deepseek/src/deepseek_harness_adapter/tests/replay.rs`:
//   npx vitest run --config bot-worker/vectors/deepseek-adapter.config.ts
// writes deepseek-adapter.jsonl, one test per line. The gateway is always a
// scripted one; PATH is closed so that no installed program can be started.
import { rmSync } from "node:fs";
import path from "node:path";
import { defineConfig } from "vitest/config";

const root = path.resolve(import.meta.dirname, "../..");
const output = path.join(import.meta.dirname, "deepseek-adapter.jsonl");
rmSync(output, { force: true });

export default defineConfig({
  root,
  test: {
    include: [
      "tests/deepseek-harness-adapter.test.ts",
      "tests/deepseek-harness-adapter-retry.test.ts",
      "tests/deepseek-subagents.test.ts",
      "tests/deepseek-history.test.ts",
      "tests/deepseek-native-model-settings.test.ts",
      "tests/quota-deepseek-pi-antigravity.test.ts",
      "bot-worker/vectors/deepseek-adapter-scripts.ts",
    ],
    setupFiles: [
      "./tests/setup-instance-env.ts", "./tests/setup-tmpdir.ts", "./tests/setup-gateway-guard.ts",
      "./bot-worker/vectors/deepseek-adapter-recorder.ts",
    ],
    testTimeout: 30_000,
    env: { PATH: "/nonexistent", TZ: "Asia/Shanghai", TB_DEEPSEEK_RECORDING: output },
    fakeTimers: { now: 1_800_000_000_000 },
    fileParallelism: false,
  },
});
