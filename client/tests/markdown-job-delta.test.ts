import { afterEach, expect, it, vi } from "vitest";
import { createMarkdownJob } from "../src/markdown-jobs.js";
import type { ParsedChunk } from "../src/markdown-parse-cache.js";
import type { MarkdownWorkerRequest, MarkdownWorkerResult } from "../src/markdown.worker.js";

let worker: TestWorker;
class TestWorker {
  requests: MarkdownWorkerRequest[] = [];
  onmessage!: (event: { data: MarkdownWorkerResult }) => void;
  constructor() { worker = this; }
  postMessage(request: MarkdownWorkerRequest) { this.requests.push(request); }
  terminate() {}
}
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

it("advances the accepted prefix and resends the latest text in full once on a rejected delta", async () => {
  vi.useFakeTimers();
  vi.stubGlobal("Worker", TestWorker);
  let previous: ParsedChunk[] = [];
  const job = createMarkdownJob(() => previous);
  const delivered: string[][] = [];
  const submit = (text: string) => job.update(text, chunks => {
    if (!chunks) throw Error("unexpected fallback");
    previous = chunks.map(c => "tree" in c ? c : { fingerprint: c.fingerprint, tree: JSON.parse(c.serialized) });
    delivered.push(previous.map(c => c.fingerprint));
  });
  const part = (fingerprint: string) => ({ fingerprint, serialized: '{"type":"root","children":[]}' });
  try {
    submit("A");
    await Promise.resolve();
    submit("AB");
    const [first] = worker.requests;
    worker.onmessage({ data: { id: first.id, chunks: [part("1"), part("2")] } });
    const second = worker.requests[1];
    expect(second.base).toMatchObject({ version: 1, fingerprints: ["1", "2"] });
    submit("ABC");
    const owner = second.base!.owner;
    worker.onmessage({ data: { id: second.id, owner, baseVersion: 1, count: 2, changes: [{ index: 1, ...part("3") }] } });
    const third = worker.requests[2];
    expect(third.base).toEqual({ owner, version: 2, fingerprints: ["1", "3"] });
    worker.onmessage({ data: { id: third.id, owner, baseVersion: 1, count: 2, changes: [] } });
    await Promise.resolve();
    const retry = worker.requests[3];
    expect(retry.id).not.toBe(third.id);
    expect(retry.text).toBe("ABC");
    expect(retry.base).toBeUndefined();
    worker.onmessage({ data: { id: third.id, chunks: [part("obsolete")] } });
    worker.onmessage({ data: { id: retry.id, chunks: [part("4"), part("5")] } });
    expect(delivered).toEqual([["1", "2"], ["1", "3"], ["4", "5"]]);
    expect(worker.requests).toHaveLength(4);
  } finally { job.dispose(); vi.advanceTimersByTime(30_000); }
});
