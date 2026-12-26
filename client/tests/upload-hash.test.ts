import { afterEach, expect, it, vi } from "vitest";
import { workerHash } from "../src/upload-hash.js";

let active: Stub;
class Stub {
  constructor() { active = this; }
  onmessage!: (event: { data: string }) => Promise<void>;
  onmessageerror!: () => void;
  terminate = vi.fn();
  postMessage = vi.fn();
}
afterEach(() => { vi.unstubAllGlobals(); });

it("transfers one owned chunk per acknowledgement including the short tail", async () => {
  vi.stubGlobal("Worker", Stub);
  const read = vi.fn(async (a: number, b: number) => new Blob([new Uint8Array(b - a)]));
  const job = workerHash(5, 3, read, () => {});
  expect(read).not.toHaveBeenCalled();
  await active.onmessage({ data: "next" });
  expect(read.mock.calls).toEqual([[0,3]]);
  await active.onmessage({ data: "next" });
  expect(read.mock.calls).toEqual([[0,3],[3,5]]);
  active.postMessage.mock.calls.forEach(([part, transfer], i) => {
    expect(part.bytes.byteLength).toBe(i ? 2 : 3);
    expect(transfer[0]).toBe(part.bytes);
    expect(part.last).toBe(Boolean(i));
  });
  await active.onmessage({ data: "a".repeat(64) });
  expect(await job).toBe("a".repeat(64));
  expect(active.terminate).toHaveBeenCalledTimes(1);
});

it("terminates on abort even during a pending read, without posting late data", async () => {
  vi.stubGlobal("Worker", Stub);
  const abort = new AbortController();
  const blob = new Blob([new Uint8Array(8 * 1024 * 1024)]);
  const materialize = vi.spyOn(blob, "arrayBuffer");
  const job = workerHash(blob.size, blob.size, async () => blob, () => {}, abort.signal);
  const reading = active.onmessage({ data: "next" });
  abort.abort();
  await expect(job).rejects.toMatchObject({ name: "AbortError" });
  await reading;
  expect(materialize).not.toHaveBeenCalled();
  expect(active.postMessage).not.toHaveBeenCalled();
  expect(active.terminate).toHaveBeenCalledOnce();
});

it("falls back on a worker failure but propagates a failed file read", async () => {
  vi.stubGlobal("Worker", Stub);
  const start = () => workerHash(1, 1, async () => { throw Error("read"); }, () => {});
  const first = start();
  active.onmessageerror();
  expect(await first).toBeUndefined();
  const second = start();
  await active.onmessage({ data: "next" });
  await expect(second).rejects.toThrow("read");
});
