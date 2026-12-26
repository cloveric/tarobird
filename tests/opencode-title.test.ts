import { EventEmitter } from "node:events";
import http from "node:http";
import type { AddressInfo } from "node:net";
import { PassThrough } from "node:stream";
import type { SpawnOptions } from "node:child_process";
import { afterEach, expect, it, vi } from "vitest";

import { OpenCodeAcpAdapter, type OpenCodeAcpChildProcess } from "../src/codex/opencode-acp-adapter.js";
import { OPENCODE_TITLE_ARGS, openOpenCodeTitle } from "../src/codex/opencode-title.js";

/** The text route of a private `opencode serve`, over a real loopback socket. */
const closers: Array<() => unknown> = [];
afterEach(async () => { for (const close of closers.splice(0).reverse()) await close(); });

type Reply = { status: number; body: unknown };
const MISSING: Reply = { status: 400, body: { _tag: "InvalidRequestError", message: 'Missing key\n  at ["prompt"]', kind: "Payload" } };
const LOADING: Reply = { status: 404, body: { _tag: "ModelNotFoundError", message: "Model not found" } };
const answer = (text: string): Reply => ({ status: 200, body: { data: { text } } });

function server(options: { probe?: Reply; answers?: Reply[]; hang?: boolean; silent?: boolean; noisy?: boolean } = {}) {
  const asked: Array<{ path?: string; authorization?: string; body: Record<string, unknown> }> = [];
  const spawned: Array<{ command: string; args: string[]; options: SpawnOptions; child: EventEmitter & { exitCode: number | null } }> = [];
  const answers = [...options.answers ?? [answer('{"title":"Backup drive"}')]];
  const spawnFn = (command: string, args: string[], spawnOptions: SpawnOptions): OpenCodeAcpChildProcess => {
    const child = Object.assign(new EventEmitter(), { pid: 4242, exitCode: null as number | null, stdin: new PassThrough(), stdout: new PassThrough(), stderr: new PassThrough() });
    const listener = http.createServer((request, response) => {
      let text = ""; request.on("data", chunk => { text += chunk; }).on("end", () => {
        const body = JSON.parse(text) as Record<string, unknown>;
        asked.push({ path: request.url, authorization: request.headers.authorization, body });
        if ("prompt" in body && options.hang) return;
        const reply = "prompt" in body ? answers.length > 1 ? answers.shift()! : answers[0]! : options.probe ?? MISSING;
        response.writeHead(reply.status, { "content-type": "application/json" }).end(JSON.stringify(reply.body));
      });
    });
    child.once("exit", () => { listener.closeAllConnections(); listener.close(); });
    closers.push(() => { listener.closeAllConnections(); listener.close(); });
    listener.listen(0, "127.0.0.1", () => {
      if (options.silent) return;
      const port = String((listener.address() as AddressInfo).port);
      if (options.noisy) {
        child.stdout.write("warning: http://127.0.0.1:0 ready\n" + "x".repeat(20_000));
        child.stdout.write("server listening on http://127.0.0.1:1\r\nopencode server listen");
        child.stdout.write("ing on http://127.0.0.1:" + port.slice(0, 2));
        child.stdout.write(port.slice(2) + "\r\n");
      } else child.stdout.write(`server listening on http://127.0.0.1:${port}\n`);
    });
    spawned.push({ command, args, options: spawnOptions, child });
    return child as unknown as OpenCodeAcpChildProcess;
  };
  const killProcessTreeFn = vi.fn(async (_pid: number | undefined) => { for (const { child } of spawned) if (child.exitCode === null) { child.exitCode = 0; child.emit("exit", 0, null); } });
  const open = (extra: { model?: string; signal?: AbortSignal } = {}) => openOpenCodeTitle({ executable: "opencode", cwd: "/workspace", env: { PATH: "/synthetic/bin", OPENCODE_SERVER_USERNAME: "owner" }, spawnFn, killProcessTreeFn, ...extra });
  return { asked, spawned, spawnFn, killProcessTreeFn, open, prompts: () => asked.filter(call => "prompt" in call.body) };
}
const never = () => new AbortController().signal;

it("reads a fragmented server line after unrelated URLs and long startup output", async () => {
  const f = server({ noisy: true });
  const title = await f.open();
  expect(f.asked).toHaveLength(1);
  await title.dispose();
  expect(f.killProcessTreeFn).toHaveBeenCalledTimes(1);
});

it("proves the route with an empty request, then asks once with only the text and the model", async () => {
  const f = server(), title = await f.open({ model: "prov/family/model-1" });
  expect(f.asked).toMatchObject([{ path: "/api/experimental/generate/text", body: {} }]);
  await expect(title.ask("the excerpts", never())).resolves.toEqual({ text: '{"title":"Backup drive"}' });
  expect(f.prompts().map(call => call.body)).toEqual([{ prompt: "the excerpts", model: { providerID: "prov", id: "family/model-1" } }]);
  await expect(title.ask("another", never())).rejects.toThrow("failed");
  expect(f.prompts()).toHaveLength(1);

  const [{ args, options }] = f.spawned as [typeof f.spawned[number]];
  expect(args).toEqual(OPENCODE_TITLE_ARGS);
  expect(args).toContain("127.0.0.1");
  // A password of its own, given to the server and to nobody else.
  const password = options.env!.OPENCODE_PASSWORD!;
  expect(password).toMatch(/^[0-9a-f]{48}$/);
  expect(options.env).toMatchObject({ PATH: "/synthetic/bin", OPENCODE_SERVER_PASSWORD: password, OPENCODE_SERVER_USERNAME: "opencode" });
  expect(new Set(f.asked.map(call => call.authorization))).toEqual(new Set([`Basic ${Buffer.from(`opencode:${password}`).toString("base64")}`]));
  await title.dispose(); await title.dispose();
  expect(f.killProcessTreeFn).toHaveBeenCalledTimes(1);
  expect(f.spawned[0]!.child.exitCode).toBe(0);
});

it("never writes the excerpt to a server without the route", async () => {
  for (const probe of [{ status: 404, body: {} }, { status: 200, body: "<html>" }, { status: 400, body: { error: "bad" } }, { status: 401, body: { _tag: "UnauthorizedError" } }]) {
    const f = server({ probe });
    await expect(f.open()).rejects.toThrow("unsupported");
    expect(f.prompts()).toEqual([]);
    expect(f.spawned[0]!.child.exitCode).toBe(0);
  }
});

it("waits for the model catalog, which refuses before a model is called, and repeats nothing else", async () => {
  const loading = server({ answers: [LOADING, LOADING, answer("ok")] });
  await expect((await loading.open({ model: "p/m" })).ask("x", never())).resolves.toEqual({ text: "ok" });
  expect(loading.prompts()).toHaveLength(3);

  const unavailable: Reply = { status: 503, body: { _tag: "ServiceUnavailableError" } };
  const defaults = server({ answers: [unavailable, answer("ok")] });
  await expect((await defaults.open()).ask("x", never())).resolves.toEqual({ text: "ok" });
  expect(defaults.prompts().map(call => call.body)).toEqual([{ prompt: "x" }, { prompt: "x" }]);

  // With a model named, 503 is not the empty catalog. A provider's error may already have cost something.
  for (const reply of [unavailable, { status: 502, body: { _tag: "ProviderRequestError" } }, { status: 404, body: { _tag: "LocationNotFoundError" } }, { status: 200, body: { data: {} } }]) {
    const f = server({ answers: [reply] });
    await expect((await f.open({ model: "p/m" })).ask("x", never())).rejects.toThrow("failed");
    expect(f.prompts()).toHaveLength(1);
  }
});

it("ends with the caller's signal, with the server and when start-up is abandoned", async () => {
  const hung = server({ hang: true }), stop = new AbortController(), first = await hung.open();
  const waiting = expect(first.ask("x", stop.signal)).rejects.toThrow("stopped");
  await vi.waitFor(() => expect(hung.prompts()).toHaveLength(1));
  stop.abort(new Error("stopped")); await waiting;

  const lost = server({ hang: true }), second = await lost.open();
  const cut = expect(second.ask("x", never())).rejects.toThrow("failed");
  await vi.waitFor(() => expect(lost.prompts()).toHaveLength(1));
  lost.spawned[0]!.child.emit("exit", 1, null); await cut;

  const silent = server({ silent: true }), leave = new AbortController();
  const opening = expect(silent.open({ signal: leave.signal })).rejects.toThrow("left");
  leave.abort(new Error("left")); await opening;
  expect(silent.spawned[0]!.child.exitCode).toBe(0);
});

it("serves the Bot: text only, the Bot's workspace, and nothing outlives the adapter", async () => {
  const f = server(), adapter = new OpenCodeAcpAdapter("opencode", { workspacePath: "/workspace", childEnv: { PATH: "/synthetic/bin" }, spawnFn: f.spawnFn, killProcessTreeFn: f.killProcessTreeFn });
  closers.push(() => adapter.destroy());
  expect(adapter.titleCapability()).toBe(true);
  expect(f.spawned).toEqual([]);
  const title = await adapter.openTitleSession({ sourceSessionId: "ses_a", workspaceOverride: "/project" });
  await expect(title.send({ text: "the excerpts", turnInstructions: "private instructions", onEngineEvent: () => {}, abortSignal: never() })).resolves.toEqual({ text: '{"title":"Backup drive"}' });
  expect(f.prompts().map(call => call.body)).toEqual([{ prompt: "the excerpts" }]);
  expect(f.spawned).toHaveLength(1);
  expect(f.spawned[0]!.options.cwd).toBe("/project");
  await adapter.destroy();
  expect(f.spawned[0]!.child.exitCode).toBe(0);
  await expect(adapter.openTitleSession({ sourceSessionId: "ses_a" })).rejects.toThrow("expired");
});

it("stops a title server that is still starting when the adapter goes away", async () => {
  const f = server({ silent: true }), adapter = new OpenCodeAcpAdapter("opencode", { workspacePath: "/workspace", spawnFn: f.spawnFn, killProcessTreeFn: f.killProcessTreeFn });
  const opening = expect(adapter.openTitleSession({ sourceSessionId: "ses_a" })).rejects.toThrow();
  await vi.waitFor(() => expect(f.spawned).toHaveLength(1));
  await adapter.destroy(); await opening;
  expect(f.spawned[0]!.child.exitCode).toBe(0);
});
