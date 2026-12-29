// Steering a running goal with real engine CLIs. Explicit local runs only:
//   TAROBIRD_STEER_REAL_CODEX=/path/to/codex  TAROBIRD_STEER_REAL_CLAUDE=/path/to/claude
//   TAROBIRD_STEER_REAL_DEEPSEEK=/path/to/dsh  TAROBIRD_STEER_REAL_OMP=/path/to/omp
// DeepSeek loads our compiled plugin, so its case needs a built dist/.
// Each engine gets a throwaway home and a fake key; every model request ends
// at the loopback fixture below. No account, credential or real model is used.
// Hub, Gateway, Core, Bridge, adapter and the CLI process are real; only the
// model provider is scripted.
import { randomBytes } from "node:crypto";
import http from "node:http";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import type { CodexAdapter } from "../src/codex/adapter.js";
import { CodexAppServerAdapter } from "../src/codex/app-server-adapter.js";
import { ClaudeStreamAdapter } from "../src/codex/claude-stream-adapter.js";
import { DeepSeekHarnessAdapter } from "../src/codex/deepseek-harness-adapter.js";
import { OmpRpcAdapter } from "../src/codex/omp-rpc-adapter.js";
import { blocksText } from "../src/client-protocol/index.js";
import { attachGateway } from "../src/gateway/service.js";
import type { GatewayChannel } from "../src/gateway/channel.js";
import { HubServer } from "../src/hub/server.js";
import { hashSecret } from "../src/hub/auth.js";
import { Bridge, type AccessStoreLike } from "../src/runtime/bridge.js";
import { SessionManager } from "../src/runtime/session-manager.js";
import { SessionStore } from "../src/state/session-store.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup().catch(() => undefined); });
async function until<T>(label: string, read: () => Promise<T> | T, timeout = 45_000): Promise<NonNullable<T>> {
  const deadline = Date.now() + timeout;
  for (;;) {
    const value = await read(); if (value) return value as NonNullable<T>;
    if (Date.now() >= deadline) throw new Error(`timeout: ${label}`);
    await new Promise(resolve => setTimeout(resolve, 50));
  }
}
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

const REAL = { codex: process.env.TAROBIRD_STEER_REAL_CODEX, claude: process.env.TAROBIRD_STEER_REAL_CLAUDE, deepseek: process.env.TAROBIRD_STEER_REAL_DEEPSEEK, omp: process.env.TAROBIRD_STEER_REAL_OMP };
type Engine = keyof typeof REAL;
async function start(engine: Engine, bin: string) {
  const root = await mkdtemp(path.join(os.tmpdir(), `goal-steer-real-${engine}-`));
  const provider = loopbackProvider(engine === "codex" ? "responses" : engine === "claude" ? "messages" : "chat");
  await new Promise<void>(resolve => provider.server.listen(0, "127.0.0.1", resolve));
  const port = (provider.server.address() as { port: number }).port;
  const home = path.join(root, "home"), engineHome = path.join(root, "engine"), workspace = path.join(root, "workspace"), tmp = path.join(root, "tmp"), stateDir = path.join(root, "worker");
  await Promise.all([home, engineHome, workspace, tmp, stateDir].map(directory => mkdir(directory, { recursive: true })));
  await writeFile(path.join(stateDir, "config.json"), JSON.stringify({ engine, locale: "en", approvalMode: "bypass" }));
  let adapter: CodexAdapter;
  if (engine === "codex") {
    await writeFile(path.join(engineHome, "config.toml"), ['model = "fixture"', 'model_provider = "fixture"', 'approval_policy = "never"', 'sandbox_mode = "read-only"',
      "[features]", "goals = true",
      "[model_providers.fixture]", 'name = "Isolated loopback"', `base_url = "http://127.0.0.1:${port}/v1"`, 'wire_api = "responses"', "request_max_retries = 0", "stream_max_retries = 0", ""].join("\n"));
    adapter = new CodexAppServerAdapter(bin, workspace, { PATH: process.env.PATH, HOME: home, CODEX_HOME: engineHome, TMPDIR: tmp, LANG: "en_US.UTF-8", OPENAI_API_KEY: "sk-fake-not-real" });
  } else if (engine === "deepseek") {
    // The Host appends its own rows, so this is a block list, not JSON.
    await mkdir(path.join(engineHome, "profiles", "web"), { recursive: true });
    await writeFile(path.join(engineHome, ".credentials.yaml"), "{}\n", { mode: 0o600 });
    const route = { provider: "fixture", apiKeyEnv: "FIXTURE_API_KEY", api: "openai-completions", baseURL: `http://127.0.0.1:${port}/v1`, models: [{ id: "fixture", name: "Fixture", contextWindow: 200000 }] };
    await writeFile(path.join(engineHome, "cordis.patch.yml"), `- insert:\n    - id: llm-pi-ai-fixture\n      name: '@deepseek-ai/dsh-llm-pi-ai/provider'\n      config: ${JSON.stringify(route)}\n`);
    const { DeepSeekHarnessHost } = await import(/* @vite-ignore */ new URL("../dist/src/codex/deepseek-harness-host.js", import.meta.url).href) as typeof import("../src/codex/deepseek-harness-host.js");
    const childEnv = { PATH: process.env.PATH, HOME: home, DSH_HOME: engineHome, TMPDIR: tmp, LANG: "en_US.UTF-8", FIXTURE_API_KEY: "sk-fake-not-real" };
    adapter = new DeepSeekHarnessAdapter({ gateway: new DeepSeekHarnessHost({ executable: bin, sharedHome: engineHome, stateDir, workspacePath: workspace, childEnv, onDiagnostic: message => console.error(message) }),
      workspacePath: workspace, sharedHome: engineHome, childEnv, goalStatePath: path.join(stateDir, "deepseek-goals.json"), permissionPreset: "workspace-write", model: { provider: "fixture", model: "fixture" } }) as unknown as CodexAdapter;
  } else if (engine === "omp") {
    await mkdir(path.join(home, ".omp", "agent"), { recursive: true });
    await writeFile(path.join(home, ".omp", "agent", "models.yml"), JSON.stringify({ providers: { fixture: { baseUrl: `http://127.0.0.1:${port}/v1`, apiKey: "sk-fake-not-real", api: "openai-completions", models: [{ id: "fixture", name: "Fixture", contextWindow: 200000, maxTokens: 8000 }] } } }));
    await writeFile(path.join(stateDir, "config.json"), JSON.stringify({ engine, model: "fixture/fixture", locale: "en", approvalMode: "bypass" }));
    adapter = new OmpRpcAdapter({ launch: { command: bin, args: ["--offline"] }, workspacePath: workspace, stateDir, configPath: path.join(stateDir, "config.json"),
      childEnv: { PATH: process.env.PATH, HOME: home, TMPDIR: tmp, LANG: "en_US.UTF-8" } }) as unknown as CodexAdapter;
  } else {
    adapter = new ClaudeStreamAdapter(bin, { workspacePath: workspace, turnInactivityTimeoutMs: 90_000, idleSweepIntervalMs: 0, childEnv: {
      PATH: process.env.PATH, HOME: home, CLAUDE_CONFIG_DIR: engineHome, TMPDIR: tmp,
      ANTHROPIC_API_KEY: "sk-ant-fake-not-a-real-key", ANTHROPIC_BASE_URL: `http://127.0.0.1:${port}`, CLAUDE_CODE_MAX_RETRIES: "0",
      DISABLE_TELEMETRY: "1", DISABLE_ERROR_REPORTING: "1", DISABLE_AUTOUPDATER: "1", CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1" } }) as unknown as CodexAdapter;
  }
  const hub = await HubServer.start({ stateDir: path.join(root, "hub") });
  let channel: GatewayChannel | undefined;
  cleanups.push(async () => { provider.release(); await channel?.disconnect(); await hub.close(); await adapter.destroy?.(); provider.server.closeAllConnections(); await new Promise<void>(resolve => provider.server.close(() => resolve())); await rm(root, { recursive: true, force: true, maxRetries: 5 }); });
  const secret = randomBytes(32).toString("base64url");
  await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,engine) VALUES('worker','Worker',?,?)", [hashSecret(secret), engine]);
  const access: AccessStoreLike = { load: vi.fn().mockResolvedValue({ policy: "allowlist", allowlist: [], pairedUsers: [], pendingPairs: [] }), issuePairingCode: vi.fn() };
  const bridge = new Bridge(access, new SessionManager(new SessionStore(path.join(stateDir, "session.json")), adapter), adapter);
  channel = await attachGateway({ stateDir, url: hub.instanceUrl.replace("http", "ws") + "/instance", botId: "worker", secret, engine, bridge, runtime: createCoreServiceRuntime(), recoverDeliveries: false });
  await until("bot online", async () => (await hub.store.bots("owner")).find(bot => bot.id === "worker")?.online === 1);
  const chat = await hub.store.createConversation("owner", ["worker"], "Goal", "direct");
  const rpc = hub as unknown as { callBot(botId: string, method: string, params: unknown): Promise<unknown>; dispatchPending(botId?: string): Promise<void> };
  return { provider, hub, adapter, chat, rpc };
}

for (const engine of Object.keys(REAL) as Engine[]) {
  const bin = REAL[engine];
  it.skipIf(!bin)(`takes the owner's steer into a goal that real ${engine} is pursuing`, async () => {
    const { provider, hub, chat, rpc } = await start(engine, bin!);
    const { message: goal } = await hub.store.sendMessage("owner", { conversationId: chat.id, clientMsgId: "goal", text: `/goal ${OBJECTIVE}`, attachments: [] });
    void rpc.dispatchPending("worker");
    // The real CLI is now working on its goal; the provider holds that response.
    await until("goal request", () => provider.held(), 60_000).catch(async error => {
      const shown = (await hub.store.snapshot("owner", chat.id)).messages.filter(message => message.authorType === "bot").map(message => blocksText(message.blocks));
      throw new Error(`${(error as Error).message}; replies: ${JSON.stringify(shown).slice(0, 1500)}`);
    });
    const before = provider.bodies.length;
    const status = await until("steer target", async () => {
      const value = await rpc.callBot("worker", "steer.status", { conversationId: chat.id }) as { targetId?: string };
      return value.targetId ? value : undefined;
    });
    const input = { conversationId: chat.id, botId: "worker", requestId: "steer-1", targetId: status.targetId!, text: STEER };
    await hub.store.beginSteering("owner", input);
    const result = await rpc.callBot("worker", "steer", { conversationId: chat.id, userId: "owner", requestId: "steer-1", targetId: status.targetId, text: STEER });
    expect(result).toEqual({ outcome: "accepted", sourceMessageId: goal.id });
    // Accepted before the held answer: it joined that very turn, not a later one.
    expect(provider.bodies).toHaveLength(before);
    provider.release();
    const carrying = await until("steered request", () => provider.bodies.find(body => body.includes("STEER_MARKER_TEXT")));
    expect(carrying).toContain("GOAL_OBJECTIVE_ONE");
    const reply = await until("reply in the goal's own card", async () => (await hub.store.snapshot("owner", chat.id)).messages
      .find(message => message.authorType === "bot" && message.replyTo === goal.id && blocksText(message.blocks).includes(FINAL)));
    expect(reply.blocks.some(block => JSON.stringify(block.extra?.runSteerMarks ?? []).includes("steer-1"))).toBe(true);
    console.log(JSON.stringify({ engine, requests: provider.bodies.length, result }));
  }, 180_000);
}
