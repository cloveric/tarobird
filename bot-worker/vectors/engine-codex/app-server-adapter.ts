import { CodexAppServerAdapter as Original } from "../../../src/codex/app-server-adapter.js";
import { recorded } from "./recorder.js";

export * from "../../../src/codex/app-server-adapter.js";

export const CodexAppServerAdapter = recorded("app-server", Original, args => {
  const [codexExecutable, cwd, childEnvOrSpawn, spawnArg, instructionsPath, engineHomePath, configPath, turnTimeoutMs, turnInactivityTimeoutMs, threadReadTimeoutMs, options] = args;
  return { codexExecutable, cwd, instructionsPath, engineHomePath, configPath, turnTimeoutMs, turnInactivityTimeoutMs, threadReadTimeoutMs,
    hasEnv: typeof childEnvOrSpawn === "object", hasSpawn: typeof childEnvOrSpawn === "function" || typeof spawnArg === "function", options };
}, [2, 3], 10);
