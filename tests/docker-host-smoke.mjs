// Run against a locally built Linux image. No host networking or model accounts.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { setTimeout as sleep } from "node:timers/promises";

const image = process.argv[2] || "tarobird:local";
const name = "tarobird-smoke-" + randomUUID();
const volume = name + "-home";
const options = ["--pull=never", "--network=none", "--init", "--cap-drop=ALL",
  "--security-opt=no-new-privileges:true", "--volume", volume + ":/home/node"];
const parent = "/home/node/.local/share/com.tarobot.client";

function invoke(...args) {
  return spawnSync("docker", args, { timeout: 45000, encoding: "utf8" });
}

function docker(...args) {
  const result = invoke(...args);
  // Never include command output, which can contain pairing invitations.
  if (result.status !== 0) throw new Error("docker " + args[0] + " failed (" + result.status + ")");
  return result.stdout.trim();
}

const exec = (...args) => docker("exec", name, ...args);
async function start(label) {
  docker("run", ...options, "-d", "--name", name, "-e", "TAROBIRD_HOST_NAME=" + label, image);
  const deadline = Date.now() + 45000;
  while (invoke("exec", name, "node", "deploy/docker/health.mjs").status !== 0) {
    assert.equal(docker("inspect", "-f", "{{.State.Running}}", name), "true", "Host exited");
    if (Date.now() > deadline) throw new Error("Host did not become healthy");
    await sleep(1000);
  }
  assert.notEqual(exec("id", "-u"), "0");
  exec("node", "--input-type=module", "-e", "import {installedWorker} from './dist/src/host-cli/standalone-worker.js'; installedWorker()");
  const status = JSON.parse(exec("tarobird", "status", "--json"));
  assert.ok(status.initialized && status.service.running && status.service.publicKey);
  assert.equal(status.profile.name, "Test Host");
  const browser = JSON.parse(exec("tarobird", "pair", "--browser", "--json"));
  assert.ok(browser.link.startsWith(status.service.url + "/#pair="));
  return status.service.publicKey;
}

function stop() {
  docker("stop", "--time", "25", name);
  assert.equal(docker("inspect", "-f", "{{.State.ExitCode}}", name), "0");
  docker("rm", name);
}

docker("volume", "create", volume);
try {
  // Simulate an interruption before the staging directory was committed.
  docker("run", "--rm", ...options, "--entrypoint", "sh", image, "-ec",
    'mkdir -p "$1/.initializing-test" && touch "$1/.initializing-test/config.json"', "sh", parent);
  const key = await start("Test Host");
  exec("touch", "/home/node/marker");
  const duplicate = invoke("run", "--rm", ...options, image, "--version");
  assert.equal(duplicate.status, 1, "second container must not enter a live home");
  stop();
  assert.ok(await start("Ignored on restart") === key, "Host identity changed");
  exec("test", "-f", "/home/node/marker");
  stop();
  // A damaged live home must fail closed, never create a new identity.
  docker("run", "--rm", ...options, "--entrypoint", "rm", image, parent + "/host/identity.json");
  const damaged = invoke("run", "--rm", ...options, image);
  assert.equal(damaged.status, 1);
  assert.ok(damaged.stderr.includes("Incomplete Host data"));
  console.log("Docker Host smoke passed");
} finally {
  invoke("rm", "-f", name);
  docker("volume", "rm", volume);
}
