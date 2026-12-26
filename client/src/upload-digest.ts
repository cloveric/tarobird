import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";

type HashModule = WebAssembly.Exports & {
  memory: WebAssembly.Memory;
  input(): number;
  absorb(size: number): void;
  finish(): void;
};

export function uploadDigest(module: string) {
  if (module) {
    try {
      const bytes = Uint8Array.from(atob(module), c => c.charCodeAt(0));
      const wasm = new WebAssembly.Instance(new WebAssembly.Module(bytes)).exports as HashModule;
      const pointer = wasm.input();
      const capacity = 256 * 1024;
      return {
        update(input: Uint8Array) {
          for (let offset = 0; offset < input.length; offset += capacity) {
            const part = input.subarray(offset, offset + capacity);
            new Uint8Array(wasm.memory.buffer, pointer, part.length).set(part);
            wasm.absorb(part.length);
          }
        },
        hex() {
          wasm.finish();
          return bytesToHex(new Uint8Array(wasm.memory.buffer, pointer, 32));
        },
        backend: "wasm",
      };
    } catch { /* unavailable on this platform, use the same incremental JS worker */ }
  }
  const js = sha256.create();
  return { update: (input: Uint8Array) => js.update(input), hex: () => bytesToHex(js.digest()), backend: "js" };
}
