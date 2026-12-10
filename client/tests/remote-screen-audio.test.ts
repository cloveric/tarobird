import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ScreenJoin } from "../../src/client-protocol/remote-screen.js";
import { SCREEN_RTC_SEQUENCE_START, type ScreenRtcFrame } from "../../src/client-protocol/screen-rtc.js";
import { setLocale } from "../src/i18n.js";
import {
  DEFAULT_SCREEN_AUDIO_PREF,
  readScreenAudioPref,
  resolveScreenAudioAvailability,
  screenAudioReasonLabel,
  writeScreenAudioPref,
} from "../src/screen-audio-prefs.js";
import { ScreenRtcReceiver } from "../src/screen-rtc-receiver.js";

function memoryStorage() {
  const map = new Map<string, string>();
  return {
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => { map.set(key, value); },
  };
}

describe("remote screen audio preferences & localized availability reasons", () => {
  afterEach(() => { setLocale("zh"); });

  it("defaults OFF and persists enabled/muted/volume independently per Host", () => {
    const store = memoryStorage();
    expect(readScreenAudioPref("host-a", store)).toEqual(DEFAULT_SCREEN_AUDIO_PREF);
    expect(readScreenAudioPref("host-a", store).enabled).toBe(false);

    writeScreenAudioPref("host-a", { enabled: true, volume: 0.65 }, store);
    writeScreenAudioPref("host-b", { enabled: false, muted: true, volume: 1.8 }, store);

    expect(readScreenAudioPref("host-a", store)).toEqual({ enabled: true, muted: false, volume: 0.65 });
    expect(readScreenAudioPref("host-b", store)).toEqual({ enabled: false, muted: true, volume: 1 });
    expect(readScreenAudioPref("host-c", store)).toEqual(DEFAULT_SCREEN_AUDIO_PREF);
  });

  it("handles corrupt or throwing storage gracefully without failing", () => {
    const broken = { getItem: () => "{not-json", setItem: () => { throw new Error("quota"); } };
    expect(readScreenAudioPref("host-a", broken)).toEqual(DEFAULT_SCREEN_AUDIO_PREF);
    expect(writeScreenAudioPref("host-a", { enabled: true, volume: -5 }, broken)).toEqual({ enabled: true, muted: false, volume: 0 });
  });

  it("classifies unavailable reasons accurately and localizes in zh / en / ja", () => {
    expect(resolveScreenAudioAvailability({
      hostAudioAvailable: false, udpEnabled: true, connected: false, udpConnected: false,
    })).toEqual({ available: false, reasonCode: "host_outdated" });

    expect(resolveScreenAudioAvailability({
      hostAudioAvailable: true, audioStatus: { allowed: true, targetSupported: false }, desktopOnline: true,
      udpEnabled: true, connected: false, udpConnected: false,
    })).toEqual({ available: false, reasonCode: "target_unsupported" });

    expect(resolveScreenAudioAvailability({
      hostAudioAvailable: true, audioStatus: { allowed: false, targetSupported: true }, desktopOnline: true,
      udpEnabled: true, connected: false, udpConnected: false,
    })).toEqual({ available: false, reasonCode: "host_disabled" });

    // TCP transport (UDP disabled OR UDP fell back to TCP).
    expect(resolveScreenAudioAvailability({
      hostAudioAvailable: true, audioStatus: { allowed: true, targetSupported: true }, desktopOnline: true,
      udpEnabled: false, connected: true, udpConnected: false, rtcProgress: "not_negotiated",
    })).toEqual({ available: false, reasonCode: "udp_required" });

    expect(resolveScreenAudioAvailability({
      hostAudioAvailable: true, audioStatus: { allowed: true, targetSupported: true }, desktopOnline: true,
      udpEnabled: true, connected: true, udpConnected: false, rtcProgress: "ice",
    })).toEqual({ available: false, reasonCode: "udp_required" });

    // Available when Host allows sound and UDP is enabled/connected.
    expect(resolveScreenAudioAvailability({
      hostAudioAvailable: true, audioStatus: { allowed: true, targetSupported: true }, desktopOnline: true,
      udpEnabled: true, connected: true, udpConnected: true, rtcProgress: "trying",
    })).toEqual({ available: true });

    // Localized reason strings across zh, en, ja.
    setLocale("zh");
    expect(screenAudioReasonLabel("udp_required")).toBe("声音仅在 UDP 下可用");
    expect(screenAudioReasonLabel("host_disabled")).toBe("被控电脑未允许共享声音");
    setLocale("en");
    expect(screenAudioReasonLabel("udp_required")).toBe("Sound is only available over UDP");
    expect(screenAudioReasonLabel("host_disabled")).toBe("Controlled computer hasn't allowed sound sharing");
    setLocale("ja");
    expect(screenAudioReasonLabel("udp_required")).toBe("音声は UDP 接続時のみ利用できます");
    expect(screenAudioReasonLabel("host_disabled")).toBe("操作対象コンピューターで音声共有が許可されていません");
  });
});

describe("ScreenRtcReceiver audio track lifecycle & background/visibility safety", () => {
  const session: ScreenJoin["session"] = {
    id: "screen_audio_rx", generation: "gen_audio_rx", desktopId: "desktop_1", deviceId: "viewer_1",
    deviceName: "Phone", state: "viewing", controlAllowed: false, createdAt: 1,
    display: { id: "1", nativeId: "1", name: "Main", revision: 1, x: 0, y: 0, width: 1280, height: 720, scale: 1, rotation: 0 },
  };
  const join: ScreenJoin = {
    session, controlTicket: "c".repeat(43), mediaTicket: "m".repeat(43), expiresAt: 10_000, serverTime: 1, rtc: true, rtcAudio: true,
  };
  const nonce = "a".repeat(43);
  const signature = "A".repeat(86) + "==";
  const fp = Array(32).fill("00").join(":");
  const offerSdp = [
    "v=0",
    "m=video 9 UDP/TLS/RTP/SAVPF 96", "a=recvonly", `a=fingerprint:sha-256 ${fp}`, "a=candidate:1 1 udp 1 127.0.0.1 5555 typ host",
    "m=audio 9 UDP/TLS/RTP/SAVPF 111", "a=recvonly", `a=fingerprint:sha-256 ${fp}`,
  ].join("\n");
  const answerSdp = [
    "v=0",
    "m=video 9 UDP/TLS/RTP/SAVPF 96", "a=sendonly", `a=fingerprint:sha-256 ${fp}`, "a=candidate:1 1 udp 1 127.0.0.1 5556 typ host",
    "m=audio 9 UDP/TLS/RTP/SAVPF 111", "a=sendonly", `a=fingerprint:sha-256 ${fp}`,
  ].join("\n");

  beforeEach(() => vi.useFakeTimers({ toFake: ["setInterval", "clearInterval", "setTimeout", "clearTimeout", "performance"] }));
  afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

  function setup(audioEnabled = false) {
    let videoCallback!: VideoFrameRequestCallback;
    const video = {
      style: {}, srcObject: null, muted: true, playsInline: true, autoplay: true,
      setAttribute: vi.fn(), remove: vi.fn(), play: vi.fn(async () => {}),
      requestVideoFrameCallback: vi.fn((cb: VideoFrameRequestCallback) => { videoCallback = cb; return 1; }),
      cancelVideoFrameCallback: vi.fn(),
    };
    const audioEl = {
      autoplay: false, muted: true, volume: 1, srcObject: null as unknown,
      play: vi.fn(async () => {}), pause: vi.fn(), remove: vi.fn(), setAttribute: vi.fn(),
    };
    const transceivers: Array<{ kind: string; setCodecPreferences: ReturnType<typeof vi.fn> }> = [];
    const peer = {
      iceGatheringState: "complete",
      connectionState: "connected",
      localDescription: undefined as RTCSessionDescriptionInit | undefined,
      ontrack: null as ((event: { track: MediaStreamTrack; receiver?: unknown }) => void) | null,
      addTransceiver: vi.fn((kind: string) => {
        const tx = { kind, setCodecPreferences: vi.fn() };
        transceivers.push(tx);
        return tx;
      }),
      createOffer: async () => ({ type: "offer", sdp: offerSdp }),
      setLocalDescription: async (desc: RTCSessionDescriptionInit) => { peer.localDescription = desc; },
      setRemoteDescription: vi.fn(async () => {}),
      close: vi.fn(),
      getStats: async () => new Map<string, Record<string, string | number>>([
        ["video", { type: "inbound-rtp", kind: "video", transportId: "t", codecId: "c", bytesReceived: 100, framesDropped: 0 }],
        ["t", { dtlsState: "connected", selectedCandidatePairId: "p" }],
        ["p", { localCandidateId: "l", remoteCandidateId: "r" }],
        ["l", { protocol: "udp", candidateType: "host", address: "127.0.0.1" }],
        ["r", { protocol: "udp", candidateType: "host", address: "127.0.0.1" }],
        ["c", { mimeType: "video/VP8" }],
      ]),
    };
    vi.stubGlobal("RTCPeerConnection", function () { return peer; });
    vi.stubGlobal("RTCRtpReceiver", { getCapabilities: (kind: string) => ({ codecs: kind === "audio" ? [{ mimeType: "audio/opus" }] : [{ mimeType: "video/VP8" }] }) });
    vi.stubGlobal("MediaStream", class { tracks: unknown[]; constructor(tracks: unknown[] = []) { this.tracks = tracks; } getAudioTracks() { return this.tracks; } });
    vi.stubGlobal("document", { body: { append: vi.fn() }, createElement: () => video });

    const audioStates: Array<{ allowed: boolean; active: boolean; reason?: string }> = [];
    const requests: Array<Record<string, unknown>> = [];
    const request = vi.fn(async (body: Record<string, unknown>) => {
      requests.push(body);
      if (body.type === "prepare") return { nonce, mode: body.mode };
      if (body.type === "offer") return { sdp: answerSdp, signature };
      if (body.type === "audio") return { allowed: true, active: body.enabled === true };
      if (body.type === "close") return { ok: true };
      throw new Error("unexpected");
    });

    const receiver = new ScreenRtcReceiver(
      join,
      { request, signOffer: async () => signature, verifyAnswer: () => true },
      vi.fn(), vi.fn(), vi.fn(), vi.fn(), vi.fn(),
      {
        videoElement: video as unknown as HTMLVideoElement,
        audioElement: audioEl as unknown as HTMLAudioElement,
        audioEnabled,
        audioMuted: false,
        audioVolume: 0.75,
        onAudioState: s => audioStates.push(s),
      },
    );

    const paintFirstFrame = async () => {
      void receiver.start();
      await vi.advanceTimersByTimeAsync(10);
      peer.ontrack?.({ track: { kind: "video" } as MediaStreamTrack });
      peer.ontrack?.({ track: { kind: "audio" } as MediaStreamTrack });
      await vi.advanceTimersByTimeAsync(10);
      const stamp: ScreenRtcFrame = {
        type: "rtc-frame", sessionId: session.id, nonce,
        streamGeneration: 1, frameSequence: SCREEN_RTC_SEQUENCE_START, rtpTimestamp: 42, captureMs: 1,
      };
      receiver.receive(stamp);
      videoCallback(performance.now(), { rtpTimestamp: 42, presentationTime: 0, expectedDisplayTime: 0, mediaTime: 0, presentedFrames: 1, width: 1280, height: 720 } as VideoFrameCallbackMetadata);
      await vi.advanceTimersByTimeAsync(10);
    };

    return { receiver, peer, audioEl, transceivers, requests, audioStates, paintFirstFrame };
  }

  it("never attaches or plays audio when viewer toggle is OFF, plays on toggle ON, and stops immediately when hidden/backgrounded or on fallback", async () => {
    const f = setup(false);
    await f.paintFirstFrame();

    // Negotiated Opus audio transceiver, but ZERO audio requested or played while toggle is OFF!
    expect(f.transceivers.some(t => t.kind === "audio")).toBe(true);
    expect(f.requests.some(r => r.type === "audio")).toBe(false);
    expect(f.audioEl.srcObject).toBeNull();
    expect(f.audioEl.play).not.toHaveBeenCalled();

    // Toggle ON -> sends { type: "audio", enabled: true }, attaches track, applies volume 0.75, plays!
    const res = await f.receiver.setAudioEnabled(true);
    expect(res).toEqual({ allowed: true, active: true });
    expect(f.audioEl.srcObject).not.toBeNull();
    expect(f.audioEl.muted).toBe(false);
    expect(f.audioEl.volume).toBe(0.75);
    expect(f.audioEl.play).toHaveBeenCalled();

    // Volume & mute changes apply live.
    f.receiver.setAudioOutput({ muted: true, volume: 0.4 });
    expect(f.audioEl.muted).toBe(true);
    expect(f.audioEl.volume).toBe(0.4);
    f.receiver.setAudioOutput({ muted: false });
    expect(f.audioEl.muted).toBe(false);

    // Panel hidden / phone backgrounded -> immediately pauses, mutes, detaches srcObject, and stops remote audio capture!
    f.receiver.setAudioOutput({ visible: false });
    await vi.advanceTimersByTimeAsync(10);
    expect(f.audioEl.pause).toHaveBeenCalled();
    expect(f.audioEl.muted).toBe(true);
    expect(f.audioEl.srcObject).toBeNull();
    expect(f.requests.filter(r => r.type === "audio").at(-1)).toMatchObject({ type: "audio", enabled: false });

    // Clean stop leaves no stray audio.
    f.receiver.stop();
    expect(f.audioEl.srcObject).toBeNull();
  });

  it("stops and detaches audio immediately on UDP fallback to TCP", async () => {
    const f = setup(true);
    await f.paintFirstFrame();
    expect(f.audioEl.srcObject).not.toBeNull();
    expect(f.audioStates.at(-1)).toMatchObject({ allowed: true, active: true });

    f.receiver.fallback("media");
    await vi.advanceTimersByTimeAsync(10);
    expect(f.audioEl.pause).toHaveBeenCalled();
    expect(f.audioEl.muted).toBe(true);
    expect(f.audioEl.srcObject).toBeNull();
    expect(f.audioStates.at(-1)).toMatchObject({ active: false });
    f.receiver.stop();
  });
});
