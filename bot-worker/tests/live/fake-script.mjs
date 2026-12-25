// Turns a scenario writes itself. `<folder of the stand-in>/script.json` holds
// rules `{ when, not, once, steps }`, tried in order before the marks in the
// text; `when` and `not` are words the input has to contain or must not contain.
import { spawn } from "node:child_process";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const list = value => value === undefined ? [] : [value].flat();

export function scripted(folder, text) {
  const file = path.join(folder, "script.json");
  let rules;
  try { rules = JSON.parse(readFileSync(file, "utf8")); } catch { return undefined; }
  const rule = rules.find(({ when, not }) => list(when).every(words => text.includes(words)) && !list(not).some(words => text.includes(words)));
  if (rule?.once) writeFileSync(file, JSON.stringify(rules.filter(other => other !== rule)));
  return rule?.steps;
}

/** `engine` offers what the stand-in can do: say, run, tool, task, act, alive. */
export async function play(steps, folder, context, log, engine) {
  const message = /--context-message (msg_\w+)/u.exec(context)?.[1] ?? process.env.TAROBOT_MESSAGE_ID ?? "";
  // `{last.name}` in a command takes a value from the answer of the one before.
  let last = {};
  const fill = value => value.replaceAll("{message}", message).replace(/\{last\.(\w+)\}/gu, (_, name) => String(last?.[name] ?? ""));
  for (const step of steps) {
    if (!engine.alive()) return;
    if (step.say !== undefined) await engine.say(step.say);
    else if (step.run) await engine.run(step.run, step.output ?? "", step.exitCode ?? 0);
    else if (step.tool) {
      // An argument that is only `{last.name}` gets the value itself, whatever it is.
      const input = JSON.parse(JSON.stringify(step.arguments ?? {}).replace(/"\{last\.(\w+)\}"/gu, (_, name) => JSON.stringify(last?.[name] ?? null)));
      const result = await engine.tool(step.tool, input);
      log({ tool: step.tool, result });
      try { last = JSON.parse((result.contentItems ?? result.content)[0].text); } catch { /* words for the model */ }
    }
    else if (step.task) await engine.task(step.task);
    else if (step.act) await engine.act(step.act);
    else if (step.take) await engine.take?.();
    else if (step.sleep) await wait(step.sleep);
    else if (step.write) writeFileSync(path.resolve(process.cwd(), step.write), step.content ?? "");
    // Waits until the scenario creates the named file.
    else if (step.hold) { const end = Date.now() + 60_000; while (engine.alive() && !existsSync(path.join(folder, step.hold)) && Date.now() < end) await wait(15); }
    // What a Bot's own shell command does: the Host CLI with the variables of the worker.
    else if (step.cli) { const answer = await cli(step.cli.map(fill)); if (answer.code === 0) last = answer.stdout; log({ cli: step.cli, ...answer }); }
  }
}

function cli(args) {
  const entry = process.env.TAROBOT_CLI_ENTRYPOINT;
  if (!entry) return Promise.resolve({ error: "no command line" });
  const loader = path.resolve(path.dirname(entry), "../node_modules/tsx/dist/loader.mjs");
  const child = spawn(process.env.TAROBOT_NODE_EXECUTABLE || process.execPath, ["--import", pathToFileURL(loader).href, entry, ...args, "--state-dir", process.env.TAROBOT_HOST_DIR], { stdio: ["ignore", "pipe", "pipe"] });
  let stdout = "", stderr = "";
  child.stdout.on("data", chunk => { stdout += chunk; }); child.stderr.on("data", chunk => { stderr += chunk; });
  return new Promise(resolve => child.once("close", code => {
    let value = stdout; try { value = JSON.parse(stdout); } catch { /* plain text */ }
    resolve({ code, stdout: value, stderr: stderr.slice(0, 600) });
  }));
}
