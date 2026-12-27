// Local-only comparison on a single synthetic store. No product startup hook.
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { HubStore } from "../../dist/src/hub/store.js";

const [library, baseline] = process.argv.slice(2);
if (!library) throw Error("Pass the locally built replay extension");
const original = baseline && (await import(pathToFileURL(resolve(baseline, "dist/src/hub/store.js")))).HubStore;
const root = await mkdtemp(join(tmpdir(), "replay-window-"));
const store = await HubStore.open(root);

async function nativeWindow(conversationId, after, remaining) {
  const { data } = await store.db.get("SELECT replay_window(?,?,?) AS data", [conversationId, after, remaining]);
  const rows = [];
  for (let p = 1; p < data.length;) {
    const seq = Number(data.readBigInt64LE(p)), at = Number(data.readBigInt64LE(p + 8));
    const kindLength = data.readUInt32LE(p + 16), length = data.readUInt32LE(p + 20);
    p += 24;
    assert.ok(kindLength <= data.length - p);
    const kind = data.toString("utf8", p, p + kindLength);
    p += kindLength;
    assert.ok(length === 0xffffffff || length <= data.length - p);
    const payload_json = length === 0xffffffff ? null : data.subarray(p, p + length);
    if (payload_json) p += length;
    rows.push({ seq, at, kind, payload_json });
  }
  return { rows, more: !!data[0] };
}

const stats = values => {
  const sorted = [...values].sort((a, b) => a - b);
  return [0.5, 0.95].map(q => +sorted[Math.ceil(values.length * q) - 1].toFixed(3));
};

try {
  await new Promise((ok, fail) => store.db.db.loadExtension(resolve(library), error => error ? fail(error) : ok()));
  const sqlWindow = store.db.replayWindow;
  await store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('worker','Fixture','fixture')");
  let n = 0;
  for (const [count, repeats, stream, runs] of [
    [1, 12, false, 80], [8, 12, false, 80], [32, 12, false, 60], [64, 12, false, 55],
    [64, 80, false, 55], [64, 480, false, 40], [64, 12, true, 55], [64, 480, true, 40],
    [256, 12, false, 20], [12, 30000, false, 10],
  ]) {
    const chat = await store.createConversation("owner", ["worker"], "Replay " + n, "replay" + n++);
    const body = "一段中文测试文字。".repeat(repeats);
    let message;
    for (let i = 0; i < count; i++) {
      message = await store.publishBotMessage("worker", { conversationId: chat.id,
        ...(stream && message ? { id: message.id } : {}), status: stream && i < count - 1 ? "streaming" : "complete",
        blocks: [{ type: "text", text: body + i }] });
    }
    const cases = [
      ...(original ? [{ name: "base", sync: original.prototype.sync, window: sqlWindow }] : []),
      { name: "sql", sync: store.sync, window: sqlWindow },
      { name: "rust", sync: store.sync, window: nativeWindow },
    ].map(method => ({ ...method, times: [], cpu: [] }));
    let expected;
    for (let i = -5; i < runs; i++) {
      for (let j = 0; j < cases.length; j++) {
        const method = cases[(i + 6 + j) % cases.length];
        store.db.replayWindow = method.window;
        const before = process.cpuUsage(), start = performance.now();
        const result = JSON.stringify(await method.sync.call(store, "owner", chat.id, 0));
        const elapsed = performance.now() - start, cost = process.cpuUsage(before);
        expected ??= result;
        assert.ok(result === expected);
        if (i >= 0) {
          method.times.push(elapsed);
          method.cpu.push((cost.user + cost.system) / 1000);
        }
      }
    }
    console.log(JSON.stringify({ count, bytes: Buffer.byteLength(body), stream, runs,
      results: cases.map(m => ({ name: m.name, ms: stats(m.times), cpuMs: stats(m.cpu) })) }));
    await store.deleteMessages("owner", chat.id, { messageIds: [message.id] });
    const projected = [];
    for (const method of cases) {
      store.db.replayWindow = method.window;
      projected.push(JSON.stringify(await method.sync.call(store, "owner", chat.id, Math.max(0, count - 3))));
      await assert.rejects(() => method.sync.call(store, "unauthorized", chat.id, 0), /conversation_forbidden/);
    }
    assert.equal(new Set(projected).size, 1);
  }
} finally {
  await store.db.close();
  await rm(root, { force: true, recursive: true });
}
