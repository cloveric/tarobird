import type { MarkdownWorkerChunk } from "./markdown.worker.js";
import type { ParsedChunk } from "./markdown-parse-cache.js";

export type MarkdownBase = { owner: number; version: number; fingerprints: string[] };
export type MarkdownDelta = {
  owner: number; baseVersion: number; count: number;
  changes: (MarkdownWorkerChunk & { index: number })[];
};

// Compare sanitized output after parsing the whole document. Neither realm
// needs a second retained copy of the serialized trees.
export function markdownReply(chunks: MarkdownWorkerChunk[], base?: MarkdownBase) {
  if (base && chunks.length > 1) {
    const changes: MarkdownDelta["changes"] = [];
    chunks.forEach((chunk, index) => {
      if (chunk.fingerprint !== base.fingerprints[index]) changes.push({ index, ...chunk });
    });
    if (changes.length < chunks.length) return { owner: base.owner, baseVersion: base.version, count: chunks.length, changes };
  }
  return { chunks };
}

export function applyMarkdownDelta(delta: MarkdownDelta, owner: number, version: number, previous: ParsedChunk[]) {
  if (delta.owner !== owner || delta.baseVersion !== version || !Number.isSafeInteger(delta.count) ||
      delta.count < 0 || delta.count > previous.length + delta.changes.length) return;
  const result: (MarkdownWorkerChunk | ParsedChunk)[] = previous.slice(0, delta.count);
  let last = -1;
  for (const change of delta.changes) {
    if (!Number.isInteger(change.index) || change.index <= last || change.index >= delta.count || change.index > result.length) return;
    result[change.index] = change;
    last = change.index;
  }
  if (result.length === delta.count) return result;
}
