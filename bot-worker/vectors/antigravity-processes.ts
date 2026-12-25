// What both Antigravity adapters tell about real processes, where the end of
// the output, the exit and a failed write come one after another:
//   npx tsx bot-worker/vectors/antigravity-processes.ts
// The processes are the shell scripts below, never an engine. The results go
// to `antigravity-processes.json`, scripts included.
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { AntigravityAcpAdapter, probeAntigravityAcpResume } from "../../src/codex/antigravity-acp-adapter.js";
import { ProcessAntigravityAdapter } from "../../src/codex/antigravity-adapter.js";

const SESSION = "3dc54fa6-0000-4000-8000-00000000000a";
const say = (message: unknown) => `echo '${JSON.stringify(message)}'`;
const answer = (id: number, result: unknown) => say({ jsonrpc: "2.0", id, result });
const initialized = `read -r _; ${answer(0, { protocolVersion: 1, agentCapabilities: { sessionCapabilities: { close: {} } } })}`;
const opened = `${initialized}\nread -r _; ${answer(1, { sessionId: SESSION, configOptions: [] })}`;
const chunk = (text: string) => say({ jsonrpc: "2.0", method: "session/update", params: { sessionId: SESSION, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } } } });
const turn = (id: number, text: string) => `read -r _; ${chunk(text)}; ${answer(id, { stopReason: "end_turn" })}`;
const tool = say({ jsonrpc: "2.0", method: "session/update", params: { sessionId: SESSION, update: { sessionUpdate: "tool_call", toolCallId: "t1", name: "run_command", title: "make", kind: "execute", status: "in_progress", rawInput: { CommandLine: "make" } } } });
const init = say({ event: "init", conversation_id: SESSION, init: {} });
const step = (text: string) => say({ event: "step_update", step_update: { conversation_id: SESSION, step_index: 1, state: "DONE", step_type: "agent_response", text_delta: text } });
const result = (text: string) => say({ event: "result", result: { conversation_id: SESSION, status: "SUCCESS", response: text } });

const quota = (version: string, usage: string) => `case "$1" in --version) echo '${version}';; *) ${usage};; esac`;

type Act = "turn" | "/goal" | "quota" | "history" | "fork" | "side" | "probe";
const cases: { name: string; runtime: "acp" | "print"; script?: string; turns?: number; act?: Act }[] = [
  { name: "exits during the turn", runtime: "acp", script: `${opened}\nread -r _; echo 'fatal: boom' >&2; exit 2` },
  { name: "is killed during the turn", runtime: "acp", script: `${opened}\nread -r _; echo 'fatal: boom' >&2; kill -9 $$` },
  { name: "closes its output first", runtime: "acp", script: `${opened}\nread -r _; echo 'fatal: boom' >&2; exec 1>&-; sleep 0.1; exit 2` },
  { name: "exits after some text", runtime: "acp", script: `${opened}\nread -r _; ${chunk("half")}; sleep 0.1; exit 2` },
  { name: "exits during a tool", runtime: "acp", script: `${opened}\nread -r _; ${tool}; sleep 0.1; exit 2` },
  { name: "exits before the first answer", runtime: "acp", script: "read -r _; echo 'not signed in' >&2; exit 3" },
  { name: "closes its input and goes on", runtime: "acp", script: `${initialized}\nexec 0<&-; sleep 0.2; exit 4` },
  { name: "exits before the session opens", runtime: "acp", script: `${initialized}\nread -r _; exit 5` },
  { name: "refuses the session", runtime: "acp", script: `${initialized}\nread -r _; ${say({ jsonrpc: "2.0", id: 1, error: { code: -32000, message: "Authentication required" } })}; read -r _` },
  { name: "speaks another protocol version", runtime: "acp", script: `read -r _; ${answer(0, { protocolVersion: 7, agentCapabilities: {} })}; read -r _` },
  { name: "writes a line that is no message", runtime: "acp", script: `${opened}\nread -r _; echo 'plain words'; ${chunk("fine")}; ${answer(2, { stopReason: "end_turn" })}; read -r _` },
  { name: "answers two turns", runtime: "acp", turns: 2, script: `${opened}\n${turn(2, "one")}\n${turn(3, "two")}\nread -r _; ${answer(4, {})}; read -r _` },
  { name: "is not there", runtime: "acp" },
  { name: "exits during the turn", runtime: "print", script: "read -r _; echo 'fatal: boom' >&2; exit 2" },
  { name: "is killed during the turn", runtime: "print", script: `read -r _; ${init}; echo 'fatal: boom' >&2; kill -9 $$` },
  { name: "exits after some text", runtime: "print", script: `read -r _; ${init}; ${step("half")}; sleep 0.1; exit 2` },
  { name: "exits before it reads", runtime: "print", script: "echo 'not signed in' >&2; exit 3" },
  { name: "ends well without a result", runtime: "print", script: `read -r _; ${init}; ${step("half")}; exit 0` },
  { name: "answers two turns", runtime: "print", turns: 2, script: `read -r _; ${init}; ${step("one")}; ${result("one")}\nread -r _; ${step("two")}; ${result("two")}\nread -r _` },
  { name: "is not there", runtime: "print" },
  { name: "is not there", runtime: "print", act: "/goal" },
  { name: "exits before it reads", runtime: "print", act: "/goal", script: "echo 'not signed in' >&2; exit 3" },
  { name: "answers", runtime: "print", act: "/goal", script: `cat > /dev/null; ${init}; ${step("done")}; ${result("done")}` },
  { name: "exits after some text", runtime: "print", act: "/goal", script: `cat > /dev/null; ${init}; ${step("half")}; exit 2` },
  ...(["acp", "print"] as const).flatMap((runtime) => [
    { name: "is not there", runtime, act: "quota" as const },
    { name: "is too old", runtime, act: "quota" as const, script: quota("1.0.0", "exit 9") },
    { name: "fails to tell", runtime, act: "quota" as const, script: quota("1.5.14", "echo 'rate limit' >&2; exit 1") },
  ]),
  { name: "is not there", runtime: "acp", act: "history" },
  { name: "exits at once", runtime: "acp", act: "history", script: "exit 3" },
  { name: "cannot fork", runtime: "acp", act: "history", script: `${initialized}\nread -r _` },
  { name: "is not there", runtime: "acp", act: "fork" },
  { name: "exits at once", runtime: "acp", act: "fork", script: "exit 3" },
  { name: "is not there", runtime: "acp", act: "side" },
  { name: "exits at once", runtime: "acp", act: "side", script: "exit 3" },
  { name: "is not there", runtime: "acp", act: "probe" },
  { name: "exits at once", runtime: "acp", act: "probe", script: "exit 3" },
  { name: "can resume", runtime: "acp", act: "probe", script: `read -r _; ${answer(0, { protocolVersion: 1, agentCapabilities: { sessionCapabilities: { resume: {} } } })}; read -r _` },
  { name: "cannot resume", runtime: "acp", act: "probe", script: `${initialized}\nread -r _` },
];

if (!process.env.AGY_PROCESSES_DIR) {
  const { spawnSync } = await import("node:child_process");
  const base = realpathSync(mkdtempSync(path.join(os.tmpdir(), "agy-processes-")));
  try {
    const done = spawnSync(process.execPath, [...process.execArgv, fileURLToPath(import.meta.url)], {
      stdio: "inherit", env: { PATH: "/usr/bin:/bin:/usr/sbin:/sbin", HOME: base, TMPDIR: base, AGY_PROCESSES_DIR: base },
    });
    process.exitCode = done.status ?? 1;
  } finally { rmSync(base, { recursive: true, force: true, maxRetries: 5 }); }
} else {
  const dir = process.env.AGY_PROCESSES_DIR, results = [];
  // Quota is only asked for where somebody has signed in.
  mkdirSync(path.join(dir, ".gemini/antigravity-cli/cache"), { recursive: true });
  writeFileSync(path.join(dir, ".gemini/antigravity-cli/cache/onboarding.json"), '{"onboardingComplete":true}');
  for (const [index, { name, runtime, script, turns = 1, act = "turn" }] of cases.entries()) {
    const run = async () => {
      const file = path.join(dir, `agy-${index}`), env = { PATH: process.env.PATH, HOME: dir, TMPDIR: dir };
      if (script) writeFileSync(file, `#!/bin/sh\necho $$ > "$0.pid"\n${script}\n`, { mode: 0o755 });
      const adapter = runtime === "acp"
        ? new AntigravityAcpAdapter(file, { childEnv: env, workspacePath: dir, brainDir: path.join(dir, "brain"), idleSweepIntervalMs: 0 })
        : new ProcessAntigravityAdapter(file, env, undefined, undefined, undefined, dir);
      const told: unknown[] = [];
      const failed = (error: Error & { code?: string }) => ({ err: { name: error.constructor.name, message: error.message, code: error.code } });
      const input = { workspaceOverride: dir, signal: new AbortController().signal };
      let session = "tarobot-1";
      if (act === "quota") {
        const { snapshot } = await adapter.getAccountQuota({ refresh: true });
        told.push({ state: snapshot.state, reason: snapshot.reason, authMode: snapshot.authMode, capability: snapshot.capability });
      } else if (act === "probe") told.push(await probeAntigravityAcpResume(file, env, "normal").then((ok) => ({ ok }), failed));
      else if (act === "history") told.push(await (adapter as AntigravityAcpAdapter).getHistoryState(SESSION, input).then((ok) => ({ ok }), failed));
      else if (act === "fork") told.push(await (adapter as AntigravityAcpAdapter).forkHistory(SESSION, { ...input, expectedHead: null } as never).then((ok) => ({ ok: { ...ok, error: undefined } }), failed));
      else if (act === "side") told.push(await (adapter as AntigravityAcpAdapter).openSideSession({ sourceSessionId: SESSION, tools: "inherited", workspaceOverride: dir } as never).then(() => ({ ok: true }), failed));
      else for (let at = 0; at < turns; at++) {
        const events: unknown[] = [];
        const outcome = await adapter.sendUserMessage(session, { text: act === "/goal" ? "/goal finish it" : "a", files: [], onEngineEvent: (event) => { events.push(event); } }).then(
          (response) => { session = response.sessionId ?? session; return { ok: { text: response.text, sessionId: response.sessionId } }; },
          failed);
        told.push({ events, ...outcome });
      }
      await adapter.destroy();
      if (script) {
        const pid = Number(readFileSync(`${file}.pid`, "utf8"));
        const alive = () => { try { process.kill(pid, 0); return true; } catch { return false; } };
        for (let waited = 0; alive(); waited += 10) { if (waited > 5_000) throw new Error(`${name}: still running`); await new Promise((resolve) => setTimeout(resolve, 10)); }
      }
      return JSON.stringify(told).replaceAll(file, "{agy}");
    };
    // The same every time, or it says nothing about the port.
    const seen = new Set<string>();
    for (let again = 0; again < 5; again++) seen.add(await run());
    if (seen.size > 1) console.log(`differs from run to run: ${runtime}, ${act}, ${name}:\n  ${[...seen].join("\n  ")}`);
    results.push({ name, runtime, act, script, turns: [...seen].map((text) => JSON.parse(text)) });
  }
  writeFileSync(path.join(path.dirname(fileURLToPath(import.meta.url)), "antigravity-processes.json"), `[\n${results.map((entry) => JSON.stringify(entry)).join(",\n")}\n]\n`);
  console.log(`${results.length} processes recorded`);
}
