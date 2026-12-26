import { describe, expect, it } from "vitest";
import type { BotCommItem } from "../../src/client-protocol/workspace-comms.js";
import { COMM_NOTE_FRESH_MS, commNoteRecord, nextCommNote } from "../src/comm-note.js";

const now = 1_800_000_000_000;
const item = (id: string, status: BotCommItem["status"], age: number, extra: Partial<BotCommItem> = {}): BotCommItem => ({
  id, kind: "outgoing_bot_message", direction: "outgoing", sourceHostName: "h", sourceBotName: "a", targetHostName: "h", targetBotName: "b",
  crossHost: false, status, canJumpToTarget: false, createdAt: now - age, updatedAt: now - age, ...extra,
});
const next = (before: BotCommItem[] | undefined, items: BotCommItem[]) => nextCommNote(before && commNoteRecord(before), items, now);

describe("nextCommNote", () => {
  it("never flies for what was already there when the rail opened", () => {
    expect(next(undefined, [item("a", "queued", 1000), item("b", "replied", 500)])).toBeUndefined();
  });
  it("flies once there when a message is sent", () => {
    const sent = [item("a", "queued", 1000)];
    expect(next([], sent)).toEqual({ id: "a", back: false });
    // Waiting, starting to work or asking for approval is not another message.
    expect(next(sent, [item("a", "running", 1000)])).toBeUndefined();
    expect(next(sent, [item("a", "needs_approval", 1000)])).toBeUndefined();
    expect(next(sent, sent)).toBeUndefined();
  });
  it("flies once back when it is answered, and not for a failure", () => {
    const running = [item("a", "running", 600_000)], answered = [item("a", "replied", 600_000, { finishedAt: now - 2000 })];
    expect(next(running, answered)).toEqual({ id: "a", back: true });
    expect(next(answered, answered)).toBeUndefined();
    expect(next(running, [item("a", "failed", 600_000, { finishedAt: now })])).toBeUndefined();
  });
  it("gives only the newest of several", () => {
    expect(next([], [item("a", "queued", 9000), item("b", "queued", 1000), item("c", "queued", 5000)])).toEqual({ id: "b", back: false });
    expect(next([item("a", "running", 60_000)], [item("a", "replied", 60_000, { finishedAt: now - 500 }), item("b", "queued", 3000)])).toEqual({ id: "a", back: true });
  });
  it("leaves out a record that only entered the list late", () => {
    expect(next([], [item("a", "queued", COMM_NOTE_FRESH_MS + 1)])).toBeUndefined();
    expect(next([item("a", "running", 1)], [item("a", "replied", 1, { finishedAt: now - COMM_NOTE_FRESH_MS - 1 })])).toBeUndefined();
  });
});
