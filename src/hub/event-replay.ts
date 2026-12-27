import { eventSchema, type HubEvent } from "../client-protocol/index.js";
import { messageEventId, personalMessageEvent } from "../client-protocol/message-deletion.js";
import type { HubDatabase, ReplayRow } from "./database.js";

function decodeEvent(conversationId: string, row: ReplayRow, payload: Buffer | string): HubEvent {
  return eventSchema.parse({ v: 1, type: "event", conversationId, seq: row.seq, kind: row.kind,
    payload: JSON.parse(payload.toString()), at: row.at });
}

/** Caller holds the store queue and has checked membership and the retention
 * floor. Recheck the actual wire size after applying per-user visibility. */
export async function readReplayPage(db: HubDatabase, userId: string, conversationId: string, after: number, count: number) {
  const checked = new Set<string>(), hidden = new Set<string>();
  const events: HubEvent[] = [];
  let bytes = 1024, cursor = after;
  for (;;) {
    const { rows, more } = await db.replayWindow(conversationId, cursor, count - events.length);
    const ids = new Set<string>();
    const decoded = rows.map(row => {
      if (row.payload_json === null) return;
      // Don't fail a page on a malformed later row beyond its byte limit.
      // If reached, decode that row again below and propagate the error.
      let event: HubEvent;
      try { event = decodeEvent(conversationId, row, row.payload_json); } catch { return; }
      const id = messageEventId(event);
      if (id && !checked.has(id)) ids.add(id);
      return event;
    });
    // Resolve only IDs from this bounded window, with the same parser as
    // personalMessageEvent (including legacy payloads and duplicate keys).
    if (ids.size) {
      const markers = await db.all<{ message_id: string }>(
        "SELECT message_id FROM message_deletions WHERE user_id=? AND message_id IN (SELECT value FROM json_each(?))",
        [userId, JSON.stringify([...ids])]);
      for (const row of markers) hidden.add(row.message_id);
      for (const id of ids) checked.add(id);
    }
    for (const [index, row] of rows.entries()) {
      let original = decoded[index];
      if (!original) {
        const raw = row.payload_json ?? (await db.get<{ payload_json: string }>(
          "SELECT * FROM events WHERE conversation_id=? AND seq=?", [conversationId, row.seq]))!.payload_json;
        original = decodeEvent(conversationId, row, raw);
        const id = messageEventId(original);
        if (id && !checked.has(id)) {
          checked.add(id);
          if (await db.get("SELECT 1 FROM message_deletions WHERE user_id=? AND message_id=?", [userId, id])) hidden.add(id);
        }
      }
      const event = personalMessageEvent(original, userId, hidden);
      const size = Buffer.byteLength(JSON.stringify(event)) + 1;
      if (events.length && bytes + size > 4 * 1024 * 1024) return { events, more: true };
      events.push(event); bytes += size; cursor = row.seq;
    }
    if (!more || events.length === count) return { events, more };
  }
}
