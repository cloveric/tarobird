import { expect, it, vi } from "vitest";
import type { NetworkDevice, NetworkManifest } from "../../src/client-protocol/private-network.js";

vi.mock("../src/connection.js", () => ({}));
vi.mock("../src/CreationDialog.js", () => ({ CreationDialog: () => null }));
const { joinReviewMembers } = await import("../src/NetworkJoinDialog.js");

const device = (memberId: string, host: string, id: string, extra: Partial<NetworkDevice> = {}) => ({ memberId, host, id, name: `${memberId} on ${host}`, platform: "ios", publicKey: `${host}-${id}`, originHost: "a", attestedBy: "a", revoked: false, ...extra }) as NetworkDevice;
const host = (publicKey: string, extra: object = {}) => ({ publicKey, name: publicKey, routes: [], state: "active", revoked: false, ...extra });
const manifest = (hosts: object[], devices: NetworkDevice[]) => ({ hosts, devices }) as unknown as NetworkManifest;
const review = (value: NetworkManifest, own: (device: NetworkDevice) => boolean = () => false) => {
  const members = joinReviewMembers(value, "source", own);
  return { hosts: members.hosts.map(item => item.publicKey), devices: members.devices.map(item => item.memberId) };
};

it("lists a device once although every host holds its own entry for it", () => {
  expect(review(manifest([host("a"), host("b")], [device("phone", "a", "1"), device("phone", "b", "2"), device("tablet", "b", "3")]))).toEqual({ hosts: ["a", "b"], devices: ["phone", "tablet"] });
});

it("keeps every other member, however alike its name is", () => {
  expect(review(manifest([host("a"), host("b", { name: "a", state: "pending" })], [device("phone", "a", "1", { name: "Phone" }), device("other", "a", "2", { name: "Phone" })]))).toEqual({ hosts: ["a", "b"], devices: ["phone", "other"] });
});

it("leaves out revoked entries, the joining host itself and, as one row with it, this App's own entries", () => {
  const value = manifest([host("a"), host("gone", { revoked: true }), host("source", { state: "pending" })],
    [device("mine", "a", "own"), device("mine", "b", "own-b"), device("lost", "a", "4", { revoked: true }), device("phone", "a", "1", { revoked: true }), device("phone", "b", "2")]);
  expect(review(value, item => item.host === "a" && item.id === "own")).toEqual({ hosts: ["a"], devices: ["phone"] });
});
