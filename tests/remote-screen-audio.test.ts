import { createHash, randomUUID, sign } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { CAPABILITIES, SERVER_CAPABILITIES } from "../src/client-protocol/index.js";
import { deviceActionProofText } from "../src/client-protocol/device-actions.js";
import {
  REMOTE_SCREEN_AUDIO_CAPABILITY,
  screenConfigureText,
  type ScreenConfigure,
  type ScreenDesktop,
} from "../src/client-protocol/remote-screen.js";
import {
  SCREEN_RTC_AUDIO_FEATURE,
  SCREEN_RTC_FEATURE,
  SCREEN_RTC_INPUT_FEATURE,
  SCREEN_RTC_SEQUENCE_START,
  screenRtcAudioDirection,
  screenRtcHasAudio,
  screenRtcOfferText,
  screenRtcSdpSchema,
} from "../src/client-protocol/screen-rtc.js";
import { deviceProof, hashSecret } from "../src/hub/auth.js";
import { HubRemoteScreen, type ScreenControlSink, type ScreenMediaSink } from "../src/hub/remote-screen.js";
import { HubServer } from "../src/hub/server.js";
import { deviceFields, enrollTrusted, loginFor, testDevice } from "./helpers/pairing-invite.js";

const fp = Array(32).fill("aa").join(":");
const desktop: ScreenDesktop = {
  desktopId: "desktop_audio",
  instanceId: "inst_audio",
  loginSession: "cgs-1",
  platform: "macos",
  capture: "granted",
  accessibility: true,
  locked: false,
  displays: [{ id: "1", nativeId: "1", name: "Main", revision: 1, x: 0, y: 0, width: 1280, height: 720, scale: 1, rotation: 0 }],
};

const channel = () => {
  const messages: any[] = [];
  return {
    messages,
    closed: "",
    send(v: unknown) { messages.push(v); return true; },
    configure(v: unknown) { messages.push(v); return true; },
    close(reason: string) { this.closed = reason; },
  } as ScreenControlSink & ScreenMediaSink & { messages: any[]; closed: string };
};

describe("Remote screen optional audio protocol & Hub negotiation (#761)", () => {
  let dir: string;
  let hub: HubServer;
  let screen: HubRemoteScreen;
  let owner: ReturnType<typeof testDevice>;
  let viewer: ReturnType<typeof testDevice>;
  let local: Awaited<ReturnType<typeof loginFor>>;
  let remote: Awaited<ReturnType<typeof loginFor>>;
  let clock = 1_800_000_000_000;

  beforeEach(async () => {
    clock = Date.now();
    dir = mkdtempSync(path.join(tmpdir(), "taro-screen-audio-hub-"));
    hub = await HubServer.start({ stateDir: dir });
    owner = testDevice("owner_audio");
    viewer = testDevice("viewer_audio");
    await hub.enrollLocalController(deviceFields(owner));
    local = await loginFor(hub.auth, owner);
    await enrollTrusted(hub.auth, viewer);
    remote = await loginFor(hub.auth, viewer);
    screen = new HubRemoteScreen(hub.store, hub.auth, () => clock, () => clock);
  });

  afterEach(async () => {
    screen.dispose();
    await hub.close();
    rmSync(dir, { recursive: true, force: true });
  });

  async function configure(partial: Partial<ScreenConfigure>, viewerOpts: { audio?: boolean; udpStatus?: boolean } = { audio: true, udpStatus: true }) {
    const status = await screen.status(local.session, { windows: true, udpStatus: true, audio: true });
    const command: ScreenConfigure = {
      operation: "screen.configure",
      expectedRevision: status.policy!.revision,
      enabled: true,
      grants: [{ deviceId: viewer.deviceId, publicKey: viewer.publicKey, permission: "control" }],
      requestId: randomUUID(),
      ...partial,
    };
    const stmt = await hub.auth.prepareDeviceAction({ operation: "screen-grant", target: hashSecret(screenConfigureText(command)) }, local.token, local.session);
    const proof = { nonce: stmt.nonce, signature: sign(null, Buffer.from(deviceActionProofText(stmt)), owner.privateKey).toString("base64") };
    return screen.configure(local.session, command, proof, viewerOpts);
  }

  it("advertises desktop.screen.audio.v1 in SERVER_CAPABILITIES only and preserves legacy screenConfigureText", () => {
    expect(SERVER_CAPABILITIES).toContain(REMOTE_SCREEN_AUDIO_CAPABILITY);
    expect(CAPABILITIES).not.toContain(REMOTE_SCREEN_AUDIO_CAPABILITY);

    const legacy: ScreenConfigure = { operation: "screen.configure", expectedRevision: 0, enabled: true, grants: [], requestId: "req_1" };
    expect(JSON.parse(screenConfigureText(legacy))).toEqual(["tarobot/screen-configure/v1", 0, true, [], "req_1"]);

    const withUdp: ScreenConfigure = { ...legacy, udpBoost: true };
    expect(JSON.parse(screenConfigureText(withUdp))).toEqual(["tarobot/screen-configure/v1", 0, true, [], "req_1", true]);

    const withAudioOnly: ScreenConfigure = { ...legacy, allowAudio: true };
    expect(JSON.parse(screenConfigureText(withAudioOnly))).toEqual(["tarobot/screen-configure/v1", 0, true, [], "req_1", { allowAudio: true }]);
    expect(screenConfigureText(withAudioOnly)).not.toEqual(screenConfigureText(withUdp));

    const withAll: ScreenConfigure = { ...legacy, udpBoost: true, allowAudio: true, muteLocalOnAudioShare: true };
    expect(JSON.parse(screenConfigureText(withAll))).toEqual(["tarobot/screen-configure/v1", 0, true, [], "req_1", true, { allowAudio: true, muteLocalOnAudioShare: true }]);
  });

  it("validates audio SDP structure and directions strictly", () => {
    const validOffer = [
      "v=0",
      "m=video 9 UDP/TLS/RTP/SAVPF 96", "a=recvonly", `a=fingerprint:sha-256 ${fp}`, "a=candidate:1 1 udp 1 127.0.0.1 9999 typ host",
      "m=audio 9 UDP/TLS/RTP/SAVPF 111", "a=recvonly", `a=fingerprint:sha-256 ${fp}`,
      "m=application 9 UDP/DTLS/SCTP webrtc-datachannel", `a=fingerprint:sha-256 ${fp}`,
    ].join("\n");
    expect(screenRtcSdpSchema.safeParse(validOffer).success).toBe(true);
    expect(screenRtcHasAudio(validOffer)).toBe(true);
    expect(screenRtcAudioDirection(validOffer, ["recvonly"])).toBe(true);
    expect(screenRtcAudioDirection(validOffer, ["sendonly"])).toBe(false);

    const badOrder = [
      "v=0",
      "m=audio 9 UDP/TLS/RTP/SAVPF 111", "a=recvonly", `a=fingerprint:sha-256 ${fp}`,
      "m=video 9 UDP/TLS/RTP/SAVPF 96", "a=recvonly", `a=fingerprint:sha-256 ${fp}`,
    ].join("\n");
    expect(screenRtcSdpSchema.safeParse(badOrder).success).toBe(false);
  });

  it("defaults allowAudio/muteLocal OFF, hides audio fields from legacy clients, and refuses audio SDP/toggles when Host permission is OFF", async () => {
    const sink = channel(), { ticket } = screen.serviceTicket(desktop.desktopId);
    screen.registerService(ticket, desktop, sink, [SCREEN_RTC_FEATURE, SCREEN_RTC_AUDIO_FEATURE]);

    await configure({ udpBoost: true });

    // Legacy client without includeAudio=1 sees neither audioStatus nor allowAudio/muteLocalOnAudioShare.
    const legacyStatus = await screen.status(local.session, { windows: true, udpStatus: true });
    expect(legacyStatus.audioStatus).toBeUndefined();
    expect("allowAudio" in (legacyStatus.policy ?? {})).toBe(false);
    expect("muteLocalOnAudioShare" in (legacyStatus.policy ?? {})).toBe(false);

    // Modern client with includeAudio=1 sees allowAudio default OFF and targetSupported true.
    const modernStatus = await screen.status(local.session, { windows: true, udpStatus: true, audio: true });
    expect(modernStatus.audioStatus).toEqual({ allowed: false, targetSupported: true, muteLocal: false, muteLocalSupported: true });
    const viewerStatus = await screen.status(remote.session, { windows: true, udpStatus: true, audio: true });
    expect(viewerStatus.audioStatus).toEqual({ allowed: false, targetSupported: true });

    // Open session while allowAudio is OFF -> join.rtcAudio is omitted.
    const join = await screen.open(remote.session, { desktopId: desktop.desktopId, displayId: "1", displayRevision: 1, requestId: randomUUID(), codecs: ["vp8"] }, { rtc: true, rtcAudio: true });
    expect(join.rtc).toBe(true);
    expect(join.rtcAudio).toBeUndefined();
    await screen.attachViewer(join.controlTicket, "control", channel());
    await screen.attachViewer(join.mediaTicket, "media", channel());

    // Viewer offering m=audio when allowAudio is OFF is rejected.
    const prep = await screen.rtcRequest(remote.session, { type: "prepare", sessionId: join.session.id, generation: join.session.generation, mode: "lan" }) as { nonce: string };
    const audioOffer = [
      "v=0",
      "m=video 9 UDP/TLS/RTP/SAVPF 96", "a=recvonly", `a=fingerprint:sha-256 ${fp}`, "a=candidate:1 1 udp 1 127.0.0.1 9999 typ host",
      "m=audio 9 UDP/TLS/RTP/SAVPF 111", "a=recvonly", `a=fingerprint:sha-256 ${fp}`,
    ].join("\n");
    const proof = sign(null, deviceProof(viewer.deviceId, prep.nonce, createHash("sha256").update(screenRtcOfferText({ sessionId: join.session.id, generation: join.session.generation, deviceId: viewer.deviceId, nonce: prep.nonce, mode: "lan", sdp: audioOffer })).digest("base64url")), viewer.privateKey).toString("base64");
    await expect(screen.rtcRequest(remote.session, { type: "offer", sessionId: join.session.id, generation: join.session.generation, nonce: prep.nonce, sdp: audioOffer, signature: proof })).rejects.toThrow("screen_rtc_description_invalid");

    // Viewer audio toggle returns screen_audio_not_allowed and never sends audio command to target.
    const toggle = await screen.rtcRequest(remote.session, { type: "audio", sessionId: join.session.id, generation: join.session.generation, enabled: true });
    expect(toggle).toEqual({ allowed: false, active: false, reason: "screen_audio_not_allowed" });
    expect(sink.messages.some(m => m.type === "audio")).toBe(false);
  });

  it("negotiates WebRTC audio when Host allows it, tracks activeSessionIds, updates muteLocal live, and revokes immediately when turned OFF", async () => {
    const sink = channel(), { ticket } = screen.serviceTicket(desktop.desktopId);
    let nextAnswer: string | undefined;
    const origSend = sink.send.bind(sink);
    sink.send = (v: any) => {
      origSend(v);
      if (v?.type === "rtc-offer" && nextAnswer) {
        const answer = nextAnswer;
        nextAnswer = undefined;
        queueMicrotask(() => screen.rtcAnswer(epoch, v.sessionId, v.nonce, answer));
      } else if (v?.type === "audio") {
        queueMicrotask(() => screen.serviceAudioState(epoch, v.sessionId, v.enabled === true));
      }
      return true;
    };
    const { epoch } = screen.registerService(ticket, desktop, sink, [SCREEN_RTC_FEATURE, SCREEN_RTC_INPUT_FEATURE, SCREEN_RTC_AUDIO_FEATURE]);

    await configure({ udpBoost: true, allowAudio: true, muteLocalOnAudioShare: false });

    const join = await screen.open(remote.session, { desktopId: desktop.desktopId, displayId: "1", displayRevision: 1, requestId: randomUUID(), codecs: ["vp8"] }, { rtc: true, rtcInput: true, rtcAudio: true });
    expect(join.rtc).toBe(true);
    expect(join.rtcAudio).toBe(true);
    await screen.attachViewer(join.controlTicket, "control", channel());
    await screen.attachViewer(join.mediaTicket, "media", channel());

    // Before UDP is active, enabling audio returns screen_audio_udp_required.
    expect(await screen.rtcRequest(remote.session, { type: "audio", sessionId: join.session.id, generation: join.session.generation, enabled: true }))
      .toEqual({ allowed: true, active: false, reason: "screen_audio_udp_required" });

    // Establish UDP with video + audio + datachannel.
    const prep = await screen.rtcRequest(remote.session, { type: "prepare", sessionId: join.session.id, generation: join.session.generation, mode: "lan" }) as { nonce: string };
    const offer = [
      "v=0",
      "m=video 9 UDP/TLS/RTP/SAVPF 96", "a=recvonly", `a=fingerprint:sha-256 ${fp}`, "a=candidate:1 1 udp 1 127.0.0.1 9999 typ host",
      "m=audio 9 UDP/TLS/RTP/SAVPF 111", "a=recvonly", `a=fingerprint:sha-256 ${fp}`,
      "m=application 9 UDP/DTLS/SCTP webrtc-datachannel", `a=fingerprint:sha-256 ${fp}`,
    ].join("\n");
    const answer = [
      "v=0",
      "m=video 9 UDP/TLS/RTP/SAVPF 96", "a=sendonly", `a=fingerprint:sha-256 ${fp}`, "a=candidate:1 1 udp 1 127.0.0.1 9998 typ host",
      "m=audio 9 UDP/TLS/RTP/SAVPF 111", "a=sendonly", `a=fingerprint:sha-256 ${fp}`,
      "m=application 9 UDP/DTLS/SCTP webrtc-datachannel", `a=fingerprint:sha-256 ${fp}`,
    ].join("\n");
    nextAnswer = answer;
    const proof = sign(null, deviceProof(viewer.deviceId, prep.nonce, createHash("sha256").update(screenRtcOfferText({ sessionId: join.session.id, generation: join.session.generation, deviceId: viewer.deviceId, nonce: prep.nonce, mode: "lan", sdp: offer })).digest("base64url")), viewer.privateKey).toString("base64");
    await screen.rtcRequest(remote.session, { type: "offer", sessionId: join.session.id, generation: join.session.generation, nonce: prep.nonce, sdp: offer, signature: proof });
    expect(sink.messages.findLast(m => m.type === "rtc-offer")?.audioAllowed).toBe(true);

    // Activate UDP via confirmed RTC frame.
    const seq = SCREEN_RTC_SEQUENCE_START;
    screen.rtcFrame(epoch, { type: "rtc-frame", sessionId: join.session.id, nonce: prep.nonce, streamGeneration: 1, frameSequence: seq, rtpTimestamp: 100, captureMs: clock });
    screen.viewerCommand(join.session.id, { type: "ack", sessionId: join.session.id, generation: join.session.generation, frameSequence: seq });
    screen.serviceFrameConfirmed(epoch, join.session.id, seq, clock, 1);

    // Enable audio -> succeeds and exposes activeSessionIds in status.
    const onRes = await screen.rtcRequest(remote.session, { type: "audio", sessionId: join.session.id, generation: join.session.generation, enabled: true });
    expect(onRes).toEqual({ allowed: true, active: true });
    expect(sink.messages.findLast(m => m.type === "audio")).toEqual({ type: "audio", sessionId: join.session.id, enabled: true, muteLocal: false });
    const statusOn = await screen.status(local.session, { windows: true, udpStatus: true, audio: true });
    expect(statusOn.audioStatus?.activeSessionIds).toEqual([join.session.id]);

    // Toggle muteLocalOnAudioShare while audio is active -> forwards updated muteLocal: true immediately.
    await configure({ udpBoost: true, allowAudio: true, muteLocalOnAudioShare: true });
    expect(sink.messages.findLast(m => m.type === "audio")).toEqual({ type: "audio", sessionId: join.session.id, enabled: true, muteLocal: true });

    // Host turns allowAudio OFF -> immediately sends enabled: false to target and clears activeSessionIds.
    await configure({ udpBoost: true, allowAudio: false, muteLocalOnAudioShare: true });
    expect(sink.messages.findLast(m => m.type === "audio")).toEqual({ type: "audio", sessionId: join.session.id, enabled: false, muteLocal: false });
    const statusOff = await screen.status(local.session, { windows: true, udpStatus: true, audio: true });
    expect(statusOff.audioStatus?.allowed).toBe(false);
    expect(statusOff.audioStatus?.activeSessionIds).toBeUndefined();
  });

  it("reports targetSupported: false and screen_audio_unsupported when target lacks SCREEN_RTC_AUDIO_FEATURE", async () => {
    const sink = channel(), { ticket } = screen.serviceTicket(desktop.desktopId);
    screen.registerService(ticket, desktop, sink, [SCREEN_RTC_FEATURE]);
    await configure({ udpBoost: true, allowAudio: true });

    const status = await screen.status(remote.session, { windows: true, udpStatus: true, audio: true });
    expect(status.audioStatus).toEqual({ allowed: true, targetSupported: false });

    const join = await screen.open(remote.session, { desktopId: desktop.desktopId, displayId: "1", displayRevision: 1, requestId: randomUUID(), codecs: ["vp8"] }, { rtc: true, rtcAudio: true });
    expect(join.rtcAudio).toBeUndefined();
    await screen.attachViewer(join.controlTicket, "control", channel());
    await screen.attachViewer(join.mediaTicket, "media", channel());
    expect(await screen.rtcRequest(remote.session, { type: "audio", sessionId: join.session.id, generation: join.session.generation, enabled: true }))
      .toEqual({ allowed: false, active: false, reason: "screen_audio_unsupported" });
  });
});
