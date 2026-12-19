import "fake-indexeddb/auto";
import { beforeEach, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({ invoke: vi.fn(), createIdentity: vi.fn() }));
vi.mock("../src/desktop-bridge.js", async load => ({ ...await load<object>(), invoke: mocks.invoke }));
vi.mock("../src/identity.js", () => ({ createIdentity: mocks.createIdentity }));
vi.mock("../src/native.js", () => ({ nativePlatform: () => "macos", deleteNativeIdentity: vi.fn() }));
const { LocalHostSetup } = await import("../src/local-host-setup.js");

const running = { available: true, running: true, url: "https://127.0.0.1:1", publicKey: "host-key", hostName: "macmini" };
beforeEach(() => {
  mocks.invoke.mockReset(); mocks.createIdentity.mockReset();
  mocks.createIdentity.mockImplementation(async (name: string) => ({ deviceId: "device", keyRef: "ref", name, platform: "macos", publicKey: "key" }));
});
const actions = () => mocks.invoke.mock.calls.map(([, args]) => args.action);

it("serves a click during the automatic start from the same request", async () => {
  let start!: (value: object) => void;
  mocks.invoke.mockImplementation(async (_command, args) => args.action === "start" ? new Promise(resolve => { start = resolve; }) : {});
  const setup = new LocalHostSetup(), save = vi.fn(async () => undefined), clicked = vi.fn(async () => undefined);
  const automatic = setup.run("macmini", { save }), click = setup.run("macmini", { save: clicked });
  expect(setup.state.busy).toBe(true);
  start(running);
  expect(await automatic).toBe(await click);
  expect(actions()).toEqual(["start", "pair"]);
  expect(save).toHaveBeenCalledOnce(); expect(clicked).not.toHaveBeenCalled();
  expect(setup.state).toMatchObject({ busy: false, error: "", device: { deviceId: "device", hubPublicKey: "host-key", deployment: "computer" } });
});

it("reports a failed start, discards an unpaired device and starts again only when asked", async () => {
  const setup = new LocalHostSetup(), discard = vi.fn(async () => undefined), save = vi.fn(async () => undefined);
  mocks.invoke.mockResolvedValueOnce({ available: true, running: false });
  await expect(setup.run("macmini", { save, discard })).rejects.toThrow("desktop_host_operation_failed");
  expect(setup.state).toEqual({ busy: false, error: "主机未能启动，请重试。已有数据不会被覆盖。" });
  expect(discard).not.toHaveBeenCalled();
  mocks.invoke.mockResolvedValueOnce(running).mockRejectedValueOnce("desktop_host_operation_failed");
  await expect(setup.run("macmini", { save, discard })).rejects.toBe("desktop_host_operation_failed");
  expect(discard).toHaveBeenCalledOnce(); expect(save).not.toHaveBeenCalled();
  mocks.invoke.mockImplementation(async (_command, args) => args.action === "start" ? running : {});
  await setup.run("macmini", { save, discard });
  expect(save).toHaveBeenCalledOnce(); expect(setup.state.error).toBe("");
});
