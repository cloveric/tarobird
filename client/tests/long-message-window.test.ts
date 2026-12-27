import { expect, it } from "vitest";
import type { Message } from "../../src/client-protocol/index.js";
import { longTextRow, textWindow } from "../src/long-message-window.js";

const row = (text: string): Message => ({
  id: "m", conversationId: "c", authorId: "a", authorType: "bot",
  status: "complete", version: 1, createdAt: 1, blocks: [{ type: "text", text }],
});
const short = row("hi"), long = row("文".repeat(9000));
const indexes = [2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

it("retains every visible message and the nearest large neighbour on either side", () => {
  const rows = Array<Message>(14).fill(long);
  expect(textWindow(indexes, rows, 6, 7)).toEqual([5, 6, 7, 8]);
  rows[5] = rows[8] = short;
  expect(textWindow(indexes, rows, 6, 7)).toEqual([4, 5, 6, 7, 8, 9]);
  expect(textWindow([0, 1, 2], rows, 0, 0)).toEqual([0, 1]);
  expect(textWindow([11, 12, 13], rows, 13, 13)).toEqual([12, 13]);
  expect(textWindow([], [], 0, 0)).toEqual([]);
});

it("does not change ordinary overscan, ignore streaming rows or estimate deleted text as long", () => {
  expect(textWindow(indexes, Array<Message>(14).fill(short), 6, 7)).toBe(indexes);
  expect(longTextRow({ ...long, status: "streaming" })).toBe(true);
  expect(longTextRow({ ...long, status: "deleted" })).toBe(false);
  expect(longTextRow(undefined)).toBe(false);
});
