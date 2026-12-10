import "fake-indexeddb/auto";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { connectionErrorMessage } from "../src/connection-verification.js";
import { setLocale } from "../src/i18n.js";
import { repairRoutes } from "../src/RepairHostRoute.js";
import {
  beforePairRefusalMessage,
  existingHostPairingStatus,
  savedHostIssue,
} from "../src/saved-host-status.js";
import type { ConnectedHost } from "../src/host-connections.js";
import type { RuntimeHost } from "../src/host-registry.js";
import type { ClientCache, Identity } from "../src/storage.js";

const io = vi.hoisted(() => ({
  socket: vi.fn(),
  fetch: vi.fn(),
  sign: vi.fn(),
  verify: vi.fn(),
  verifyRevocation: vi.fn(),
}));
vi.mock("../src/identity.js", () => ({
  randomNonce: () => "fixture-nonce-12345678901234567890123456789012",
  signChallenge: io.sign,
  verifyHub: io.verify,
  verifyRevocation: io.verifyRevocation,
}));
vi.mock("../src/transport.js", () => ({
  hubSocket: io.socket,
  hubFetch: io.fetch,
  usesPinnedTransport: () => false,
}));

import { HubConnection } from "../src/connection.js";
import { HostRegistry } from "../src/host-registry.js";
import { ClientCache as RealClientCache } from "../src/storage.js";

const syntheticHubKey = (seed: number) =>
  btoa(String.fromCharCode(0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00, ...Array<number>(32).fill(seed)));
const HUB_KEY_A = syntheticHubKey(11);
const HUB_KEY_B = syntheticHubKey(22);

function fakeSocket() {
  const ws = {
    readyState: 1,
    onopen: undefined as undefined | (() => void),
    onclose: undefined as undefined | ((event: { code: number; reason?: string }) => void),
    onmessage: undefined as undefined | ((event: { data: string }) => void),
    onerror: undefined as undefined | ((event: unknown) => void),
    send: vi.fn(),
    close: vi.fn(),
  };
  return ws;
}

function makeIdentity(overrides: Partial<Identity> = {}): Identity {
  return {
    deviceId: "device_phone_a",
    name: "Test Phone",
    publicKey: "device_pub_a",
    hubPublicKey: HUB_KEY_A,
    routes: [{ name: "Direct", url: "https://hub-a.example" }],
    ...overrides,
  };
}

function makeStubCache(identity: Identity, overrides: Partial<Record<string, unknown>> = {}): ClientCache {
  return {
    isClosed: false,
    activeMessages: async () => [],
    profiles: async () => ({ avatars: [] }),
    identityRevoked: async () => false,
    identity: async () => identity,
    outbox: async () => [],
    conversationFolders: async () => ({ version: 1, revision: 0, folders: [], assignments: {} }),
    networkMembership: async () => undefined,
    pendingReset: async () => false,
    discardSnapshot: async () => {},
    syncResume: async () => ({ cursors: {}, syncLineages: {} }),
    selectedConversation: async () => "",
    saveConversations: vi.fn(async () => {}),
    saveProfiles: vi.fn(async () => {}),
    markIdentityRevoked: vi.fn(async () => {}),
    downloadCheckpoints: () => ({ sweep: async () => {} }),
    ...overrides,
  } as unknown as ClientCache;
}

describe("stale connection error mapping (issue #754)", () => {
  afterEach(() => {
    setLocale("zh");
  });

  it.each(["zh", "en", "ja"] as const)("maps host_cache_identity_mismatch without raw code or false auto-retry in %s", (locale) => {
    setLocale(locale);
    const message = connectionErrorMessage("host_cache_identity_mismatch");
    expect(message).not.toBe("host_cache_identity_mismatch");
    expect(message).not.toMatch(/^[a-z_]+$/);
    expect(message).not.toMatch(/正在自动重试|Reconnecting automatically|自動で再接続/);
    if (locale === "zh") {
      expect(message).toContain("本地缓存不一致");
      expect(message).toContain("无需清除应用数据");
    } else if (locale === "en") {
      expect(message).toContain("local cache");
      expect(message).toContain("Do not clear app data");
    } else {
      expect(message).toContain("ローカルキャッシュ");
      expect(message).toContain("アプリデータの消去は不要");
    }
  });

  it.each([
    "host_cache_identity_mismatch",
    "local_reset_in_progress",
    "host_removal_in_progress",
    "device_revoked",
    "untrusted_device",
    "signature_invalid",
    "host_already_registered",
    "host_not_ready",
    "host_setup_failed",
    "host_connection_failed",
    "migration_repair_invalid",
    "legacy_host_requires_import",
  ])("maps %s to actionable non-retrying guidance instead of raw code or generic network retry", (code) => {
    const message = connectionErrorMessage(code);
    expect(message).not.toBe(code);
    expect(message).not.toMatch(/^[a-z_]+$/);
    expect(message).not.toMatch(/连接中断，正在自动重试/);
  });
});

describe("HubConnection stale-state handling (issue #754)", () => {
  beforeEach(() => {
    vi.resetAllMocks();
    vi.useFakeTimers();
    vi.stubGlobal("window", new EventTarget());
    vi.stubGlobal("document", new EventTarget());
  });

  afterEach(() => {
    vi.clearAllTimers();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    setLocale("zh");
  });

  it("routes host_cache_identity_mismatch in start() through connectionErrorMessage while keeping rejection code", async () => {
    const identity = makeIdentity();
    const mismatchedCache = makeStubCache({ ...identity, deviceId: "device_other" });
    const connection = new HubConnection(identity, mismatchedCache);

    await expect(connection.start()).rejects.toThrow("host_cache_identity_mismatch");
    expect(connection.isClosed).toBe(true);
    expect(io.socket).not.toHaveBeenCalled();
    expect(connection.state.error).toBe(connectionErrorMessage("host_cache_identity_mismatch"));
    expect(connection.state.error).not.toBe("host_cache_identity_mismatch");
    expect(connection.state.error).not.toContain("正在自动重试");
  });

  it("routes local_reset_in_progress in start() through connectionErrorMessage without exposing raw code", async () => {
    const identity = makeIdentity();
    const resettingCache = makeStubCache(identity, { pendingReset: async () => true });
    const connection = new HubConnection(identity, resettingCache);

    await expect(connection.start()).rejects.toThrow("local_reset_in_progress");
    expect(connection.isClosed).toBe(true);
    expect(connection.state.error).toBe(connectionErrorMessage("local_reset_in_progress"));
    expect(connection.state.error).not.toBe("local_reset_in_progress");
  });

  it("handles signed auth.denied revocation by persisting revocation and stopping retries", async () => {
    const identity = makeIdentity();
    const ws = fakeSocket();
    ws.close.mockImplementation(() => ws.onclose?.({ code: 4001 }));
    io.socket.mockReturnValue(ws);
    io.fetch.mockImplementation(async () => Response.json({ ok: true, publicKey: HUB_KEY_A }));
    const markIdentityRevoked = vi.fn(async () => {});
    const cache = makeStubCache(identity, { markIdentityRevoked });
    const connection = new HubConnection(identity, cache);

    await connection.start();
    ws.onopen!();
    await vi.advanceTimersByTimeAsync(0);
    ws.onmessage!({
      data: JSON.stringify({
        v: 1,
        type: "auth.denied",
        code: "device_revoked",
        deviceId: identity.deviceId,
        clientNonce: "fixture-nonce-12345678901234567890123456789012",
        publicKey: HUB_KEY_A,
        signature: "verified-signature",
      }),
    });
    await vi.advanceTimersByTimeAsync(60_000);

    expect(io.verifyRevocation).toHaveBeenCalledOnce();
    expect(markIdentityRevoked).toHaveBeenCalledWith(identity);
    expect(connection.isRevoked).toBe(true);
    expect(connection.isReadOnly).toBe(true);
    expect(connection.isAuthRejected).toBe(false);
    expect(connection.isClosed).toBe(true);
    expect(connection.state.error).toBe("此设备已被吊销，请重新配对");
    expect(io.socket).toHaveBeenCalledTimes(1);
  });

  it("detects Host-forgotten device (untrusted_device) without poisoning cache, slows retries, and does not let rate_limited hide it", async () => {
    const identity = makeIdentity();
    const sockets: ReturnType<typeof fakeSocket>[] = [];
    io.socket.mockImplementation(() => {
      const ws = fakeSocket();
      ws.close.mockImplementation(() => ws.onclose?.({ code: 4001 }));
      sockets.push(ws);
      return ws;
    });
    io.fetch.mockImplementation(async () => Response.json({ ok: true, publicKey: HUB_KEY_A }));
    const markIdentityRevoked = vi.fn(async () => {});
    const cache = makeStubCache(identity, { markIdentityRevoked });
    const connection = new HubConnection(identity, cache);

    await connection.start();
    sockets[0]!.onopen!();
    await vi.advanceTimersByTimeAsync(0);
    sockets[0]!.onmessage!({ data: JSON.stringify({ v: 1, type: "error", code: "untrusted_device", retryable: false }) });
    await vi.advanceTimersByTimeAsync(0);

    expect(connection.isAuthRejected).toBe(true);
    expect(connection.isRevoked).toBe(false);
    expect(markIdentityRevoked).not.toHaveBeenCalled();
    expect(connection.state.error).toBe(connectionErrorMessage("untrusted_device"));
    expect(connection.state.error).toContain("此设备的连接");
    // Must not spin at 0ms / 1s into rate_limited on a single route.
    await vi.advanceTimersByTimeAsync(14_000);
    expect(sockets).toHaveLength(1);

    // Slow backoff probe fires at 15s; if the server replies rate_limited, keep the auth rejection copy visible.
    await vi.advanceTimersByTimeAsync(1_000);
    expect(sockets).toHaveLength(2);
    sockets[1]!.onopen!();
    await vi.advanceTimersByTimeAsync(0);
    sockets[1]!.onmessage!({ data: JSON.stringify({ v: 1, type: "error", code: "rate_limited", retryable: true }) });
    await vi.advanceTimersByTimeAsync(0);
    expect(connection.isAuthRejected).toBe(true);
    expect(connection.state.error).toBe(connectionErrorMessage("untrusted_device"));
    expect(connection.state.error).not.toContain("连接尝试过于频繁");
    connection.close();
  });

  it("still fails over immediately to another healthy route if one route spoofs untrusted_device, and clears authRejected on ready", async () => {
    const identity = makeIdentity({
      routes: [
        { name: "Direct", url: "https://rogue.example" },
        { name: "VPS", url: "https://healthy.example" },
      ],
    });
    const sockets: { url: string; ws: ReturnType<typeof fakeSocket> }[] = [];
    io.socket.mockImplementation((url: string) => {
      const ws = fakeSocket();
      ws.close.mockImplementation(() => ws.onclose?.({ code: 1000 }));
      sockets.push({ url, ws });
      return ws;
    });
    io.fetch.mockImplementation(async () => Response.json({ ok: true, publicKey: HUB_KEY_A }));
    io.sign.mockResolvedValue("device-proof");
    const cache = makeStubCache(identity);
    const connection = new HubConnection(identity, cache);

    await connection.start();
    expect(sockets).toHaveLength(1);
    const firstUrl = sockets[0]!.url;
    sockets[0]!.ws.onopen!();
    await vi.advanceTimersByTimeAsync(0);
    sockets[0]!.ws.onmessage!({ data: JSON.stringify({ v: 1, type: "error", code: "untrusted_device", retryable: false }) });
    await vi.advanceTimersByTimeAsync(250);

    // Failover promptly opens the second (non-cooling) route instead of waiting 15s.
    expect(sockets).toHaveLength(2);
    expect(sockets[1]!.url).not.toBe(firstUrl);
    sockets[1]!.ws.onopen!();
    await vi.advanceTimersByTimeAsync(0);
    sockets[1]!.ws.onmessage!({ data: JSON.stringify({ v: 1, type: "challenge", nonce: "srv-nonce", signature: "srv-sig", publicKey: HUB_KEY_A }) });
    await vi.advanceTimersByTimeAsync(0);
    sockets[1]!.ws.onmessage!({
      data: JSON.stringify({
        v: 1,
        type: "ready",
        serverCapabilities: [],
        sessionToken: "tok",
        expiresAt: Date.now() + 60_000,
        user: { id: "owner", name: "Owner", role: "owner" },
        bots: [],
        conversations: [],
      }),
    });
    await vi.advanceTimersByTimeAsync(0);

    expect(connection.state.status).toBe("online");
    expect(connection.isAuthRejected).toBe(false);
    expect(connection.state.error).toBeUndefined();
    connection.close();
  });

  it("keeps pendingPairing untrusted_device in awaitingApproval without flagging authRejected", async () => {
    const identity = makeIdentity({ pendingPairing: { code: "12345678", expiresAt: Date.now() + 60_000 } });
    const ws = fakeSocket();
    ws.close.mockImplementation(() => ws.onclose?.({ code: 4001 }));
    io.socket.mockReturnValue(ws);
    io.fetch.mockImplementation(async () => Response.json({ ok: true, publicKey: HUB_KEY_A }));
    const connection = new HubConnection(identity, makeStubCache(identity));

    await connection.start();
    ws.onopen!();
    await vi.advanceTimersByTimeAsync(0);
    ws.onmessage!({ data: JSON.stringify({ v: 1, type: "error", code: "untrusted_device", retryable: false }) });
    await vi.advanceTimersByTimeAsync(0);

    expect(connection.state.awaitingApproval).toBe(true);
    expect(connection.isAuthRejected).toBe(false);
    connection.close();
  });

  it("exposes isPairingRequired on device_pairing_required and stops without persisting revocation", async () => {
    const identity = makeIdentity({ keyRef: "device_phone_a" });
    const ws = fakeSocket();
    ws.close.mockImplementation(() => ws.onclose?.({ code: 1000 }));
    io.socket.mockReturnValue(ws);
    io.fetch.mockImplementation(async () => Response.json({ ok: true, publicKey: HUB_KEY_A }));
    io.sign.mockRejectedValue(new Error("device_pairing_required"));
    const markIdentityRevoked = vi.fn(async () => {});
    const connection = new HubConnection(identity, makeStubCache(identity, { markIdentityRevoked }));

    await connection.start();
    ws.onopen!();
    await vi.advanceTimersByTimeAsync(0);
    ws.onmessage!({ data: JSON.stringify({ v: 1, type: "challenge", nonce: "srv-nonce", signature: "srv-sig", publicKey: HUB_KEY_A }) });
    await vi.advanceTimersByTimeAsync(60_000);

    expect(connection.isPairingRequired).toBe(true);
    expect(connection.isReadOnly).toBe(true);
    expect(connection.isRevoked).toBe(false);
    expect(connection.isClosed).toBe(true);
    expect(markIdentityRevoked).not.toHaveBeenCalled();
    expect(connection.state.error).toBe(connectionErrorMessage("device_pairing_required"));
    expect(io.socket).toHaveBeenCalledTimes(1);
  });

  it("marks signature_invalid after a valid challenge as authRejected without poisoning cache", async () => {
    const identity = makeIdentity();
    const sockets: ReturnType<typeof fakeSocket>[] = [];
    io.socket.mockImplementation(() => {
      const ws = fakeSocket();
      ws.close.mockImplementation(() => ws.onclose?.({ code: 4001 }));
      sockets.push(ws);
      return ws;
    });
    io.fetch.mockImplementation(async () => Response.json({ ok: true, publicKey: HUB_KEY_A }));
    io.sign.mockResolvedValue("stale-device-signature");
    const markIdentityRevoked = vi.fn(async () => {});
    const connection = new HubConnection(identity, makeStubCache(identity, { markIdentityRevoked }));

    await connection.start();
    sockets[0]!.onopen!();
    await vi.advanceTimersByTimeAsync(0);
    sockets[0]!.onmessage!({ data: JSON.stringify({ v: 1, type: "challenge", nonce: "srv-nonce", signature: "srv-sig", publicKey: HUB_KEY_A }) });
    await vi.advanceTimersByTimeAsync(0);
    sockets[0]!.onmessage!({ data: JSON.stringify({ v: 1, type: "error", code: "signature_invalid", retryable: false }) });
    await vi.advanceTimersByTimeAsync(0);

    expect(connection.isAuthRejected).toBe(true);
    expect(connection.isRevoked).toBe(false);
    expect(markIdentityRevoked).not.toHaveBeenCalled();
    expect(connection.state.error).toBe(connectionErrorMessage("signature_invalid"));
    await vi.advanceTimersByTimeAsync(14_000);
    expect(sockets).toHaveLength(1);
    connection.close();
  });

  it("detects reinstalled Host key substitution as identity-mismatch instead of trusting the new key", async () => {
    const identity = makeIdentity();
    io.fetch.mockImplementation(async () => Response.json({ ok: true, publicKey: HUB_KEY_B }));
    const connection = new HubConnection(identity, makeStubCache(identity));

    await connection.start();
    expect(io.socket).not.toHaveBeenCalled();
    expect(connection.state.routeDiagnosis?.code).toBe("identity-mismatch");
    expect(connection.state.error).toContain("主机身份校验未通过");
    connection.close();
  });
});

describe("saved-host status & beforePair refusal guidance (issue #754)", () => {
  const baseHost = (overrides: Partial<RuntimeHost> = {}): RuntimeHost => ({
    id: "hub_fixture",
    name: "Studio Mac",
    publicKey: HUB_KEY_A,
    deviceId: "device_phone_a",
    databaseName: "tarocub-host-hub_fixture-reg1",
    registrationId: "reg1",
    createdAt: 1,
    state: "ready",
    ...overrides,
  });

  it("classifies cache mismatch, revoked, auth-rejected, pairing-required, and removing hosts as stale instead of paired", () => {
    const cases: Array<{
      name: string;
      entry: ConnectedHost;
      expectedPairing: ReturnType<typeof existingHostPairingStatus>;
      expectedIssueKind: string;
      expectRouteUpdateMsg: boolean;
    }> = [
      {
        name: "host_cache_identity_mismatch",
        entry: { host: baseHost(), error: "host_cache_identity_mismatch" },
        expectedPairing: "mismatch",
        expectedIssueKind: "cache-mismatch",
        expectRouteUpdateMsg: false,
      },
      {
        name: "signed revocation",
        entry: { host: baseHost(), connection: { isRevoked: true, isNetworkBlocked: false, isPairingRequired: false, isAuthRejected: false, isClosed: true, identity: {}, state: { error: "此设备已被吊销，请重新配对" } } as unknown as HubConnection },
        expectedPairing: "revoked",
        expectedIssueKind: "revoked",
        expectRouteUpdateMsg: false,
      },
      {
        name: "Host forgot device (authRejected)",
        entry: { host: baseHost(), connection: { isRevoked: false, isNetworkBlocked: false, isPairingRequired: false, isAuthRejected: true, isClosed: false, identity: {}, state: { error: connectionErrorMessage("untrusted_device") } } as unknown as HubConnection },
        expectedPairing: "revoked",
        expectedIssueKind: "auth-rejected",
        expectRouteUpdateMsg: false,
      },
      {
        name: "retired installation (pairingRequired)",
        entry: { host: baseHost(), connection: { isRevoked: false, isNetworkBlocked: false, isPairingRequired: true, isAuthRejected: false, isClosed: true, identity: {}, state: { error: connectionErrorMessage("device_pairing_required") } } as unknown as HubConnection },
        expectedPairing: "pairing-required",
        expectedIssueKind: "pairing-required",
        expectRouteUpdateMsg: false,
      },
      {
        name: "interrupted removal",
        entry: { host: baseHost({ state: "removing" }) },
        expectedPairing: "removing",
        expectedIssueKind: "removing",
        expectRouteUpdateMsg: false,
      },
      {
        name: "healthy paired host",
        entry: { host: baseHost(), connection: { isRevoked: false, isNetworkBlocked: false, isPairingRequired: false, isAuthRejected: false, isClosed: false, identity: {}, state: { status: "online" } } as unknown as HubConnection },
        expectedPairing: "paired",
        expectedIssueKind: "none",
        expectRouteUpdateMsg: true,
      },
    ];

    for (const item of cases) {
      const issue = savedHostIssue(item.entry);
      expect(issue?.kind ?? "none", item.name).toBe(item.expectedIssueKind);
      if (issue) {
        expect(issue.detail, item.name).not.toMatch(/^[a-z_]+$/);
      }
      expect(existingHostPairingStatus(item.entry), item.name).toBe(item.expectedPairing);
      const refusal = beforePairRefusalMessage(item.entry.host, item.entry);
      if (item.expectRouteUpdateMsg) {
        expect(refusal, item.name).toContain("更新线路");
      } else {
        expect(refusal, item.name).not.toContain("更新线路");
        expect(refusal, item.name).toContain("此设备的连接");
      }
    }
  });

  it("preserves the pending-pairing guard in beforePair and existingHostPairingStatus", () => {
    const entry: ConnectedHost = {
      host: baseHost(),
      connection: {
        isRevoked: false,
        isNetworkBlocked: false,
        isPairingRequired: false,
        isAuthRejected: false,
        isClosed: false,
        identity: { pendingPairing: { code: "12345678", expiresAt: Date.now() + 60_000 } },
        state: {},
      } as unknown as HubConnection,
    };
    expect(existingHostPairingStatus(entry)).toBeUndefined();
    expect(beforePairRefusalMessage(entry.host, entry)).toContain("未完成的配对申请");
  });
});

describe("per-Host recovery in HostRegistry without clearing App data (issue #754)", () => {
  beforeEach(() => {
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: {
        onLine: true,
        locks: {
          request: async (_name: string, optsOrFn: unknown, maybeFn?: unknown) => {
            const fn = typeof optsOrFn === "function" ? optsOrFn : maybeFn;
            return (fn as () => Promise<unknown>)();
          },
        },
      },
    });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it.each(["missing-identity", "different-device-id"] as const)(
    "removes a %s Host and re-pairs it cleanly while preserving another Host's pairing and drafts",
    async (corruption) => {
      const registry = new HostRegistry("stale_recovery_" + crypto.randomUUID());
      try {
        const identityA = makeIdentity({ deviceId: "device_a_old", hubPublicKey: HUB_KEY_A });
        const identityB = makeIdentity({
          deviceId: "device_b",
          hubPublicKey: HUB_KEY_B,
          routes: [{ name: "Direct", url: "https://hub-b.example" }],
        });
        const hostA = await registry.add(identityA, "Host A");
        const hostB = await registry.add(identityB, "Host B");

        const handleB = await registry.open(hostB.id);
        await handleB.cache.saveDraft("chat_b", "Keep Host B draft intact");
        handleB.cache.close();

        // Corrupt Host A's cache so opening it fails with host_cache_identity_mismatch.
        const rawCacheA = new RealClientCache(hostA.databaseName);
        if (corruption === "missing-identity") {
          await rawCacheA.forgetIdentity();
        } else {
          await rawCacheA.saveIdentity({ ...identityA, deviceId: "device_foreign_owner" });
          await rawCacheA.saveDraft("foreign_chat", "Foreign pairing draft must survive");
        }
        rawCacheA.close();

        await expect(registry.open(hostA.id)).rejects.toThrow("host_cache_identity_mismatch");
        // Host B remains healthy even while Host A is broken.
        const verifyB1 = await registry.open(hostB.id);
        expect(await verifyB1.cache.draft("chat_b")).toBe("Keep Host B draft intact");
        verifyB1.cache.close();

        // Per-Host removal cleans up only Host A.
        const removingA = await registry.beginRemoval(hostA.id);
        await registry.finishRemoval(hostA.id, removingA.registrationId, {
          shared: async () => undefined,
          push: async () => undefined,
          browser: async () => undefined,
          key: async () => undefined,
        });

        // If cache belonged to a different pairing, fenceRemoval left it untouched.
        if (corruption === "different-device-id") {
          const checkForeign = new RealClientCache(hostA.databaseName);
          expect(await checkForeign.draft("foreign_chat")).toBe("Foreign pairing draft must survive");
          checkForeign.close();
        }

        // Fresh pairing for the same Host A succeeds cleanly.
        const identityANew = makeIdentity({ deviceId: "device_a_fresh", hubPublicKey: HUB_KEY_A });
        const repairedA = await registry.add(identityANew, "Host A");
        const handleA = await registry.open(repairedA.id);
        expect(handleA.identity.deviceId).toBe("device_a_fresh");
        expect(handleA.identity.hubPublicKey).toBe(HUB_KEY_A);
        handleA.cache.close();

        // Host B's pairing and draft survived untouched.
        const verifyB2 = await registry.open(hostB.id);
        expect(verifyB2.identity.deviceId).toBe("device_b");
        expect(await verifyB2.cache.draft("chat_b")).toBe("Keep Host B draft intact");
        verifyB2.cache.close();
      } finally {
        registry.close();
      }
    },
  );

  it("preserves Host public key pinning in route repair (rejects a QR carrying a substituted Host key)", () => {
    const saved = makeIdentity({ hubPublicKey: HUB_KEY_A });
    expect(() =>
      repairRoutes(saved, {
        v: 1,
        kind: "connect",
        hubPublicKey: HUB_KEY_B,
        routes: [{ name: "Direct", url: "https://192.168.1.50:8788" }],
      }),
    ).toThrow("这不是当前主机的二维码");
  });
});
