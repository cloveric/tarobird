#!/usr/bin/env node
// Stands in for the native Bot worker: control messages are lines on standard
// input and output, as src/hub/worker-process.ts expects.
import { spawn } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";
import path from "node:path";
import { WebSocket } from "ws";
const args = process.argv.slice(2), arg = (name) => args[args.indexOf(name) + 1];
const mode = process.env.TAROCUB_FIXTURE_NATIVE ?? "";
const stateDir = arg("--state-dir"), botId = arg("--bot-id");
if (stateDir && args.includes("--state-dir")) appendFileSync(path.join(stateDir, "native-starts.log"), `${process.pid}\n`);
if (mode === "unsupported") process.exit(78);
if (mode === "crash") process.exit(1);
// The earlier worker of a crashed Hub takes a while to stop.
if (mode === "locked" && readFileSync(path.join(stateDir, "native-starts.log"), "utf8").split("\n").length <= 4) process.exit(73);
const send = (value, done) => process.stdout.write(`${JSON.stringify(value)}\n`, done);
if (mode === "last-words") send({ type: "last", text: "é".repeat(200_000) }, () => process.exit(75));
else {
  if (mode === "noise") process.stdout.write(`not json\n\n${"x".repeat(1_200_000)}\n`);
  // Only "\n" ends a message; node:readline would also stop at U+2028.
  let pending = "";
  process.stdin.setEncoding("utf8").on("end", () => process.exit(0)).on("data", (chunk) => {
    const lines = (pending + chunk).split("\n"); pending = lines.pop();
    for (const line of lines) receive(JSON.parse(line));
  });
  const receive = (message) => {
    if (message.type === "echo") send({ type: "echoed", text: message.text });
    if (message.type === "shutdown.now") process.exit(0);
    if (message.type === "restart.whenIdle") send({ type: "restart.queued", requestId: message.requestId, pid: process.pid }, () => process.exit(75));
  };
  if (args.includes("--hub-url")) {
    // Something it started keeps the pipe open after its own end.
    if (mode === "held") spawn("sleep", ["3"], { stdio: ["ignore", "inherit", "ignore"] });
    // An engine whose command runs in a process group of its own.
    if (mode === "engine") appendFileSync(path.join(stateDir, "native-engine.log"), `${spawn(process.execPath, ["-e", 'const c = require("node:child_process").spawn("sleep", ["300"], { detached: true, stdio: "ignore" }); require("node:fs").appendFileSync(process.argv[1], `${c.pid}\\n`); setInterval(() => {}, 1000);', path.join(stateDir, "native-engine.log")], { stdio: "ignore" }).pid}\n`);
    const config = JSON.parse(readFileSync(path.join(stateDir, "config.json"), "utf8"));
    const secret = readFileSync(path.join(stateDir, "gateway.key"), "utf8").trim();
    const ws = new WebSocket(arg("--hub-url"));
    ws.on("open", () => ws.send(JSON.stringify({ v: 1, type: "instance.hello", botId, secret, engine: config.engine, model: config.model ?? "", effort: config.effort ?? "" })));
  }
}
