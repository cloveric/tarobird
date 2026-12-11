import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ClientCache, Identity } from "../src/storage.js";

const io = vi.hoisted(() => ({ socket: vi.fn(), fetch: vi.fn() }));
vi.mock("../src/storage.js", () => ({ cache: {}, ClientCache: class {}, defaultPreferences: {} }));
vi.mock("../src/identity.js", () => ({ randomNonce: () => "nonce", signChallenge: async () => "signature", verifyHub: async () => {} }));
vi.mock("../src/transport.js", () => ({ hubSocket: io.socket, hubFetch: io.fetch, usesPinnedTransport: () => true }));
vi.mock("../src/native.js", () => ({ nativePlatform: () => "macos", isNativeAppActive: () => true, NATIVE_ACTIVE_EVENT: "tarocub:native-active" }));
vi.mock("../src/share-inbox.js", () => ({ syncShareUploadLimit: async () => {} }));
import { HubConnection } from "../src/connection.js";

type MockSocket = {
  readyState: number;
  onopen?: () => void;
  onmessage?: (event: { data: string }) => void;
  onclose?: (event: { code: number; reason: string }) => void;
  send: ReturnType<typeof vi.fn>;
  close: ReturnType<typeof vi.fn>;
};

const direct = { name: "Direct" as const, url: "https://lan.example" };
const relay = { name: "VPS" as const, url: "https://relay.example" };

beforeEach(() => {
  vi.resetAllMocks();
  vi.useFakeTimers();
  vi.stubGlobal("window", new EventTarget());
  vi.stubGlobal("document", Object.assign(new EventTarget(), { hidden: false, visibilityState: "visible", hasFocus: () => true }));
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function createSocket(): MockSocket {
  return { readyState: 1, send: vi.fn(), close: vi.fn() };
}

async function connectWith(coldHealthMs: number, route: { name: "Direct" | "VPS"; url: string } = direct) {
  const sockets: MockSocket[] = [];
  io.socket.mockImplementation(() => {
    const ws = createSocket();
    sockets.push(ws);
    return ws;
  });
  const identity: Identity = {
    deviceId: "device",
    name: "Fixture",
    publicKey: "device-key",
    hubPublicKey: "trusted",
    routes: [direct, relay],
  };
  const cache = {
    discardSnapshot: async () => {},
    syncResume: async () => ({ cursors: {}, syncLineages: {} }),
    selectedConversation: async () => "chat",
    saveConversations: async () => {},
    saveProfiles: async () => {},
    outbox: async () => [],
    apply: vi.fn(async (_event: unknown) => undefined),
  };
  const connection = new HubConnection(identity, cache as unknown as ClientCache);
  Reflect.set(connection, "selectRoute", async () => ({ route, latency: coldHealthMs }));
  Reflect.set(connection, "presence", () => {});
  Reflect.set(connection, "refreshNotificationPreferences", async () => {});

  await (Reflect.get(connection, "connect") as () => Promise<void>).call(connection);
  const ws = sockets.at(-1)!;
  const emit = (frame: object) => ws.onmessage!({ data: JSON.stringify({ v: 1, ...frame }) });
  const receive = async (frame: object) => {
    emit(frame);
    await vi.advanceTimersByTimeAsync(0);
  };
  ws.onopen!();
  await vi.advanceTimersByTimeAsync(0);
  await receive({ type: "challenge", nonce: "server-nonce", signature: "signature", publicKey: "trusted" });
  await receive({
    type: "ready",
    sessionToken: "token",
    expiresAt: Date.now() + 900_000,
    user: { id: "owner", name: "Owner", role: "owner" },
    bots: [],
    conversations: [],
  });
  expect(connection.state.status).toBe("online");
  return { connection, cache, ws, sockets, emit, receive };
}

it("measures steady-state WebSocket ping/pong RTT instead of cold /health setup latency", async () => {
  const { connection, ws, emit } = await connectWith(238);
  // Cold /health setup latency (238 ms) is never published as connection latency.
  expect(connection.state.latency).toBeUndefined();
  expect(ws.send).toHaveBeenCalledWith('{"v":1,"type":"ping"}');

  await vi.advanceTimersByTimeAsync(4);
  emit({ type: "pong" });
  expect(connection.state.latency).toBe(4);

  // Subsequent heartbeat fires at t = 3000 ms and reflects real changes without being stuck at cold setup.
  await vi.advanceTimersByTimeAsync(2996);
  await vi.advanceTimersByTimeAsync(40);
  emit({ type: "pong" });
  expect(connection.state.latency).toBe(15); // round(4 * 0.7 + 40 * 0.3)

  connection.close();
});

it("does not let periodic /health route probes overwrite steady-state WebSocket RTT", async () => {
  const { connection, emit } = await connectWith(238);
  await vi.advanceTimersByTimeAsync(3);
  emit({ type: "pong" });
  expect(connection.state.latency).toBe(3);

  // Simulate a periodic probePreferred /health check that pays a cold TLS handshake.
  connection.state = {
    ...connection.state,
    routeHealth: [{ url: direct.url, status: "reachable", latency: 260 }],
  };
  Reflect.set(connection, "selectRoute", async () => ({ route: direct, latency: 260 }));
  await (Reflect.get(connection, "probePreferred") as (generation: number) => Promise<void>).call(
    connection,
    Reflect.get(connection, "generation"),
  );
  expect(connection.state.latency).toBe(3);

  connection.close();
});

it("measures pong RTT at socket arrival before slow IndexedDB catch-up work", async () => {
  const { connection, cache, emit } = await connectWith(210);
  let release!: () => void;
  cache.apply.mockImplementationOnce(() => new Promise<undefined>(resolve => { release = () => resolve(undefined); }));

  // Queue an event that stalls the IndexedDB processing chain.
  emit({
    type: "event",
    conversationId: "chat",
    seq: 1,
    kind: "message.created",
    at: Date.now(),
    payload: {
      id: "msg-1",
      conversationId: "chat",
      authorId: "bot",
      authorType: "bot",
      blocks: [{ type: "text", text: "hi" }],
      status: "complete",
      version: 1,
      createdAt: Date.now(),
    },
  });
  await vi.advanceTimersByTimeAsync(5);
  // Pong arrives 5 ms after ready while IndexedDB is still blocked.
  emit({ type: "pong" });
  expect(connection.state.latency).toBe(5);

  // Even if IndexedDB takes 400 ms to finish, the recorded RTT remains 5 ms.
  await vi.advanceTimersByTimeAsync(400);
  release();
  await vi.advanceTimersByTimeAsync(0);
  expect(connection.state.latency).toBe(5);

  connection.close();
});

it("clears stale latency on disconnect and route switch", async () => {
  const { connection, ws, sockets, emit } = await connectWith(238, relay);
  await vi.advanceTimersByTimeAsync(180);
  emit({ type: "pong" });
  expect(connection.state.latency).toBe(180);

  // Disconnect clears stale latency immediately.
  ws.readyState = WebSocket.CLOSED;
  ws.onclose!({ code: 1006, reason: "" });
  expect(connection.state.status).toBe("offline");
  expect(connection.state.latency).toBeUndefined();

  // Reconnecting onto direct LAN clears old relay latency until direct pong arrives.
  Reflect.set(connection, "selectRoute", async () => ({ route: direct, latency: 220 }));
  await (Reflect.get(connection, "connect") as () => Promise<void>).call(connection);
  expect(connection.state.route).toEqual(direct);
  expect(connection.state.latency).toBeUndefined();

  const nextWs = sockets.at(-1)!;
  const emitNext = (frame: object) => nextWs.onmessage!({ data: JSON.stringify({ v: 1, ...frame }) });
  nextWs.onopen!();
  await vi.advanceTimersByTimeAsync(0);
  emitNext({ type: "challenge", nonce: "n2", signature: "signature", publicKey: "trusted" });
  await vi.advanceTimersByTimeAsync(0);
  emitNext({
    type: "ready",
    sessionToken: "token-2",
    expiresAt: Date.now() + 900_000,
    user: { id: "owner", name: "Owner", role: "owner" },
    bots: [],
    conversations: [],
  });
  await vi.advanceTimersByTimeAsync(0);
  expect(connection.state.latency).toBeUndefined();

  await vi.advanceTimersByTimeAsync(2);
  emitNext({ type: "pong" });
  expect(connection.state.latency).toBe(2);

  connection.close();
});

it("ignores pre-suspension pings after foreground wake so OS sleep is not reported as RTT", async () => {
  const { connection, emit } = await connectWith(150);
  // First pong arrives normally at 6 ms.
  await vi.advanceTimersByTimeAsync(6);
  emit({ type: "pong" });
  expect(connection.state.latency).toBe(6);

  // Heartbeat sends a ping at t = 3000 ms, then app wakes after a 4 s pause.
  await vi.advanceTimersByTimeAsync(3000);
  await vi.advanceTimersByTimeAsync(4000);
  connection.resume();
  // Delayed pong for the pre-wake ping arrives right after resume: must be ignored.
  emit({ type: "pong" });
  expect(connection.state.latency).toBe(6);

  // Pong for the fresh post-wake ping arrives 8 ms later: measured cleanly.
  await vi.advanceTimersByTimeAsync(8);
  emit({ type: "pong" });
  expect(connection.state.latency).toBe(6); // round(6 * 0.7 + 8 * 0.3) = 7 (< 5 ms hysteresis)

  connection.close();
});
