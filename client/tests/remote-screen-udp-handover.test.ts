// Regression tests for #747 UDP stability & control-safe UDP/TCP handover:
// 1. TCP -> UDP upgrade during active control keeps control, fences held inputs, and moves input to 8 ms DataChannel
// 2. DataChannel opening mid-lease moves input from 32 ms TCP to 8 ms DataChannel with input fence
// 3. UDP -> TCP fallback (and DataChannel close/error/send throw) keeps control and hands input back to TCP
// 4. Timer-driven UDP start & retry works on a static screen without TCP frame paint (no manual refresh needed)
// 5. Static screen (2+ min idle) never triggers false UDP stall/RTC_INACTIVE_MS fallback; dead DC heartbeat still retires
// 6. Brief ICE disconnected blip recovers via restartIce + bounded grace; sustained disconnect retires cleanly
// 7. Route-aware jitter/playout targets avoid 0 ms judder and initial direct connect survives past 1800 ms
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ScreenJoin } from "../../src/client-protocol/remote-screen.js";
import { SCREEN_RTC_INPUT_CHANNEL, SCREEN_RTC_SEQUENCE_START, type ScreenRtcFrame, type ScreenRtcMode } from "../../src/client-protocol/screen-rtc.js";
import { writeScreenFrame } from "../../src/client-protocol/screen-wire.js";
import { RemoteScreenViewer, SCREEN_CONTROL_UPGRADE_WAIT_MS, type ViewerState } from "../src/remote-screen-viewer.js";
import {
  SCREEN_RTC_DIRECT_PICTURE_WAIT_MS,
  SCREEN_RTC_ICE_DISCONNECTED_GRACE_MS,
  SCREEN_RTC_RELAY_PICTURE_WAIT_MS,
  screenRtcPlayoutTargetMs,
} from "../src/screen-rtc-receiver.js";
import type { ScreenViewerPort, ScreenViewerTransport } from "../src/screen-viewer-transport.js";

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "clearTimeout", "performance"] });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const display = { id: "display", nativeId: "1", name: "Display", revision: 1, x: 0, y: 0, width: 1280, height: 720, scale: 1, rotation: 0 as const };
const session = {
  id: "screen_747",
  desktopId: "desktop_747",
  deviceId: "viewer_747",
  deviceName: "Viewer",
  generation: "generation_747",
  display,
  controlAllowed: true,
  state: "viewing" as const,
  createdAt: 1,
};
const baseJoin: ScreenJoin = {
  session,
  controlTicket: "c".repeat(43),
  mediaTicket: "m".repeat(43),
  expiresAt: 2,
  serverTime: 1,
  rtc: true,
  rtcInput: true,
};
const stampScope = { sessionId: session.id, generation: session.generation };
const signature = "A".repeat(86) + "==";
const leaseOf = (letter: string) => ({
  id: letter.repeat(43),
  expiresAt: Date.now() + 60_000,
  challenge: "h".repeat(43),
  challengeExpiresAt: Date.now() + 30_000,
});
const makeSdp = (direction: "recvonly" | "sendonly", mode: ScreenRtcMode = "lan") => [
  "v=0",
  "m=video 9 UDP/TLS/RTP/SAVPF 96",
  `a=${direction}`,
  `a=fingerprint:sha-256 ${Array(32).fill("aa").join(":")}`,
  mode === "relay"
    ? "a=candidate:1 1 udp 1 203.0.113.10 8443 typ relay raddr 0.0.0.0 rport 0"
    : mode === "tailscale"
      ? "a=candidate:1 1 udp 1 fd7a:115c:a1e0::1 5555 typ host"
      : mode === "p2p"
        ? "a=candidate:1 1 udp 1 198.51.100.2 5555 typ srflx raddr 192.168.1.2 rport 5555"
        : "a=candidate:1 1 udp 1 192.168.1.2 5555 typ host",
].join("\n");

type FakeDc = {
  label: string;
  readyState: string;
  bufferedAmount: number;
  onopen?: (() => void) | null;
  onmessage?: ((ev: { data: string }) => void) | null;
  onclose?: (() => void) | null;
  onerror?: (() => void) | null;
  send: ReturnType<typeof vi.fn>;
  close: ReturnType<typeof vi.fn>;
};

type PeerRecord = {
  mode: ScreenRtcMode;
  nonce: string;
  peer: FakePeer;
  dc?: FakeDc;
  track: { kind: string; readyState: string; muted: boolean };
  receiver: { playoutDelayHint: number; jitterBufferTarget: number };
  dtlsState: string;
  closed: boolean;
};

class FakePeer {
  iceGatheringState = "complete";
  connectionState = "connected";
  iceConnectionState = "connected";
  localDescription?: RTCSessionDescriptionInit;
  ontrack?: ((ev: unknown) => void) | null;
  onconnectionstatechange?: (() => void) | null;
  oniceconnectionstatechange?: (() => void) | null;
  restartIce = vi.fn();
  close = vi.fn(() => {
    this.rec.closed = true;
    this.connectionState = "closed";
  });
  rec: PeerRecord;
  constructor(
    rec: PeerRecord,
    private readonly onCreateDc: (rec: PeerRecord) => FakeDc,
  ) {
    this.rec = rec;
  }
  addTransceiver = () => ({ setCodecPreferences: () => {} });
  createDataChannel = () => {
    const dc = this.onCreateDc(this.rec);
    this.rec.dc = dc;
    return dc;
  };
  createOffer = async () => ({ type: "offer", sdp: makeSdp("recvonly", this.rec.mode) });
  setLocalDescription = async (v: RTCSessionDescriptionInit) => { this.localDescription = v; };
  setRemoteDescription = async () => {
    this.ontrack?.({ track: this.rec.track, receiver: this.rec.receiver });
  };
  getStats = async () => {
    const mode = this.rec.mode;
    const isRelay = mode === "relay";
    const addr = mode === "tailscale" ? "fd7a:115c:a1e0::1" : isRelay ? "203.0.113.10" : "192.168.1.2";
    const remoteAddr = mode === "tailscale" ? "fd7a:115c:a1e0::2" : isRelay ? "203.0.113.10" : "192.168.1.3";
    const cType = isRelay ? "relay" : mode === "p2p" ? "srflx" : "host";
    return new Map<string, Record<string, unknown>>([
      ["v", { type: "inbound-rtp", kind: "video", transportId: "t", codecId: "c", bytesReceived: 512, framesDropped: 0 }],
      ["t", { dtlsState: this.rec.dtlsState, selectedCandidatePairId: "p" }],
      ["p", { localCandidateId: "l", remoteCandidateId: "r" }],
      ["l", { protocol: "udp", candidateType: cType, address: addr }],
      ["r", { protocol: "udp", candidateType: cType, address: remoteAddr }],
      ["c", { mimeType: "video/H264" }],
    ]);
  };
}

async function createLab(opts: {
  allowModes?: (mode: ScreenRtcMode) => boolean;
  holdOffer?: boolean;
  autoPong?: boolean;
  join?: Partial<ScreenJoin>;
} = {}) {
  const allowModes = opts.allowModes ?? ((m: ScreenRtcMode) => m === "lan");
  let holdOffer = opts.holdOffer ?? false;
  let autoPong = opts.autoPong ?? true;
  const join: ScreenJoin = { ...baseJoin, ...opts.join };

  const posted: Record<string, unknown>[] = [];
  const states: ViewerState[] = [];
  const requests: Record<string, unknown>[] = [];
  const dcMessages: Record<string, unknown>[] = [];
  const peers: PeerRecord[] = [];
  const offers: Array<{ nonce: string; mode: ScreenRtcMode; resolve: (value: unknown) => void; reject: (err: Error) => void }> = [];

  let deliver!: (message: unknown) => void;
  const port: ScreenViewerPort = {
    postMessage: message => { posted.push(message); },
    start: receive => { deliver = receive; },
    close: () => {},
  };
  let attach!: () => void;
  const transport: ScreenViewerTransport = () => ({
    open: async (_network, handlers) => { attach = () => handlers.attach(port); },
    close: () => {},
  });

  let nonceSeq = 0;
  const chars = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
  let pendingMode: ScreenRtcMode = "lan";
  let pendingNonce = "a".repeat(43);

  let rVfc: VideoFrameRequestCallback | undefined;
  const video = {
    style: {},
    srcObject: null,
    muted: false,
    playsInline: false,
    autoplay: false,
    readyState: 2,
    play: async () => {},
    remove: () => {},
    requestVideoFrameCallback: (cb: VideoFrameRequestCallback) => { rVfc = cb; return 1; },
    cancelVideoFrameCallback: () => { rVfc = undefined; },
  } as unknown as HTMLVideoElement;

  const makeDc = (_rec: PeerRecord): FakeDc => {
    const dc: FakeDc = {
      label: SCREEN_RTC_INPUT_CHANNEL,
      readyState: "connecting",
      bufferedAmount: 0,
      send: vi.fn((text: string) => {
        const parsed = JSON.parse(text) as Record<string, unknown>;
        if (parsed.type === "ping") {
          if (autoPong) {
            dc.onmessage?.({ data: JSON.stringify({ type: "pong", t: parsed.t }) });
          }
          return;
        }
        dcMessages.push(parsed);
      }),
      close: vi.fn(() => { dc.readyState = "closed"; }),
    };
    return dc;
  };

  vi.stubGlobal("MediaStream", class { constructor(readonly tracks: unknown[]) {} });
  vi.stubGlobal("RTCPeerConnection", function () {
    const rec: PeerRecord = {
      mode: pendingMode,
      nonce: pendingNonce,
      peer: undefined as unknown as FakePeer,
      track: { kind: "video", readyState: "live", muted: false },
      receiver: { playoutDelayHint: 1, jitterBufferTarget: 500 },
      dtlsState: "connected",
      closed: false,
    };
    const peer = new FakePeer(rec, makeDc);
    rec.peer = peer;
    peers.push(rec);
    return peer;
  });
  vi.stubGlobal("RTCRtpReceiver", {
    getCapabilities: () => ({ codecs: [{ mimeType: "video/H264", sdpFmtpLine: "packetization-mode=1;profile-level-id=640034" }] }),
  });

  let decoded!: (frame: unknown) => void;
  vi.stubGlobal("VideoDecoder", class {
    state = "unconfigured";
    constructor(init: { output: (frame: unknown) => void }) { decoded = init.output; }
    configure() { this.state = "configured"; }
    decode() {}
    close() { this.state = "closed"; }
  });
  vi.stubGlobal("EncodedVideoChunk", class { constructor(readonly init: unknown) {} });
  const rafs: Array<() => void> = [];
  vi.stubGlobal("requestAnimationFrame", (cb: () => void) => { rafs.push(cb); return rafs.length; });

  const rtcSignaling = {
    request: async (req: Record<string, unknown>) => {
      requests.push(req);
      if (req.type === "close") return { ok: true };
      if (req.type === "prepare") {
        const mode = req.mode as ScreenRtcMode;
        if (!allowModes(mode)) {
          throw new Error(mode === "relay" ? "screen_rtc_relay_unavailable" : "screen_rtc_candidate_unavailable");
        }
        pendingMode = mode;
        pendingNonce = chars[nonceSeq++ % chars.length]!.repeat(43);
        return {
          nonce: pendingNonce,
          mode,
          ...(mode === "relay"
            ? { ice: { address: "203.0.113.10", port: 8443, username: "u".repeat(24), credential: "p".repeat(32) } }
            : mode === "p2p"
              ? { ice: { address: "198.51.100.1", port: 3478 } }
              : {}),
        };
      }
      if (req.type === "offer") {
        const rec = [...peers].reverse().find(p => p.nonce === req.nonce);
        const mode = rec?.mode ?? "lan";
        if (holdOffer) {
          return new Promise((resolve, reject) => {
            offers.push({ nonce: String(req.nonce), mode, resolve, reject });
          });
        }
        return { sdp: makeSdp("sendonly", mode), signature };
      }
      throw new Error("unexpected signaling request");
    },
    signOffer: async () => signature,
    verifyAnswer: () => true,
  };

  const surface = {
    width: 1280,
    height: 720,
    focus: vi.fn(),
    getContext: () => ({ drawImage: vi.fn() }),
    getBoundingClientRect: () => ({ left: 0, top: 0, width: 1280, height: 720 }),
  } as unknown as HTMLCanvasElement;

  const viewer = new RemoteScreenViewer(join, surface, s => states.push(s), {
    transport,
    inputActive: () => true,
    videoElement: video,
    rtcSignaling,
  });
  await viewer.open({});
  attach();
  deliver({ type: "state", session, serverTime: Date.now() });

  let tcpSeq = 0;
  let tcpGen = 1;
  let udpSeq = 0;
  const api = {
    viewer,
    posted,
    states,
    requests,
    dcMessages,
    peers,
    offers,
    deliver: (msg: unknown) => deliver(msg),
    setHoldOffer: (v: boolean) => { holdOffer = v; },
    setAutoPong: (v: boolean) => { autoPong = v; },
    posts: (type: string) => posted.filter(m => m.type === type),
    tcpStream(gen: number) {
      tcpGen = gen;
      deliver({
        type: "stream",
        streamGeneration: gen,
        geometryRevision: 1,
        codec: "h264",
        codecString: "avc1.640028",
        width: 1280,
        height: 720,
        contentRect: { x: 0, y: 0, width: 1280, height: 720 },
      });
    },
    tcpPaint() {
      const seq = ++tcpSeq;
      deliver(writeScreenFrame({ key: true, codec: "h264", sequence: seq, geometryRevision: 1, streamGeneration: tcpGen, captureMs: Date.now(), width: 1280, height: 720 }, new Uint8Array([1, 2, 3])).buffer);
      decoded({ timestamp: seq, close() {} });
      for (const cb of rafs.splice(0)) cb();
      deliver({ type: "frame-ready", ...stampScope, streamGeneration: tcpGen, frameSequence: seq, expiresAt: Date.now() + 60_000 });
      return seq;
    },
    async answerOffers() {
      for (const o of offers.splice(0)) o.resolve({ sdp: makeSdp("sendonly", o.mode), signature });
      await vi.advanceTimersByTimeAsync(250);
    },
    udpFrame(gen: number, nonce = peers.at(-1)!.nonce): number {
      const frameSequence = SCREEN_RTC_SEQUENCE_START + ++udpSeq;
      const rtpTimestamp = udpSeq * 3000;
      const frame: ScreenRtcFrame & { generation: string } = {
        type: "rtc-frame",
        ...stampScope,
        nonce,
        streamGeneration: gen,
        frameSequence,
        rtpTimestamp,
        captureMs: Date.now(),
      };
      deliver(frame);
      rVfc?.(performance.now(), {
        rtpTimestamp,
        presentationTime: 0,
        expectedDisplayTime: 0,
        mediaTime: 0,
        presentedFrames: udpSeq,
        width: 1280,
        height: 720,
      } as VideoFrameCallbackMetadata);
      return frameSequence;
    },
    udpReady(frameSequence: number, gen: number) {
      deliver({ type: "frame-ready", ...stampScope, streamGeneration: gen, frameSequence, expiresAt: Date.now() + 60_000 });
    },
    openDc(rec = peers.at(-1)!) {
      rec.dc!.readyState = "open";
      rec.dc!.onopen?.();
    },
  };
  return api;
}

it("TCP -> UDP upgrade during active control keeps control, fences held TCP inputs, and moves pointer moves to 8 ms DataChannel", async () => {
  const lab = await createLab({ holdOffer: true });
  lab.tcpStream(1);
  lab.tcpPaint();
  await vi.advanceTimersByTimeAsync(SCREEN_CONTROL_UPGRADE_WAIT_MS + 10);
  // Keep the TCP picture fresh past the 2 s frame-freshness window before clicking Start.
  lab.tcpPaint();

  // Start control on TCP while the initial UDP offer is still in flight.
  lab.viewer.control();
  expect(lab.posts("control")).toHaveLength(1);
  // In-flight UDP attempt is NOT closed by starting TCP control.
  expect(lab.requests.some(r => r.type === "close")).toBe(false);

  // Host grants TCP control in generation 2.
  const lease = leaseOf("L");
  lab.deliver({ type: "state", session, serverTime: Date.now(), streamGeneration: 2, controlPending: true });
  lab.tcpStream(2);
  lab.tcpPaint();
  lab.deliver({ type: "state", session: { ...session, state: "controlling" }, serverTime: Date.now(), streamGeneration: 2, lease });
  expect(lab.viewer.state).toMatchObject({ controlling: true, fresh: true, inputTransport: "tcp" });

  // Hold ShiftLeft and left mouse button on TCP.
  expect(lab.viewer.input({ kind: "key", code: "ShiftLeft", down: true })).toBe(true);
  expect(lab.viewer.input({ kind: "button", x: 0.3, y: 0.4, button: 0, down: true, clicks: 1 })).toBe(true);
  const tcpInputsBeforeUpgrade = lab.posts("input").length;
  expect(tcpInputsBeforeUpgrade).toBe(2);

  // Now the UDP attempt finishes and paints a stamped gen-2 frame while controlling!
  await lab.answerOffers();
  lab.openDc();
  const udpSeq = lab.udpFrame(2);

  // Input fence released held ShiftLeft and button 0 over TCP BEFORE switching to UDP.
  const fenceInputs = lab.posts("input").slice(tcpInputsBeforeUpgrade);
  expect(fenceInputs.map(m => m.event)).toEqual([
    { kind: "key", code: "ShiftLeft", down: false },
    { kind: "button", x: 0.3, y: 0.4, button: 0, down: false, clicks: 1 },
  ]);
  // Control NEVER dropped; zero release sent.
  expect(lab.posts("release")).toHaveLength(0);
  expect(lab.viewer.state).toMatchObject({ controlling: true, rtcVideoActive: true, inputTransport: "udp_datachannel" });

  // Host confirms the UDP frame -> fresh returns true and moves flow over 8 ms DataChannel!
  lab.udpReady(udpSeq, 2);
  expect(lab.viewer.state.fresh).toBe(true);

  const tcpInputsAfterFence = lab.posts("input").length;
  for (let t = 0; t <= 80; t += 2) {
    lab.viewer.input({ kind: "move", x: t / 80, y: 0.5 });
    await vi.advanceTimersByTimeAsync(2);
  }
  await vi.advanceTimersByTimeAsync(20);
  expect(lab.posts("input").length).toBe(tcpInputsAfterFence); // Zero moves stuck on TCP!
  const dcMoves = lab.dcMessages.filter(m => (m.event as { kind?: string }).kind === "move");
  expect(dcMoves.length).toBeGreaterThanOrEqual(9); // ~8 ms cadence over 80 ms
  expect(dcMoves[0]?.sequence).toBe(5); // Strictly continues monotonic sequence after TCP 1..4
  expect(dcMoves.every(m => m.leaseId === lease.id)).toBe(true);
  lab.viewer.dispose();
});

it("UDP -> TCP fallback and DataChannel close during active control hand input back to TCP WITHOUT dropping control", async () => {
  const lab = await createLab();
  lab.tcpStream(1);
  await vi.advanceTimersByTimeAsync(250);
  const firstUdp = lab.udpFrame(1);
  lab.openDc();
  lab.udpReady(firstUdp, 1);

  // Acquire control on UDP + DataChannel.
  lab.viewer.control();
  const lease = leaseOf("U");
  lab.deliver({ type: "state", session, serverTime: Date.now(), streamGeneration: 2, controlPending: true });
  const gen2Udp = lab.udpFrame(2);
  lab.udpReady(gen2Udp, 2);
  lab.deliver({ type: "state", session: { ...session, state: "controlling" }, serverTime: Date.now(), streamGeneration: 2, lease });
  expect(lab.viewer.state).toMatchObject({ controlling: true, rtcVideoActive: true, inputTransport: "udp_datachannel" });

  // Press ShiftLeft on DataChannel.
  expect(lab.viewer.input({ kind: "key", code: "ShiftLeft", down: true })).toBe(true);
  expect(lab.dcMessages).toHaveLength(1);

  // 1. DataChannel closes while UDP video stays active -> hands input back to TCP WITHOUT dropping control!
  const peer1 = lab.peers[0]!;
  peer1.dc!.readyState = "closed";
  peer1.dc!.onclose?.();
  expect(lab.posts("release")).toHaveLength(0);
  expect(lab.viewer.state).toMatchObject({ controlling: true, rtcVideoActive: true, inputTransport: "tcp" });
  expect(lab.viewer.input({ kind: "key", code: "KeyA", down: true })).toBe(true);
  expect(lab.posts("input").at(-1)).toMatchObject({
    leaseId: lease.id,
    sequence: 2,
    event: { kind: "key", code: "KeyA", down: true },
  });

  // 2. Now UDP video itself fails (DTLS failed) -> falls back to TCP WITHOUT dropping control!
  peer1.dtlsState = "failed";
  await vi.advanceTimersByTimeAsync(250);
  expect(lab.posts("release")).toHaveLength(0);
  expect(lab.viewer.state).toMatchObject({ controlling: true, rtcVideoActive: false, inputTransport: "tcp" });
  expect(lab.viewer.state.reason).toBeUndefined();

  // Host restarts TCP on generation 3 keeping the same lease.
  lab.deliver({ type: "state", session: { ...session, state: "controlling" }, serverTime: Date.now(), streamGeneration: 3, lease });
  lab.tcpStream(3);
  const tcpSeq = lab.tcpPaint();
  expect(lab.viewer.state).toMatchObject({ controlling: true, fresh: true, rtcVideoActive: false, inputTransport: "tcp" });

  // Input continues seamlessly over TCP against the confirmed generation-3 TCP frame.
  expect(lab.viewer.input({ kind: "key", code: "KeyB", down: true })).toBe(true);
  expect(lab.posts("input").at(-1)).toMatchObject({
    leaseId: lease.id,
    sequence: 3,
    frameSequence: tcpSeq,
    event: { kind: "key", code: "KeyB", down: true },
  });
  lab.viewer.dispose();
});

it("runs timer-driven UDP start and retries on a static screen with ZERO TCP frame paints (no manual refresh needed)", async () => {
  let lanAvailable = false;
  const lab = await createLab({ allowModes: mode => lanAvailable && mode === "lan" });

  // Stream metadata arrives, but ZERO TCP frames ever paint (static desktop).
  lab.tcpStream(1);
  await vi.advanceTimersByTimeAsync(50);
  const initialPrepares = lab.requests.filter(r => r.type === "prepare").length;
  expect(initialPrepares).toBeGreaterThanOrEqual(1);
  expect(lab.viewer.state.rtcVideoActive).toBeFalsy();

  // Make LAN UDP reachable without painting ANY TCP frame -> timer retry reaches UDP automatically!
  lanAvailable = true;
  await vi.advanceTimersByTimeAsync(5_500);
  expect(lab.peers.length).toBeGreaterThanOrEqual(1);
  const activePeer = lab.peers.at(-1)!;
  expect(activePeer.closed).toBe(false);
  const seq = lab.udpFrame(1, activePeer.nonce);
  lab.udpReady(seq, 1);
  expect(lab.viewer.state).toMatchObject({ rtcVideoActive: true, fresh: true });
  lab.viewer.dispose();
});

it("keeps UDP alive across a 2.5-minute static screen (zero new video frames) and still retires when DataChannel heartbeat goes dead", async () => {
  const lab = await createLab({ autoPong: true });
  lab.tcpStream(1);
  await vi.advanceTimersByTimeAsync(250);
  const seq1 = lab.udpFrame(1);
  lab.openDc();
  lab.udpReady(seq1, 1);
  expect(lab.viewer.state).toMatchObject({ rtcVideoActive: true, fresh: true });

  // Desktop stays completely static for 150 seconds (2.5 minutes): ZERO new video frames!
  await vi.advanceTimersByTimeAsync(150_000);
  expect(lab.peers[0]!.closed).toBe(false);
  expect(lab.viewer.state.rtcVideoActive).toBe(true);
  expect(lab.requests.some(r => r.type === "close")).toBe(false);

  // Activity resumes after 2.5 minutes: frame paints immediately on the SAME UDP peer!
  const seq2 = lab.udpFrame(1);
  lab.udpReady(seq2, 1);
  expect(lab.peers).toHaveLength(1);
  expect(lab.viewer.state.rtcVideoActive).toBe(true);

  // Contrast: if the peer stops answering DataChannel heartbeats while zero frames arrive,
  // receiver detects the dead transport and falls back cleanly within the heartbeat timeout.
  lab.setAutoPong(false);
  await vi.advanceTimersByTimeAsync(7_000);
  expect(lab.peers[0]!.closed).toBe(true);
  expect(lab.viewer.state.rtcVideoActive).toBe(false);
  lab.viewer.dispose();
});

it("recovers from a brief ICE disconnected blip via restartIce + bounded grace, and falls back only if disconnected past grace", async () => {
  const lab = await createLab();
  lab.tcpStream(1);
  await vi.advanceTimersByTimeAsync(250);
  const seq1 = lab.udpFrame(1);
  lab.udpReady(seq1, 1);
  const peerRec = lab.peers[0]!;
  expect(lab.viewer.state.rtcVideoActive).toBe(true);

  // Brief ICE disconnected blip (3 s < 5 s grace): calls restartIce, does NOT kill UDP.
  peerRec.peer.iceConnectionState = "disconnected";
  peerRec.peer.connectionState = "disconnected";
  peerRec.peer.oniceconnectionstatechange?.();
  expect(peerRec.peer.restartIce).toHaveBeenCalledTimes(1);

  await vi.advanceTimersByTimeAsync(SCREEN_RTC_ICE_DISCONNECTED_GRACE_MS - 1000);
  expect(peerRec.closed).toBe(false);
  expect(lab.viewer.state.rtcVideoActive).toBe(true);

  // ICE recovers within grace -> UDP stays alive indefinitely!
  peerRec.peer.iceConnectionState = "connected";
  peerRec.peer.connectionState = "connected";
  peerRec.peer.oniceconnectionstatechange?.();
  await vi.advanceTimersByTimeAsync(10_000);
  expect(peerRec.closed).toBe(false);
  expect(lab.viewer.state.rtcVideoActive).toBe(true);

  // Sustained ICE disconnected past grace (5 s) -> retires cleanly with "ice" and schedules retry.
  peerRec.peer.iceConnectionState = "disconnected";
  peerRec.peer.connectionState = "disconnected";
  peerRec.peer.oniceconnectionstatechange?.();
  expect(peerRec.peer.restartIce).toHaveBeenCalledTimes(2);
  await vi.advanceTimersByTimeAsync(SCREEN_RTC_ICE_DISCONNECTED_GRACE_MS + 50);
  expect(peerRec.closed).toBe(true);
  expect(lab.viewer.state.rtcVideoActive).toBe(false);
  expect(lab.viewer.state.rtcProgress).toBe("ice");
  lab.viewer.dispose();
});

it("applies route-aware non-zero jitter/playout targets and gives initial direct UDP connect a realistic budget past 1800 ms", async () => {
  expect(screenRtcPlayoutTargetMs("lan")).toBe(8);
  expect(screenRtcPlayoutTargetMs("tailscale")).toBe(16);
  expect(screenRtcPlayoutTargetMs("p2p")).toBe(20);
  expect(screenRtcPlayoutTargetMs("relay")).toBe(30);
  expect(SCREEN_RTC_DIRECT_PICTURE_WAIT_MS).toBeGreaterThanOrEqual(4000);
  expect(SCREEN_RTC_RELAY_PICTURE_WAIT_MS).toBeGreaterThanOrEqual(5000);

  const lab = await createLab({ allowModes: mode => mode === "tailscale" });
  lab.tcpStream(1);
  await vi.advanceTimersByTimeAsync(250);
  const peerRec = lab.peers[0]!;
  expect(peerRec.receiver.jitterBufferTarget).toBe(16);
  expect(peerRec.receiver.playoutDelayHint).toBeCloseTo(0.016, 6);

  // First picture arrives at 3000 ms (past the old premature 1800 ms cutoff): succeeds cleanly!
  await vi.advanceTimersByTimeAsync(2_750);
  expect(peerRec.closed).toBe(false);
  const seq = lab.udpFrame(1);
  lab.udpReady(seq, 1);
  expect(lab.viewer.state.rtcVideoActive).toBe(true);
  lab.viewer.dispose();

  // Relay mode applies 30 ms playout/jitter target (no 0 ms judder).
  const relayLab = await createLab({ allowModes: mode => mode === "relay", join: { rtcRelayFirst: true } });
  relayLab.tcpStream(1);
  await vi.advanceTimersByTimeAsync(250);
  expect(relayLab.peers.at(-1)?.mode).toBe("relay");
  expect(relayLab.peers.at(-1)?.receiver.jitterBufferTarget).toBe(30);
  expect(relayLab.peers.at(-1)?.receiver.playoutDelayHint).toBeCloseTo(0.03, 6);
  relayLab.viewer.dispose();
});
