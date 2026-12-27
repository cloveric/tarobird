import type { ImageDimensions } from "./image-dimensions.js";

// Metadata only. Never allocate an image from unchecked header values. Complex
// formats, unusual headers and animations can still use the browser's <img>.
export function rasterSize(type: string, data: DataView): ImageDimensions | undefined {
  const n = data.byteLength;
  if (type === "image/png" && n >= 24 && data.getUint32(0) === 0x89504e47 && data.getUint32(4) === 0x0d0a1a0a && data.getUint32(12) === 0x49484452) {
    return { width: data.getUint32(16), height: data.getUint32(20) };
  }
  if (type !== "image/jpeg" || n < 4 || data.getUint16(0) !== 0xffd8) return;
  let p = 2;
  while (p + 4 <= n && data.getUint8(p) === 0xff) {
    const marker = data.getUint8(p + 1);
    if (marker === 0xff) { p++; continue; }
    if (marker === 0xda || marker === 0xd9) return;
    const length = data.getUint16(p + 2);
    if (length < 2 || p + length + 2 > n) return;
    if ((marker === 0xc0 || marker === 0xc2) && length >= 8) {
      return { width: data.getUint16(p + 7), height: data.getUint16(p + 5) };
    }
    p += length + 2;
  }
}

export function previewSize({ width, height }: ImageDimensions, edge: number) {
  const longest = Math.max(width, height);
  if (Math.min(width, height) < longest / 5 || longest < edge * 1.5 || width * height > 40_000_000) return;
  const scale = edge / longest;
  return { width: Math.round(width * scale), height: Math.round(height * scale) };
}

export async function decodePreview(source: Blob, canvas: HTMLCanvasElement, edge: number, signal: AbortSignal): Promise<ImageDimensions | undefined> {
  const original = rasterSize(source.type, new DataView(await source.slice(0, 65536).arrayBuffer()));
  const size = original && previewSize(original, edge);
  if (!original || !size || signal.aborted) return;
  const bytes = await source.arrayBuffer();
  if (signal.aborted) return;
  // Blink can decode JPEG directly at a smaller DCT scale. Close the frame
  // after drawing. No re-encode, second decode, or full-size GPU upload.
  const decoder = new ImageDecoder({ type: source.type, data: bytes, transfer: [bytes],
    desiredWidth: size.width, desiredHeight: size.height });
  void decoder.completed.catch(() => {}); // Cancellation also rejects this separate completion signal.
  const cancel = () => decoder.close();
  signal.addEventListener("abort", cancel);
  try {
    await decoder.tracks.ready;
    const track = decoder.tracks.selectedTrack;
    if (!track || track.animated || track.frameCount !== 1) return;
    const { image } = await decoder.decode();
    try {
      // Leave orientation/flip handling to the original decoder for EXIF photos.
      if (("rotation" in image && image.rotation) || ("flip" in image && image.flip) || signal.aborted) return;
      canvas.width = size.width; canvas.height = size.height;
      const ctx = canvas.getContext("2d", { willReadFrequently: true });
      if (!ctx) return;
      ctx.drawImage(image, 0, 0, size.width, size.height);
    } finally { image.close(); }
    return original;
  } finally {
    signal.removeEventListener("abort", cancel);
    decoder.close();
  }
}

// Count cache hits too. A remounted gallery may receive all its blobs at once.
// Cancel queued work on navigation and release every active slot on failure.
let running = 0;
const queue = new Set<() => void>();
export function schedulePreview(source: Blob, canvas: HTMLCanvasElement, edge: number, signal: AbortSignal, done: (value?: ImageDimensions) => void) {
  const start = () => {
    queue.delete(start);
    signal.removeEventListener("abort", remove);
    running++;
    void decodePreview(source, canvas, edge, signal).catch(() => undefined).then(value => {
      if (!signal.aborted) done(value);
    }).finally(() => {
      running--;
      queue.values().next().value?.();
    });
  };
  const remove = () => queue.delete(start);
  if (signal.aborted) return;
  if (running < 2) start();
  else { queue.add(start); signal.addEventListener("abort", remove, { once: true }); }
}
