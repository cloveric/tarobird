import { afterEach, describe, expect, it, vi } from "vitest";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { HOST_CLI_HELP, runHostCli } from "../src/host-cli/cli.js";
import { LocalHostClient } from "../src/host-cli/client.js";
import * as setup from "../src/host-cli/setup.js";
import * as runtime from "../src/host-cli/update.js";
import * as guard from "../src/host-cli/schema-guard.js";
import * as desktop from "../src/hub/desktop.js";
import * as service from "../src/hub/service.js";
import * as tls from "../src/hub/desktop-tls.js";
import * as network from "../src/hub/desktop-network.js";
import * as lifecycle from "../src/host-cli/lifecycle.js";
import { parsePairingLink } from "../client/src/pairing-link.js";

const roots: string[] = [];
const key = "A".repeat(59) + "=";
const ca = "C".repeat(120);
const status = {
  running: true,
  pid: process.pid,
  publicKey: key,
  url: "http://127.0.0.1:8788",
  drained: false,
  draining: false,
  controlCapabilities: ["drain-renew", "drained-stop"],
};

afterEach(async () => {
  vi.restoreAllMocks();
  for (const dir of roots.splice(0)) await rm(dir, { recursive: true, force: true });
});

async function cliFixture() {
  const directory = await mkdtemp(path.join(os.tmpdir(), "tb-cli-ts-manual-"));
  roots.push(directory);
  const output = vi.spyOn(console, "log").mockImplementation(() => {});
  const errOutput = vi.spyOn(console, "error").mockImplementation(() => {});
  vi.spyOn(setup, "requireInitialized").mockResolvedValue(undefined as never);
  vi.spyOn(setup, "readHostProfile").mockResolvedValue({ name: "Fixture", revision: 0 });
  vi.spyOn(runtime, "resolveHostRuntime").mockResolvedValue({ entrypoint: "/fixture/dist/src/index.js", executable: process.execPath } as never);
  vi.spyOn(guard, "assertHostRuntimeCompatible").mockResolvedValue({ schema: 14, minHubSchema: 1, maxHubSchema: 14, writeHubSchema: 14 });
  vi.spyOn(service, "inspectHubService").mockResolvedValue(status as never);
  vi.spyOn(service, "hubServiceCommand").mockResolvedValue(status as never);
  const request = vi.fn(async (route: string, method: string) => {
    if (route !== "/api/devices/invites" || method !== "POST") throw new Error("unexpected_fixture_request");
    return { id: "i".repeat(22), invite: "t".repeat(43), expiresAt: Date.now() + 300000, serverTime: Date.now() };
  });
  vi.spyOn(LocalHostClient, "connect").mockResolvedValue({
    request,
    supports: (cap: string) => cap === "pairing-invites.v1",
    close: vi.fn(),
  } as never);
  return { directory, output, errOutput, args: ["--state-dir", directory] };
}

describe("host-cli pair --tailscale --address", () => {
  it("normalizes IPv4 manual address, passes tailscaleAddress, decodes QR with address and CA, and emits manualTailscale in JSON", async () => {
    const f = await cliFixture();
    const cert = path.join(f.directory, "desktop-tls/tailscale-manual.pem");
    const keyFile = path.join(f.directory, "desktop-tls/tailscale-manual-key.pem");
    await mkdir(path.dirname(cert), { recursive: true });
    await writeFile(cert, "cert");
    await writeFile(keyFile, "key");
    await writeFile(path.join(f.directory, "config.json"), JSON.stringify({ host: "127.0.0.1", port: 8788, instancePort: 8789, tlsListeners: [] }));
    vi.spyOn(tls, "desktopLanAddresses").mockReturnValue([]);
    vi.spyOn(tls, "desktopTailscaleAddresses").mockReturnValue([]);
    vi.spyOn(tls, "desktopTls").mockResolvedValue({ cert, key: keyFile, certificateAuthority: ca, renewed: false });
    vi.spyOn(network, "verifyNetworkRoute").mockResolvedValue(undefined);
    vi.spyOn(lifecycle, "waitForHostIdle").mockResolvedValue("drain-1");
    vi.spyOn(lifecycle, "captureDrainedStopGuard").mockResolvedValue({ pid: process.pid, drainId: "drain-1" } as never);
    const desktopSpy = vi.spyOn(desktop, "desktopHost");

    await runHostCli(["pair", "--tailscale", "--address", " 100.64.0.1 ", "--json", ...f.args]);

    expect(desktopSpy).toHaveBeenCalledWith(
      "tailscale",
      f.directory,
      expect.any(String),
      { tailscaleAddress: "100.64.0.1" },
      expect.any(Object),
    );
    const json = JSON.parse(f.output.mock.calls[0]![0]);
    expect(json.manualTailscale).toBe(true);
    expect(json.routes).toEqual([
      expect.objectContaining({ name: "Tailscale", url: expect.stringMatching(/^https:\/\/100\.64\.0\.1:\d+$/), certificateAuthority: ca }),
    ]);
    const decoded = parsePairingLink(json.link);
    expect(decoded).toMatchObject({
      kind: "connect",
      routes: [{ name: "Tailscale", url: json.routes[0].url, certificateAuthority: ca }],
    });
    expect(JSON.parse(await readFile(path.join(f.directory, "config.json"), "utf8")).tlsListeners ?? []).toEqual([]);
  });

  it("normalizes MagicDNS hostname with uppercase and trailing dot, and combines with --new-port", async () => {
    const f = await cliFixture();
    const suffix = "ts." + "net";
    const rawDomain = `  MacMini.TailNet.${suffix}.  `;
    const normalized = `macmini.tailnet.${suffix}`;
    const desktopSpy = vi.spyOn(desktop, "desktopHost").mockImplementation(async (_cmd, _dir, _entry, _device, hooks) => {
      expect(hooks?.selectAddress?.([normalized])).toBe(normalized);
      return {
        available: true,
        ...status,
        manualTailscale: true,
        routes: [{ name: "Tailscale", url: `https://${normalized}:8790`, certificateAuthority: ca }],
      } as never;
    });

    await runHostCli(["pair", "--tailscale", "--address", rawDomain, "--new-port", "--json", ...f.args]);

    expect(desktopSpy).toHaveBeenCalledWith(
      "tailscale",
      f.directory,
      expect.any(String),
      { reallocatePort: true, tailscaleAddress: normalized },
      expect.any(Object),
    );
    const json = JSON.parse(f.output.mock.calls[0]![0]);
    expect(json.manualTailscale).toBe(true);
    expect(json.routes[0].url).toBe(`https://${normalized}:8790`);
  });

  it("keeps Tailscale IPv6 on the original path without passing tailscaleAddress", async () => {
    const f = await cliFixture();
    const ipv6 = "fd7a:115c:a1e0::1234";
    const desktopSpy = vi.spyOn(desktop, "desktopHost").mockResolvedValue({
      available: true,
      ...status,
      routes: [{ name: "Tailscale", url: `https://[${ipv6}]:8790`, certificateAuthority: ca }],
    } as never);

    await runHostCli(["pair", "--tailscale", "--address", ipv6, "--json", ...f.args]);

    expect(desktopSpy).toHaveBeenCalledWith(
      "tailscale",
      f.directory,
      expect.any(String),
      undefined,
      expect.any(Object),
    );
    const json = JSON.parse(f.output.mock.calls[0]![0]);
    expect("manualTailscale" in json).toBe(false);
  });

  it.each(["192.168.1.2", "example.com", "fd7a:115c:a1e0::zzzz"])("rejects invalid Tailscale address %s before calling desktopHost or creating --out", async bad => {
    const f = await cliFixture();
    const outFile = path.join(f.directory, "invite.txt");
    const desktopSpy = vi.spyOn(desktop, "desktopHost");

    await expect(runHostCli(["pair", "--tailscale", "--address", bad, "--out", outFile, ...f.args])).rejects.toThrow(/Tailscale.*ts\.net/);
    expect(desktopSpy).not.toHaveBeenCalled();
    await expect(stat(outFile)).rejects.toThrow();
  });

  it("translates desktop_host_no_tailscale and desktop_host_tailscale_interface_present while preserving cause", async () => {
    const f = await cliFixture();
    const noTsCause = new Error("desktop_host_no_tailscale");
    vi.spyOn(desktop, "desktopHost").mockRejectedValueOnce(noTsCause);
    const err1 = await runHostCli(["pair", "--tailscale", ...f.args]).catch(e => e);
    expect(err1).toBeInstanceOf(Error);
    expect(err1.message).toBe("没有检测到 Tailscale 网卡；使用 Surge 等内置 Tailscale 时，加 --address 指定本机的 Tailscale IP 或 *.ts.net 域名。");
    expect(err1.cause).toBe(noTsCause);

    const presentCause = new Error("desktop_host_tailscale_interface_present");
    vi.spyOn(desktop, "desktopHost").mockRejectedValueOnce(presentCause);
    const err2 = await runHostCli(["pair", "--tailscale", "--address", "100.64.0.1", ...f.args]).catch(e => e);
    expect(err2).toBeInstanceOf(Error);
    expect(err2.message).toBe("检测到本机的官方 Tailscale 网卡，指定的地址不属于它；去掉 --address 或改用网卡上的地址。");
    expect(err2.cause).toBe(presentCause);
  });

  it("prints manual Tailscale proxy notice on stderr only when manualTailscale is true", async () => {
    const f = await cliFixture();
    const notice = "已确认本机入口就绪；其他设备能否连上，取决于代理是否允许接入并转到本机（Surge 需开启 allow-peer-access）。";

    vi.spyOn(desktop, "desktopHost").mockResolvedValueOnce({
      available: true,
      ...status,
      manualTailscale: true,
      routes: [{ name: "Tailscale", url: "https://100.64.0.1:8790", certificateAuthority: ca }],
    } as never);
    await runHostCli(["pair", "--tailscale", "--address", "100.64.0.1", ...f.args]);
    expect(f.errOutput.mock.calls.flat()).toContain(notice);

    f.errOutput.mockClear();
    vi.spyOn(desktop, "desktopHost").mockResolvedValueOnce({
      available: true,
      ...status,
      routes: [{ name: "Tailscale", url: "https://100.64.0.1:8790", certificateAuthority: ca }],
    } as never);
    await runHostCli(["pair", "--tailscale", ...f.args]);
    expect(f.errOutput.mock.calls.flat()).not.toContain(notice);
  });

  it("keeps --lan --address call arguments unchanged without tailscaleAddress", async () => {
    const f = await cliFixture();
    const desktopSpy = vi.spyOn(desktop, "desktopHost").mockResolvedValue({
      available: true,
      ...status,
      routes: [{ name: "Direct", url: "https://192.168.1.20:8790", certificateAuthority: ca }],
    } as never);

    await runHostCli(["pair", "--lan", "--address", "192.168.1.20", "--json", ...f.args]);

    expect(desktopSpy).toHaveBeenCalledWith(
      "network",
      f.directory,
      expect.any(String),
      undefined,
      expect.any(Object),
    );
  });

  it("documents manual Tailscale domain and Surge usage in HOST_CLI_HELP", () => {
    expect(HOST_CLI_HELP).toContain("--address IP|DOMAIN");
    expect(HOST_CLI_HELP).toContain("allow-peer-access");
  });
});
