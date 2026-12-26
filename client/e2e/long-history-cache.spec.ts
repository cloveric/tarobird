import { expect, test } from "@playwright/test";
import { createServer } from "./fixtures/vite.js";
import type { ClientCache } from "../src/storage.js";
import type { Message } from "../../src/client-protocol/index.js";

test("streaming updates reuse a large open conversation after one IndexedDB history read", async ({ page }) => {
  const server = await createServer({ server: { port: 0, host: "127.0.0.1" } });
  await server.listen();
  try {
    await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/stream.html");
    const result = await page.evaluate(async () => {
      const cache = (window as unknown as { streamCache: ClientCache }).streamCache;
      const conversationId = "long-history";
      const tail: Message = {
        id: "tail", conversationId, authorType: "bot", authorId: "bot",
        blocks: [{ type: "text", text: "start" }], status: "streaming", createdAt: 1536, version: 1,
      };
      // Seed the real store before the first read. The bodies occupy about
      // 26 MiB in UTF-16, well within the 12,000-message history limit.
      await cache.activeMessages();
      const request = indexedDB.open(cache.databaseName);
      const db = await new Promise<IDBDatabase>((resolve, reject) => {
        request.onsuccess = () => resolve(request.result);
        request.onerror = () => reject(request.error);
      });
      try {
        const tx = db.transaction("messages", "readwrite");
        const messages = tx.objectStore("messages");
        const body = "语".repeat(8956);
        for (let i = 1; i < tail.createdAt; i++) {
          messages.put({ ...tail, id: "row-" + i, createdAt: i, status: "complete", blocks: [{ type: "text", text: i + body }] });
        }
        messages.put(tail);
        await new Promise<void>((resolve, reject) => {
          tx.oncomplete = () => resolve();
          tx.onabort = () => reject(tx.error);
        });
      } finally { db.close(); }

      let fullReads = 0;
      const getAll = IDBIndex.prototype.getAll;
      IDBIndex.prototype.getAll = function (...args) {
        if (this.objectStore.name === "messages" && this.name === "conversation" && args[0] === conversationId) fullReads++;
        return getAll.apply(this, args);
      };
      try {
        const initial = await cache.messages(conversationId);
        const versions: number[] = [];
        for (let seq = 1; seq <= 4; seq++) {
          await cache.apply({
            v: 1, type: "event", kind: "message.updated", conversationId, seq, at: tail.createdAt + seq,
            payload: { ...tail, version: seq + 1, blocks: [{ type: "text", text: "revision " + seq }] },
          });
          const visible = cache.peekMessages(conversationId) ?? await cache.messages(conversationId);
          versions.push(visible.at(-1)!.version);
        }
        return { rows: initial.length, versions, fullReads };
      } finally { IDBIndex.prototype.getAll = getAll; }
    });
    expect(result).toEqual({ rows: 1536, versions: [2, 3, 4, 5], fullReads: 1 });
  } finally { await page.close(); await server.close(); }
});
