import type { BotCommItem } from "../../src/client-protocol/workspace-comms.js";

/** One paper note between the two Bots of a message: there when it is sent, back when it is answered. */
export type CommNote = { id: string; back: boolean };
export type CommNoteRecord = ReadonlyMap<string, BotCommItem["status"]>;

/** The list is read every 6 to 30 seconds, so what it shows as new can be that old. */
export const COMM_NOTE_FRESH_MS = 45_000;

export const commNoteRecord = (items: readonly BotCommItem[]): CommNoteRecord => new Map(items.map(item => [item.id, item.status]));

/** The newest message or answer that arrived between two readings of the same
 * conversation. Without an earlier reading everything is history, and history
 * never flies; several at once give one note, not a queue. */
export function nextCommNote(before: CommNoteRecord | undefined, items: readonly BotCommItem[], now: number): CommNote | undefined {
  if (!before) return undefined;
  let newest: { note: CommNote; at: number } | undefined;
  for (const item of items) {
    const known = before.get(item.id), back = item.status === "replied";
    if (back ? known === "replied" : known !== undefined || !["queued", "running", "steered", "needs_approval"].includes(item.status)) continue;
    const at = back ? item.finishedAt ?? item.updatedAt : item.createdAt;
    if (now - at > COMM_NOTE_FRESH_MS || newest && newest.at >= at) continue;
    newest = { note: { id: item.id, back }, at };
  }
  return newest?.note;
}
