import { afterEach, describe, expect, it, vi } from "vitest";
import { generateKeyPairSync } from "node:crypto";
import { pairingLink, parsePairingLink } from "../client/src/pairing-link.js";

const key = generateKeyPairSync("ed25519").publicKey.export({ type: "spki", format: "der" }).toString("base64");
const base = {
  v: 1 as const,
  kind: "connect" as const,
  hubPublicKey: key,
  routes: [{ name: "Tailscale" as const, url: "https://192.0.2.10:30677" }],
};

/** HarmonyOS ArkWeb parses a non-standard scheme such as `tarocub://` with an
 * empty hostname, which made every valid link look malformed on device. */
function stubArkWebUrl(): void {
  const RealURL = globalThis.URL;
  class ArkWebURL extends RealURL {
    constructor(input: string | URL, base?: string | URL) {
      super(input, base);
      if (!/^(?:https?|wss?|file|ftp):$/.test(this.protocol)) Object.defineProperty(this, "hostname", { value: "" });
    }
  }
  vi.stubGlobal("URL", ArkWebURL);
}

describe("pairing links on WebViews that drop the host of non-standard schemes", () => {
  afterEach(() => vi.unstubAllGlobals());

  it("reads a valid tarocub:// link when the engine reports an empty hostname", () => {
    const link = pairingLink(base);
    stubArkWebUrl();
    expect(new URL(link).hostname).toBe("");
    expect(parsePairingLink(link)).toEqual(base);
    expect(parsePairingLink(` ${link} `)).toEqual(base);
    const upperScheme = link.replace("tarocub://pair", "TAROCUB://PAIR");
    expect(parsePairingLink(upperScheme)).toEqual(base);
  });

  it("still rejects links that are not exactly tarocub://pair with a query", () => {
    const link = pairingLink(base);
    stubArkWebUrl();
    for (const bad of [
      link.replace("tarocub://pair", "tarocub://evil"),
      link.replace("tarocub://pair", "tarocub://pair/extra"),
      link.replace("tarocub://pair", "tarocub://user:pw@pair"),
      link.replace("tarocub://pair", "tarocub://pair:8443"),
      link + "#fragment",
      "https://pair?data=%7B%7D",
      "",
    ]) expect(() => parsePairingLink(bad)).toThrow();
  });
});
