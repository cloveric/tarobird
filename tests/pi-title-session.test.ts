import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

import { afterEach, expect, it, vi } from "vitest";

import type { Conversation } from "../src/client-protocol/index.js";
import { PiRpcAdapter } from "../src/codex/pi-rpc-adapter.js";
import { PI_TITLE_ARGS } from "../src/codex/pi-title.js";
import { buildCoreConversationKey, stableCoreNumericId } from "../src/core/message-normalizer.js";
import { bridgeCanWriteTitle, gatewayConversationTitleSummary, sideCanWriteTitle } from "../src/gateway/conversation-title.js";
import { Bridge, type AccessStoreLike } from "../src/runtime/bridge.js";
import { SessionManager } from "../src/runtime/session-manager.js";
import { SessionStore } from "../src/state/session-store.js";
import { UsageStore } from "../src/state/usage-store.js";
import { fakePiModel, fakePiSpawner, type FakePiOptions, type FakePiProcess } from "./helpers/pi-fake-rpc.js";

/**
 * A Pi Bot's conversation title, through the real Gateway title service, the
 * real Bridge and the real adapter over the in-process fake Pi. The title is
 * a second Pi process with nothing loaded; the conversation's own process is
 * not asked anything.
 */

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => { for (const cleanup of cleanups.splice(0).reverse()) await cleanup().catch(() => {}); });

const CONVERSATION = "conversation_a", OWNER = "owner";
const KEY = buildCoreConversationKey(CONVERSATION);
const SCOPE = { chatId: stableCoreNumericId(KEY), userId: stableCoreNumericId(`user:gwuser_${OWNER}`), chatType: "bus", conversationKey: KEY };
const MODELS = [fakePiModel("fakeprov", "chat-model"), fakePiModel("fakeprov", "bot-default"), fakePiModel("fakeprov", "pi-default")];
const isTitle = (process: FakePiProcess) => process.args.includes("--no-tools");

async function stack(options: { config?: Record<string, unknown>; title?: FakePiOptions; worker?: FakePiOptions } = {}) {
  const stateDir = await mkdtemp(path.join(os.tmpdir(), "pi-title-session-")), workspace = path.join(stateDir, "ws");
  await mkdir(workspace, { recursive: true });
  const configPath = path.join(stateDir, "config.json");
  await writeFile(configPath, JSON.stringify({ engine: "pi", approvalMode: "bypass", locale: "en", ...options.config }));
  // The conversation's process lists the owner's commands; the bare title process lists none, as the real one does.
  const spawner = fakePiSpawner((_index, args) => args.includes("--no-tools")
    ? { commands: [], models: MODELS, model: MODELS[2], onPrompt: run => { run.reply('{"title":"Backup volume offline"}'); run.finish(); }, ...options.title }
    : { commands: [{ name: "ext", source: "extension" }], models: MODELS, model: MODELS[0], ...options.worker });
  const adapter = new PiRpcAdapter({
    launch: { command: "pi", args: [] }, workspacePath: workspace, stateDir, configPath, childEnv: { PATH: "/synthetic/bin" }, bridgeExtensionPath: null,
    // Every fake has the same pid, so a kill ends the title processes only: the test then
    // shows that the conversation's process is still up because nothing asked it to stop.
    spawnFn: spawner.spawn, killProcessTreeFn: () => { for (const process of spawner.processes) if (isTitle(process) && !process.exited) process.exit(null, "SIGKILL"); },
    queryCatalogFn: async () => ({ models: [] }),
    idleSweepIntervalMs: 0, cancelGraceMs: 80, startupTimeoutMs: 500, turnTimeoutMs: null, inactivityTimeoutMs: null,
  });
  const manager = new SessionManager(new SessionStore(path.join(stateDir, "session.json")), adapter);
  const bridge = new Bridge({} as AccessStoreLike, manager, adapter).createAuthenticatedSurface();
  cleanups.push(async () => { await adapter.destroy(); await rm(stateDir, { recursive: true, force: true, maxRetries: 4, retryDelay: 50 }); });
  const readConversation = vi.fn(async (id: string, _signal: AbortSignal): Promise<Conversation> => ({
    id, type: "direct", title: "First prompt", ownerId: OWNER, botIds: ["bot_a"], archived: false, createdAt: 1,
  }));
  const service = gatewayConversationTitleSummary({ stateDir, botId: "bot_a", bridge, readConversation });
  const turn = (text: string) => bridge.handleAuthorizedMessage({ ...SCOPE, locale: "en", text, authoredText: text, files: [] } as never);
  const titles = () => spawner.processes.filter(isTitle);
  const workers = () => spawner.processes.filter(process => !isTitle(process));
  const summarize = () => service.call({ conversationId: CONVERSATION, userId: OWNER, prompt: "Inspect the backup error.", reply: "The drive disconnected." });
  return { stateDir, adapter, bridge, service, spawner, turn, titles, workers, summarize };
}

it("reports that a Pi Bot can write titles although its side conversation does not qualify", async () => {
  const f = await stack();
  expect(sideCanWriteTitle(f.bridge.sideCapability())).toBe(false);
  expect(f.bridge.titleSessionSupported()).toBe(true);
  expect(bridgeCanWriteTitle(f.bridge)).toBe(true);
  // Asking what the engine can do starts nothing.
  expect(f.spawner.processes).toEqual([]);
});

it("writes the title in a bare process of its own and asks the conversation's process nothing", async () => {
  const f = await stack();
  await f.turn("Inspect the backup error.");
  const [worker] = f.workers();
  const before = worker!.received.length;

  await expect(f.summarize()).resolves.toEqual({ title: "Backup volume offline" });

  expect(f.workers()).toHaveLength(1);
  // The conversation's process: not one command more, still running.
  expect(worker!.received).toHaveLength(before);
  expect(worker!.exited).toBe(false);
  const [title] = f.titles();
  expect(f.titles()).toHaveLength(1);
  for (const flag of PI_TITLE_ARGS) expect(title!.args).toContain(flag);
  for (const flag of ["-e", "--extension", "--session", "--session-id", "--session-dir"]) expect(title!.args).not.toContain(flag);
  expect(title!.spawnArgs.options.env).toEqual({ PATH: "/synthetic/bin" });
  // The conversation's model, read from memory.
  expect(title!.received.find(command => command.type === "set_model")).toMatchObject({ provider: "fakeprov", modelId: "chat-model" });
  const prompts = title!.received.filter(command => command.type === "prompt");
  expect(prompts).toHaveLength(1);
  // Only the two excerpts: no Bot instructions, App tool text or attachments.
  const message = String(prompts[0]!.message);
  expect(JSON.parse(message.split("\n").at(-1)!)).toEqual({ userRequest: "Inspect the backup error.", botReply: "The drive disconnected." });
  expect(Object.keys(prompts[0]!).sort()).toEqual(["id", "message", "type"]);
  // Ended as soon as it answered, and what the model was paid is on the Bot's usage record.
  expect(title!.exited).toBe(true);
  await expect(new UsageStore(f.stateDir).load()).resolves.toMatchObject({ totalInputTokens: 80, totalOutputTokens: 20, totalCostUsd: 0.001 });

  // The conversation goes on in the same process and session.
  await f.turn("And now?");
  expect(f.workers()).toHaveLength(1);
  expect(worker!.received.filter(command => command.type === "prompt")).toHaveLength(2);
});

it("stays off under a spending limit and for a chat with no session, before any process starts", async () => {
  const budgeted = await stack({ config: { budgetUsd: 10 } });
  await budgeted.turn("Inspect the backup error.");
  await expect(budgeted.summarize()).resolves.toEqual({ title: null, reason: "budget" });
  expect(budgeted.titles()).toEqual([]);

  const fresh = await stack();
  await expect(fresh.summarize()).resolves.toEqual({ title: null, reason: "no_session" });
  expect(fresh.spawner.processes).toEqual([]);
  await expect(fresh.bridge.openTitleSession({ ...SCOPE })).rejects.toThrow("no_main_session");
  expect(fresh.spawner.processes).toEqual([]);
});

it("names the engine when the bare process cannot use the conversation's model", async () => {
  // A model only an extension provides is absent from a process that loads none.
  const f = await stack({ title: { models: [MODELS[2]!] } });
  await f.turn("Inspect the backup error.");
  await expect(f.summarize()).resolves.toEqual({ title: null, reason: "engine_unsupported" });
  const [title] = f.titles();
  expect(title!.received.map(command => command.type)).toEqual(["get_state", "get_commands", "set_model"]);
  expect(title!.exited).toBe(true);
  await expect(new UsageStore(f.stateDir).load()).resolves.toMatchObject({ totalInputTokens: 0, totalOutputTokens: 0 });
});

it("refuses a title whose process reports a tool, and records what the model was paid", async () => {
  const f = await stack({ title: { onPrompt: run => {
    run.tool({ id: "call_1", name: "bash", args: { command: "id" }, output: "uid" });
    run.reply('{"title":"Should not be used"}'); run.finish();
  } } });
  await f.turn("Inspect the backup error.");
  await expect(f.summarize()).resolves.toEqual({ title: null, reason: "failed" });
  expect(f.titles()[0]!.exited).toBe(true);
  expect(f.workers()[0]!.exited).toBe(false);
});

it("takes the model from the live conversation, else the Bot's default, else Pi's own", async () => {
  const configured = await stack({ config: { model: "fakeprov/bot-default" } });
  const setModel = (process: FakePiProcess) => process.received.filter(command => command.type === "set_model").map(command => command.modelId);
  // No process is up for this session: the Bot's configured default.
  const idle = await configured.adapter.openTitleSession({ sourceSessionId: "not-running" });
  expect(setModel(configured.titles()[0]!)).toEqual(["bot-default"]);
  await idle.dispose();
  expect(configured.titles()[0]!.exited).toBe(true);

  // Neither a live process nor a configured default: the model a new Pi process starts with.
  const plain = await stack();
  const own = await plain.adapter.openTitleSession({ sourceSessionId: "not-running" });
  expect(setModel(plain.titles()[0]!)).toEqual([]);
  expect(plain.titles()[0]!.received.map(command => command.type)).toEqual(["get_state", "get_commands", "set_thinking_level"]);
  await own.dispose();
});

it("ends a title process with the adapter and opens none afterwards", async () => {
  const f = await stack({ title: { onPrompt: () => { /* never answers */ } } });
  await f.turn("Inspect the backup error.");
  const title = await f.bridge.openTitleSession({ ...SCOPE });
  const pending = title.send({ text: "Write a title.", onEngineEvent: vi.fn(), abortSignal: new AbortController().signal });
  pending.catch(() => {});
  await vi.waitFor(() => expect(f.titles()[0]!.received.some(command => command.type === "prompt")).toBe(true));
  await f.adapter.destroy();
  await expect(pending).rejects.toThrow();
  expect(f.titles()[0]!.exited).toBe(true);
  // Not "unsupported": a Bot that is stopping can write titles again once it is back.
  await expect(f.adapter.openTitleSession({ sourceSessionId: "any" })).rejects.toThrow("Pi adapter has been destroyed");
  expect(f.titles()).toHaveLength(1);
});

it("stops the title process when the request is withdrawn while the model is answering", async () => {
  const f = await stack({ title: { onPrompt: () => { /* never answers */ } } });
  await f.turn("Inspect the backup error.");
  const pending = f.summarize();
  await vi.waitFor(() => expect(f.titles()[0]?.received.some(command => command.type === "prompt")).toBe(true));
  // A new message in the chat comes first: the optional title gives way. The
  // model was already asked, so the attempt is spent and not repeated.
  f.service.preempt();
  await expect(pending).resolves.toEqual({ title: null, reason: "failed" });
  await vi.waitFor(() => expect(f.titles()[0]!.exited).toBe(true));
  // The Gateway counts as busy until the process is gone, then no longer.
  await vi.waitFor(() => expect(f.service.hasReader()).toBe(false));
  expect(f.workers()[0]!.exited).toBe(false);
});
