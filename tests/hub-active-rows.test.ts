import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { expect, it } from "vitest";
import { HubHostResources } from "../src/hub/host-resources.js";
import { HubStore } from "../src/hub/store.js";

it("filters large text at the SQLite boundary and decodes escaped cards before deduplication", async () => {
  const directory = await mkdtemp(path.join(os.tmpdir(), "active-rows-"));
  const store = await HubStore.open(directory);
  try {
    await store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('b','Bot','synthetic')");
    const c = await store.createConversation("owner", ["b"], "Synthetic", "conv");
    const card = (phase: string) => JSON.stringify([{ type: "card", extra: { nativeRun: {
      version: 1, id: "run", revision: 1, phase, startedAt: 42, updatedAt: 99,
      count: 1, completed: 0, failed: 0, truncated: false,
    } } }]);
    const rows = [card("done").replace("card", "\\u0063ard"), card("working"), JSON.stringify([{ type: "text", text: "长".repeat(32768) }])];
    for (const [index, value] of rows.entries()) {
      await store.db.run("INSERT INTO messages(id,conversation_id,author_id,author_type,blocks_json,status,version,created_at) VALUES(?,?,'b','bot',?,'streaming',1,?)",
        ["m" + index, c.id, value, index + 1]);
    }
    const resources = Object.assign(Object.create(HubHostResources.prototype), { options: { store } });
    expect(await resources.allActiveTurns()).toEqual([{ botId: "b", conversationId: c.id, startedAt: 42 }]);
    await store.db.run("UPDATE messages SET status='complete' WHERE id='m1'");
    expect(await resources.allActiveTurns()).toEqual([{ botId: "b", conversationId: c.id, startedAt: 3 }]);
  } finally { await store.db.close(); await rm(directory, { recursive: true, force: true }); }
});
