import { createHash } from "node:crypto";
import { expect, it } from "vitest";
import { uploadDigest } from "../src/upload-digest.js";
import { uploadHashModule } from "../upload-hash-build.js";

it("matches native whole-file digests including a short final chunk and a memory-window crossing", () => {
  const wasm = uploadHashModule();
  for (const module of [wasm, "", "invalid!"]) {
    for (const length of [0, 1, 65, 262143, 262144, 262145, 1048593]) {
      const bytes = Uint8Array.from({ length }, (_, i) => (i * 29 + 1) & 255);
      const digest = uploadDigest(module);
      expect(digest.backend).toBe(module && module === wasm ? "wasm" : "js");
      digest.update(bytes.subarray(0, 7));
      digest.update(bytes.subarray(7));
      expect(digest.hex()).toBe(createHash("sha256").update(bytes).digest("hex"));
    }
  }
}, 120_000);
