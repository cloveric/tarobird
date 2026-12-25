import type { Root } from "hast";

export type ParsedChunk = { fingerprint: string; tree: Root };
// One text can be shown both ways: as written by a Bot, and as typed by a
// person, whose line endings are kept (`lineBreaks`).
type Parsed = { flow?: ParsedChunk[]; lines?: ParsedChunk[] };
// Parsed results for exact texts, most recently used last. Virtualized rows
// remount while scrolling; reusing a finished parse avoids showing source text
// again and a second height change for the same message. Bounded by text size.
const PARSED_CACHE_CHARS = 800_000, PARSED_CACHE_ENTRY_CHARS = 100_000;
const parsed = new Map<string, Parsed>();
let parsedChars = 0;
export function cachedMarkdown(text: string, lineBreaks = false): ParsedChunk[] | undefined {
  const value = parsed.get(text);
  if (value) { parsed.delete(text); parsed.set(text, value); }
  return lineBreaks ? value?.lines : value?.flow;
}
export function rememberMarkdown(text: string, chunks: ParsedChunk[], lineBreaks = false): void {
  if (!chunks.length || text.length > PARSED_CACHE_ENTRY_CHARS) return;
  const value = parsed.get(text) ?? {};
  if (parsed.has(text)) parsedChars -= text.length;
  if (lineBreaks) value.lines = chunks; else value.flow = chunks;
  parsed.delete(text); parsed.set(text, value); parsedChars += text.length;
  for (const [key] of parsed) { if (parsedChars <= PARSED_CACHE_CHARS) break; parsed.delete(key); parsedChars -= key.length; }
}
