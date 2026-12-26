/** Acknowledgements provide backpressure. The worker owns at most one chunk,
 * and is destroyed on completion, cancellation or the first failure. */
export async function workerHash(size: number, step: number,
  read: (start: number, end: number) => Promise<Blob>, check: () => void,
  signal?: AbortSignal): Promise<string | undefined> {
  if (typeof Worker === "undefined") return;
  check();
  let worker: Worker;
  try { worker = new Worker(new URL("./upload-hash.worker.ts", import.meta.url), { type: "module" }); }
  catch { return; }
  return new Promise<string | undefined>((resolve, reject) => {
    let offset = 0, stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    function finish(value?: string, error?: unknown) {
      if (stopped) return;
      stopped = true;
      clearTimeout(timer);
      signal?.removeEventListener("abort", cancel);
      worker.terminate();
      if (error !== undefined) reject(error); else resolve(value);
    }
    function cancel() {
      try { check(); } catch (error) { finish(undefined, error); return; }
      finish(undefined, new DOMException("Aborted", "AbortError"));
    }
    function watch() { timer = setTimeout(() => finish(), 30_000); }
    signal?.addEventListener("abort", cancel, { once: true });
    worker.onerror = event => { event.preventDefault(); finish(); };
    worker.onmessageerror = () => finish();
    worker.onmessage = async ({ data }: MessageEvent<unknown>) => {
      clearTimeout(timer);
      if (stopped) return;
      if (offset === size) {
        finish(typeof data === "string" && /^[a-f0-9]{64}$/.test(data) ? data : undefined);
        return;
      }
      if (data !== "next") { finish(); return; }
      const end = Math.min(offset + step, size);
      let bytes: ArrayBuffer;
      try {
        check();
        const blob = await read(offset, end);
        if (stopped) return;
        check();
        bytes = await blob.arrayBuffer();
        if (stopped) return;
        check();
      } catch (error) { finish(undefined, error); return; }
      offset = end;
      try {
        watch();
        worker.postMessage({ bytes, last: end === size }, [bytes]);
      } catch { finish(); }
    };
    watch();
    if (signal?.aborted) cancel();
  });
}
