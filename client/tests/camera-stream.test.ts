import { afterEach, beforeEach, expect, it, vi } from "vitest";

let platform = "ios";
vi.mock("../src/native.js", () => ({ nativePlatform: () => platform }));
import { requestPhoneCamera } from "../src/camera-stream.js";

const camera = () => { const stop = vi.fn(); return { stop, stream: { getTracks: () => [{ stop }] } as unknown as MediaStream }; };
let answers: ((stream: MediaStream) => void)[] = [];
beforeEach(() => {
  platform = "ios"; answers = [];
  vi.stubGlobal("navigator", { mediaDevices: { getUserMedia: vi.fn(() => new Promise<MediaStream>(resolve => answers.push(resolve))) } });
});
afterEach(() => { vi.unstubAllGlobals(); });

it("asks only on phones, at the tap", () => {
  platform = "web"; expect(requestPhoneCamera()).toBeUndefined();
  expect(answers).toHaveLength(0);
  platform = "android"; expect(requestPhoneCamera()).toBeDefined();
  expect(answers).toHaveLength(1);
});

it("stops a camera that arrives after the scanner was given up", async () => {
  const late = camera(), request = requestPhoneCamera()!;
  request.release(); answers[0]!(late.stream);
  await vi.waitFor(() => expect(late.stop).toHaveBeenCalledTimes(1));
});

it("hands the first stream to one owner and asks again for the next", async () => {
  const first = camera(), second = camera(), request = requestPhoneCamera()!;
  const taken = request.take(() => true); request.release(); answers[0]!(first.stream);
  expect(await taken).toBe(first.stream); expect(first.stop).not.toHaveBeenCalled();
  const again = request.take(() => true); answers[1]!(second.stream);
  expect(await again).toBe(second.stream);
});
