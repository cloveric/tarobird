#!/usr/bin/env node
// Stands in for the program of every engine: gives the answers that the JSON
// file named by FAKE_ENGINE holds, and writes down what it was asked. Never
// starts an engine. Used by config-models.ts, config-settings.ts and the tests
// of crates/config.
import { appendFileSync, readFileSync } from "node:fs";
import readline from "node:readline";

const plan = JSON.parse(readFileSync(process.env.FAKE_ENGINE, "utf8"));
const args = process.argv.slice(2);
const note = value => appendFileSync(`${process.env.FAKE_ENGINE}.log`, JSON.stringify(value) + "\n");
const send = value => process.stdout.write((typeof value === "string" ? value : JSON.stringify(value)) + "\n");
const hidden = ["CCTB_SEND_TOKEN", "TELEGRAM_BOT_TOKEN"].filter(name => name in process.env);
note({ args, ...(hidden.length ? { hidden } : {}) });

const listen = receive => readline.createInterface({ input: process.stdin }).on("line", line => {
  const message = JSON.parse(line);
  note(message);
  receive(message);
});
const rpc = (id, answer) => send({ jsonrpc: "2.0", id, ...(answer?.error ? { error: answer.error } : { result: answer ?? null }) });

if (args[0] === "--version") {
  process.stdout.write(plan.version ?? "");
  process.exitCode = plan.version === undefined ? 1 : 0;
} else if (args[0] === "models") {
  process.stdout.write(plan.models ?? "");
  process.exitCode = plan.models === undefined ? 1 : plan.exit ?? 0;
} else if (args.includes("app-server") && plan.codex) {
  let page = 0;
  for (const line of plan.codex.noise ?? []) send(line);
  listen(({ id, method }) => {
    if (method === "initialize") rpc(id, plan.codex.initialize ?? { userAgent: "fake" });
    else if (method === "model/list" && !plan.codex.silent) rpc(id, plan.codex.pages[page++]);
  });
} else if (args[0] === "acp" && plan.acp) {
  listen(({ id, method, params }) => {
    if (method === "initialize") rpc(id, plan.acp.initialize ?? { protocolVersion: 1 });
    else if (method === "session/new") rpc(id, plan.acp.session);
    else if (method === "session/set_config_option") rpc(id, plan.acp.changed?.[params.value] ?? { error: { code: -32602, message: "unknown" } });
    else if (method === "session/delete" && plan.acp.deletes !== false) rpc(id, {});
  });
} else if (args.includes("--mode") && plan.rpc) {
  if (plan.rpc.ready !== false) send({ type: "ready", protocolVersion: 1, supportedProtocolVersions: [1] });
  listen(({ id, type }) => {
    const data = type === "get_available_models" ? { models: plan.rpc.models } : type === "get_state" ? plan.rpc.state ?? {} : undefined;
    send(data ? { type: "response", id, command: type, success: true, data } : { type: "response", id, command: type, success: false, error: "unknown command" });
  });
} else if (args.includes("stream-json") && plan.claude) {
  for (const line of plan.claude.noise ?? []) send(line);
  listen(({ request_id, request }) => {
    if (request?.subtype !== "initialize" || plan.claude.silent) return;
    if (plan.claude.error) send({ type: "control_response", response: { subtype: "error", request_id, error: plan.claude.error } });
    else send({ type: "control_response", response: { subtype: "success", request_id, response: plan.claude.payload } });
  });
} else process.exitCode = 1;
