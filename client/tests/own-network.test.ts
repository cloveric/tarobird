import { afterEach, beforeEach, expect, it, vi } from "vitest";

vi.mock("../src/connection.js", () => ({}));
const { claimNetworkJoin, ensureOnboardingNetwork, ensureOwnNetwork } = await import("../src/own-network.js");
const { HubHttpError } = await import("../src/http-error.js");
const { readOnboarding, writeOnboarding } = await import("../src/onboarding.js");
const { writeDesktopJoinIntent } = await import("../src/desktop-join-intent.js");

const key = (value: number) => Buffer.concat([Buffer.from([48, 42, 48, 5, 6, 3, 43, 101, 112, 3, 33, 0]), Buffer.alloc(32, value)]).toString("base64");
const hostKey = key(1), otherKey = key(2);
beforeEach(() => {
  const data = new Map<string, string>();
  vi.stubGlobal("localStorage", { get length() { return data.size; }, key: (index: number) => [...data.keys()][index] ?? null,
    getItem: (name: string) => data.get(name) ?? null, setItem: (name: string, value: string) => { data.set(name, value); }, removeItem: (name: string) => { data.delete(name); } });
});
afterEach(() => vi.unstubAllGlobals());

const standalone = { host: { publicKey: hostKey, name: "macmini", routes: [], state: "active", revoked: false }, sync: "standalone", lastSyncedAt: 0 };
const member = { ...standalone, sync: "current", membership: { manifest: {}, signature: "" } };
function connection(view: object | undefined = standalone) {
  const sent: string[] = [];
  const value = { sent, view: view as object | undefined, identity: { hubPublicKey: hostKey },
    refreshNetwork: vi.fn(async () => value.view),
    networkCommand: vi.fn(async (command: { operation: string }) => { sent.push(command.operation); if (command.operation === "create") value.view = member; return { view: value.view }; }) };
  return value;
}
const ensure = (value: ReturnType<typeof connection>) => ensureOwnNetwork(value as never);

it("creates the host's own network once, however often and however concurrently it is asked", async () => {
  const value = connection();
  expect(await Promise.all([ensure(value), ensure(value), ensure(value)])).toEqual(["created", "created", "created"]);
  expect(value.networkCommand).toHaveBeenCalledExactlyOnceWith({ operation: "create", name: "macmini的网络" });
  expect(await ensure(value)).toBe("member");
  expect(value.sent).toEqual(["create"]);
});

it("leaves members and hosts it cannot read alone", async () => {
  for (const [view, result] of [[member, "member"], [{ ...standalone, sync: "removed" }, "member"], [undefined, "unavailable"]] as const) {
    const value = connection(); value.view = view;
    expect(await ensure(value)).toBe(result);
    expect(value.sent).toEqual([]);
  }
});

it("never creates a network while this host is joining one, even when the join begins during the check", async () => {
  const value = connection();
  writeDesktopJoinIntent({ sourceKey: hostKey, targetKey: otherKey });
  expect(await ensure(value)).toBe("joining");
  // Another host's join does not concern this one.
  writeDesktopJoinIntent({ sourceKey: otherKey, targetKey: hostKey });
  const claim = claimNetworkJoin(otherKey); await claim.ready;
  let answer!: () => void;
  value.refreshNetwork.mockImplementationOnce(() => new Promise(resolve => { answer = () => resolve(value.view); }));
  const creation = ensure(value);
  const join = claimNetworkJoin(hostKey); answer();
  expect(await creation).toBe("joining");
  expect(value.sent).toEqual([]);
  join.release(); join.release(); claim.release();
  expect(await ensure(value)).toBe("created");
});

it("holds a join back until a creation that was already sent has finished", async () => {
  const value = connection(); let finish!: () => void;
  value.networkCommand.mockImplementationOnce(() => new Promise(resolve => { finish = () => { value.sent.push("create"); value.view = member; resolve({ view: member }); }; }));
  const creation = ensure(value);
  await vi.waitFor(() => expect(value.networkCommand).toHaveBeenCalled());
  const claim = claimNetworkJoin(hostKey), join = claim.ready.then(() => value.sent.push("propose"));
  await Promise.resolve(); expect(value.sent).toEqual([]);
  finish(); expect(await creation).toBe("created"); await join; claim.release();
  expect(value.sent).toEqual(["create", "propose"]);
});

it("treats the host's own refusal during a join as joining, not as a failure", async () => {
  // The request came from another device, so nothing in this App knows about it.
  const value = connection();
  value.networkCommand.mockRejectedValueOnce(new HubHttpError(409, "network_join_in_progress"));
  expect(await ensure(value)).toBe("joining");
  expect(value.refreshNetwork).toHaveBeenCalledOnce();
  expect(await ensure(value)).toBe("created");
});

it("accepts a creation whose answer was lost, and reports a real failure so it can be tried again", async () => {
  const lost = connection();
  lost.networkCommand.mockImplementationOnce(async () => { lost.view = member; throw new Error("connection_lost"); });
  expect(await ensure(lost)).toBe("member");
  const failed = connection();
  failed.networkCommand.mockRejectedValueOnce(new Error("fixture_failure"));
  await expect(ensure(failed)).rejects.toThrow("fixture_failure");
  expect(await ensure(failed)).toBe("created");
});

it("creates one from 「添加设备」 only while this host's first use is unfinished", async () => {
  const value = connection();
  expect(await ensureOnboardingNetwork(value as never)).toBeUndefined();
  writeOnboarding({ hostKey: otherKey, step: "later" });
  expect(await ensureOnboardingNetwork(value as never)).toBeUndefined();
  expect(value.refreshNetwork).not.toHaveBeenCalled();
  writeOnboarding({ hostKey, step: "later" });
  expect(await ensureOnboardingNetwork(value as never)).toBe("created");
  localStorage.setItem("tarobird:onboarding:v1", JSON.stringify({ hostKey, step: "elsewhere" }));
  expect(readOnboarding()).toBeUndefined();
});
