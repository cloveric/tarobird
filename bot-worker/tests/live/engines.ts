/** The stand-in program of every engine, and how a Bot is set to use each. */
import { chmodSync, copyFileSync, mkdirSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
/** Program name, its source and the variable that names it to a worker. Every
 * engine has one, so that nothing looks for a program of this computer. */
const programs: Array<[name: string, source: string, variable?: string]> = [
  ["codex", "fake-codex.mjs", "CODEX_EXECUTABLE"], ["claude", "fake-claude.mjs", "CLAUDE_EXECUTABLE"],
  ["kimi", "fake-acp.mjs", "KIMI_EXECUTABLE"], ["opencode", "fake-acp.mjs", "OPENCODE_EXECUTABLE"], ["custom-acp", "fake-acp.mjs"],
  ["antigravity", "fake-antigravity.mjs", "ANTIGRAVITY_EXECUTABLE"],
  ["pi", "fake-pi.mjs", "PI_EXECUTABLE"], ["omp", "fake-omp.mjs", "OMP_EXECUTABLE"], ["deepseek", "fake-deepseek.mjs", "DSH_EXECUTABLE"],
];
/** Names of this folder's programs that are an engine in another mode. */
const variants: Record<string, { engine: string; config: Record<string, unknown> }> = {
  "antigravity-acp": { engine: "antigravity", config: { antigravityRuntime: "acp" } },
  "custom-acp": { engine: "custom-acp", config: { customAgentId: "fixture-agent" } },
};

const windows = process.platform === "win32";
const program = (bin: string, name: string) => path.join(bin, windows ? `${name}.cmd` : name);

export function installEngines(bin: string): void {
  // For `ws`, which the DeepSeek program serves its events with.
  symlinkSync(realpathSync(path.join(here, "../../../node_modules")), path.join(bin, "node_modules"), "junction");
  for (const helper of ["fake-kit.mjs", "fake-acp.mjs", "fake-script.mjs"]) copyFileSync(path.join(here, helper), path.join(bin, helper));
  for (const [name, source] of programs) {
    copyFileSync(path.join(here, source), path.join(bin, `${name}.mjs`));
    // A program without an extension, or one that npm made on Windows, is what a CLI looks like to the worker.
    if (windows) writeFileSync(program(bin, name), `@ECHO OFF\r\n"${process.execPath}" "%~dp0${name}.mjs" %*\r\n`);
    else writeFileSync(program(bin, name), `#!/bin/sh\nexec "${process.execPath}" "${path.join(bin, `${name}.mjs`)}" "$@"\n`);
    chmodSync(program(bin, name), 0o755);
  }
}
export const engineEnvironment = (bin: string): NodeJS.ProcessEnv => Object.fromEntries(programs.flatMap(([name, , variable]) => variable ? [[variable, program(bin, name)]] : []));
export const engineConfig = (name: string): Record<string, unknown> => ({ engine: variants[name]?.engine ?? name, ...variants[name]?.config });
export const programOf = (name: string): string => variants[name]?.engine ?? name;

/** The owner's own agent as the App saves it after its check. */
export function registerCustomAgent(hostDir: string, bin: string): void {
  const capabilities = { protocolVersion: 1, agentName: "fixture", loadSession: true, listSessions: true, toolApprovals: true, modelSelection: false, models: [], imagePrompt: true, audioPrompt: false, embeddedContext: true };
  writeFileSync(path.join(hostDir, "custom-agents.json"), JSON.stringify({ version: 1, agents: [{ id: "fixture-agent", name: "Fixture agent", protocol: "acp-stdio", executable: program(bin, "custom-acp"), args: ["acp"], verifiedAt: 1_700_000_000_000, capabilities }], receipt: null }));
}

/** What an engine that was used without the worker leaves in the person's home, without an account. */
export function prepareHome(home: string, engine: string): void {
  const write = (file: string, text: string) => { mkdirSync(path.dirname(path.join(home, file)), { recursive: true }); writeFileSync(path.join(home, file), text); };
  if (engine === "deepseek") {
    write(".dsh/profiles/web/package.json", JSON.stringify({ name: "web", private: true, dependencies: {} }));
    for (const name of ["settings.yaml", ".credentials.yaml"]) write(`.dsh/${name}`, "{}\n");
  }
  // Old talks of `agy` are only found by the names in its log.
  if (programOf(engine) === "antigravity") write(".gemini/antigravity-cli/log/cli-1.log", "started conversation=22222222-0000-4000-8000-000000000001 ok\n");
}
