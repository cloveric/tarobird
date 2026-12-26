import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { Block, Conversation, Message } from "../../src/client-protocol/index.js";
import { renderCoreApprovalCard } from "../../src/core/card-renderer.js";
import { translateCard } from "../../src/gateway/card-translator.js";
import { DesktopIslandFeed, ISLAND_FINISHED_MS, islandApproval, islandCandidates, islandQuotas, type IslandInput } from "../src/desktop-island.js";
import type { ConnectedHost } from "../src/host-connections.js";
import type { ConversationActivity } from "../src/storage.js";
import type { QuotaView } from "../src/usage-readings.js";

const HOST = `hub_${"a".repeat(64)}`, NOW = 1_800_000_000_000, HOUR = 3_600_000;
const chat = (id: string, patch: Partial<Conversation> = {}): Conversation => ({ id, title: `Chat ${id}`, ownerId: "owner", type: "direct", botIds: ["bot"], archived: false, createdAt: 1, ...patch } as Conversation);
const activity = (patch: Partial<ConversationActivity> = {}): ConversationActivity => ({ preview: "", at: 1, lastContentSeq: 1, unread: {}, ...patch });
const message = (id: string, conversationId: string, blocks: Block[], patch: Partial<Message> = {}): Message => ({ id, conversationId, authorType: "bot", authorId: "bot", blocks, status: "complete", createdAt: NOW, ...patch } as Message);
const approvalCard = (toolInput: unknown, patch: Partial<Parameters<typeof renderCoreApprovalCard>[0]> = {}) => translateCard(renderCoreApprovalCard({ requestId: "request-1", toolName: "Bash", toolInput, ...patch }));
const ask = (toolInput: unknown, patch = {}) => islandApproval(message("m", "c", [approvalCard(toolInput, patch)]));

function fixture() {
  const sent: Record<string, unknown>[] = [], frames: Record<string, unknown>[] = [], messages = new Map<string, Message>(), live = new Set<string>();
  const connection = { state: { status: "online", bots: [{ id: "bot", name: "Codex", model: "gpt" }], avatars: [], serverTimeOffset: 0, notifications: undefined as { mutedConversations: string[] } | undefined }, identity: { hubPublicKey: "key", pendingPairing: false },
    isClosed: false, isReadOnly: false, isNetworkBlocked: false, sessionEpoch: 1, hasLiveConversation: (id: string) => live.has(id),
    cache: { workbenchSourceMessage: async (id: string) => messages.get(id) }, send: async (frame: Record<string, unknown>) => { frames.push(frame); } };
  const entry = { host: { id: HOST, name: "macmini", registrationId: "00000000-0000-4000-8000-000000000001", state: "ready", publicKey: "key" }, connection } as unknown as ConnectedHost;
  const directory = { registration: entry.host.registrationId, traySession: 1, conversations: [] as Conversation[], activity: {} as Record<string, ConversationActivity>, bots: [{ id: "bot", name: "Codex" }] };
  const input = (patch: Partial<IslandInput> = {}): IslandInput => ({ entries: [entry], directories: { [HOST]: directory }, localHostKey: "key", ready: true, motion: true, ...patch });
  const put = (value: Conversation, state: ConversationActivity) => { live.add(value.id); directory.conversations = [...directory.conversations.filter(item => item.id !== value.id), value]; directory.activity = { ...directory.activity, [value.id]: state }; };
  const feed = new DesktopIslandFeed(async args => { sent.push(args); }, async () => ({ src: "data:image/webp;base64,AA==", foot: .9, round: false }), 0);
  const updates = () => sent.filter(item => item.action === "update") as unknown as { rows: { conversationId: string; state: string; text: string; detail?: string; requestId?: string; allow?: boolean; reply?: boolean }[]; more: number }[];
  const settle = () => vi.advanceTimersByTimeAsync(900);
  return { sent, frames, messages, live, connection, directory, input, put, feed, updates, settle };
}
const waiting = (id: string, at = NOW - 5000) => activity({ attention: { [id]: { kind: "approval", at } } });
const working = (id: string) => activity({ workingReplies: { [id]: NOW - 3000 } });
const finished = (id: string, at = NOW - 1000) => activity({ workingReplies: {}, replies: { bot: { id, status: "complete", createdAt: at, at } }, unread: { [id]: 7 } });

beforeEach(() => { vi.useFakeTimers(); vi.setSystemTime(NOW); });
afterEach(() => { vi.useRealTimers(); });

it("reads the Host's own approval card and offers only this one use", () => {
  const result = ask({ command: "git push origin main", description: "推送更新说明", timeout: 5000 })!;
  expect(result).toMatchObject({ requestId: "request-1", complete: true, text: "推送更新说明", detail: "git push origin main\ntimeout: 5000" });
  const allow = approvalCard({ command: "x" }), buttons = JSON.stringify(allow.elements);
  expect(buttons).toContain(`"${result.allow}"`); expect(result.allow).not.toBe(result.deny);
  expect(ask({ file_path: "/tmp/a", content: "hi" }, { toolName: "Write", workerName: "调研" })).toMatchObject({ complete: true, detail: "file_path: /tmp/a\ncontent: hi" });
  expect(ask({ command: "echo ````" })).toMatchObject({ complete: true, detail: "echo ````" });
  expect(ask({ command: "x" }, { approvalScopes: { session: "session" } })?.allow).toBeUndefined();
  expect(ask({ command: "x" }, { decidedStatus: "已允许" })).toBeUndefined();
});

it("never offers approval for something it cannot show in full", () => {
  expect(ask({ command: "x".repeat(4100) })).toMatchObject({ complete: false });
  expect(ask({ command: "y".repeat(200_000) })).toMatchObject({ complete: false });
  expect(ask({ command: "ls \u202Etxt.exe" })).toMatchObject({ complete: false, detail: "ls \\u{202e}txt.exe" });
  expect(ask({ command: "ls", note: "a\u200Bb" })).toMatchObject({ complete: false });
  expect(ask({ command: "ls", description: "字".repeat(700) })).toMatchObject({ complete: false });
  expect(ask(undefined)).toMatchObject({ complete: false });
  const two = [...approvalCard({ command: "a" }).elements, ...approvalCard({ command: "b" }, { requestId: "request-2" }).elements];
  expect(islandApproval(message("m", "c", [{ type: "card", elements: two }]))).toMatchObject({ complete: false });
});

it("shows finished replies only for work this App watched, for a limited time and not in muted chats", () => {
  const f = fixture(), seen = new Map<string, string>(), states = (now = NOW) => islandCandidates(f.input(), seen, now).map(item => [item.chat.id, item.state]);
  f.put(chat("old"), finished("m1")); f.put(chat("busy"), working("m2")); f.put(chat("closed", { archived: true }), working("m3")); f.put(chat("wait"), waiting("m4"));
  expect(states()).toEqual([["wait", "approval"], ["busy", "working"]]);
  f.put(chat("busy"), finished("m2"));
  expect(states()).toEqual([["wait", "approval"], ["busy", "done"]]);
  expect(states(NOW + ISLAND_FINISHED_MS)).toEqual([["wait", "approval"]]);
  f.connection.state.notifications = { mutedConversations: ["busy", "wait"] };
  expect(states()).toEqual([["wait", "approval"]]);
  f.connection.state.notifications = undefined;
  f.put(chat("busy"), activity()); expect(states()).toEqual([["wait", "approval"]]);
  f.put(chat("busy"), finished("m5")); expect(states()).toEqual([["wait", "approval"]]);
  f.connection.state.status = "offline"; expect(states()).toEqual([]);
});

it("shows the turn's result, not the approval card it asked with", async () => {
  const f = fixture(), run = (status: Message["status"]) => message("run", "c", [{ type: "text", text: "说明已经推送" }] as Block[], { status });
  f.messages.set("ask", message("ask", "c", [approvalCard({ command: "git push" }, { decidedStatus: "已允许" })])); f.messages.set("run", run("complete"));
  f.put(chat("c"), activity({ workingReplies: { run: NOW - 9000 }, attention: { ask: { kind: "approval", at: NOW - 5000 } } })); f.feed.update(f.input()); await f.settle();
  // The card is the newer message, so it stays this Bot's newest reply.
  const over = activity({ at: NOW - 1000, workingReplies: {}, replies: { bot: { id: "ask", status: "complete", createdAt: NOW - 5000, at: NOW - 4000 } }, unread: { ask: 8, run: 9 } });
  f.put(chat("c"), over); f.feed.update(f.input()); await f.settle();
  expect(f.updates().at(-1)!.rows[0]).toMatchObject({ state: "done", text: "说明已经推送", since: NOW - 1000, reply: true });
  f.messages.set("run", run("error")); f.feed.update(f.input()); await f.settle();
  expect(f.updates().at(-1)!.rows[0]).toMatchObject({ state: "failed" }); f.feed.close();
});

it("publishes faces before rows, skips repeats, and clears when the App is not ready", async () => {
  const f = fixture(); f.messages.set("m1", message("m1", "c", [approvalCard({ command: "git push" })]));
  f.put(chat("c"), waiting("m1")); f.feed.update(f.input()); await f.settle();
  expect(f.sent.map(item => item.action)).toEqual(["avatar", "update"]);
  expect(f.updates()[0]!.rows[0]).toMatchObject({ conversationId: "c", state: "approval", requestId: "request-1", allow: true, deny: true, detail: "git push" });
  f.feed.update(f.input()); await f.settle(); expect(f.sent).toHaveLength(2);
  f.feed.update(f.input({ ready: false })); await f.settle(); expect(f.updates().at(-1)).toMatchObject({ rows: [], more: 0 });
  f.feed.close(); f.feed.update(f.input()); await f.settle(); expect(f.sent).toHaveLength(3);
});

it("names the computer only when there is more than one", async () => {
  const f = fixture(), names = () => (f.updates().at(-1)!.rows as unknown as { hostName: string }[]).map(row => row.hostName);
  f.put(chat("c"), working("m1")); f.feed.update(f.input()); await f.settle(); expect(names()).toEqual([""]);
  const [entry] = f.input().entries; f.feed.update(f.input({ entries: [entry!, { host: { ...entry!.host, id: `hub_${"b".repeat(64)}` } } as ConnectedHost] })); await f.settle(); expect(names()).toEqual(["macmini"]); f.feed.close();
});

it("keeps the most urgent rows and counts the rest", async () => {
  const f = fixture();
  for (let i = 0; i < 27; i++) f.put(chat(`w${i}`), working(`m${i}`));
  f.put(chat("ask"), waiting("a")); f.feed.update(f.input()); await f.settle();
  expect(f.updates()[0]).toMatchObject({ more: 4 }); expect(f.updates()[0]!.rows).toHaveLength(24); expect(f.updates()[0]!.rows[0]!.conversationId).toBe("ask"); f.feed.close();
});

it("decides only the request that was on the island and only while it is still open", async () => {
  const f = fixture(), act = (act: "allow" | "deny", requestId: string) => f.feed.act({ id: "i1", act, hostId: HOST, registrationId: "00000000-0000-4000-8000-000000000001", conversationId: "c", requestId });
  const card = approvalCard({ command: "git push" }); f.messages.set("m1", message("m1", "c", [card]));
  f.put(chat("c"), waiting("m1")); f.feed.update(f.input()); await f.settle();
  expect(await act("allow", "request-0")).toBe(false); expect(f.frames).toEqual([]);
  expect(await act("allow", "request-1")).toBe(true);
  expect(f.frames).toEqual([expect.objectContaining({ type: "interaction.submit", conversationId: "c", messageId: "m1", actionId: islandApproval(message("m1", "c", [card]))!.allow, values: {} })]);
  f.messages.set("m1", message("m1", "c", [approvalCard({ command: "git push --force" }, { requestId: "request-2" })]));
  expect(await act("deny", "request-1")).toBe(false); expect(await act("allow", "request-2")).toBe(false);
  f.live.delete("c"); expect(await act("deny", "request-2")).toBe(false); expect(f.frames).toHaveLength(1); f.feed.close();
});

it("sends a reply to the Bot that finished, then marks the conversation read", async () => {
  const f = fixture(), text = [{ type: "text", text: "**三家**的价格整理好了" }] as Block[];
  f.messages.set("m1", message("m1", "g", text)); f.messages.set("m2", message("m2", "r", text, { authorId: "remote", botSource: { hostId: "h2", hostName: "Air", botId: "remote", botName: "远端", requestId: "r1", hops: 1 } }));
  f.put(chat("g", { type: "group" }), working("m1")); f.put(chat("r", { type: "group" }), working("m2")); f.feed.update(f.input());
  f.put(chat("g", { type: "group" }), finished("m1")); f.put(chat("r", { type: "group" }), finished("m2")); f.feed.update(f.input()); await f.settle();
  const rows = f.updates().at(-1)!.rows; expect(rows.find(row => row.conversationId === "g")).toMatchObject({ state: "done", text: "三家的价格整理好了", reply: true });
  expect(rows.find(row => row.conversationId === "r")).toMatchObject({ botName: "远端", reply: false });
  expect(await f.feed.act({ id: "i1", act: "reply", hostId: HOST, registrationId: "00000000-0000-4000-8000-000000000001", conversationId: "g", text: " 好的 " })).toBe(true);
  expect(f.frames).toEqual([expect.objectContaining({ type: "message.send", conversationId: "g", text: "好的", mentions: ["bot"] }), expect.objectContaining({ type: "read.mark", conversationId: "g", seq: 7 })]); f.feed.close();
});

it("forecasts from the pace since the last reset and stays quiet about old or thin readings", () => {
  const day = 24 * HOUR, week = 7 * day;
  const view = (left: number, resetsIn: number, patch: Partial<QuotaView> = {}, period = week): QuotaView => ({ left, blocked: [], stale: false, ageMs: 0, observedAt: new Date(NOW).toISOString(), windows: [{ id: "w", pool: "p", label: "7 days", periodSeconds: period / 1000, left, resetsAt: new Date(NOW + resetsIn).toISOString() }], ...patch });
  const one = (value: QuotaView) => islandQuotas([{ engine: "claude", name: "Claude Code", view: value }], NOW)[0];
  // 79% used in 3.5 of 7 days: 21% lasts 3.5 × 21/79 days, well before the reset.
  expect(one(view(21, 3.5 * day))!.emptyAt! - NOW).toBeCloseTo(3.5 * day * 21 / 79, -3);
  expect(one(view(21, 3.5 * day))!.note).toContain("用完");
  expect(one(view(80, 3.5 * day))!.note).toBe("预计够用");
  expect(one(view(97, 6.9 * day))).toMatchObject({ emptyAt: null, note: "" });
  expect(one(view(0, day))!.note).toBe("已用完");
  const weekly = view(80, 2 * day), hourly = view(3, HOUR, {}, 5 * HOUR);
  expect(one(weekly)?.resetsAt).toBe(NOW + 2 * day);
  expect(one({ ...weekly, windows: [...weekly.windows, ...hourly.windows] })).toMatchObject({ left: 3, resetsAt: NOW + HOUR });
  expect(one({ ...weekly, windows: [{ ...weekly.windows[0]!, resetsAt: undefined }] })).toBeUndefined();
  expect(one(view(3, 0))).toBeUndefined();
  expect(one(view(3, -HOUR))).toBeUndefined();
  expect(one(view(21, 3.5 * day, { ageMs: 7 * HOUR }))).toBeUndefined();
  expect(one(view(21, HOUR, { ageMs: HOUR }, 5 * HOUR))).toBeUndefined();
  // Two Bots on one account show one line; the engine that runs out first leads.
  const rows = islandQuotas([{ engine: "codex", name: "Codex", view: view(60, 3 * day) }, { engine: "claude", name: "Claude Code", view: view(21, 3.5 * day) }, { engine: "claude", name: "Claude Code", view: view(22, 3.5 * day + 30_000, { observedAt: new Date(NOW - 60_000).toISOString(), ageMs: 60_000 }) }], NOW);
  expect(rows.map(row => [row.name, row.left])).toEqual([["Claude Code", 21], ["Codex", 60]]);
});
