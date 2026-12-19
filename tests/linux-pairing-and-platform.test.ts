import { afterEach, describe, expect, it, vi } from "vitest";
// Client packages resolve from client/node_modules, not the repository root.
import { Capacitor } from "../client/node_modules/@capacitor/core";
import { generateKeyPairSync, randomBytes } from "node:crypto";
import { pairingLink, parsePairingLink } from "../client/src/pairing-link.js";
import { flushDeferredPairingLink, navigateDeepLink, PAIRING_LINK_EVENT, type PairingLinkDetail } from "../client/src/native.js";
import { pairingSchema } from "../src/client-protocol/index.js";
import { pairRequestSchema } from "../src/client-protocol/pairing-invites.js";
import { networkDeviceSchema, networkEnrollmentSchema, networkPublishedEnrollmentSchema } from "../src/client-protocol/private-network.js";
import { RELEASED_DEVICE_PLATFORMS, wireDevicePlatform } from "../src/client-protocol/device-platform.js";
import { z } from "zod";
import { linuxSecretServiceMessage } from "../client/src/connection-verification.js";
import { setLocale } from "../client/src/i18n.js";

const key = generateKeyPairSync("ed25519").publicKey.export({ type: "spki", format: "der" }).toString("base64");
const base = { v: 1 as const, kind: "connect" as const, hubPublicKey: key, routes: [{ name: "Direct" as const, url: "https://100.64.0.1:8788" }] };
const invite = randomBytes(32).toString("base64url");
const requestId = randomBytes(32).toString("base64url");

describe("Linux desktop pairing and protocol platform support", () => {
  const originalWindow = globalThis.window;
  afterEach(() => {
    if (originalWindow === undefined) delete (globalThis as { window?: Window }).window;
    else globalThis.window = originalWindow;
  });

  const linuxDesktop = (target: EventTarget) => Object.assign(target, {
    tarobotDesktop: { version: 1, engine: "electron", platform: "linux", invoke: async () => undefined, openSocket: async () => undefined, on: () => () => undefined },
  });

  it("keeps the shared pairing-link parser on tarocub:// only", () => {
    const link = pairingLink({ ...base, invite });
    expect(parsePairingLink(link)).toEqual({ ...base, invite });
    expect(() => parsePairingLink(link.replace(/^tarocub:/, "tarobird:"))).toThrow();
  });

  it("routes tarobird://pair and tarocub://pair deep links on Linux with deferred delivery before mount", () => {
    const target = linuxDesktop(new EventTarget());
    globalThis.window = target as unknown as Window;
    const tarocubLink = pairingLink({ ...base, invite });
    const tarobirdLink = tarocubLink.replace(/^tarocub:/, "tarobird:");

    // Invalid pair payload is rejected without firing an event.
    const received: PairingLinkDetail[] = [];
    const listener = (event: Event) => {
      received.push((event as CustomEvent<PairingLinkDetail>).detail);
      event.preventDefault();
    };

    // Unhandled before listener mounts -> deferred until flushDeferredPairingLink().
    expect(navigateDeepLink(tarobirdLink)).toBe(false);
    target.addEventListener(PAIRING_LINK_EVENT, listener);
    expect(flushDeferredPairingLink()).toBe(true);
    expect(flushDeferredPairingLink()).toBe(false);
    expect(received).toEqual([{ payload: { ...base, invite }, raw: tarobirdLink }]);

    // Live tarocub://pair delivery is handled immediately.
    expect(navigateDeepLink(tarocubLink)).toBe(true);
    expect(received).toEqual([
      { payload: { ...base, invite }, raw: tarobirdLink },
      { payload: { ...base, invite }, raw: tarocubLink },
    ]);

    // Malformed pair URLs are ignored.
    expect(navigateDeepLink("tarobird://pair?data=not-json")).toBe(false);
    expect(received).toHaveLength(2);
    target.removeEventListener(PAIRING_LINK_EVENT, listener);
  });

  it("opens tarocub://pair on an iPhone, where the system camera reads the QR code, but not tarobird://", () => {
    const target = new EventTarget(), tarocubLink = pairingLink({ ...base, invite }), received: PairingLinkDetail[] = [];
    globalThis.window = target as unknown as Window;
    target.addEventListener(PAIRING_LINK_EVENT, event => { received.push((event as CustomEvent<PairingLinkDetail>).detail); event.preventDefault(); });
    const platform = vi.spyOn(Capacitor, "getPlatform").mockReturnValue("ios");
    try {
      expect(navigateDeepLink(tarocubLink)).toBe(true);
      expect(received).toEqual([{ payload: { ...base, invite }, raw: tarocubLink }]);
      expect(navigateDeepLink(tarocubLink.replace(/^tarocub:/, "tarobird:"))).toBe(false);
      expect(navigateDeepLink("tarocub://pair?data=not-json")).toBe(false);
      platform.mockReturnValue("android");
      expect(navigateDeepLink(tarocubLink)).toBe(false);
      expect(received).toHaveLength(1);
    } finally { platform.mockRestore(); }
  });

  it("keeps pair and tarobird:// deep links off on the other platforms", () => {
    const target = new EventTarget();
    globalThis.window = target as unknown as Window;
    const tarocubLink = pairingLink({ ...base, invite });
    const received: unknown[] = [];
    const listener = (event: Event) => { received.push((event as CustomEvent).detail); event.preventDefault(); };
    target.addEventListener(PAIRING_LINK_EVENT, listener);
    target.addEventListener("tarocub-navigate", listener);

    expect(navigateDeepLink(tarocubLink)).toBe(false);
    expect(navigateDeepLink(tarocubLink.replace(/^tarocub:/, "tarobird:"))).toBe(false);
    expect(navigateDeepLink("tarobird://conversation/conv_1")).toBe(false);
    expect(flushDeferredPairingLink()).toBe(false);
    expect(received).toEqual([]);
    // Existing conversation links still work.
    expect(navigateDeepLink("tarocub://conversation/conv_1")).toBe(true);
    expect(received).toEqual([{ conversationId: "conv_1", messageId: null }]);
  });

  it("accepts linux as a first-class desktop client platform in pairing schemas", () => {
    expect(pairingSchema.parse({ deviceId: "device_linux1", name: "Linux workstation", platform: "linux", publicKey: key }).platform).toBe("linux");
    expect(pairRequestSchema.parse({
      invite,
      requestId,
      deviceId: "device_linux1",
      name: "Linux workstation",
      platform: "linux",
      publicKey: key,
    }).platform).toBe("linux");
  });

  // main (1.9.0) parses these with strict enums; only `platform` differs from today's schemas.
  const mainPlatforms = z.enum(["web", "macos", "windows", "ios", "android"]);
  const mainPairing = pairingSchema.extend({ platform: mainPlatforms }).strict();
  const mainPairRequest = pairRequestSchema.extend({ platform: mainPlatforms }).strict();
  const mainEnrollment = networkEnrollmentSchema.extend({ platform: mainPlatforms }).strict();
  const mainPublished = networkPublishedEnrollmentSchema.extend({ platform: mainPlatforms }).strict();
  const mainDevice = networkDeviceSchema.extend({ platform: mainPlatforms }).strict();

  it("sends only platforms that main's Hosts and Apps parse, mapping linux to web", () => {
    expect([...RELEASED_DEVICE_PLATFORMS].sort()).toEqual([...mainPlatforms.options].sort());
    expect(wireDevicePlatform("linux")).toBe("web");
    expect(wireDevicePlatform(undefined)).toBe("web");
    expect(wireDevicePlatform("freebsd")).toBe("web");
    for (const local of ["web", "macos", "windows", "linux", "ios", "android", undefined]) {
      const platform = wireDevicePlatform(local);
      if (local && local !== "linux") expect(platform).toBe(local);
      // Pair request (Pairing.tsx), desktop-controller pair (local-controller.ts), attest (network-sync.ts).
      expect(mainPairRequest.parse({ deviceId: "device_linux1", name: "Linux 电脑", platform, publicKey: key, invite, requestId }).platform).toBe(platform);
      expect(mainPairing.parse({ deviceId: "device_linux1", name: "Linux 电脑", platform, publicKey: key }).platform).toBe(platform);
      const hostKey = `${"A".repeat(59)}=`;
      expect(mainEnrollment.parse({ id: "device_linux1", publicKey: hostKey, host: hostKey, name: "Linux", platform }).platform).toBe(platform);
      expect(mainPublished.parse({ id: "device_linux1", publicKey: hostKey, host: hostKey, name: "Linux", platform, scope: "network" }).platform).toBe(platform);
    }
    expect(() => mainPairing.parse({ deviceId: "device_linux1", name: "Linux", platform: "linux", publicKey: key })).toThrow();
  });

  it("keeps unknown platforms from newer devices instead of rejecting them", () => {
    const hostKey = `${"A".repeat(59)}=`;
    for (const platform of ["linux", "freebsd"]) {
      expect(pairingSchema.parse({ deviceId: "device_new1", name: "New", platform, publicKey: key }).platform).toBe(platform);
      expect(networkEnrollmentSchema.parse({ id: "device_new1", publicKey: hostKey, host: hostKey, name: "New", platform }).platform).toBe(platform);
    }
    for (const platform of ["", "Linux", "x".repeat(33), "web os"]) expect(() => pairingSchema.parse({ deviceId: "device_new1", name: "New", platform, publicKey: key })).toThrow();
    expect(mainDevice.shape.platform.options).toEqual(mainPlatforms.options);
  });

  it("explains the Secret Service requirement when Linux cannot store the device key (zh / en / ja)", () => {
    const expected = { zh: /Secret Service（例如 GNOME Keyring 或 KWallet）/, en: /Secret Service \(for example GNOME Keyring or KWallet\)/, ja: /Secret Service（GNOME Keyring や KWallet など）/ };
    for (const locale of ["zh", "en", "ja"] as const) {
      setLocale(locale);
      expect(linuxSecretServiceMessage(new Error("system_keychain_write_failed"), "linux")).toMatch(expected[locale]);
      expect(linuxSecretServiceMessage("system_keychain_write_failed", "linux")).toMatch(expected[locale]);
    }
    setLocale("zh");
    expect(linuxSecretServiceMessage(new Error("system_keychain_write_failed"), "macos")).toBeUndefined();
    expect(linuxSecretServiceMessage(new Error("system_keychain_busy"), "linux")).toBeUndefined();
  });
});
