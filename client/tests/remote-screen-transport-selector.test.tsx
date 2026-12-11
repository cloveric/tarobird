import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ScreenJoin, ScreenStatus } from "../../src/client-protocol/remote-screen.js";
import { SCREEN_RTC_INPUT_CHANNEL, SCREEN_RTC_SEQUENCE_START } from "../../src/client-protocol/screen-rtc.js";
import { writeScreenFrame } from "../../src/client-protocol/screen-wire.js";
import type { HubConnection } from "../src/connection.js";
import { setLocale } from "../src/i18n.js";
import { RemoteScreenViewer, type ViewerState } from "../src/remote-screen-viewer.js";
import type { ScreenViewerPort, ScreenViewerTransport } from "../src/screen-viewer-transport.js";
import {
  DEFAULT_SCREEN_TRANSPORT_PREFERENCE,
  SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY,
  canRetryUdpIssue,
  readScreenTransportPreference,
  resolveEffectiveScreenTransport,
  resolveHostUdpAvailability,
  transportOptionDescriptors,
  transportStatusBadgeLabel,
  transportSwitchHelpLabel,
  transportUdpNoticeLabel,
  transportUdpUnavailableReasonLabel,
  writeScreenTransportPreference,
  type ScreenTransportStorage,
} from "../src/screen-transport-preference.js";

const mockPlatform = vi.hoisted(() => ({ platform: "web" as "web" | "ios" | "android" }));
vi.mock("@capacitor/core", () => ({
  Capacitor: {
    getPlatform: () => mockPlatform.platform,
    isNativePlatform: () => mockPlatform.platform !== "web",
  },
  registerPlugin: () => ({}),
}));
vi.mock("../src/desktop-bridge.js", () => ({
  isDesktop: () => mockPlatform.platform === "web",
  isElectron: () => mockPlatform.platform === "web",
  invoke: vi.fn(async () => undefined),
}));
vi.mock("../src/mobile-screen-viewer-transport.js", () => ({
  isMobileScreenApp: () => mockPlatform.platform !== "web",
  mobileScreenViewerTransport: () => ({ open: async () => {}, close: () => {} }),
  screenViewerFlight: async () => undefined,
}));
vi.mock("../src/use-screen-mobile-lifecycle.js", () => ({
  useScreenMobileLifecycle: () => true,
}));

import { RemoteScreenPanel } from "../src/RemoteScreenPanel.js";

function memoryStorage(initial: Record<string, string> = {}): ScreenTransportStorage & { data: Record<string, string> } {
  const data = { ...initial };
  return {
    data,
    getItem: key => (key in data ? data[key]! : null),
    setItem: (key, value) => { data[key] = value; },
  };
}

describe("screen transport preference persistence & pure resolvers", () => {
  afterEach(() => { setLocale("zh"); });

  it("defaults to auto and persists cleanly per Host key", () => {
    const store = memoryStorage();
    expect(readScreenTransportPreference("host-a", store)).toBe(DEFAULT_SCREEN_TRANSPORT_PREFERENCE);
    expect(readScreenTransportPreference("host-b", store)).toBe("auto");

    writeScreenTransportPreference("host-a", "tcp", store);
    writeScreenTransportPreference("host-b", "udp", store);

    expect(readScreenTransportPreference("host-a", store)).toBe("tcp");
    expect(readScreenTransportPreference("host-b", store)).toBe("udp");
    expect(readScreenTransportPreference("host-c", store)).toBe("auto");

    writeScreenTransportPreference("host-a", "auto", store);
    expect(readScreenTransportPreference("host-a", store)).toBe("auto");
    expect(readScreenTransportPreference("host-b", store)).toBe("udp");
  });

  it("falls back safely to auto on missing, corrupt, non-object, or throwing storage", () => {
    expect(readScreenTransportPreference("", memoryStorage())).toBe("auto");
    expect(readScreenTransportPreference(undefined, memoryStorage())).toBe("auto");
    expect(readScreenTransportPreference("host-a", memoryStorage({ [SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY]: "{not-json" }))).toBe("auto");
    expect(readScreenTransportPreference("host-a", memoryStorage({ [SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY]: "[\"tcp\"]" }))).toBe("auto");
    expect(readScreenTransportPreference("host-a", memoryStorage({ [SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY]: JSON.stringify({ "host-a": "quic" }) }))).toBe("auto");

    const broken: ScreenTransportStorage = {
      getItem: () => { throw new Error("storage_blocked"); },
      setItem: () => { throw new Error("quota_exceeded"); },
    };
    expect(readScreenTransportPreference("host-a", broken)).toBe("auto");
    expect(() => writeScreenTransportPreference("host-a", "tcp", broken)).not.toThrow();

    // Writing over corrupt JSON recovers cleanly instead of failing.
    const corrupt = memoryStorage({ [SCREEN_TRANSPORT_PREFERENCE_STORAGE_KEY]: "corrupt" });
    writeScreenTransportPreference("host-a", "tcp", corrupt);
    expect(readScreenTransportPreference("host-a", corrupt)).toBe("tcp");
  });

  it("resolves live status badges, UDP notices, and Host-unavailable reasons in zh / en / ja", () => {
    const enabled = resolveHostUdpAvailability({
      hostUdpBoostAvailable: true,
      status: { udpStatus: { enabled: true, state: "connected", route: "udp_lan_direct" } },
    });
    const disabled = resolveHostUdpAvailability({
      hostUdpBoostAvailable: true,
      status: { udpStatus: { enabled: false, state: "disabled", route: "tcp_lan_direct" } },
    });
    const outdated = resolveHostUdpAvailability({
      hostUdpBoostAvailable: false,
      status: {},
    });
    const loading = resolveHostUdpAvailability({});

    expect(enabled).toEqual({ available: true });
    expect(disabled).toEqual({ available: false, reason: "host_udp_disabled" });
    expect(outdated).toEqual({ available: false, reason: "host_update_required" });
    expect(loading).toEqual({ available: true, pending: true });

    // Disconnected UDP-only view on a Host with UDP disabled never claims active TCP streaming.
    const udpOffClosed = resolveEffectiveScreenTransport({
      preference: "udp",
      hostUdpAvailability: disabled,
      sessionState: "closed",
      udpConnected: false,
    });
    expect(udpOffClosed).toMatchObject({
      allowRtc: false,
      liveState: "udp_unavailable",
      showUdpNotice: false,
      udpIssue: "host_udp_disabled",
    });

    // UDP-only mode pinned to TCP during control (no active RTC attempt) must not spin "UDP 连接中…".
    const udpPausedForControl = resolveEffectiveScreenTransport({
      preference: "udp",
      hostUdpAvailability: enabled,
      sessionState: "controlling",
      udpConnected: false,
      rtcProgress: "waiting",
      rtcAttemptActive: false,
      controllingOnTcp: true,
    });
    expect(udpPausedForControl).toMatchObject({
      allowRtc: true,
      effectiveMode: "udp",
      liveState: "tcp_active",
      showUdpNotice: true,
      udpIssue: "paused_for_control",
    });
    expect(canRetryUdpIssue(udpPausedForControl.udpIssue)).toBe(true);
    expect(transportStatusBadgeLabel({ preference: "udp", behavior: udpPausedForControl, route: "tcp_lan_direct" })).toBe("TCP");
    expect(transportUdpNoticeLabel(udpPausedForControl.udpIssue)).toContain("本轮控制当前使用 TCP");

    // Badge variations in Chinese
    setLocale("zh");
    const autoUdp = resolveEffectiveScreenTransport({ preference: "auto", hostUdpAvailability: enabled, sessionState: "viewing", udpConnected: true, rtcProgress: "trying" });
    const autoTcp = resolveEffectiveScreenTransport({ preference: "auto", hostUdpAvailability: enabled, sessionState: "viewing", udpConnected: false, rtcProgress: "ice" });
    const connecting = resolveEffectiveScreenTransport({ preference: "udp", hostUdpAvailability: enabled, sessionState: "viewing", udpConnected: false, rtcProgress: "trying" });
    const udpLan = resolveEffectiveScreenTransport({ preference: "udp", hostUdpAvailability: enabled, sessionState: "viewing", udpConnected: true, rtcProgress: "waiting" });
    const udpFailed = resolveEffectiveScreenTransport({ preference: "udp", hostUdpAvailability: enabled, sessionState: "viewing", udpConnected: false, rtcProgress: "relay_unavailable" });
    const udpOff = resolveEffectiveScreenTransport({ preference: "udp", hostUdpAvailability: disabled, sessionState: "viewing", udpConnected: false, rtcProgress: "not_negotiated" });
    const tcpForced = resolveEffectiveScreenTransport({ preference: "tcp", hostUdpAvailability: enabled, sessionState: "viewing", udpConnected: false, rtcProgress: "waiting" });

    expect(transportStatusBadgeLabel({ preference: "auto", behavior: autoUdp, route: "udp_lan_direct" })).toBe("自动 · UDP");
    expect(transportStatusBadgeLabel({ preference: "auto", behavior: autoTcp, route: "tcp_lan_direct" })).toBe("自动 · TCP");
    expect(transportStatusBadgeLabel({ preference: "udp", behavior: connecting, route: "tcp_lan_direct" })).toBe("UDP 连接中…");
    expect(transportStatusBadgeLabel({ preference: "udp", behavior: udpLan, route: "udp_lan_direct" })).toBe("UDP · 局域网直连");
    expect(transportStatusBadgeLabel({ preference: "udp", behavior: udpLan, route: "udp_tailscale_direct" })).toBe("UDP · Tailscale 直连");
    expect(transportStatusBadgeLabel({ preference: "udp", behavior: udpLan, route: "udp_p2p" })).toBe("UDP · P2P");
    expect(transportStatusBadgeLabel({ preference: "udp", behavior: udpLan, route: "udp_vps_relay" })).toBe("UDP · 中转");
    expect(transportStatusBadgeLabel({ preference: "tcp", behavior: tcpForced, route: "tcp_lan_direct" })).toBe("TCP");
    expect(udpFailed.showUdpNotice).toBe(true);
    expect(canRetryUdpIssue(udpFailed.udpIssue)).toBe(true);
    expect(udpOff.showUdpNotice).toBe(true);
    expect(canRetryUdpIssue(udpOff.udpIssue)).toBe(false);
    expect(transportUdpNoticeLabel(udpFailed.udpIssue)).toContain("VPS 未提供本次会话的 UDP 中继");

    // Disabled reason across zh / en / ja
    for (const [locale, disabledText, outdatedText] of [
      ["zh", "此主机未开启 UDP 传输", "此主机需要更新后才能开启 UDP 传输"],
      ["en", "UDP transport is off on this Host", "Update this Host to enable UDP transport"],
      ["ja", "このホストでは UDP 転送が無効です", "UDP 転送を有効にするにはこのホストの更新が必要です"],
    ] as const) {
      setLocale(locale);
      expect(transportUdpUnavailableReasonLabel("host_udp_disabled")).toBe(disabledText);
      expect(transportUdpUnavailableReasonLabel("host_update_required")).toBe(outdatedText);
      const options = transportOptionDescriptors(disabled);
      const udpOption = options.find(opt => opt.value === "udp")!;
      expect(udpOption.disabled).toBe(true);
      expect(udpOption.description).toBe(disabledText);
      expect(udpOption.unavailableTag).toBeTruthy();
    }
  });

  it("promises a control-safe switch only when the session negotiated rtcHandover, in zh / en / ja", () => {
    for (const [locale, safe, unsafe] of [
      ["zh", "切换立即生效且不中断控制，按设备与主机记住选择。", "控制中切换可能会停止控制，需要重新开始控制；按设备与主机记住选择。"],
      ["en", "Applies immediately without dropping control, remembered per device and Host.", "Switching during control may stop it; start control again afterwards. Remembered per device and Host."],
      ["ja", "操作を中断せず即座に反映され、デバイスとホストごとに記憶されます。", "操作中に切り替えると操作が停止することがあり、その場合は再度操作を開始してください。デバイスとホストごとに記憶されます。"],
    ] as const) {
      setLocale(locale);
      expect(transportSwitchHelpLabel(true)).toBe(safe);
      expect(transportSwitchHelpLabel(false)).toBe(unsafe);
    }
    for (const locale of ["zh", "en", "ja"] as const) {
      setLocale(locale);
      expect(transportSwitchHelpLabel(false)).not.toMatch(/不中断|without dropping|中断せず/);
    }
  });
});

// Synthetic RemoteScreenViewer + ScreenRtcReceiver harness for viewer-side switching tests.
const display = { id: "display", nativeId: "1", name: "Display", revision: 1, x: 0, y: 0, width: 1280, height: 720, scale: 1, rotation: 0 as const };
const session = { id: "screen_switch", desktopId: "desktop_switch", deviceId: "viewer_switch", deviceName: "Viewer", generation: "generation_switch", display, controlAllowed: true, state: "viewing" as const, createdAt: 1 };
const baseJoin: ScreenJoin = { session, controlTicket: "c".repeat(43), mediaTicket: "m".repeat(43), expiresAt: 2, serverTime: 1, rtc: true, rtcInput: true };
const stamp = { sessionId: session.id, generation: session.generation };
const sdp = (direction: "recvonly" | "sendonly") => [
  "v=0",
  "m=video 9 UDP/TLS/RTP/SAVPF 96",
  `a=${direction}`,
  `a=fingerprint:sha-256 ${Array(32).fill("aa").join(":")}`,
  "a=candidate:1 1 udp 1 127.0.0.1 5555 typ host",
].join("\n");
const leaseOf = (letter: string) => ({ id: letter.repeat(43), expiresAt: Date.now() + 6000, challenge: "h".repeat(43), challengeExpiresAt: Date.now() + 3000 });

async function viewerRig(
  initialPreference: "auto" | "udp" | "tcp" = "auto",
  opts: { rtcHandover?: boolean; deferClose?: boolean; busyFailures?: number } = {},
) {
  const posted: Record<string, unknown>[] = [];
  const states: ViewerState[] = [];
  const requests: Record<string, unknown>[] = [];
  const dcMessages: Record<string, unknown>[] = [];
  const pendingCloses: Array<() => void> = [];
  let remainingBusy = opts.busyFailures ?? 0;
  let portClosed = false;
  let deliver!: (message: unknown) => void;
  const port: ScreenViewerPort = {
    postMessage: message => { posted.push(message); },
    start: receive => { deliver = receive; },
    close: () => { portClosed = true; },
  };
  let attach!: () => void;
  const transport: ScreenViewerTransport = () => ({
    open: async (_network, handlers) => { attach = () => handlers.attach(port); },
    close: () => {},
  });

  let dc: { label: string; readyState: string; bufferedAmount: number; onopen?: () => void; onclose?: () => void; onerror?: () => void; send: (text: string) => void; close: () => void } | undefined;
  let presented: VideoFrameRequestCallback | undefined;
  const video = {
    style: {}, srcObject: null, muted: false, playsInline: false, autoplay: false, readyState: 2,
    play: async () => {}, remove: () => {},
    requestVideoFrameCallback: (callback: VideoFrameRequestCallback) => { presented = callback; return 1; },
    cancelVideoFrameCallback: () => { presented = undefined; },
  } as unknown as HTMLVideoElement;

  class Peer {
    iceGatheringState = "complete";
    connectionState = "connected";
    localDescription?: RTCSessionDescriptionInit;
    addTransceiver = () => ({ setCodecPreferences: () => {} });
    createDataChannel = () => {
      dc = {
        label: SCREEN_RTC_INPUT_CHANNEL,
        readyState: "connecting",
        bufferedAmount: 0,
        send: text => { dcMessages.push(JSON.parse(text)); },
        close: () => { if (dc) dc.readyState = "closed"; },
      };
      return dc;
    };
    createOffer = async () => ({ type: "offer", sdp: sdp("recvonly") });
    setLocalDescription = async (value: RTCSessionDescriptionInit) => { this.localDescription = value; };
    setRemoteDescription = async () => {};
    close = () => {};
    getStats = async () => new Map<string, Record<string, unknown>>([
      ["v", { type: "inbound-rtp", kind: "video", transportId: "t", codecId: "c", bytesReceived: 100, framesDropped: 0 }],
      ["t", { dtlsState: "connected", selectedCandidatePairId: "p" }],
      ["p", { localCandidateId: "l", remoteCandidateId: "r" }],
      ["l", { protocol: "udp", candidateType: "host", address: "127.0.0.1" }],
      ["r", { protocol: "udp", candidateType: "host", address: "127.0.0.1" }],
      ["c", { mimeType: "video/H264" }],
    ]);
  }
  vi.stubGlobal("RTCPeerConnection", Peer);
  vi.stubGlobal("RTCRtpReceiver", { getCapabilities: () => ({ codecs: [{ mimeType: "video/H264", sdpFmtpLine: "packetization-mode=1;profile-level-id=640034" }] }) });
  let decoded!: (frame: unknown) => void;
  vi.stubGlobal("VideoDecoder", class {
    state = "unconfigured";
    constructor(init: { output: (frame: unknown) => void }) { decoded = init.output; }
    configure() { this.state = "configured"; }
    decode() {}
    close() { this.state = "closed"; }
  });
  vi.stubGlobal("EncodedVideoChunk", class { constructor(readonly init: unknown) {} });
  const frames: Array<() => void> = [];
  vi.stubGlobal("requestAnimationFrame", (callback: () => void) => { frames.push(callback); return frames.length; });

  let nonceIndex = 0;
  let activeNonce = "";
  let refusing = false;
  const offers: Array<{ resolve: (value: unknown) => void; reject: (error: Error) => void }> = [];
  const rtcSignaling = {
    request: async (request: Record<string, unknown>) => {
      requests.push(request);
      if (request.type === "close") {
        if (opts.deferClose) {
          await new Promise<void>(resolve => { pendingCloses.push(resolve); });
        }
        return { ok: true };
      }
      if (refusing) throw new Error("screen_rtc_answer_unavailable");
      if (request.type === "prepare") {
        if (remainingBusy > 0) {
          remainingBusy--;
          throw new Error("screen_rtc_busy");
        }
        activeNonce = String.fromCharCode(97 + ((++nonceIndex) % 26)).repeat(43);
        return { nonce: activeNonce, mode: request.mode };
      }
      return new Promise((resolve, reject) => { offers.push({ resolve, reject }); });
    },
    signOffer: async () => "A".repeat(86) + "==",
    verifyAnswer: () => true,
  };

  const surface = {
    width: 1280, height: 720, focus: vi.fn(),
    getContext: () => ({ drawImage: vi.fn() }),
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 1280, height: 720 }),
  } as unknown as HTMLCanvasElement & { focus: ReturnType<typeof vi.fn> };

  const join: ScreenJoin = opts.rtcHandover ? ({ ...baseJoin, rtcHandover: true } as ScreenJoin) : baseJoin;
  const viewer = new RemoteScreenViewer(join, surface, state => states.push(state), {
    transport,
    inputActive: () => true,
    videoElement: video,
    rtcSignaling,
    routeHint: "tcp_lan_direct",
    udpRequested: true,
    transportPreference: initialPreference,
  });
  await viewer.open({});
  attach();

  let tcpSequence = 0, tcpGeneration = 1, udpIndex = 0;
  const api = {
    viewer, posted, states, requests, dcMessages,
    deliver: (message: unknown) => deliver(message),
    flushCloses() { for (const resolve of pendingCloses.splice(0)) resolve(); },
    pendingCloseCount: () => pendingCloses.length,
    isPortClosed: () => portClosed,
    posts: (type: string) => posted.filter(m => m.type === type),
    rtcCloseCount: () => requests.filter(r => r.type === "close").length,
    rtcPrepareCount: () => requests.filter(r => r.type === "prepare").length,
    setRefusing: (value: boolean) => { refusing = value; },
    tcpStream(generation: number) {
      tcpGeneration = generation;
      deliver({ type: "stream", streamGeneration: generation, geometryRevision: 1, codec: "vp8", codecString: "vp8", width: 1280, height: 720, contentRect: { x: 0, y: 0, width: 1280, height: 720 } });
    },
    tcp() {
      const sequence = ++tcpSequence;
      deliver(writeScreenFrame({ key: true, codec: "vp8", sequence, geometryRevision: 1, streamGeneration: tcpGeneration, captureMs: 1, width: 1280, height: 720 }, new Uint8Array([1, 2, 3])).buffer);
      decoded({ timestamp: sequence, close() {} });
      for (const cb of frames.splice(0)) cb();
      deliver({ type: "frame-ready", ...stamp, streamGeneration: tcpGeneration, frameSequence: sequence, expiresAt: Date.now() + 60_000 });
      return sequence;
    },
    async answer() {
      for (const offer of offers.splice(0)) offer.resolve({ sdp: sdp("sendonly"), signature: "A".repeat(86) + "==" });
      await vi.advanceTimersByTimeAsync(250);
    },
    async refuse() {
      refusing = true;
      for (const offer of offers.splice(0)) offer.reject(new Error("screen_rtc_answer_unavailable"));
      await vi.advanceTimersByTimeAsync(1);
    },
    udp(generation = 1) {
      const frameSequence = SCREEN_RTC_SEQUENCE_START + udpIndex;
      const rtpTimestamp = 100 * ++udpIndex;
      deliver({ type: "rtc-frame", ...stamp, nonce: activeNonce, streamGeneration: generation, frameSequence, rtpTimestamp, captureMs: Date.now() });
      presented?.(performance.now(), { rtpTimestamp, presentationTime: 0, expectedDisplayTime: 0, mediaTime: 0, presentedFrames: udpIndex, width: 1280, height: 720 } as VideoFrameCallbackMetadata);
      return frameSequence;
    },
    udpReady(frameSequence: number, generation = 1) {
      deliver({ type: "frame-ready", ...stamp, streamGeneration: generation, frameSequence, expiresAt: Date.now() + 60_000 });
    },
    openChannel() {
      if (dc) { dc.readyState = "open"; dc.onopen?.(); }
    },
    grant(lease: ReturnType<typeof leaseOf>, generation: number, route: "udp" | "tcp") {
      deliver({ type: "state", session, serverTime: Date.now(), streamGeneration: generation, controlPending: true });
      const seq = route === "udp" ? (() => { const s = api.udp(generation); api.udpReady(s, generation); return s; })() : (() => { api.tcpStream(generation); return api.tcp(); })();
      deliver({ type: "state", session: { ...session, state: "controlling" }, serverTime: Date.now(), streamGeneration: generation, lease });
      return seq;
    },
  };

  deliver({ type: "state", session, serverTime: Date.now() });
  api.tcpStream(1);
  api.tcp();
  await vi.advanceTimersByTimeAsync(0);
  return api;
}

describe("RemoteScreenViewer.setTransportPreference handover, legacy-Host gating & RTC lifecycle", () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "clearTimeout", "performance"] });
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it.each(["auto", "udp"] as const)("switching %s -> tcp on a handover Host fences held DC inputs, pauses stale RTC TCP inputs, and preserves control across generation 2 -> 3", async initialMode => {
    const r = await viewerRig(initialMode, { rtcHandover: true });
    await r.answer();
    const first = r.udp(1);
    r.openChannel();
    r.udpReady(first, 1);

    const lease = leaseOf("u");
    r.viewer.control();
    r.grant(lease, 2, "udp");
    expect(r.viewer.state).toMatchObject({ controlling: true, rtcVideoActive: true, inputTransport: "udp_datachannel" });
    expect(r.viewer.state.metrics?.udpConnected).toBe(true);

    // Hold a key and mouse button on DataChannel before switching.
    expect(r.viewer.input({ kind: "key", code: "KeyA", down: true })).toBe(true);
    expect(r.viewer.input({ kind: "button", x: 0.3, y: 0.4, button: 0, down: true, clicks: 1 })).toBe(true);
    expect(r.dcMessages).toHaveLength(2);
    expect(r.posts("input")).toHaveLength(0);

    // Switch immediately to TCP while controlling.
    r.viewer.setTransportPreference("tcp");

    // Held key & button were fenced on DataChannel BEFORE RTC closed.
    expect(r.dcMessages.slice(2).map(m => [
      (m.event as { kind: string }).kind,
      (m.event as { down: boolean }).down,
    ])).toEqual([["key", false], ["button", false]]);
    expect(r.viewer.state.controlling).toBe(true);
    expect(r.viewer.state.fresh).toBe(false);
    expect(r.viewer.state.transportPreference).toBe("tcp");
    expect(r.viewer.state.rtcVideoActive).toBe(false);
    expect(r.viewer.state.inputTransport).toBe("tcp");
    expect(r.viewer.state.metrics?.udpConnected).toBe(false);
    expect(r.viewer.state.metrics?.route).toBe("tcp_lan_direct");
    expect(r.posts("release")).toEqual([]);
    expect(r.posts("disconnect")).toEqual([]);
    expect(r.isPortClosed()).toBe(false);
    expect(r.rtcCloseCount()).toBeGreaterThanOrEqual(1);

    // Inputs & renewals MUST NOT fire over TCP with the retired RTC frameSequence while awaiting TCP stream(3).
    expect(r.viewer.input({ kind: "key", code: "KeyX", down: true })).toBe(false);
    expect(r.viewer.input({ kind: "key", code: "KeyA", down: false })).toBe(false);
    await vi.advanceTimersByTimeAsync(250);
    expect(r.posts("input")).toHaveLength(0);
    expect(r.posts("renew")).toHaveLength(0);

    // Real Hub closeRtc() -> resetStreamForHandover() increments streamGeneration (2 -> 3)
    // and sends state(3, lease) followed by stream(3) and fresh TCP frames.
    r.deliver({ type: "state", session: { ...session, state: "controlling" }, serverTime: Date.now(), streamGeneration: 3, lease });
    r.tcpStream(3);
    const tcpSeq = r.tcp();
    expect(r.viewer.state.controlling).toBe(true);
    expect(r.viewer.state.fresh).toBe(true);

    // Subsequent input flows over TCP using the new TCP frameSequence (< SCREEN_RTC_SEQUENCE_START).
    expect(r.viewer.input({ kind: "key", code: "KeyB", down: true })).toBe(true);
    expect(r.viewer.input({ kind: "key", code: "KeyB", down: false })).toBe(true);
    expect(r.dcMessages).toHaveLength(4);
    expect(r.posts("input").map(m => (m.event as { code: string }).code)).toEqual(["KeyB", "KeyB"]);
    expect(r.posts("input").every(m => (m.frameSequence as number) === tcpSeq && (m.frameSequence as number) < SCREEN_RTC_SEQUENCE_START)).toBe(true);
    expect(r.posts("release")).toEqual([]);

    r.viewer.dispose();
  });

  it("UDP -> TCP handover also preserves control when media stream(3) arrives before control state(3)", async () => {
    const r = await viewerRig("udp", { rtcHandover: true });
    await r.answer();
    const first = r.udp(1);
    r.openChannel();
    r.udpReady(first, 1);

    const lease = leaseOf("m");
    r.viewer.control();
    r.grant(lease, 2, "udp");

    r.viewer.setTransportPreference("tcp");
    // Media WebSocket delivers stream(3) BEFORE control WebSocket delivers state(3).
    r.tcpStream(3);
    const tcpSeq = r.tcp();
    r.deliver({ type: "state", session: { ...session, state: "controlling" }, serverTime: Date.now(), streamGeneration: 3, lease });

    expect(r.viewer.state.controlling).toBe(true);
    expect(r.viewer.state.fresh).toBe(true);
    expect(r.viewer.input({ kind: "key", code: "KeyZ", down: true })).toBe(true);
    expect(r.posts("input").at(-1)?.frameSequence).toBe(tcpSeq);
    expect(r.posts("release")).toEqual([]);

    r.viewer.dispose();
  });

  it("switching UDP -> TCP on a legacy Host (without rtcHandover) fences held DC inputs, releases cleanly, and decodes generation-3 TCP without stale RTC inputs", async () => {
    const r = await viewerRig("udp", { rtcHandover: false });
    await r.answer();
    const first = r.udp(1);
    r.openChannel();
    r.udpReady(first, 1);

    r.viewer.control();
    r.grant(leaseOf("l"), 2, "udp");
    expect(r.viewer.input({ kind: "key", code: "ShiftLeft", down: true })).toBe(true);

    r.viewer.setTransportPreference("tcp");

    // Held key fenced on DC before close, lease cleanly released, no stale TCP input emitted.
    expect(r.dcMessages.map(m => [(m.event as { code: string }).code, (m.event as { down: boolean }).down])).toEqual([
      ["ShiftLeft", true],
      ["ShiftLeft", false],
    ]);
    expect(r.posts("release")).toHaveLength(1);
    expect(r.posts("input")).toEqual([]);
    expect(r.viewer.state.controlling).toBe(false);
    expect(r.viewer.state.fresh).toBe(false);

    // Hub closeRtc() -> resetStream() emits state(3, viewing) + stream(3) + fresh TCP frame.
    r.deliver({ type: "state", session: { ...session, state: "viewing" }, serverTime: Date.now(), streamGeneration: 3 });
    r.tcpStream(3);
    const tcpSeq = r.tcp();
    expect(r.viewer.state.fresh).toBe(true);
    expect(r.viewer.state.controlling).toBe(false);

    // User can cleanly start control again on TCP.
    r.viewer.control();
    expect(r.posts("control").at(-1)).toMatchObject({ type: "control", frameSequence: tcpSeq });

    r.viewer.dispose();
  });

  it("without rtcHandover, switching tcp -> udp during control settles control on the UDP switch and tcp -> auto waits until control ends", async () => {
    const r = await viewerRig("tcp", { rtcHandover: false });
    expect(r.viewer.state.transportHandover).toBe(false);
    r.viewer.control();
    r.grant(leaseOf("t"), 2, "tcp");
    expect(r.viewer.state).toMatchObject({ controlling: true, inputTransport: "tcp" });

    // Auto never starts UDP under a legacy lease: control stays on TCP.
    r.viewer.setTransportPreference("auto");
    await vi.advanceTimersByTimeAsync(1);
    expect(r.rtcPrepareCount()).toBe(0);
    expect(r.viewer.state.controlling).toBe(true);
    expect(r.posts("release")).toEqual([]);

    // UDP only does switch now; once UDP video takes over, held TCP input is
    // fenced and control is released (the legacy Host revokes it on UDP).
    expect(r.viewer.input({ kind: "key", code: "KeyH", down: true })).toBe(true);
    r.viewer.setTransportPreference("udp");
    await vi.advanceTimersByTimeAsync(1);
    expect(r.rtcPrepareCount()).toBe(1);
    expect(r.viewer.state.controlling).toBe(true);
    await r.answer();
    r.udp(2);
    expect(r.posts("input").map(m => [(m.event as { code: string }).code, (m.event as { down: boolean }).down])).toEqual([
      ["KeyH", true],
      ["KeyH", false],
    ]);
    expect(r.posts("release")).toHaveLength(1);
    expect(r.viewer.state).toMatchObject({ controlling: false, pending: false });
    expect(r.viewer.input({ kind: "key", code: "KeyD", down: true })).toBe(false);
    r.viewer.dispose();
  });

  it.each(["auto", "udp"] as const)("switching tcp -> %s on a handover Host fences held TCP inputs and upgrades without calling release()", async targetMode => {
    const r = await viewerRig("tcp", { rtcHandover: true });
    expect(r.viewer.state.transportHandover).toBe(true);
    // Starting in TCP mode never starts RTC negotiation.
    expect(r.rtcPrepareCount()).toBe(0);
    expect(r.viewer.state.transportPreference).toBe("tcp");

    r.viewer.control();
    r.grant(leaseOf("t"), 2, "tcp");
    expect(r.viewer.state).toMatchObject({ controlling: true, inputTransport: "tcp" });
    expect(r.viewer.state.rtcVideoActive).toBeFalsy();
    expect(r.rtcPrepareCount()).toBe(0);

    // Hold a key over TCP before upgrading to UDP.
    expect(r.viewer.input({ kind: "key", code: "KeyH", down: true })).toBe(true);

    // Switch from TCP to auto/udp while actively controlling.
    r.viewer.setTransportPreference(targetMode);
    await vi.advanceTimersByTimeAsync(1);

    expect(r.viewer.state.controlling).toBe(true);
    expect(r.viewer.state.transportPreference).toBe(targetMode);
    expect(r.viewer.state.rtcProgress).toBe("trying");
    expect(r.viewer.state.rtcAttemptActive).toBe(true);
    expect(r.rtcPrepareCount()).toBe(1);
    expect(r.posts("release")).toEqual([]);
    expect(r.isPortClosed()).toBe(false);

    // When the Host answers and UDP video arrives, held TCP key is fenced and video pauses freshness until UDP frame-ready confirms.
    await r.answer();
    const udpSeq = r.udp(2);
    expect(r.posts("input").map(m => [(m.event as { code: string }).code, (m.event as { down: boolean }).down])).toEqual([
      ["KeyH", true],
      ["KeyH", false],
    ]);
    expect(r.viewer.state.fresh).toBe(false);
    expect(r.viewer.input({ kind: "key", code: "KeyD", down: true })).toBe(false);

    r.udpReady(udpSeq, 2);
    expect(r.viewer.state.controlling).toBe(true);
    expect(r.viewer.state.fresh).toBe(true);
    expect(r.viewer.state.rtcVideoActive).toBe(true);
    expect(r.viewer.state.metrics?.udpConnected).toBe(true);
    expect(r.viewer.state.metrics?.route).toBe("udp_lan_direct");
    expect(r.posts("release")).toEqual([]);

    // Input continues working on the active control lease using the confirmed UDP frameSequence.
    expect(r.viewer.input({ kind: "key", code: "KeyC", down: true })).toBe(true);
    expect(r.viewer.input({ kind: "key", code: "KeyC", down: false })).toBe(true);
    expect(r.posts("input").slice(-2).map(m => [(m.event as { code: string }).code, m.frameSequence])).toEqual([
      ["KeyC", udpSeq],
      ["KeyC", udpSeq],
    ]);
    expect(r.posts("release")).toEqual([]);

    r.viewer.dispose();
  });

  it("UDP-only mode after starting control on TCP clears rtcAttemptActive (no stuck 'UDP 连接中…') and restarts UDP on retryUdp() or static-screen release()", async () => {
    const r = await viewerRig("udp", { rtcHandover: true });
    await r.refuse();
    expect(r.viewer.state.rtcProgress).toBe("signaling");
    expect(r.viewer.state.rtcAttemptActive).toBe(false);

    r.viewer.control();
    r.grant(leaseOf("p"), 2, "tcp");
    expect(r.viewer.state.controlling).toBe(true);
    expect(r.viewer.state.rtcProgress).toBe("waiting");
    expect(r.viewer.state.rtcAttemptActive).toBe(false);

    const behavior = resolveEffectiveScreenTransport({
      preference: "udp",
      hostUdpAvailability: { available: true },
      sessionState: r.viewer.state.state,
      udpConnected: r.viewer.state.metrics?.udpConnected === true,
      rtcProgress: r.viewer.state.rtcProgress,
      rtcAttemptActive: r.viewer.state.rtcAttemptActive,
      controllingOnTcp: (r.viewer.state.controlling || r.viewer.state.pending) && !r.viewer.state.rtcAttemptActive && r.viewer.state.rtcProgress !== "trying",
    });
    expect(behavior.liveState).toBe("tcp_active");
    expect(behavior.showUdpNotice).toBe(true);
    expect(behavior.udpIssue).toBe("paused_for_control");
    expect(canRetryUdpIssue(behavior.udpIssue)).toBe(true);

    // Stopping control on a completely static screen (no new TCP frame) immediately resumes UDP negotiation.
    r.setRefusing(false);
    const preparesBefore = r.rtcPrepareCount();
    r.viewer.release();
    await vi.advanceTimersByTimeAsync(1);
    expect(r.viewer.state.rtcAttemptActive).toBe(true);
    expect(r.viewer.state.rtcProgress).toBe("trying");
    expect(r.rtcPrepareCount()).toBe(preparesBefore + 1);

    r.viewer.dispose();
  });

  it("rapid UDP -> TCP -> UDP toggle waits for pending RTC close before issuing prepare, and retries transient 409 screen_rtc_busy", async () => {
    const r = await viewerRig("udp", { rtcHandover: true, deferClose: true });
    await r.answer();
    const first = r.udp(1);
    r.udpReady(first, 1);
    const preparesBefore = r.rtcPrepareCount();

    // Switch UDP -> TCP -> UDP immediately while close is still in flight.
    r.viewer.setTransportPreference("tcp");
    expect(r.pendingCloseCount()).toBe(1);
    r.viewer.setTransportPreference("udp");
    await vi.advanceTimersByTimeAsync(10);

    // Replacement prepare MUST NOT race ahead of the uncompleted close request.
    expect(r.rtcPrepareCount()).toBe(preparesBefore);

    // Once close completes, prepare fires cleanly.
    r.flushCloses();
    await vi.advanceTimersByTimeAsync(1);
    expect(r.rtcPrepareCount()).toBe(preparesBefore + 1);
    r.viewer.dispose();
    vi.unstubAllGlobals();

    // Transient 409 screen_rtc_busy on prepare backs off and retries the same mode instead of failing signaling.
    const busy = await viewerRig("udp", { busyFailures: 2 });
    const lanPrepares = () => busy.requests.filter(req => req.type === "prepare" && req.mode === "lan").length;
    expect(lanPrepares()).toBe(1);
    expect(busy.viewer.state.rtcProgress).toBe("trying");
    await vi.advanceTimersByTimeAsync(600);
    expect(lanPrepares()).toBe(2);
    expect(busy.viewer.state.rtcProgress).toBe("trying");
    await vi.advanceTimersByTimeAsync(600);
    expect(lanPrepares()).toBe(3);
    // Third attempt succeeded on LAN without falling through to tailscale/p2p/relay or emitting signaling failure!
    expect(busy.requests.some(req => req.type === "prepare" && req.mode !== "lan")).toBe(false);
    await busy.answer();
    const seq = busy.udp(1);
    busy.udpReady(seq, 1);
    expect(busy.viewer.state.rtcVideoActive).toBe(true);
    busy.viewer.dispose();
  });

  it("switching auto <-> udp while UDP is already connected does not tear down the active session", async () => {
    const r = await viewerRig("auto");
    await r.answer();
    const first = r.udp(1);
    r.openChannel();
    r.udpReady(first, 1);
    r.viewer.control();
    r.grant(leaseOf("k"), 2, "udp");

    const closeBefore = r.rtcCloseCount();
    const prepareBefore = r.rtcPrepareCount();

    r.viewer.setTransportPreference("udp");
    expect(r.viewer.state).toMatchObject({ transportPreference: "udp", controlling: true, rtcVideoActive: true });
    expect(r.rtcCloseCount()).toBe(closeBefore);
    expect(r.rtcPrepareCount()).toBe(prepareBefore);

    r.viewer.setTransportPreference("auto");
    expect(r.viewer.state).toMatchObject({ transportPreference: "auto", controlling: true, rtcVideoActive: true });
    expect(r.rtcCloseCount()).toBe(closeBefore);
    expect(r.rtcPrepareCount()).toBe(prepareBefore);
    expect(r.posts("release")).toEqual([]);

    r.viewer.dispose();
  });

  it("retryUdp() starts a fresh UDP attempt after failure while preserving control", async () => {
    const r = await viewerRig("udp");
    await r.refuse();
    expect(r.viewer.state.rtcProgress).toBe("signaling");

    r.viewer.control();
    r.grant(leaseOf("r"), 2, "tcp");
    expect(r.viewer.state.controlling).toBe(true);

    r.setRefusing(false);
    const preparesBefore = r.rtcPrepareCount();
    expect(r.viewer.retryUdp()).toBe(true);
    await vi.advanceTimersByTimeAsync(1);

    expect(r.rtcPrepareCount()).toBe(preparesBefore + 1);
    expect(r.viewer.state.rtcProgress).toBe("trying");
    expect(r.viewer.state.controlling).toBe(true);
    expect(r.posts("release")).toEqual([]);

    r.viewer.dispose();
  });
});

describe("RemoteScreenPanel transport selector UI (desktop & phone, zh / en / ja)", () => {
  let root: Root;
  let container: HTMLElement;
  let storage: ReturnType<typeof memoryStorage>;
  let landscapeMatches = false;

  beforeEach(() => {
    mockPlatform.platform = "web";
    landscapeMatches = false;
    storage = memoryStorage();
    const dom = parseHTML("<html><body><div id='root'></div></body></html>");
    let activeEl: Element | null = dom.document.body;
    Object.defineProperty(dom.document, "activeElement", {
      get: () => (activeEl && activeEl.isConnected ? activeEl : dom.document.body),
      configurable: true,
    });
    const protoFocus = dom.HTMLElement.prototype.focus;
    dom.HTMLElement.prototype.focus = function focus(this: HTMLElement, ...args: unknown[]) {
      activeEl = this;
      return protoFocus?.apply(this, args as []);
    };
    Object.defineProperty(dom.document, "visibilityState", { value: "visible", configurable: true });
    Object.defineProperty(dom.document, "hasFocus", { value: () => true, configurable: true });
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    vi.stubGlobal("window", dom.window);
    vi.stubGlobal("document", dom.document);
    vi.stubGlobal("Node", dom.Node);
    vi.stubGlobal("Element", dom.Element);
    vi.stubGlobal("HTMLElement", dom.HTMLElement);
    vi.stubGlobal("HTMLButtonElement", dom.HTMLButtonElement);
    vi.stubGlobal("localStorage", storage);
    vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => { cb(0); return 1; });
    vi.stubGlobal("cancelAnimationFrame", () => {});
    vi.stubGlobal("matchMedia", () => ({
      get matches() { return landscapeMatches; },
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    setLocale("zh");
    container = document.getElementById("root")!;
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    setLocale("zh");
    vi.unstubAllGlobals();
  });

  function mockConnection(opts: {
    hostKey: string;
    udpEnabled?: boolean;
    udpBoostAvailable?: boolean;
    canManage?: boolean;
  }): HubConnection {
    const status: ScreenStatus = {
      supported: true,
      enabled: true,
      canManage: opts.canManage ?? false,
      permission: "control",
      desktop: {
        desktopId: "desktop_1",
        instanceId: "inst_1",
        loginSession: "login_1",
        platform: "macos",
        capture: "granted",
        accessibility: true,
        locked: false,
        displays: [{ id: "d1", nativeId: "1", name: "Main", revision: 1, x: 0, y: 0, width: 1280, height: 720, scale: 1, rotation: 0 }],
      },
      sessions: [],
      serverTime: Date.now(),
      ...(opts.udpEnabled !== undefined ? {
        udpStatus: {
          enabled: opts.udpEnabled,
          state: opts.udpEnabled ? "fallback_tcp" : "disabled",
          route: "tcp_lan_direct",
        },
      } : {}),
    };
    return {
      state: {
        status: "online",
        screenAvailable: true,
        screenQualityAvailable: true,
        screenQhdAvailable: true,
        screenUdpBoostAvailable: opts.udpBoostAvailable ?? true,
        route: { name: "Direct", url: "http://127.0.0.1:8788" },
      },
      subscribe: () => () => {},
      identity: { hubPublicKey: opts.hostKey, deviceId: "dev_1" },
      screenStatus: vi.fn(async () => status),
      screenOpen: vi.fn(),
      screenStop: vi.fn(async () => {}),
    } as unknown as HubConnection;
  }

  it("renders toolbar selector, switches modes, persists per Host, and restores on Host switch", async () => {
    const hostA = mockConnection({ hostKey: "host-key-A", udpEnabled: true });
    const hostB = mockConnection({ hostKey: "host-key-B", udpEnabled: true });

    await act(async () => {
      root.render(createElement(RemoteScreenPanel, { connection: hostA, hostName: "Host A", visible: true, close: () => {} }));
    });
    await act(async () => { await Promise.resolve(); });

    const trigger = () => container.querySelector<HTMLButtonElement>('button[data-screen-transport="trigger"]')!;
    expect(trigger()).toBeTruthy();
    expect(trigger().textContent).toContain("自动");
    expect(trigger().dataset.transportMode).toBe("auto");

    // Open popover and switch Host A to TCP.
    await act(async () => { trigger().click(); });
    const popover = container.querySelector(".screen-transport-popover");
    expect(popover).toBeTruthy();
    expect(popover!.querySelectorAll('button[role="radio"]')).toHaveLength(3);

    const tcpBtn = popover!.querySelector<HTMLButtonElement>('button[data-transport-option="tcp"]')!;
    await act(async () => { tcpBtn.click(); });

    expect(trigger().dataset.transportMode).toBe("tcp");
    expect(trigger().textContent).toContain("TCP");
    expect(readScreenTransportPreference("host-key-A", storage)).toBe("tcp");

    // Switch to Host B -> defaults to auto, switch Host B to UDP.
    await act(async () => {
      root.render(createElement(RemoteScreenPanel, { connection: hostB, hostName: "Host B", visible: true, close: () => {} }));
    });
    await act(async () => { await Promise.resolve(); });
    expect(trigger().dataset.transportMode).toBe("auto");

    await act(async () => { trigger().click(); });
    const udpBtn = container.querySelector<HTMLButtonElement>('button[data-transport-option="udp"]')!;
    expect(udpBtn.disabled).toBe(false);
    await act(async () => { udpBtn.click(); });
    expect(trigger().dataset.transportMode).toBe("udp");
    expect(readScreenTransportPreference("host-key-B", storage)).toBe("udp");

    // Switching back to Host A reloads Host A's saved TCP preference.
    await act(async () => {
      root.render(createElement(RemoteScreenPanel, { connection: hostA, hostName: "Host A", visible: true, close: () => {} }));
    });
    await act(async () => { await Promise.resolve(); });
    expect(trigger().dataset.transportMode).toBe("tcp");
  });

  it.each([
    ["zh", "此主机未开启 UDP 传输", "打开屏幕控制设置"],
    ["en", "UDP transport is off on this Host", "Open Screen control settings"],
    ["ja", "このホストでは UDP 転送が無効です", "画面制御設定を開く"],
  ] as const)("disables UDP with localized reason and quick settings action in %s when Host has UDP off", async (locale, expectedReason, expectedSettingsLabel) => {
    setLocale(locale);
    const openSettings = vi.fn();
    const hostOff = mockConnection({ hostKey: `host-off-${locale}`, udpEnabled: false, canManage: true });

    await act(async () => {
      root.render(createElement(RemoteScreenPanel, { connection: hostOff, hostName: "Host Off", visible: true, close: () => {}, openSettings }));
    });
    await act(async () => { await Promise.resolve(); });

    const trigger = container.querySelector<HTMLButtonElement>('button[data-screen-transport="trigger"]')!;
    await act(async () => { trigger.click(); });

    const popover = container.querySelector(".screen-transport-popover")!;
    const udpBtn = popover.querySelector<HTMLButtonElement>('button[data-transport-option="udp"]')!;
    expect(udpBtn.disabled).toBe(true);
    expect(udpBtn.textContent).toContain(expectedReason);

    const settingsBtn = popover.querySelector<HTMLButtonElement>("button.screen-transport-action")!;
    expect(settingsBtn).toBeTruthy();
    expect(settingsBtn.textContent).toBe(expectedSettingsLabel);
    await act(async () => { settingsBtn.click(); });
    expect(openSettings).toHaveBeenCalledOnce();
  });

  it("renders toolbar selector on portrait phone and inline selector inside More sheet on landscape phone", async () => {
    mockPlatform.platform = "ios";
    const host = mockConnection({ hostKey: "host-mobile", udpEnabled: true });

    // Portrait phone: trigger chip sits right in the toolbar.
    landscapeMatches = false;
    await act(async () => {
      root.render(createElement(RemoteScreenPanel, { connection: host, hostName: "Phone Host", visible: true, close: () => {} }));
    });
    await act(async () => { await Promise.resolve(); });
    const portraitTrigger = container.querySelector<HTMLButtonElement>('button[data-screen-transport="trigger"]');
    expect(portraitTrigger).toBeTruthy();

    // Landscape phone: inline selector lives inside More sheet so the 56px rail stays clean.
    landscapeMatches = true;
    await act(async () => {
      root.render(createElement(RemoteScreenPanel, { connection: host, hostName: "Phone Host", visible: true, close: () => {} }));
    });
    await act(async () => { await Promise.resolve(); });
    expect(container.querySelector('button[data-screen-transport="trigger"]')).toBeNull();

    const moreBtn = container.querySelector<HTMLButtonElement>('button[aria-label="屏幕更多操作"]')!;
    await act(async () => { moreBtn.click(); });

    const inlineGroup = container.querySelector(".screen-transport-inline");
    expect(inlineGroup).toBeTruthy();
    const tcpOption = inlineGroup!.querySelector<HTMLButtonElement>('button[data-transport-option="tcp"]')!;
    await act(async () => { tcpOption.click(); });
    expect(readScreenTransportPreference("host-mobile", storage)).toBe("tcp");
  });

  it("restores focus inside RemoteScreenPanel when closing the transport popover via keyboard selection on desktop and mobile", async () => {
    for (const platform of ["web", "ios"] as const) {
      mockPlatform.platform = platform;
      landscapeMatches = false;
      const host = mockConnection({ hostKey: `host-focus-${platform}`, udpEnabled: true });

      await act(async () => {
        root.render(createElement(RemoteScreenPanel, { connection: host, hostName: "Focus Host", visible: true, close: () => {} }));
      });
      await act(async () => { await Promise.resolve(); });

      const panel = container.querySelector<HTMLElement>(".remote-screen-panel")!;
      const trigger = container.querySelector<HTMLButtonElement>('button[data-screen-transport="trigger"]')!;
      await act(async () => { trigger.click(); });

      const tcpOption = container.querySelector<HTMLButtonElement>('.screen-transport-popover button[data-transport-option="tcp"]')!;
      tcpOption.focus();
      expect(document.activeElement).toBe(tcpOption);

      await act(async () => { tcpOption.click(); });
      expect(container.querySelector(".screen-transport-popover")).toBeNull();
      expect(panel.contains(document.activeElement)).toBe(true);
      expect(document.activeElement).toBe(trigger);
    }
  });

  it("does not show TCP-streaming notice while disconnected or settings CTA for outdated Hosts, and does not misclassify unloaded status as UDP disabled", async () => {
    writeScreenTransportPreference("host-outdated", "udp", storage);
    const openSettings = vi.fn();
    const outdated = mockConnection({ hostKey: "host-outdated", udpBoostAvailable: false, canManage: true });

    await act(async () => {
      root.render(createElement(RemoteScreenPanel, { connection: outdated, hostName: "Old Host", visible: true, close: () => {}, openSettings }));
    });
    await act(async () => { await Promise.resolve(); });

    // While disconnected, no "Showing the screen over TCP for now" notice bar is rendered.
    expect(container.querySelector(".screen-transport-notice")).toBeNull();

    // Popover shows update-required reason without settings CTA.
    const trigger = container.querySelector<HTMLButtonElement>('button[data-screen-transport="trigger"]')!;
    await act(async () => { trigger.click(); });
    const popover = container.querySelector(".screen-transport-popover")!;
    expect(popover.textContent).toContain("此主机需要更新后才能开启 UDP 传输");
    expect(popover.querySelector("button.screen-transport-action")).toBeNull();

    // While status has not loaded yet and hostUdpBoostAvailable is undefined, do not claim UDP is disabled.
    const pendingHost = {
      state: {
        status: "connecting",
        screenAvailable: true,
        route: { name: "Direct", url: "http://127.0.0.1:8788" },
      },
      subscribe: () => () => {},
      identity: { hubPublicKey: "host-loading", deviceId: "dev_1" },
      screenStatus: vi.fn(() => new Promise(() => {})),
      screenOpen: vi.fn(),
      screenStop: vi.fn(async () => {}),
    } as unknown as HubConnection;
    writeScreenTransportPreference("host-loading", "udp", storage);

    await act(async () => {
      root.render(createElement(RemoteScreenPanel, { connection: pendingHost, hostName: "Loading Host", visible: true, close: () => {} }));
    });
    const loadingTrigger = container.querySelector<HTMLButtonElement>('button[data-screen-transport="trigger"]')!;
    expect(loadingTrigger.dataset.transportState).toBe("idle");
    expect(loadingTrigger.textContent).not.toContain("UDP 不可用");
    expect(container.querySelector(".screen-transport-notice")).toBeNull();
  });
});
