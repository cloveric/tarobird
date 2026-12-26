import { uploadDigest } from "./upload-digest.js";

declare const __TAROBIRD_UPLOAD_WASM__: string;
const hash = uploadDigest(typeof __TAROBIRD_UPLOAD_WASM__ === "string" ? __TAROBIRD_UPLOAD_WASM__ : "");
self.onmessage = ({ data }: MessageEvent<{ bytes: ArrayBuffer; last: boolean }>) => {
  hash.update(new Uint8Array(data.bytes));
  self.postMessage(data.last ? hash.hex() : "next");
};
self.postMessage("next");
