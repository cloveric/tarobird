/// <reference lib="es2023.array" />
// Opt-in smoke test of the actual Rust Bot, using installed CLIs with isolated
// homes and scripted model responses. Run npm run build for the DSH plugin, then
// WORKER=/path/to/tarobot-worker TAROBIRD_STEER_REAL_CODEX=/path/to/codex \
//   npx vitest run tests/goal-steer-real-cli.test.ts
// Set any combination of the five CLI paths below. No engine is auto-selected.
import http from "node:http";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { mkdir, unlink, writeFile } from "node:fs/promises";
import path from "node:path";
import { expect, it } from "vitest";
import { App } from "../bot-worker/tests/live/app.js";
import { LiveBot, repository, until } from "../bot-worker/tests/live/live.js";
import { startHubControl } from "../src/hub/service.js";
import { messageHostId } from "../src/hub/bot-messages.js";
import { blocksText } from "../src/client-protocol/index.js";

const OBJECTIVE = "GOAL_OBJECTIVE_ONE write a short plan", STEER = "STEER_MARKER_TEXT use the staging database", FINAL = "FINAL_AFTER_STEER";

/** Holds the first model request of the goal until released, and answers
 * nothing after the first steered request: an unfinished goal goes on forever. */
function loopbackProvider(kind: "responses" | "messages" | "chat") {
  const bodies: string[] = [];
  let release!: () => void, held = false, finished = false;
  const released = new Promise<void>(resolve => { release = resolve; });
  const server = http.createServer((request, response) => {
    let raw = ""; request.on("data", chunk => { raw += chunk; });
    request.on("end", () => void (async () => {
      const route = request.url?.split("?")[0] ?? "";
      if (request.method !== "POST" || !route.endsWith({ responses: "/v1/responses", messages: "/v1/messages", chat: "/v1/chat/completions" }[kind])) { response.writeHead(404, { "content-type": "application/json" }).end("{}"); return; }
      const chat = (delta: object, reason: string | null = null) => response.write(`data: ${JSON.stringify({ id: "c", object: "chat.completion.chunk", created: 1, model: "fixture", choices: [{ index: 0, delta, finish_reason: reason }] })}\n\n`);
      // Titles and capability probes carry no tools; they are not the goal's turn.
      if (kind === "chat" && !(JSON.parse(raw) as { tools?: unknown[] }).tools?.length) {
        response.writeHead(200, { "content-type": "text/event-stream" }); chat({ role: "assistant", content: "ok" }); chat({}, "stop"); response.end("data: [DONE]\n\n"); return;
      }
      if (finished) return;
      bodies.push(raw);
      if (raw.includes("GOAL_OBJECTIVE_ONE") && !raw.includes("STEER_MARKER_TEXT") && !held) { held = true; await released; }
      finished = raw.includes("STEER_MARKER_TEXT");
      const text = finished ? FINAL : "FIRST_SEGMENT";
      if (kind === "chat") {
        response.writeHead(200, { "content-type": "text/event-stream" }); chat({ role: "assistant", content: text }); chat({}, "stop"); response.end("data: [DONE]\n\n"); return;
      }
      if (kind === "responses") {
        const id = `resp_${bodies.length}`;
        response.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
        const event = (type: string, data: object) => response.write(`event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`);
        event("response.created", { response: { id } });
        const item = { type: "message", role: "assistant", id: `m_${bodies.length}` };
        event("response.output_item.added", { output_index: 0, item: { ...item, content: [] } });
        event("response.output_text.delta", { item_id: item.id, output_index: 0, content_index: 0, delta: text });
        event("response.output_item.done", { output_index: 0, item: { ...item, content: [{ type: "output_text", text }] } });
        event("response.completed", { response: { id, usage: { input_tokens: 1, input_tokens_details: null, output_tokens: 1, output_tokens_details: null, total_tokens: 2 } } });
        response.end(); return;
      }
      const body = JSON.parse(raw) as { model?: string; stream?: boolean };
      const usage = { input_tokens: 5, output_tokens: 3, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 };
      const message = { id: `msg_${bodies.length}`, type: "message", role: "assistant", model: body.model ?? "fake", stop_sequence: null, usage };
      if (!body.stream) { response.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ ...message, content: [{ type: "text", text }], stop_reason: "end_turn" })); return; }
      const frames: Array<[string, unknown]> = [
        ["message_start", { type: "message_start", message: { ...message, content: [], stop_reason: null } }],
        ["content_block_start", { type: "content_block_start", index: 0, content_block: { type: "text", text: "" } }],
        ["content_block_delta", { type: "content_block_delta", index: 0, delta: { type: "text_delta", text } }],
        ["content_block_stop", { type: "content_block_stop", index: 0 }],
        ["message_delta", { type: "message_delta", delta: { stop_reason: "end_turn", stop_sequence: null }, usage: { output_tokens: 3 } }],
        ["message_stop", { type: "message_stop" }],
      ];
      response.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" }).end(frames.map(([name, data]) => `event: ${name}\ndata: ${JSON.stringify(data)}\n\n`).join(""));
    })());
  });
  return { server, bodies, release, held: () => held };
}
const programs = {
  codex: process.env.TAROBIRD_STEER_REAL_CODEX,
  claude: process.env.TAROBIRD_STEER_REAL_CLAUDE,
  deepseek: process.env.TAROBIRD_STEER_REAL_DEEPSEEK,
  omp: process.env.TAROBIRD_STEER_REAL_OMP,
  opencode: process.env.TAROBIRD_STEER_REAL_OPENCODE,
};
type Engine = keyof typeof programs;

async function configure(engine: Engine, executable: string, home: string, port: number, env: NodeJS.ProcessEnv) {
  const base = `http://127.0.0.1:${port}`;
  async function file(relative: string, text: string, mode = 0o600) {
    const name = path.join(home, relative);
    await mkdir(path.dirname(name), { recursive: true });
    await writeFile(name, text, { mode });
    return name;
  }
  const config = path.join(home, ".config");
  Object.assign(env, {
    TAROBOT_CLI_ENTRYPOINT: path.join(repository, "dist/src/index.js"),
    XDG_CONFIG_HOME: config, XDG_CACHE_HOME: path.join(home, ".cache"),
    XDG_DATA_HOME: path.join(home, ".local/share"), XDG_STATE_HOME: path.join(home, ".local/state"),
    TMPDIR: path.join(home, "tmp"),
  });
  await mkdir(env.TMPDIR!, { recursive: true });
  const url = base + "/v1", key = "sk-fake-not-real";
  switch (engine) {
    case "codex":
      Object.assign(env, { CODEX_HOME: path.join(home, ".codex"), CODEX_EXECUTABLE: executable, OPENAI_API_KEY: key });
      await file(".codex/config.toml", [
        'model = "fixture"', 'model_provider = "fixture"', 'approval_policy = "never"', 'sandbox_mode = "read-only"',
        "[features]", "goals = true", "[model_providers.fixture]", 'name = "Isolated loopback"',
        `base_url = "${url}"`, 'wire_api = "responses"', "request_max_retries = 0", "stream_max_retries = 0", "",
      ].join("\n"));
      break;
    case "claude":
      Object.assign(env, {
        CLAUDE_EXECUTABLE: executable, CLAUDE_CONFIG_DIR: path.join(home, ".claude"),
        ANTHROPIC_API_KEY: "sk-ant-fake-not-a-real-key", ANTHROPIC_BASE_URL: base, CLAUDE_CODE_MAX_RETRIES: "0",
        DISABLE_TELEMETRY: "1", DISABLE_ERROR_REPORTING: "1", DISABLE_AUTOUPDATER: "1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
      });
      break;
    case "deepseek": {
      Object.assign(env, { DSH_HOME: path.join(home, ".dsh"), DSH_EXECUTABLE: executable, FIXTURE_API_KEY: key });
      // LiveBot prepares an empty package for its fake DSH. Let the real CLI
      // seed its own profile, including its built-in plugins.
      await unlink(path.join(home, ".dsh/profiles/web/package.json"));
      const route = { provider: "fixture", apiKeyEnv: "FIXTURE_API_KEY", api: "openai-completions", baseURL: url, models: [{ id: "fixture", name: "Fixture", contextWindow: 200000 }] };
      await file(".dsh/cordis.patch.yml", `- insert:\n    - id: llm-pi-ai-fixture\n      name: '@deepseek-ai/dsh-llm-pi-ai/provider'\n      config: ${JSON.stringify(route)}\n`);
      break;
    }
    case "omp":
      env.TAROBIRD_STEER_OMP_BIN = executable;
      env.OMP_EXECUTABLE = process.platform === "win32"
        ? await file("omp.cmd", '@echo off\r\n"%TAROBIRD_STEER_OMP_BIN%" --offline %*\r\n')
        : await file("omp", '#!/bin/sh\nexec "$TAROBIRD_STEER_OMP_BIN" --offline "$@"\n', 0o700);
      await file(".omp/agent/models.yml", JSON.stringify({ providers: { fixture: {
        baseUrl: url, apiKey: key, api: "openai-completions", models: [{ id: "fixture", name: "Fixture", contextWindow: 200000, maxTokens: 8000 }],
      } } }));
      break;
    case "opencode":
      Object.assign(env, {
        OPENCODE_EXECUTABLE: executable, OPENCODE_TEST_HOME: home, OPENCODE_DISABLE_AUTOUPDATE: "true",
        OPENCODE_DISABLE_MODELS_FETCH: "true", OPENCODE_DISABLE_DEFAULT_PLUGINS: "true", OPENCODE_DISABLE_LSP_DOWNLOAD: "true",
        OPENCODE_DISABLE_SHARE: "true", OPENCODE_DISABLE_CLAUDE_CODE: "true",
      });
      await file(".config/opencode/opencode.json", JSON.stringify({
        model: "fixture/fixture", small_model: "fixture/fixture", enabled_providers: ["fixture"],
        provider: { fixture: { npm: "@ai-sdk/openai-compatible", name: "Fixture", options: { baseURL: url, apiKey: key },
          models: { fixture: { name: "Fixture", limit: { context: 200000, output: 8000 } } } } },
      }));
  }
}

// Use the instance CLI against this isolated Hub. The receiver stays offline
// so a duplicate delivery cannot escape observation.
async function dispatchFromGoal(bot: LiveBot, contextMessage: string) {
  const { hub, id } = bot, directory = path.join(bot.root, "hub");
  const host = messageHostId(hub.auth.publicKey), file = path.join(bot.stateDir, "workspace", "task.txt");
  await hub.profile.update({ name: "Fixture", revision: 0 });
  await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('receiver','Receiver','fixture')");
  await hub.botMessages.grant({ sourceHost: host, sourceBot: id, targetBot: "receiver" }, async () => undefined);
  await writeFile(path.join(directory, "config.json"), JSON.stringify({ host: "127.0.0.1", port: 8788, instancePort: 8789 }));
  bot.closers.push(await startHubControl(directory, { running: true, pid: process.pid, url: hub.url, instanceUrl: hub.instanceUrl, publicKey: hub.auth.publicKey }, () => {}));
  await mkdir(path.dirname(file), { recursive: true });
  await writeFile(file, "Review fixture");
  const send = async (requestId: string) => {
    const { stdout } = await promisify(execFile)(process.execPath, [path.join(repository, "dist/src/index.js"), "messages", "send",
      "--to", host + "/receiver", "--text-file", file, "--context-message", contextMessage, "--request-id", requestId, "--json"], {
      cwd: bot.home, timeout: 15_000, env: { HOME: bot.home, SystemRoot: process.env.SystemRoot, TAROBOT_HOST_DIR: directory, TAROBOT_INSTANCE: id, TAROBOT_STATE_DIR: bot.stateDir },
    });
    return JSON.parse(stdout);
  };
  expect(await send("qa_dispatch")).toMatchObject({ status: "queued", duplicate: false });
  expect(await send("qa_dispatch")).toMatchObject({ duplicate: true });
  expect(await hub.store.pendingForBot("receiver")).toHaveLength(1);
  return send;
}

for (const engine of Object.keys(programs) as Engine[]) {
  const cli = programs[engine];
  it.skipIf(!cli)(`adopts the owner's input in a running ${engine} goal via the native worker`, async () => {
    const worker = process.env.WORKER;
    if (!worker) throw new Error("Set WORKER to the Rust tarobot-worker binary under test");
    const provider = loopbackProvider(engine === "codex" ? "responses" : engine === "claude" ? "messages" : "chat");
    let bot: LiveBot | undefined;
    try {
      await new Promise<void>((resolve, reject) => {
        provider.server.once("error", reject);
        provider.server.listen(0, "127.0.0.1", resolve);
      });
      const address = provider.server.address();
      if (!address || typeof address === "string") throw new Error("Missing model fixture port");
      const env: NodeJS.ProcessEnv = {};
      const model = engine === "codex" ? "fixture" : engine === "claude" ? "sonnet" : "fixture/fixture";
      bot = await LiveBot.start("native", { engine, binary: path.resolve(worker), config: { model, approvalMode: "normal" }, env, spawn: false });
      await configure(engine, path.resolve(cli!), bot.home, address.port, env);
      await bot.hub.store.db.run("UPDATE bots SET engine=? WHERE id=?", [engine, bot.id]);
      bot.spawn();
      await bot.ready();
      const app = await App.open(bot);
      const conversationId = await bot.chat("Goal");
      const goal = await bot.send(conversationId, "/goal " + OBJECTIVE);
      const route = `/api/conversations/${conversationId}/steer`;
      await until("goal sent to model", () => provider.held(), 60_000);
      const count = provider.bodies.length;
      const targetId = await until("running goal steer target", async () => {
        const status = await app.api(`${route}?botId=${bot!.id}`);
        return status.targetId as string | undefined;
      });
      const autonomous = engine === "codex" || engine === "deepseek" || engine === "omp";
      if (autonomous) {
        // Only the owner can steer an autonomous turn.
        expect((await bot.call("botMessage.steer.status", { conversationId })).targetId).toBeUndefined();
        await until("goal command acknowledged", async () =>
          !!await bot!.hub.store.db.get("SELECT 1 FROM deliveries WHERE bot_id=? AND message_id=? AND status='accepted'", [bot!.id, goal.id]));
        expect(await bot.call("botMessage.goalContext", { conversationId, messageId: "msg_wrong" })).toBeNull();
        expect(await bot.call("botMessage.goalContext", { conversationId, messageId: goal.id })).toEqual(expect.any(String));
      }
      const input = { botId: bot.id, requestId: "steer-1", targetId, text: STEER };
      const result = await app.api(route, input);
      expect(result.blocks).toContainEqual(expect.objectContaining({ type: "steering", targetId, outcome: "accepted", sourceMessageId: goal.id }));
      // Retrying the same HTTP request must not deliver the input twice.
      expect((await app.api(route, input)).id).toBe(result.id);
      const dispatch = autonomous ? await dispatchFromGoal(bot, goal.id) : undefined;
      const proof = autonomous ? await bot.hub.botMessages.readGoalContext!(bot.id, conversationId, goal.id) : undefined;
      if (autonomous) expect(proof?.current()).toBe(true);
      expect(provider.bodies).toHaveLength(count);
      provider.release();
      const request = await until("model saw the input", () => provider.bodies.find(body => body.includes("STEER_MARKER_TEXT")), 45_000);
      expect(request).toContain("GOAL_OBJECTIVE_ONE");
      if (engine === "codex") expect(request.includes("--context-message " + goal.id)).toBe(true);
      expect(request.match(/STEER_MARKER_TEXT/g)).toHaveLength(1);
      const reply = await until("reply on the original goal card", async () => (await bot!.messages(conversationId))
        .find(m => m.authorType === "bot" && m.replyTo === goal.id && blocksText(m.blocks).includes(FINAL)));
      expect(reply.blocks).toContainEqual(expect.objectContaining({
        type: "card", extra: expect.objectContaining({
          runSteerMarks: expect.arrayContaining([expect.objectContaining({ requestId: input.requestId })]),
        }),
      }));
      if (dispatch) {
        expect(await bot.call("stop", { conversationId })).toMatchObject({ stopped: true });
        if (proof) await until("source revoked", () => !proof.current());
        expect(await bot.call("botMessage.goalContext", { conversationId, messageId: goal.id })).toBeNull();
        await expect(dispatch("qa_after_stop")).rejects.toThrow(/bot_message_context_not_active/);
        expect(await bot.hub.store.pendingForBot("receiver")).toHaveLength(1);
      }
    } finally {
      provider.release();
      try { await bot?.stop(); } finally {
        provider.server.closeAllConnections();
        await new Promise<void>(resolve => provider.server.close(() => resolve()));
      }
    }
  }, 180_000);
}
