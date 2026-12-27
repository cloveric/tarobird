import type { Message } from "../../src/client-protocol/index.js";

// Treat only unusually large text rows as viewport-sized until measured.
// Keep the estimate conservative for code fences, tables and folded content.
export function longTextRow(message: Message | undefined): boolean {
  if (!message || message.status === "deleted" || message.botSource) return false;
  return message.blocks.some(block => block.type === "text" && block.text.length >= 8192);
}

// Keep every visible row, and at least one neighbour on either side. Stop
// overscan after a large neighbour instead of laying out several screens of
// offscreen text at once. Focused rows, readers and the tail get added later.
export function textWindow(indexes: number[], messages: readonly Message[], start: number, end: number) {
  const from = indexes[0], to = indexes.at(-1);
  if (from === undefined || to === undefined) return indexes;
  let first = 0, last = indexes.length;
  for (let i = start - 1; i >= from; i--) {
    if (longTextRow(messages[i])) { first = i - from; break; }
  }
  for (let i = end + 1; i <= to; i++) {
    if (longTextRow(messages[i])) { last = i - from + 1; break; }
  }
  return first || last < indexes.length ? indexes.slice(first, last) : indexes;
}
