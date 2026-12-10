import { describe, expect, it } from "vitest";
import { generateKeyPairSync, randomBytes } from "node:crypto";
import { pairingLink, parsePairingLink } from "../client/src/pairing-link.js";
import { pairingSchema } from "../src/client-protocol/index.js";
import { pairRequestSchema } from "../src/client-protocol/pairing-invites.js";

const key = generateKeyPairSync("ed25519").publicKey.export({ type: "spki", format: "der" }).toString("base64");
const base = { v: 1 as const, kind: "connect" as const, hubPublicKey: key, routes: [{ name: "Direct" as const, url: "https://100.64.0.1:8788" }] };
const invite = randomBytes(32).toString("base64url");
const requestId = randomBytes(32).toString("base64url");

describe("Linux desktop pairing and protocol platform support", () => {
  it("accepts tarobird:// pairing links alongside tarocub://", () => {
    const link = pairingLink({ ...base, invite });
    expect(parsePairingLink(link.replace(/^tarocub:/, "tarobird:"))).toEqual({ ...base, invite });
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
