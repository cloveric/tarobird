import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ScreenJoin } from "../../src/client-protocol/remote-screen.js";
import { writeScreenFrame } from "../../src/client-protocol/screen-wire.js";
import { setLocale } from "../src/i18n.js";

vi.mock("../src/mobile-screen-viewer-transport.js", () => ({
  isMobileScreenApp: () => false,
  mobileScreenViewerTransport: () => () => ({ open: async () => {}, close() {} }),
  screenViewerFlight: () => undefined,
}));

import { ScreenLastAutoStopNotice } from "../src/RemoteScreenPanel.js";
import { formatScreenLocalTime, RemoteScreenViewer, type ViewerState } from "../src/remote-screen-viewer.js";
import type { ScreenViewerPort, ScreenViewerTransport } from "../src/screen-viewer-transport.js";

const cleanups: Array<() => void> = [];
beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date(2026, 11, 10, 14, 5, 9));
  setLocale("zh");
});
afterEach(() => {
  for (const close of cleanups.splice(0).reverse()) close();
  setLocale("zh");
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const display = { id: "display", nativeId: "1", name: "Display", revision: 1, x: 0, y: 0, width: 1280, height: 720, scale: 1, rotation: 0 as const };
function makeJoin(serverTime: number): ScreenJoin {
  return {
    session: {
      id: "screen_d12", desktopId: "desktop_d12", deviceId: "viewer_d12", deviceName: "Viewer",
      generation: "generation_d12", display, controlAllowed: true, state: "viewing", createdAt: serverTime,
    },
    controlTicket: "c".repeat(43), mediaTicket: "m".repeat(43), expiresAt: serverTime + 30_000, serverTime,
  };
}

async function createControllingViewer(options: { targetPlatform?: "macos" | "windows" | "unknown" } = {}) {
  const startWall = Date.now();
  const join = makeJoin(startWall);
  const stamp = { sessionId: join.session.id, generation: join.session.generation };
  const canvas = { width: 1280, height: 720, focus: vi.fn(), getContext: () => ({ drawImage: vi.fn() }), getBoundingClientRect: () => ({ left: 0, top: 0, width: 1280, height: 720 }) };
  vi.stubGlobal("document", { hasFocus: () => true, activeElement: canvas, visibilityState: "visible", documentElement: { lang: "zh-CN" } });
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => { cb(0); return 1; });
  vi.stubGlobal("EncodedVideoChunk", class { timestamp: number; constructor(v: { timestamp: number }) { this.timestamp = v.timestamp; } });
  vi.stubGlobal("VideoDecoder", class {
    state = "unconfigured";
    constructor(private callbacks: { output: (frame: unknown) => void }) {}
    configure() { this.state = "configured"; }
    close() { this.state = "closed"; }
    decode(chunk: { timestamp: number }) { this.callbacks.output({ timestamp: chunk.timestamp, close() {} }); }
  });
  let deliver!: (data: unknown) => void;
  let failTransport!: (reason: string) => void;
  const posted: Record<string, unknown>[] = [];
  const port: ScreenViewerPort = {
    start: fn => { deliver = fn; },
    postMessage: msg => { posted.push(msg); },
    close() {},
  };
  const transport: ScreenViewerTransport = () => ({
    async open(_network, events) { failTransport = events.fail; events.attach(port); },
    close() {},
  });
  const states: ViewerState[] = [];
  const viewer = new RemoteScreenViewer(join, canvas as unknown as HTMLCanvasElement, state => states.push({ ...state }), {
    transport,
    inputActive: () => true,
    targetPlatform: options.targetPlatform ?? "macos",
  });
  cleanups.push(() => viewer.dispose());
  await viewer.open({});
  const sendStream = (streamGeneration: number) => deliver({ type: "stream", streamGeneration, geometryRevision: 1, codec: "vp8", codecString: "vp8", width: 1280, height: 720, contentRect: { x: 0, y: 0, width: 1280, height: 720 } });
  const sendFrame = (sequence: number, streamGeneration: number, captureMs = Date.now()) => {
    deliver(writeScreenFrame({ key: sequence <= 2, codec: "vp8", sequence, geometryRevision: 1, streamGeneration, captureMs, width: 1280, height: 720 }, new Uint8Array([1, 2, 3])).buffer);
    deliver({ type: "frame-ready", ...stamp, streamGeneration, frameSequence: sequence, expiresAt: captureMs + 2000 });
  };
  const grantLease = (serverTime = Date.now(), challenge = "h".repeat(43)) => {
    deliver({
      type: "state",
      session: { ...join.session, state: "controlling" },
      serverTime,
      streamGeneration: 2,
      lease: { id: "l".repeat(43), expiresAt: serverTime + 6000, challenge, challengeExpiresAt: serverTime + 3000 },
    });
  };
  deliver({ type: "state", session: join.session, serverTime: startWall });
  sendStream(1);
  sendFrame(1, 1, startWall);
  viewer.control();
  sendStream(2);
  sendFrame(2, 2, startWall);
  grantLease(startWall);
  expect(viewer.state.controlling).toBe(true);
  expect(viewer.state.lastAutoRelease).toBeUndefined();
  return { viewer, join, stamp, states, posted, deliver: (v: unknown) => deliver(v), failTransport: (r: string) => failTransport(r), sendFrame, grantLease };
}

it("keeps Viewer control alive over >10s static screen with keepalive frames, and records screen_frame_stale + timestamp if capture truly stalls", async () => {
  const f = await createControllingViewer();
  let seq = 2;
  let challengeIdx = 0;
  // 12 seconds of simulated static screen: keepalive frame-ready every 750 ms keeps control alive.
  for (let elapsed = 0; elapsed < 12_000; elapsed += 750) {
    await vi.advanceTimersByTimeAsync(750);
    const now = Date.now();
    f.sendFrame(++seq, 2, now);
    if (f.posted.some(m => m.type === "renew")) {
      f.posted.length = 0;
      f.grantLease(now, String(challengeIdx++).padStart(43, "c"));
    }
    expect(f.viewer.state.controlling).toBe(true);
    expect(f.viewer.state.fresh).toBe(true);
    expect(f.viewer.state.lastAutoRelease).toBeUndefined();
  }

  // Now simulate genuinely broken capture: stop frames for > 2.4 s.
  await vi.advanceTimersByTimeAsync(2500);
  expect(f.viewer.state.controlling).toBe(false);
  expect(f.viewer.state.reason).toBe("screen_frame_stale");
  expect(f.viewer.state.lastAutoRelease).toMatchObject({
    reason: "screen_frame_stale",
    time: formatScreenLocalTime(Date.now()),
  });
  expect(f.viewer.state.lastAutoRelease!.time).toMatch(/^\d{2}:\d{2}:\d{2}$/);
  expect(f.viewer.state.lastAutoRelease!.message).toContain("画面暂未更新");
});

it("records non-manual Host releases with exact reason code, corrected screen_local_takeover copy, and HH:MM:SS time, but never records manual stop", async () => {
  const f1 = await createControllingViewer();
  // Manual stop leaves lastAutoRelease untouched.
  f1.viewer.release();
  expect(f1.viewer.state.controlling).toBe(false);
  expect(f1.viewer.state.lastAutoRelease).toBeUndefined();

  // screen_takeover_unavailable from Host
  const f2 = await createControllingViewer();
  f2.deliver({ type: "state", session: { ...f2.join.session, state: "viewing", reason: "screen_takeover_unavailable" }, serverTime: Date.now(), streamGeneration: 2 });
  expect(f2.viewer.state.controlling).toBe(false);
  expect(f2.viewer.state.lastAutoRelease).toMatchObject({
    reason: "screen_takeover_unavailable",
    time: "14:05:09",
  });

  // screen_lease_invalid from Host
  const f3 = await createControllingViewer();
  f3.deliver({ type: "state", session: { ...f3.join.session, state: "viewing", reason: "screen_lease_invalid" }, serverTime: Date.now(), streamGeneration: 2 });
  expect(f3.viewer.state.lastAutoRelease).toMatchObject({
    reason: "screen_lease_invalid",
    time: "14:05:09",
  });

  // screen_local_takeover from Host closes session and surfaces corrected message + exact timestamp
  const f4 = await createControllingViewer();
  await vi.advanceTimersByTimeAsync(1000);
  f4.deliver({ type: "state", session: { ...f4.join.session, state: "closed", reason: "screen_local_takeover" }, serverTime: Date.now(), streamGeneration: 2 });
  expect(f4.viewer.state.controlling).toBe(false);
  expect(f4.viewer.state.lastAutoRelease).toEqual({
    reason: "screen_local_takeover",
    message: "目标电脑有人移动了鼠标或按下了键盘，控制已停止。",
    at: Date.now(),
    time: "14:05:10",
  });

  // Transport disconnect while controlling records exact code + timestamp
  const f5 = await createControllingViewer();
  await vi.advanceTimersByTimeAsync(1000);
  f5.failTransport("screen_network_timeout");
  expect(f5.viewer.state.controlling).toBe(false);
  expect(f5.viewer.state.lastAutoRelease).toMatchObject({
    reason: "screen_network_timeout",
    time: "14:05:11",
  });
});

it("records screen_transport_fallback with timestamp when UDP falls back to TCP during control", async () => {
  const { SCREEN_RTC_SEQUENCE_START } = await import("../../src/client-protocol/screen-rtc.js");
  const startWall = Date.now();
  const join: ScreenJoin = { ...makeJoin(startWall), rtc: true };
  const stamp = { sessionId: join.session.id, generation: join.session.generation };
  let rVfc!: VideoFrameRequestCallback;
  const video = {
    style: {}, srcObject: null, muted: false, playsInline: false, autoplay: false,
    play: async () => {}, remove: () => {},
    requestVideoFrameCallback: (cb: VideoFrameRequestCallback) => { rVfc = cb; return 1; },
    cancelVideoFrameCallback: () => {},
  } as unknown as HTMLVideoElement;
  const validSdp = (dir: "recvonly" | "sendonly") => [
    "v=0", "m=video 9 UDP/TLS/RTP/SAVPF 96", `a=${dir}`,
    `a=fingerprint:sha-256 ${Array(32).fill("aa").join(":")}`,
    "a=candidate:1 1 udp 1 127.0.0.1 5555 typ host",
  ].join("\n");
  class FakePeer {
    iceGatheringState = "complete"; connectionState = "connected"; localDescription?: RTCSessionDescriptionInit;
    addTransceiver = () => ({ setCodecPreferences: () => {} });
    createOffer = async () => ({ type: "offer", sdp: validSdp("recvonly") });
    setLocalDescription = async (v: RTCSessionDescriptionInit) => { this.localDescription = v; };
    setRemoteDescription = async () => {};
    close = () => { this.connectionState = "closed"; };
    getStats = async () => new Map<string, Record<string, unknown>>([
      ["v", { type: "inbound-rtp", kind: "video", transportId: "t", codecId: "c", bytesReceived: 100, framesDropped: 0 }],
      ["t", { dtlsState: "connected", selectedCandidatePairId: "p" }],
      ["p", { localCandidateId: "l", remoteCandidateId: "r" }],
      ["l", { protocol: "udp", candidateType: "host", address: "127.0.0.1" }],
      ["r", { protocol: "udp", candidateType: "host", address: "127.0.0.1" }],
      ["c", { mimeType: "video/VP8" }],
    ]);
  }
  const canvas = { width: 1280, height: 720, focus: vi.fn(), getContext: () => ({ drawImage: vi.fn() }), getBoundingClientRect: () => ({ left: 0, top: 0, width: 1280, height: 720 }) };
  vi.stubGlobal("document", { hasFocus: () => true, activeElement: canvas, visibilityState: "visible", documentElement: { lang: "zh-CN" } });
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => { cb(0); return 1; });
  vi.stubGlobal("EncodedVideoChunk", class { timestamp: number; constructor(v: { timestamp: number }) { this.timestamp = v.timestamp; } });
  vi.stubGlobal("VideoDecoder", class {
    state = "unconfigured";
    constructor(private callbacks: { output: (frame: unknown) => void }) {}
    configure() { this.state = "configured"; }
    close() { this.state = "closed"; }
    decode(chunk: { timestamp: number }) { this.callbacks.output({ timestamp: chunk.timestamp, close() {} }); }
  });
  vi.stubGlobal("RTCPeerConnection", FakePeer);
  vi.stubGlobal("RTCRtpReceiver", { getCapabilities: () => ({ codecs: [{ mimeType: "video/VP8" }] }) });
  const nonce = "u".repeat(43);
  let deliver!: (data: unknown) => void;
  const port: ScreenViewerPort = { start: fn => { deliver = fn; }, postMessage() {}, close() {} };
  const transport: ScreenViewerTransport = () => ({ async open(_n, events) { events.attach(port); }, close() {} });
  const viewer = new RemoteScreenViewer(join, canvas as unknown as HTMLCanvasElement, () => {}, {
    transport, inputActive: () => true, videoElement: video, targetPlatform: "macos",
    rtcSignaling: {
      request: async req => req.type === "prepare" ? { nonce, mode: req.mode } : req.type === "offer" ? { sdp: validSdp("sendonly"), signature: "A".repeat(86) + "==" } : { ok: true },
      signOffer: async () => "A".repeat(86) + "==", verifyAnswer: () => true,
    },
  });
  cleanups.push(() => viewer.dispose());
  await viewer.open({});
  deliver({ type: "state", session: join.session, serverTime: startWall });
  deliver({ type: "stream", streamGeneration: 1, geometryRevision: 1, codec: "vp8", codecString: "vp8", width: 1280, height: 720, contentRect: { x: 0, y: 0, width: 1280, height: 720 } });
  deliver(writeScreenFrame({ key: true, codec: "vp8", sequence: 1, geometryRevision: 1, streamGeneration: 1, captureMs: startWall, width: 1280, height: 720 }, new Uint8Array([1])).buffer);
  await vi.advanceTimersByTimeAsync(250);
  const nowWall = Date.now();
  deliver({ type: "rtc-frame", ...stamp, nonce, streamGeneration: 1, frameSequence: SCREEN_RTC_SEQUENCE_START, rtpTimestamp: 100, captureMs: nowWall });
  rVfc(performance.now(), { rtpTimestamp: 100, presentationTime: 0, expectedDisplayTime: 0, mediaTime: 0, presentedFrames: 1, width: 1280, height: 720 });
  deliver({ type: "frame-ready", ...stamp, streamGeneration: 1, frameSequence: SCREEN_RTC_SEQUENCE_START, expiresAt: nowWall + 2000 });
  viewer.control();
  deliver({ type: "state", session: { ...join.session, state: "viewing" }, serverTime: nowWall, streamGeneration: 2, controlPending: true });
  deliver({ type: "rtc-frame", ...stamp, nonce, streamGeneration: 2, frameSequence: SCREEN_RTC_SEQUENCE_START + 1, rtpTimestamp: 200, captureMs: nowWall });
  rVfc(performance.now(), { rtpTimestamp: 200, presentationTime: 0, expectedDisplayTime: 0, mediaTime: 0, presentedFrames: 2, width: 1280, height: 720 });
  deliver({ type: "frame-ready", ...stamp, streamGeneration: 2, frameSequence: SCREEN_RTC_SEQUENCE_START + 1, expiresAt: nowWall + 2000 });
  deliver({ type: "state", session: { ...join.session, state: "controlling" }, serverTime: nowWall, streamGeneration: 2, lease: { id: "l".repeat(43), expiresAt: nowWall + 6000, challenge: "h".repeat(43), challengeExpiresAt: nowWall + 3000 } });
  expect(viewer.state.controlling).toBe(true);

  // Trigger UDP stall -> fallback to TCP
  await vi.advanceTimersByTimeAsync(2250);
  expect(viewer.state.controlling).toBe(false);
  expect(viewer.state.reason).toBe("screen_transport_fallback");
  expect(viewer.state.lastAutoRelease).toMatchObject({
    reason: "screen_transport_fallback",
    time: formatScreenLocalTime(Date.now()),
  });
});

it("re-anchors Viewer server-clock estimate when Host wall clock jumps backward during active control", async () => {
  const f = await createControllingViewer();
  await vi.advanceTimersByTimeAsync(500);
  // Host NTP jumps backward by 4 seconds; Host reports new serverTime on renewal state.
  const jumpedHostWall = Date.now() - 4000;
  f.grantLease(jumpedHostWall, "b".repeat(43));
  // Next frame-ready uses the new Host wall clock: Viewer must recognize it as fresh!
  f.sendFrame(3, 2, jumpedHostWall);
  expect(f.viewer.state.fresh).toBe(true);
  expect(f.viewer.state.controlling).toBe(true);
  await vi.advanceTimersByTimeAsync(1000);
  expect(f.viewer.state.controlling).toBe(true);
  expect(f.viewer.state.lastAutoRelease).toBeUndefined();
});

it("renders ScreenLastAutoStopNotice on RemoteScreenPanel with time, accurate localized copy, and exact reason code", () => {
  const record = {
    reason: "screen_local_takeover",
    message: "目标电脑有人移动了鼠标或按下了键盘，控制已停止。",
    at: Date.now(),
    time: "14:05:09",
  };
  const zhMarkup = renderToStaticMarkup(<ScreenLastAutoStopNotice record={record} target="macos" />);
  expect(zhMarkup).toContain('data-screen-auto-stop="screen_local_takeover"');
  expect(zhMarkup).toContain("上次自动停止（14:05:09）：目标电脑有人移动了鼠标或按下了键盘，控制已停止。");
  expect(zhMarkup).toContain("<code class=\"screen-last-auto-stop-code\">screen_local_takeover</code>");

  vi.stubGlobal("document", { documentElement: { lang: "zh-CN" } });
  setLocale("en");
  const enMarkup = renderToStaticMarkup(<ScreenLastAutoStopNotice record={record} target="windows" />);
  expect(enMarkup).toContain("Last auto-stop (14:05:09): Someone at the target computer moved the mouse or pressed a key, so control stopped.");
  expect(enMarkup).toContain("screen_local_takeover");

  setLocale("ja");
  const jaMarkup = renderToStaticMarkup(<ScreenLastAutoStopNotice record={record} target="macos" />);
  expect(jaMarkup).toContain("前回の自動停止（14:05:09）：対象コンピュータでマウスまたはキーボードが操作されたため、リモート操作を停止しました。");
});
