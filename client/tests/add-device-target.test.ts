import { describe, expect, it } from "vitest";
import { addDeviceTarget } from "../src/add-device-context.js";

type Entry = Parameters<typeof addDeviceTarget>[0][number];
const host = (publicKey: string, { status = "online", role = "owner", authorityKey, networkBlocked }: { status?: "online" | "offline"; role?: "owner" | "member"; authorityKey?: string; networkBlocked?: boolean } = {}) => ({
  host: { publicKey, networkBlocked },
  connection: { state: { status, user: { id: "owner", name: "Owner", role }, ...(authorityKey ? { network: { membership: { manifest: { authorityKey } } } } : {}) } },
}) as unknown as Entry;

describe("where a new device is added", () => {
  it("is the current host while it has no network", () => {
    const current = host("a");
    expect(addDeviceTarget([current, host("b")], current)).toEqual({ key: "a", ready: true });
  });
  it("is the host that keeps the network's members, from any of its hosts", () => {
    const keeper = host("keeper", { authorityKey: "keeper" }), current = host("a", { authorityKey: "keeper" });
    expect(addDeviceTarget([current, keeper], current)).toEqual({ key: "keeper", ready: true });
  });
  it("is not ready when that host is unknown, offline, blocked or not owned, and never falls back to another host", () => {
    const current = host("a", { authorityKey: "keeper" });
    expect(addDeviceTarget([current], current)).toEqual({ key: "keeper", ready: false });
    for (const state of [{ status: "offline" as const }, { networkBlocked: true }, { role: "member" as const }])
      expect(addDeviceTarget([current, host("keeper", { authorityKey: "keeper", ...state })], current)).toEqual({ key: "keeper", ready: false });
  });
  it("has no host before any is paired", () => { expect(addDeviceTarget([], undefined)).toEqual({ key: undefined, ready: false }); });
});
