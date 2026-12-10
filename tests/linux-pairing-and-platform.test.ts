import { afterEach, describe, expect, it } from "vitest";
import { generateKeyPairSync, randomBytes } from "node:crypto";
import { pairingLink, parsePairingLink } from "../client/src/pairing-link.js";
import { flushDeferredPairingLink, navigateDeepLink, PAIRING_LINK_EVENT, type PairingLinkDetail } from "../client/src/native.js";
import { pairingSchema } from "../src/client-protocol/index.js";
import { pairRequestSchema } from "../src/client-protocol/pairing-invites.js";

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

  it("accepts tarobird:// pairing links alongside tarocub://", () => {
    const link = pairingLink({ ...base, invite });
    expect(parsePairingLink(link.replace(/^tarocub:/, "tarobird:"))).toEqual({ ...base, invite });
  });

  it("routes tarobird://pair and tarocub://pair deep links with deferred delivery before mount", () => {
    const target = new EventTarget();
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
});
