import { expect, it, vi } from "vitest";
import { observeHostDirectory } from "../src/host-directory-reader.js";
import type { HostDirectory } from "../src/HostApp.js";
import type { HubConnection } from "../src/connection.js";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}

function fixture(tray = false) {
  const chat = { id: "chat", type: "group", title: "Chat", botIds: ["bot"], archived: false };
  const row = { at: 1, lastMessageAt: 1, preview: "first", unread: {}, lastContentSeq: 1, workingReplies: { reply: 1 } };
  const directory = { chat: row, other: { ...row, workingReplies: {} } };
  let repair = () => {};
  const cache = {
    directoryWriterEpoch: 1,
    activity: vi.fn(async () => structuredClone(directory)), conversations: vi.fn(async () => [structuredClone(chat)]),
    pins: vi.fn(async () => ["chat"]), botNames: vi.fn(async () => []),
    subscribeSortTimeBackfill: (fn: () => void) => { repair = fn; return () => { repair = () => {}; }; },
    streamActivity: vi.fn(async (_id: string): Promise<typeof row | undefined> => ({ ...row, preview: "second" })),
    trayReplyAuthor: vi.fn(async () => ({ conversationId: "chat", authorId: "bot" })),
  };
  const connection = { cache, state: { cacheRevision: 0, status: "online", bots: [] }, sessionEpoch: 1,
    hasLiveConversation: () => true, directoryStreamSince: (since: number) => connection.state.cacheRevision > since ? "chat" : undefined };
  const views: HostDirectory[] = [];
  const reader = observeHostDirectory(connection as unknown as HubConnection, tray, value => views.push(value));
  const read = async () => {
    const n = views.length; connection.state.cacheRevision++; reader.request();
    await vi.waitFor(() => expect(views.length).toBe(n + 1), { interval: 2 });
    return views[n]!;
  };
  return { chat, row, cache, connection, views, reader, read, repair: () => repair() };
}

it("refreshes just the affected preview, keeps group tray authors and never mutates previous snapshots", async () => {
  const { cache, reader, read } = fixture(true);
  const old = await read(), next = await read();
  expect(cache.activity).toHaveBeenCalledTimes(1);
  expect(cache.conversations).toHaveBeenCalledTimes(1);
  expect(cache.streamActivity).toHaveBeenCalledWith("chat");
  expect(next.activity.chat!.preview).toBe("second");
  expect(old.activity.chat!.preview).toBe("first");
  expect(old.activity.other).toBe(next.activity.other);
  expect(next.trayAuthors).toEqual({ reply: { conversationId: "chat", authorId: "bot" } });
  expect(cache.trayReplyAuthor).toHaveBeenCalledTimes(1);
  reader.close();
});

it("falls back on incomplete rows, new sessions, bot changes and an interrupted read", async () => {
  const { cache, connection, reader, read, chat, views } = fixture();
  await read();
  cache.streamActivity.mockResolvedValueOnce(undefined);
  chat.title = "renamed";
  expect((await read()).conversations[0]!.title).toBe("renamed");
  connection.sessionEpoch++;
  await read();
  connection.state.bots = [];
  await read();
  expect(cache.activity).toHaveBeenCalledTimes(4);
  cache.streamActivity.mockRejectedValueOnce(new Error("aborted"));
  connection.state.cacheRevision++; reader.request();
  await vi.waitFor(() => expect(cache.streamActivity).toHaveBeenCalledTimes(2), { interval: 2 });
  expect(views).toHaveLength(4);
  await read();
  expect(cache.activity).toHaveBeenCalledTimes(5);
  reader.close();
});

it("does not swallow a sort repair in flight or publish to a removed host", async () => {
  const { cache, reader, read, repair, views, connection, row } = fixture();
  await read();
  const pending = deferred<typeof row>();
  cache.streamActivity.mockReturnValueOnce(pending.promise);
  connection.state.cacheRevision++; reader.request();
  repair(); row.at = 99; pending.resolve({ ...row, at: 2 });
  await vi.waitFor(() => expect(views.at(-1)?.activity.chat?.at).toBe(99), { interval: 2 });
  expect(cache.activity).toHaveBeenCalledTimes(2);
  const count = views.length;
  connection.state.cacheRevision++; reader.request(); reader.close(); repair();
  await new Promise(resolve => setTimeout(resolve, 10));
  expect(views).toHaveLength(count);
});

it("does not combine fresh activity with old pins if a sibling writes during the read", async () => {
  const { cache, reader, read, row } = fixture();
  expect((await read()).globalPins).toEqual(["chat"]);
  const pending = deferred<typeof row>();
  cache.streamActivity.mockReturnValueOnce(pending.promise);
  const next = read();
  await vi.waitFor(() => expect(cache.streamActivity).toHaveBeenCalledTimes(1), { interval: 2 });
  cache.pins.mockResolvedValue(["other"]);
  cache.directoryWriterEpoch++;
  pending.resolve({ ...row, preview: "after handoff" });
  expect((await next).globalPins).toEqual(["other"]);
  expect(cache.conversations).toHaveBeenCalledTimes(2);
  reader.close();
});
