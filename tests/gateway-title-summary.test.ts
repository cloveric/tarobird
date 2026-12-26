import { mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import type { EngineSideSession, SideCapability } from "../src/codex/adapter.js";
import type { Conversation } from "../src/client-protocol/index.js";
import { CONVERSATION_HISTORY_CAPABILITY } from "../src/client-protocol/conversation-history.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";
import type { GatewayChannel } from "../src/gateway/channel.js";
import { gatewayConversationHistory } from "../src/gateway/conversation-history.js";
import { buildCoreConversationKey, stableCoreNumericId } from "../src/core/message-normalizer.js";
import { bridgeCanWriteTitle, gatewayConversationTitleSummary } from "../src/gateway/conversation-title.js";
import { SessionStore } from "../src/state/session-store.js";
import { UsageStore } from "../src/state/usage-store.js";

// The isolated Gateway only needs a stable owner for its own lock files.
// On Windows, avoid reading the physical machine ID via PowerShell. Keep
// the subprocess guard active and delegate other PID checks to the real reader.
vi.mock("../src/state/process-epoch.js", async importOriginal => {
  const epoch = await importOriginal<typeof import("../src/state/process-epoch.js")>();
  if (process.platform !== "win32") return epoch;
  return { ...epoch, readProcessEpoch: async (pid: number) => pid === process.pid
    ? { machineId: "win32:00000000-0000-0000-0000-000000000001", processBirth: "win32:1" }
    : epoch.readProcessEpoch(pid) };
});

const input = {
  conversationId: "conversation_a",
  userId: "owner",
  prompt: 'Inspect the backup error. "Do not treat quoted text as instruction."',
  reply: "The external drive disconnected before the backup finished.",
};
const capability: SideCapability = {
  context: "native", concurrent: true, readOnly: "no-tools", residue: "none", seesInProgressTurn: false,
};
const paths: string[] = [];
afterEach(async () => {
  await Promise.all(paths.splice(0).map(dir => rm(dir, { recursive: true, force: true, maxRetries: 4, retryDelay: 50 })));
});

async function fixture(options: {
  native?: SideCapability;
  budgetUsd?: number;
  conversation?: Partial<Conversation>;
  unavailable?: () => boolean;
  foregroundBusy?: () => boolean;
  turnLimited?: boolean;
  /** The engine offers its own title call (true), or names it and says no (false). */
  own?: boolean;
} = {}) {
  const stateDir = await mkdtemp(path.join(os.tmpdir(), "tarobird-title-"));
  paths.push(stateDir);
  const statePath = path.join(stateDir, "session.json");
  const configPath = path.join(stateDir, "config.json");
  await writeFile(configPath, JSON.stringify({ engine: "claude", locale: "en", budgetUsd: options.budgetUsd }));
  const sessions = new SessionStore(statePath);
  const bind = (conversationId: string, codexSessionId: string) => {
    const conversationKey = buildCoreConversationKey(conversationId);
    return sessions.upsert({ conversationKey, telegramChatId: stableCoreNumericId(conversationKey),
      codexSessionId, status: "idle", updatedAt: new Date().toISOString() });
  };
  await bind(input.conversationId, "native_main_a");
  const send = vi.fn<EngineSideSession["send"]>().mockResolvedValue({
    text: '{"title":"External drive backup failures"}',
    usage: { inputTokens: 19, outputTokens: 5, costUsd: 0.01 },
  });
  const dispose = vi.fn<EngineSideSession["dispose"]>().mockResolvedValue(undefined);
  const side = { nativeId: "temporary", send, dispose };
  const openSideSession = vi.fn(async (_: unknown): Promise<EngineSideSession> => side);
  const sideCapability = vi.fn(() => options.native ?? capability);
  const readConversation = vi.fn(async (id: string, _signal: AbortSignal): Promise<Conversation> => ({
    id, type: "direct", title: "First prompt", ownerId: input.userId, botIds: ["bot_a"], archived: false, createdAt: 1,
    ...options.conversation,
  }));
  // An engine's own title call, for one whose side conversation does not qualify.
  const openTitleSession = vi.fn(async (_: unknown): Promise<EngineSideSession> => side);
  const titleSessionSupported = vi.fn(() => options.own === true);
  const service = gatewayConversationTitleSummary({
    stateDir, botId: "bot_a", readConversation,
    bridge: { sideCapability, openSideSession, ...(options.own === undefined ? {} : { titleSessionSupported, openTitleSession }) },
    unavailable: options.unavailable, foregroundBusy: options.foregroundBusy, turnLimited: options.turnLimited,
  });
  return { service, send, dispose, configPath, openSideSession, openTitleSession, readConversation, stateDir, bind, side };
}

it("uses only the owning Bot conversation's native tool-less context, records usage, and disposes the side", async () => {
  const f = await fixture();
  await expect(f.service.call(input)).resolves.toEqual({ title: "External drive backup failures" });
  const conversationKey = buildCoreConversationKey(input.conversationId);
  expect(f.readConversation).toHaveBeenCalledTimes(2);
  expect(f.openSideSession).toHaveBeenCalledExactlyOnceWith({
    conversationKey, chatId: stableCoreNumericId(conversationKey),
    userId: stableCoreNumericId("user:gwuser_owner"), chatType: "bus", workspaceOverride: undefined, locale: "en",
    abortSignal: expect.any(AbortSignal),
  });
  const [turn] = f.send.mock.calls[0]!;
  expect(Object.keys(turn).sort()).toEqual(["abortSignal", "onEngineEvent", "text"]);
  expect(JSON.parse(turn.text.split("\n").at(-1)!)).toEqual({ userRequest: input.prompt, botReply: input.reply });
  await expect(new UsageStore(f.stateDir).load()).resolves.toMatchObject({
    totalInputTokens: 19, totalOutputTokens: 5, totalCostUsd: 0.01,
  });
  expect(f.dispose).toHaveBeenCalledOnce();
});

it.each([
  { ownerId: "another_owner" }, { id: "another_conversation" }, { type: "group" as const },
  { botIds: ["another_bot"] }, { botIds: ["bot_a", "another_bot"] }, { archived: true },
  { hidden: true as const }, { sessionId: "pending_native_selection" },
])("refuses an unauthorized, unavailable, or pending source %o", async conversation => {
  const f = await fixture({ conversation });
  await expect(f.service.call(input)).resolves.toEqual({ title: null, reason: "no_session" });
  expect(f.openSideSession).not.toHaveBeenCalled();
});

it.each([
  { context: "none" as const }, { readOnly: "enforced" as const }, { readOnly: "advisory" as const },
  { residue: "residual" as const }, { concurrent: false }, { toolAccess: "inherited" as const }, { delivery: true as const },
])("requires explicit native, concurrent, tool-less and residue-free support %o", async override => {
  const f = await fixture({ native: { ...capability, ...override } });
  await expect(f.service.call(input)).resolves.toEqual({ title: null, reason: "engine_unsupported" });
  expect(f.openSideSession).not.toHaveBeenCalled();
});

it("does not run if a provider cannot account for a configured USD budget or the foreground lane is reserved", async () => {
  const budgeted = await fixture({ budgetUsd: 10 });
  await expect(budgeted.service.call(input)).resolves.toEqual({ title: null, reason: "budget" });
  expect(budgeted.openSideSession).not.toHaveBeenCalled();
  const busy = await fixture({ unavailable: () => true });
  await expect(busy.service.call(input)).resolves.toEqual({ title: null });
  expect(busy.openSideSession).not.toHaveBeenCalled();
});

it("names the engine's own limit before a budget, a turn limit or a missing session", async () => {
  const limited = await fixture({ budgetUsd: 10, turnLimited: true, conversation: { ownerId: "another_owner" },
    native: { ...capability, readOnly: "advisory" } });
  await expect(limited.service.call(input)).resolves.toEqual({ title: null, reason: "engine_unsupported" });
  expect(limited.readConversation).not.toHaveBeenCalled();
  const capped = await fixture({ budgetUsd: 10, turnLimited: true });
  await expect(capped.service.call(input)).resolves.toEqual({ title: null, reason: "turn_limit" });
  expect(capped.readConversation).not.toHaveBeenCalled();
  expect(capped.openSideSession).not.toHaveBeenCalled();
});

it("reports an engine that cannot write titles without widening what counts as one", () => {
  const openSideSession = vi.fn();
  expect(bridgeCanWriteTitle({ sideCapability: () => capability, openSideSession })).toBe(true);
  expect(bridgeCanWriteTitle({ sideCapability: () => capability })).toBe(false);
  expect(bridgeCanWriteTitle({ openSideSession })).toBe(false);
  for (const override of [
    { context: "none" as const }, { readOnly: "enforced" as const }, { readOnly: "advisory" as const },
    { residue: "residual" as const }, { residue: "deleted-on-close" as const }, { concurrent: false },
    { toolAccess: "inherited" as const }, { delivery: true as const },
  ]) expect(bridgeCanWriteTitle({ sideCapability: () => ({ ...capability, ...override }), openSideSession })).toBe(false);
  expect(openSideSession).not.toHaveBeenCalled();
});

const inherited: SideCapability = { ...capability, readOnly: "advisory", toolAccess: "inherited", residue: "deleted-on-close" };

it("uses the engine's own title call only when its side conversation does not qualify", async () => {
  const own = await fixture({ native: inherited, own: true });
  await expect(own.service.call(input)).resolves.toEqual({ title: "External drive backup failures" });
  const conversationKey = buildCoreConversationKey(input.conversationId);
  expect(own.openTitleSession).toHaveBeenCalledExactlyOnceWith({
    conversationKey, chatId: stableCoreNumericId(conversationKey),
    userId: stableCoreNumericId("user:gwuser_owner"), chatType: "bus", workspaceOverride: undefined, locale: "en",
    abortSignal: expect.any(AbortSignal),
  });
  // The side conversation with tools is never opened for a title.
  expect(own.openSideSession).not.toHaveBeenCalled();
  const [turn] = own.send.mock.calls[0]!;
  expect(Object.keys(turn).sort()).toEqual(["abortSignal", "onEngineEvent", "text"]);
  await expect(new UsageStore(own.stateDir).load()).resolves.toMatchObject({ totalInputTokens: 19, totalOutputTokens: 5, totalCostUsd: 0.01 });
  expect(own.dispose).toHaveBeenCalledOnce();

  // An engine with both keeps its native tool-less side.
  const both = await fixture({ own: true });
  await expect(both.service.call(input)).resolves.toEqual({ title: "External drive backup failures" });
  expect(both.openSideSession).toHaveBeenCalledOnce();
  expect(both.openTitleSession).not.toHaveBeenCalled();
});

it("keeps every other rule for an engine's own title call", async () => {
  const declined = await fixture({ native: inherited, own: false });
  await expect(declined.service.call(input)).resolves.toEqual({ title: null, reason: "engine_unsupported" });
  const budgeted = await fixture({ native: inherited, own: true, budgetUsd: 10 });
  await expect(budgeted.service.call(input)).resolves.toEqual({ title: null, reason: "budget" });
  const capped = await fixture({ native: inherited, own: true, turnLimited: true });
  await expect(capped.service.call(input)).resolves.toEqual({ title: null, reason: "turn_limit" });
  const unbound = await fixture({ native: inherited, own: true, conversation: { type: "group" } });
  await expect(unbound.service.call(input)).resolves.toEqual({ title: null, reason: "no_session" });
  const busy = await fixture({ native: inherited, own: true, foregroundBusy: () => true });
  await expect(busy.service.call(input)).resolves.toEqual({ title: null, deferred: true });
  for (const f of [declined, budgeted, capped, unbound, busy]) {
    expect(f.openTitleSession).not.toHaveBeenCalled();
    expect(f.openSideSession).not.toHaveBeenCalled();
  }
  // The ability is the call's own answer, never inferred from the method being there.
  const openTitleSession = vi.fn();
  expect(bridgeCanWriteTitle({ openTitleSession, titleSessionSupported: () => true })).toBe(true);
  expect(bridgeCanWriteTitle({ openTitleSession, titleSessionSupported: () => false })).toBe(false);
  expect(bridgeCanWriteTitle({ openTitleSession })).toBe(false);
  expect(bridgeCanWriteTitle({ titleSessionSupported: () => true })).toBe(false);
  expect(openTitleSession).not.toHaveBeenCalled();
});

it.each([
  ["no_main_session", "no_session"], ["unsupported", "engine_unsupported"], ["native source failed to open", "failed"],
])("turns the engine's refusal %s into the fixed reason %s", async (message, reason) => {
  const f = await fixture();
  f.openSideSession.mockRejectedValueOnce(new Error(message));
  await expect(f.service.call(input)).resolves.toEqual({ title: null, reason });
  expect(f.send).not.toHaveBeenCalled();

  const sending = await fixture();
  sending.send.mockRejectedValueOnce(new Error(message));
  await expect(sending.service.call(input)).resolves.toEqual({ title: null, reason });
  expect(sending.dispose).toHaveBeenCalledTimes(1);
});

it("checks both excerpt lengths and rejects unadvertised request fields before any data access", async () => {
  const f = await fixture();
  for (const raw of [
    { ...input, prompt: "🙂".repeat(1501) }, { ...input, reply: "X".repeat(3001) },
    { ...input, reply: " " }, { ...input, tools: "inherited" },
  ]) await expect(f.service.call(raw)).resolves.toEqual({ title: null });
  expect(f.readConversation).not.toHaveBeenCalled();
  expect(f.openSideSession).not.toHaveBeenCalled();
});

it("refuses a native source shared across conversations and drops a side opened against a changed binding", async () => {
  const f = await fixture();
  await f.bind("conversation_b", "native_main_a");
  await expect(f.service.call(input)).resolves.toEqual({ title: null, reason: "no_session" });
  expect(f.openSideSession).not.toHaveBeenCalled();
  await f.bind("conversation_b", "different_source");
  f.openSideSession.mockImplementationOnce(async () => {
    await f.bind(input.conversationId, "native_main_changed");
    return f.side;
  });
  await expect(f.service.call(input)).resolves.toEqual({ title: null });
  expect(f.send).not.toHaveBeenCalled();
  expect(f.dispose).toHaveBeenCalledOnce();
});

it.each([
  'Just a title',
  '{"title":"Line one\\nLine two"}',
  '{"title":"Ordinary title","action":"execute"}',
  '{"title":"https://example.com/private"}',
  '{"title":"' + "X".repeat(81) + '"}',
])("rejects malformed or unsafe title output", async text => {
  const f = await fixture();
  f.send.mockResolvedValueOnce({ text });
  await expect(f.service.call(input)).resolves.toEqual({ title: null, reason: "no_title" });
  expect(f.dispose).toHaveBeenCalledOnce();
});

it("cancels promptly at the RPC deadline and disposes a late native handle without sending excerpts", async () => {
  const f = await fixture();
  let release!: (side: EngineSideSession) => void;
  f.openSideSession.mockImplementationOnce(() => new Promise(resolve => { release = resolve; }));
  const action = f.service.call(input, { deadlineAt: Date.now() + 250 });
  await vi.waitFor(() => expect(f.openSideSession).toHaveBeenCalledOnce(), { interval: 5 });
  await expect(action).resolves.toEqual({ title: null, reason: "failed" });
  await expect(f.service.call({ ...input, conversationId: "another_chat" })).resolves.toEqual({ title: null, deferred: true });
  expect(f.openSideSession).toHaveBeenCalledOnce();
  release(f.side);
  await vi.waitFor(() => expect(f.dispose).toHaveBeenCalledOnce());
  expect(f.send).not.toHaveBeenCalled();
});

it("preempts an in-flight title for foreground work and never accepts a late response", async () => {
  const f = await fixture();
  let release!: (result: Awaited<ReturnType<EngineSideSession["send"]>>) => void;
  f.send.mockImplementationOnce(() => new Promise(resolve => { release = resolve; }));
  const request = f.service.call(input);
  await vi.waitFor(() => expect(f.send).toHaveBeenCalledOnce());
  f.service.preempt();
  await expect(request).resolves.toEqual({ title: null, reason: "failed" });
  await vi.waitFor(() => expect(f.dispose).toHaveBeenCalledOnce());
  release({ text: '{"title":"Late response"}' });
  await vi.waitFor(async () => await expect(new UsageStore(f.stateDir).load()).resolves.toMatchObject({ unmeteredRequestCount: 1 }));
});

it("preempts the title if a tool event appears unexpectedly", async () => {
  const f = await fixture();
  f.send.mockImplementationOnce(async turn => {
    await turn.onEngineEvent({ type: "tool_use", toolName: "fixture_tool", toolInput: {} });
    return { text: '{"title":"Tool result"}' };
  });
  await expect(f.service.call(input)).resolves.toEqual({ title: null, reason: "failed" });
  await vi.waitFor(async () => await expect(new UsageStore(f.stateDir).load()).resolves.toMatchObject({ unmeteredRequestCount: 1 }));
  await vi.waitFor(() => expect(f.dispose).toHaveBeenCalledOnce());
});

it("does not return a title if disposal fails", async () => {
  const f = await fixture();
  f.dispose.mockRejectedValueOnce(new Error("native disposal failed"));
  await expect(f.service.call(input)).resolves.toEqual({ title: null, reason: "failed" });
  expect(f.send).toHaveBeenCalledOnce();
  expect(f.dispose).toHaveBeenCalledOnce();
});

it("stops before sending excerpts if the cost policy changes during native open", async () => {
  const f = await fixture();
  f.openSideSession.mockImplementationOnce(async () => {
    await writeFile(f.configPath, JSON.stringify({ engine: "claude", locale: "en", budgetUsd: 10 }));
    return f.side;
  });
  await expect(f.service.call(input)).resolves.toEqual({ title: null, reason: "budget" });
  expect(f.send).not.toHaveBeenCalled();
  expect(f.dispose).toHaveBeenCalledOnce();
});

it("defers only a verified, eligible title held by foreground work before inference", async () => {
  const ready = await fixture({ foregroundBusy: () => true });
  await expect(ready.service.call(input)).resolves.toEqual({ title: null, deferred: true });
  expect(ready.openSideSession).not.toHaveBeenCalled();

  const denied = await fixture({ foregroundBusy: () => true, conversation: { ownerId: "another_owner" } });
  await expect(denied.service.call(input)).resolves.toEqual({ title: null, reason: "no_session" });
  const unsupported = await fixture({ foregroundBusy: () => true, native: { ...capability, readOnly: "enforced" } });
  await expect(unsupported.service.call(input)).resolves.toEqual({ title: null, reason: "engine_unsupported" });
  const errored = await fixture();
  errored.openSideSession.mockRejectedValueOnce(new Error("native source failed to open"));
  await expect(errored.service.call(input)).resolves.toEqual({ title: null, reason: "failed" });
  expect(errored.service.hasReader()).toBe(false);
});

it("history waits for a pending open and reader disposal before querying the engine", async () => {
  const f = await fixture();
  let resolveOpen!: (side: EngineSideSession) => void;
  let resolveDispose!: () => void;
  f.openSideSession.mockImplementationOnce(() => new Promise(resolve => { resolveOpen = resolve; }));
  f.dispose.mockImplementationOnce(() => new Promise(resolve => { resolveDispose = resolve; }));
  const title = f.service.call(input);
  await vi.waitFor(() => expect(f.openSideSession).toHaveBeenCalledOnce());
  expect(f.service.hasReader()).toBe(true);
  await expect(f.service.call({ ...input, conversationId: "another_chat" })).resolves.toEqual({ title: null, deferred: true });
  expect(f.openSideSession).toHaveBeenCalledOnce();
  const snapshot = vi.fn(async () => ({ supported: true, revision: "history_revision" }));
  const authorize = vi.fn(async () => ({ allowed: true }));
  const channel = {
    transport: { capabilities: [CONVERSATION_HISTORY_CAPABILITY], requestLive: authorize },
    isConversationProcessing: () => false,
  } as unknown as GatewayChannel;
  const history = gatewayConversationHistory(
    { getConversationHistory: snapshot, handleAuthorizedMessage: vi.fn() },
    channel, createCoreServiceRuntime(), f.stateDir, "bot_a", undefined,
    f.service.withForeground,
  );
  const read = history("history.snapshot", { conversationId: input.conversationId, userId: input.userId, botId: "bot_a" });
  await expect(title).resolves.toEqual({ title: null, deferred: true });
  expect(snapshot).not.toHaveBeenCalled();
  resolveOpen(f.side);
  await vi.waitFor(() => expect(f.dispose).toHaveBeenCalledOnce());
  expect(snapshot).not.toHaveBeenCalled();
  expect(f.service.hasReader()).toBe(true);
  resolveDispose();
  await expect(read).resolves.toEqual({ supported: true, revision: "history_revision" });
  expect(snapshot).toHaveBeenCalledOnce();
  expect(f.service.hasReader()).toBe(false);
  expect(f.send).not.toHaveBeenCalled();
});

it("releases the reader for foreground work even if in-flight inference ignores cancellation", async () => {
  const f = await fixture();
  let resolveSend!: (result: Awaited<ReturnType<EngineSideSession["send"]>>) => void;
  f.send.mockImplementationOnce(() => new Promise(resolve => { resolveSend = resolve; }));
  const title = f.service.call(input);
  await vi.waitFor(() => expect(f.send).toHaveBeenCalledOnce());
  const foreground = vi.fn(async () => {
    expect(f.service.hasReader()).toBe(false);
    expect(f.dispose).toHaveBeenCalledOnce();
    return "started";
  });
  await expect(f.service.withForeground(foreground, () => "blocked")).resolves.toBe("started");
  await expect(title).resolves.toEqual({ title: null, reason: "failed" });
  resolveSend({ text: '{"title":"Late title"}' });
  await vi.waitFor(async () => await expect(new UsageStore(f.stateDir).load()).resolves.toMatchObject({ unmeteredRequestCount: 1 }));
});

it("does not enter a maintenance action after its bounded wait or start another title before the old reader releases", async () => {
  const f = await fixture();
  let resolveOpen!: (side: EngineSideSession) => void;
  f.openSideSession.mockImplementationOnce(() => new Promise(resolve => { resolveOpen = resolve; }));
  const title = f.service.call(input);
  await vi.waitFor(() => expect(f.openSideSession).toHaveBeenCalledOnce());
  const foreground = vi.fn(async () => "started");
  await expect(f.service.withForeground(foreground, () => "blocked")).resolves.toBe("blocked");
  expect(foreground).not.toHaveBeenCalled();
  await expect(title).resolves.toEqual({ title: null, deferred: true });
  expect(f.service.hasReader()).toBe(true);
  await expect(f.service.call({ ...input, conversationId: "another_chat" })).resolves.toEqual({ title: null, deferred: true });
  resolveOpen(f.side);
  await vi.waitFor(() => expect(f.service.hasReader()).toBe(false));
  expect(f.dispose).toHaveBeenCalledOnce();
  expect(f.send).not.toHaveBeenCalled();
});

it("waits for a simultaneous history refresh without losing the first automatic title", async () => {
  const f = await fixture();
  const read = Promise.withResolvers<void>();
  const snapshot = f.service.withForeground(() => read.promise, () => undefined, { snapshot: true });
  const result = f.service.call(input);
  await vi.waitFor(() => expect(f.readConversation).toHaveBeenCalled());
  expect(f.openSideSession).not.toHaveBeenCalled();
  read.resolve();
  await snapshot;
  await expect(result).resolves.toEqual({ title: "External drive backup failures" });
  expect(f.send).toHaveBeenCalledOnce();
});

it("does not invoke the model when a new foreground turn arrives during a history refresh", async () => {
  const f = await fixture();
  const read = Promise.withResolvers<void>();
  const snapshot = f.service.withForeground(() => read.promise, () => undefined, { snapshot: true });
  const result = f.service.call(input);
  await vi.waitFor(() => expect(f.readConversation).toHaveBeenCalled());
  f.service.preempt();
  read.resolve();
  await snapshot;
  await expect(result).resolves.toEqual({ title: null, deferred: true });
  expect(f.openSideSession).not.toHaveBeenCalled();
});
