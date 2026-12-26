import { createHash } from "node:crypto";
import { mkdtemp, open, readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import os from "node:os";
import { expect, it, vi } from "vitest";
import { HubAttachments } from "../src/hub/attachments.js";
import { HubStore } from "../src/hub/store.js";

it("recovers a damaged chunk and never publishes a failed file sync", async () => {
  const directory = await mkdtemp(path.join(os.tmpdir(), "merge-chunks-"));
  const store = await HubStore.open(directory);
  try {
    await store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('b','Bot','synthetic')");
    const c = await store.createConversation("owner", ["b"], "Synthetic", "conv");
    const files = new HubAttachments(store, directory);
    await files.initialize();
    const bytes = Buffer.alloc(512 * 1024 + 3, 42), sha256 = createHash("sha256").update(bytes).digest("hex");
    const { id } = await files.create("owner", { name: "test.bin", mime: "application/octet-stream", size: bytes.length, sha256, conversationId: c.id });
    await files.putChunk("owner", id, 0, bytes);
    await writeFile(path.join(files.directory, id + ".0.chunk"), Buffer.alloc(bytes.length));
    await expect(files.complete("owner", id)).rejects.toThrow("upload_incomplete");
    expect((await files.status("owner", id)).chunks).toEqual([]);
    await files.putChunk("owner", id, 0, bytes);
    const handle = await open(path.join(directory, "probe"), "w");
    const prototype = Object.getPrototypeOf(handle);
    await handle.close();
    const sync = vi.spyOn(prototype, "sync").mockRejectedValueOnce(new Error("disk_sync_failed"));
    try { await expect(files.complete("owner", id)).rejects.toThrow("disk_sync_failed"); }
    finally { sync.mockRestore(); }
    expect((await files.status("owner", id)).complete).toBe(false);
    const row = await files.complete("owner", id);
    expect((await readFile(path.join(files.directory, row.stored_name))).equals(bytes)).toBe(true);
  } finally { await store.db.close(); await rm(directory, { recursive: true, force: true }); }
});
