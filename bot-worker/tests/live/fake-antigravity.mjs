#!/usr/bin/env node
// A stand-in for the Antigravity CLI. `agy acp` is the shared ACP program; every
// other start is print mode: user lines on stdin, step updates on stdout, until
// stdin closes. Print mode has no way to ask or to be steered. See fake-codex.mjs.
import { randomUUID } from "node:crypto";
import path from "node:path";
import { createInterface } from "node:readline";
import { grow, log, logStart, plainAnswer, scenarioOf, tableText, wait, words } from "./fake-kit.mjs";

const args = process.argv.slice(2), flag = name => args.includes(name) ? args[args.indexOf(name) + 1] : undefined;
if (args[0] === "acp" || args.includes("--version")) await import("./fake-acp.mjs");
else if (args[0] === "models") {
  logStart();
  console.log(["gemini-4-neon-high\tGemini 4 Neon (High)", "gemini-4-neon-low\tGemini 4 Neon (Low)", "gemini-4-argon-medium\tGemini 4 Argon (Medium)"].join("\n"));
} else if (!args.includes("--output-format")) {
  logStart();
  console.error(`unsupported ${args[0]}`);
  process.exit(2);
} else {
  logStart();
  const send = value => process.stdout.write(JSON.stringify(value) + "\n");
  const conversation = flag("--conversation") ?? randomUUID();
  let index = 0;
  const step = value => send({ event: "step_update", step_update: { conversation_id: conversation, ...value } });
  const say = async (answer, delay = 8) => {
    const step_index = ++index;
    for (const word of words(answer)) { step({ step_index, step_type: "agent_response", state: "ACTIVE", text_delta: word }); if (delay) await wait(delay); }
    step({ step_index, step_type: "agent_response", state: "DONE", usage: { input_tokens: 1200, output_tokens: 300, cache_read_tokens: 400 } });
    return answer;
  };
  const tool = async (name, parameters, output, error) => {
    const step_index = ++index, common = { step_index, step_type: "tool", tool_name: name };
    step({ ...common, state: "ACTIVE", tool_info: { name, parameters } });
    if (name === "run_command") await grow(output, sofar => step({ ...common, state: "ACTIVE", tool_info: { name, parameters, output: sofar } })); else await wait(15);
    step({ ...common, state: error ? "ERROR" : "DONE", tool_info: { name, parameters, output, ...(error ? { error } : {}) } });
  };
  const turn = async text => {
    const scenario = scenarioOf(text);
    let answer, status = "SUCCESS", error;
    switch (scenario) {
      case "tools": {
        await tool("run_command", { CommandLine: "ls -la" }, "total 0\nnotes.md\n");
        await tool("run_command", { CommandLine: "cat missing.txt" }, "cat: missing.txt: No such file or directory\n", "exit status 1");
        await tool("replace_file_content", { TargetFile: path.join(process.cwd(), "notes.md"), TargetContent: "one\n", ReplacementContent: "one\ntwo\n" }, "Edited");
        answer = await say(tableText);
        break;
      }
      // Nobody can answer here, so the command runs as the approval mode says.
      case "approve":
        await tool("run_command", { CommandLine: "rm -rf build" }, "removed\n");
        answer = await say("Build folder removed.");
        break;
      case "ask": answer = await say("Which colour?\n\n1. Blue\n2. Red"); break;
      case "slow":
        await say("Working on it.");
        await wait(10_000);
        answer = await say("Finished the slow work.");
        break;
      case "fail":
        await say("Starting.");
        answer = ""; status = "ERROR"; error = "The model is overloaded.";
        break;
      case "crash":
        await say("About to crash.");
        console.error("fixture crash");
        process.exit(7);
      // eslint-disable-next-line no-fallthrough
      default: answer = await say(plainAnswer(scenario, text) ?? "", scenario === "long" ? 0 : 8);
    }
    send({ event: "result", result: { conversation_id: conversation, status, response: answer, ...(error ? { error, finished_reason: "error" } : {}), usage: { input_tokens: 1200, output_tokens: 300, cache_read_tokens: 400 } } });
  };
  send({ event: "init", conversation_id: conversation, init: { cwd: process.cwd(), model: flag("--model") ?? "gemini-4-neon-high" } });
  const lines = createInterface({ input: process.stdin });
  if (flag("--input-format") === "stream-json") {
    for await (const line of lines) {
      const frame = JSON.parse(line);
      log(frame);
      if (frame.event !== "user") continue;
      send({ event: "user", message: { content: frame.message.content } });
      await turn(frame.message.content);
    }
  } else {
    // A native command: the whole of stdin is the prompt of one turn.
    const text = (await Array.fromAsync(lines)).join("\n");
    log({ prompt: text });
    await turn(text);
  }
}
