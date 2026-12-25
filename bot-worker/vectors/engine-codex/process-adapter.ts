import { ProcessCodexAdapter as Original } from "../../../src/codex/process-adapter.js";
import { recorded } from "./recorder.js";

export * from "../../../src/codex/process-adapter.js";

export const ProcessCodexAdapter = recorded("process", Original, args => {
  const [codexExecutable, childEnvOrSpawn, spawnArg, instructionsPath, configPath, engineHomePath, cwd, turnTimeoutMs, turnInactivityTimeoutMs, options] = args;
  return { codexExecutable, cwd, instructionsPath, engineHomePath, configPath, turnTimeoutMs, turnInactivityTimeoutMs,
    hasEnv: typeof childEnvOrSpawn === "object", hasSpawn: typeof childEnvOrSpawn === "function" || typeof spawnArg === "function", options };
}, [1, 2], 9);
