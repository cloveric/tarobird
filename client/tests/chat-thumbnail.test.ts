import { afterEach, expect, it, vi } from "vitest";
import { decodePreview, previewSize, rasterSize, schedulePreview } from "../src/chat-thumbnail.js";

const jpeg = Uint8Array.of(255, 216, 255, 224, 0, 4, 0, 0, 255, 255, 194, 0, 8, 8, 8, 112, 15, 0, 3);
const source = new Blob([jpeg], { type: "image/jpeg" });
const canvas = () => ({ getContext: () => ({ drawImage: vi.fn() }) }) as unknown as HTMLCanvasElement;

afterEach(() => vi.unstubAllGlobals());

it("reads only bounded JPEG/PNG metadata and rejects malformed and extreme sizes", () => {
  expect(rasterSize(source.type, new DataView(jpeg.buffer))).toEqual({ width: 3840, height: 2160 });
  for (let i = 0; i < jpeg.length; i++) expect(rasterSize(source.type, new DataView(jpeg.buffer, 0, i))).toBeUndefined();
  const broken = jpeg.slice(); broken[5] = 0;
  expect(rasterSize(source.type, new DataView(broken.buffer))).toBeUndefined();
  const png = new DataView(new ArrayBuffer(24));
  [0x89504e47, 0x0d0a1a0a, 13, 0x49484452, 1600, 1200].forEach((v, i) => png.setUint32(i * 4, v));
  expect(rasterSize("image/png", png)).toEqual({ width: 1600, height: 1200 });
  expect(rasterSize("image/gif", png)).toBeUndefined();
  expect(previewSize({ width: 3840, height: 2160 }, 480)).toEqual({ width: 480, height: 270 });
  for (const [width, height] of [[0, 0], [90, 120], [800, 9000], [32000, 32000]]) {
    expect(previewSize({ width, height }, 960)).toBeUndefined();
  }
});

it("paints a scaled frame, closes both resources and leaves the original intact", async () => {
  const close = vi.fn(), closeFrame = vi.fn();
  const target = canvas();
  let options: ImageDecoderInit | undefined;
  vi.stubGlobal("ImageDecoder", class {
    constructor(init: ImageDecoderInit) { options = init; }
    completed = Promise.resolve();
    tracks = { ready: Promise.resolve(), selectedTrack: { animated: false, frameCount: 1 } };
    decode = async () => ({ image: { close: closeFrame } });
    close = close;
  });
  expect(await decodePreview(source, target, 480, new AbortController().signal)).toEqual({ width: 3840, height: 2160 });
  expect(options).toMatchObject({ desiredWidth: 480, desiredHeight: 270 });
  expect(target).toMatchObject({ width: 480, height: 270 });
  expect(closeFrame).toHaveBeenCalledOnce(); expect(close).toHaveBeenCalledOnce();
  expect(new Uint8Array(await source.arrayBuffer())).toEqual(jpeg);
});

it("falls back before sampling animations and cancels queued work on unmount", async () => {
  const start = vi.fn(), decode = vi.fn(), close = vi.fn(), done = vi.fn();
  let release!: () => void;
  const ready = new Promise<void>(resolve => { release = resolve; });
  vi.stubGlobal("ImageDecoder", class {
    constructor() { start(); }
    completed = Promise.resolve();
    tracks = { ready, selectedTrack: { animated: true, frameCount: 2 } };
    decode = decode;
    close = close;
  });
  const controllers = Array.from({ length: 4 }, () => new AbortController());
  for (const c of controllers) schedulePreview(source, canvas(), 480, c.signal, done);
  await vi.waitFor(() => expect(start).toHaveBeenCalledTimes(2));
  controllers[2]!.abort(); controllers[0]!.abort(); release();
  await vi.waitFor(() => expect(done).toHaveBeenCalledTimes(2));
  expect(done.mock.calls).toEqual([[undefined], [undefined]]);
  expect(start).toHaveBeenCalledTimes(3);
  expect(decode).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalled();
});
