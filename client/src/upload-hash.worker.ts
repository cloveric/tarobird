import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";

const hash = sha256.create();
self.onmessage = ({ data }: MessageEvent<{ bytes: ArrayBuffer; last: boolean }>) => {
  hash.update(new Uint8Array(data.bytes));
  self.postMessage(data.last ? bytesToHex(hash.digest()) : "next");
};
self.postMessage("next");
