import { expect, it } from "vitest";
import { HubServer } from "../src/hub/server.js";

function peer(userId = "owner", capabilities = ["cards.v1", "streaming.v1"]) {
  return { session: { userId }, capabilities, conversationIds: new Set(["conv"]), streams: new Map(), cursors: { conv: 0 },
    syncing: false, pendingSync: new Set(), syncFailures: new Set(), received: [] as any[] };
}
function fixture() {
  const hub = Object.create(HubServer.prototype);
  hub.publishClient = (client: ReturnType<typeof peer>, value: unknown) => client.received.push(value);
  return (clients: ReturnType<typeof peer>[], seq: number) => {
    const payload = { id: "msg", conversationId: "conv", authorId: "bot", authorType: "bot", status: "streaming", version: seq,
      createdAt: 1, blocks: [{ type: "text", text: "x".repeat(1000 + seq) }] };
    const event = { v: 1, type: "event", kind: "message.updated", payload, seq, conversationId: "conv", at: seq };
    return hub.broadcastOrdered(event, clients, Promise.resolve(new Map([["owner", event], ["other", event]])));
  };
}
it("shares one projection only across compatible streams, leaving late clients on full snapshots", async () => {
  const send = fixture(), a = peer(), b = peer(), late = peer(), legacy = peer("owner", []), other = peer("other");
  await send([a,b,legacy,other], 1);
  await send([a,b,late,legacy,other], 2);
  expect(a.received[1].kind).toBe("message.stream");
  expect(b.received[1]).toBe(a.received[1]);
  expect(other.received[1]).not.toBe(a.received[1]);
  expect(legacy.received[1].kind).toBe("message.updated");
  expect(late.received[0].kind).toBe("message.updated");
  expect(late.streams.get("msg").version).toBe(2);
  expect(legacy.streams.size).toBe(0);
});
it("does not inherit membership, pending sync or the cursor from another recipient", async () => {
  const send = fixture(), a = peer(), hidden = peer("hidden"), syncing = peer(), revoked = peer(), ahead = peer();
  revoked.conversationIds.clear(); syncing.syncing = true; ahead.cursors.conv = 4;
  await send([a,hidden,syncing,revoked,ahead], 1);
  expect(syncing.pendingSync.has("conv")).toBe(true);
  expect(a.cursors.conv).toBe(1);
  expect(ahead.cursors.conv).toBe(4);
  for (const client of [hidden,syncing,revoked,ahead]) expect(client.received).toHaveLength(0);
});
