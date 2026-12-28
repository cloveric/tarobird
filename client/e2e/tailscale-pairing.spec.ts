import { test, expect, type Page } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { ViteDevServer } from "vite";
import { desktopTls } from "../../src/hub/desktop-tls.js";
import { parsePairingLink } from "../src/pairing-link.js";
import { createServer } from "./fixtures/vite.js";

declare global { interface Window { tailscaleFixture: { state: { calls: string[]; lanAddresses: string[]; unavailableRouteCount: number; fail: boolean; wrongHost: boolean; certificateAuthority: string; hold?: () => void }; render(): void; decode(): Promise<string>; setLocale(locale: "zh" | "en"): void } } }
let server: ViteDevServer, directory: string, certificateAuthority: string;
test.beforeAll(async () => {
  directory = await mkdtemp(path.join(os.tmpdir(), "tailscale-invite-"));
  ({ certificateAuthority } = await desktopTls(directory, ["100.101.102.103"]));
  server = await createServer({ server: { host: "127.0.0.1", port: 0 } }); await server.listen();
});
test.afterAll(async () => { await server?.close(); await rm(directory, { recursive: true, force: true }); });
test.beforeEach(async ({ page }) => {
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/tailscale-pairing.html");
  await page.waitForFunction(() => !!window.tailscaleFixture);
  await page.evaluate(ca => { window.tailscaleFixture.state.certificateAuthority = ca; window.tailscaleFixture.render(); }, certificateAuthority);
});

/** One way to reach this computer has its own page; the other one is a page away. */
const settings = (page: Page, method: "network" | "tailscale") => page.evaluate(method => (window.tailscaleFixture as any).renderSettings(method), method);

test("explicit Tailscale choice creates a decodable, scoped HTTPS invite and explains existing phone repair", async ({ page }, testInfo) => {
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual([]);
  await page.getByRole("button", { name: "生成局域网二维码", exact: true }).click();
  await expect(page.getByLabel("连接地址", { exact: true })).toHaveValue("https://192.168.10.20:8788");
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await expect(page.locator(".pair-qr")).toHaveCount(0);
  await expect(page.getByText(/手机已经配对过/)).toBeVisible();
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual(["status", "network"]);
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  const payload = parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()));
  expect(payload).toMatchObject({ kind: "connect", deployment: "computer", routes: [{ name: "Tailscale", url: "https://100.101.102.103:8788", certificateAuthority }] });
  expect(payload.kind === "connect" && payload.invite).toMatch(/^[A-Za-z0-9_-]{43}$/);
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual(["status", "network", "status", "tailscale"]);
  await page.locator(".pairing-network-choice").scrollIntoViewIfNeeded();
  await page.screenshot({ path: testInfo.outputPath("tailscale-invite.png"), animations: "disabled" });
  for (const width of [320, 390, 1360]) {
    await page.setViewportSize({ width, height: 900 });
    await expect(page.getByRole("dialog")).toBeInViewport();
    await page.locator(".pair-qr").scrollIntoViewIfNeeded();
    await expect(page.locator(".pair-qr")).toBeInViewport();
    expect(await page.locator(".desktop-host-invite").evaluate(element => element.scrollWidth <= element.clientWidth)).toBe(true);
  }
});

test("a later Wi-Fi candidate remains selectable; its QR is v1 unless several candidates are asked for", async ({ page }) => {
  await page.evaluate(() => { window.tailscaleFixture.state.lanAddresses = ["192.168.50.2", "172.16.10.1", "172.16.11.1", "10.10.10.2", "192.168.10.20"]; });
  await page.getByRole("button", { name: "生成局域网二维码", exact: true }).click();
  const selector = page.getByRole("combobox", { name: /^选择电脑所在网络/ });
  await expect(selector.locator("option:not([disabled])")).toHaveCount(5);
  await selector.selectOption("4");
  await expect(page.getByLabel("连接地址", { exact: true })).toHaveValue("https://192.168.10.20:8788");
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  // Default: only the selected address, in the v1 code Apps up to 1.6.0 can read.
  await expect.poll(async () => parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()))).toMatchObject({
    v: 1,
    kind: "connect",
    routes: [{ name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority }],
  });
  const payload = parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()));
  expect(payload.kind === "connect" && payload.routes.length).toBe(1);
  const several = page.getByLabel("加入多个候选地址（仅适用于高于 1.6.0 的 App）");
  await expect(several).not.toBeChecked();
  await several.check();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await expect.poll(async () => parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()))).toMatchObject({
    v: 2,
    kind: "connect",
    routes: [
      { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority },
      { name: "Direct", url: "https://192.168.50.2:8788", certificateAuthority },
      { name: "Direct", url: "https://172.16.10.1:8788", certificateAuthority },
      { name: "Direct", url: "https://172.16.11.1:8788", certificateAuthority },
    ],
  });
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual(["status", "network"]);
});

test("missing VPN can retry, a refresh never leaves a stale QR, and a different host is never configured", async ({ page }) => {
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.evaluate(() => { window.tailscaleFixture.state.fail = true; });
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("请确认电脑已安装并连接 Tailscale");
  await expect(page.locator(".pair-qr")).toHaveCount(0);
  await page.evaluate(() => { window.tailscaleFixture.state.fail = false; window.tailscaleFixture.state.hold = () => {}; });
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("button", { name: "正在准备连接…", exact: true })).toBeDisabled();
  await expect(page.getByRole("button", { name: "同一 Wi-Fi", exact: true })).toBeDisabled();
  await expect.poll(() => page.evaluate(() => window.tailscaleFixture.state.calls.length)).toBe(4);
  await page.evaluate(() => { window.tailscaleFixture.state.hold?.(); window.tailscaleFixture.state.hold = undefined; });
  await expect(page.locator(".pair-qr")).toBeVisible();
  await page.evaluate(() => { window.tailscaleFixture.state.fail = true; });
  await page.getByRole("button", { name: "网络变了？重新准备线路", exact: true }).click();
  await expect(page.getByRole("alert")).toBeVisible(); await expect(page.locator(".pair-qr")).toHaveCount(0);
  await page.evaluate(() => { window.tailscaleFixture.state.calls = []; window.tailscaleFixture.state.wrongHost = true; });
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("请先启动当前电脑上的主机");
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual(["status"]);
});

test("the same pairing choices and failure guidance are translated", async ({ page }) => {
  await page.evaluate(() => { window.tailscaleFixture.setLocale("en"); window.tailscaleFixture.state.fail = true; });
  await page.getByRole("button", { name: "Remote access with Tailscale", exact: true }).click();
  await expect(page.getByText(/Already paired/)).toBeVisible();
  await page.getByRole("button", { name: "Generate Tailscale QR code", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("Make sure Tailscale is installed and connected");
});


test("a LAN invitation keeps the legacy signed directory compatible while preserving Tailscale without rewriting it", async ({ page }) => {
  await page.evaluate(() => (window.tailscaleFixture as any).renderNetwork("pairing"));
  await page.getByRole("button", { name: "生成局域网二维码", exact: true }).click();
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture as any).selectLanCalls.length)).toBe(1);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared.map((r: any) => r.name))).toEqual(["Tailscale"]);
});

test("network LAN preparation preserves Tailscale without a destructive replacement choice or spurious directory write", async ({ page }) => {
  await page.evaluate(() => (window.tailscaleFixture as any).renderNetwork());
  await expect(page.getByRole("button", { name: "准备局域网线路", exact: true })).toBeEnabled();
  await expect(page.getByRole("checkbox")).toHaveCount(0);
  await page.getByRole("button", { name: "准备局域网线路", exact: true }).click();
  await expect(page.getByText("本机线路已共享，可以继续确认加入。", { exact: true })).toBeVisible();
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).selectLanCalls)).toMatchObject([{ name: "Direct", url: "https://192.168.10.20:8788" }]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared)).toMatchObject([{ name: "Tailscale", url: "https://100.101.102.103:8788" }]);
});

 test("a route publication acknowledged after the waiting notice clears that notice without a second request", async ({ page }) => {
  await page.clock.install();
  await page.evaluate(() => { const f = window.tailscaleFixture as any; f.holdRoutes(); f.renderNetwork(); });
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByRole("button", { name: "准备 Tailscale 线路", exact: true }).click();
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture as any).networkCalls.length)).toBe(1);
  await page.clock.fastForward(21000);
  await expect(page.getByRole("alert")).toContainText("网络线路仍在同步");
  await expect(page.getByRole("button", { name: "重新准备线路", exact: true })).toBeDisabled();
  await page.evaluate(() => (window.tailscaleFixture as any).releaseRoutes());
  await expect(page.getByRole("status")).toHaveText("本机线路已共享，可以继续确认加入。");
  await expect(page.getByRole("alert")).toHaveCount(0);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls.length)).toBe(1);
});

test("capability alone does not falsely confirm that a LAN address was shared", async ({ page }) => {
  await page.evaluate(() => { (window.tailscaleFixture.state as any).unpublished = true; (window.tailscaleFixture as any).renderNetwork(); });
  await page.getByRole("button", { name: "准备局域网线路", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("此地址尚未自动共享");
  await expect(page.getByText("本机线路已共享，可以继续确认加入。", { exact: true })).toHaveCount(0);
});

test("connection settings show listener state without QR or mutations and fit compact windows", async ({ page }, testInfo) => {
  await page.evaluate(() => (window.tailscaleFixture as any).renderSettings());
  await expect(page.getByText("本机入口已就绪", { exact: true })).toBeVisible();
  await expect(page.locator(".pair-qr")).toHaveCount(0);
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual([]);
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture.state as any).reads)).toBe(2);
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual([]);
  await settings(page, "tailscale");
  await expect(page.getByRole("button", { name: "开启 Tailscale 访问", exact: true })).toBeVisible();
  await expect(page.getByText(/若旧线路已全部失效/)).not.toBeVisible();
  for (const width of [320, 390, 1360]) {
    await page.setViewportSize({ width, height: 820 });
    await expect(page.getByRole("button", { name: "开启 Tailscale 访问", exact: true })).toBeInViewport();
    expect(await page.locator(".local-connection-settings").evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
    await page.screenshot({ path: testInfo.outputPath(`local-connection-${width}.png`), animations: "disabled" });
  }
  await page.getByText("连接说明与排查", { exact: true }).click();
  await expect(page.getByText(/若旧线路已全部失效/)).toBeVisible();
  await page.evaluate(() => window.tailscaleFixture.setLocale("en"));
  await expect(page.getByRole("button", { name: "Enable Tailscale access", exact: true })).toBeVisible();
});

test("enabling access preserves LAN, waits for publication, and never creates a QR", async ({ page }) => {
  await page.evaluate(() => { const f = window.tailscaleFixture as any; f.renderSettings(); f.holdRoutes(); });
  await settings(page, "tailscale");
  await page.getByRole("button", { name: "开启 Tailscale 访问", exact: true }).click();
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture as any).networkCalls.length)).toBe(1);
  await expect(page.getByRole("button", { name: "关闭本机对外连接", exact: true })).toBeDisabled();
  await expect(page.getByRole("button", { name: "正在准备连接…", exact: true })).toBeDisabled();
  await page.keyboard.press("Escape"); await expect(page.getByRole("dialog")).toBeVisible();
  await page.evaluate(() => (window.tailscaleFixture as any).releaseRoutes());
  await expect(page.getByText("本机入口已就绪", { exact: true })).toBeVisible();
  await settings(page, "network"); await expect(page.getByText("本机入口已就绪", { exact: true })).toBeVisible();
  await settings(page, "tailscale");
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual(["status", "tailscale"]);
  await expect(page.locator(".pair-qr")).toHaveCount(0);
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await expect(page.getByRole("button", { name: "刷新状态", exact: true })).toBeVisible();
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual(["status", "tailscale"]);
  await page.keyboard.press("Escape"); await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("failed or mismatched status never reports ready and native identity is checked before enabling", async ({ page }) => {
  await page.evaluate(() => { const f = window.tailscaleFixture as any; f.state.statusWrongHost = true; f.renderSettings(); });
  await expect(page.getByRole("alert")).toHaveText("未能读取本机入口状态，请重试。");
  await expect(page.getByText("本机入口已就绪", { exact: true })).toHaveCount(0);
  await page.evaluate(() => { const s = window.tailscaleFixture.state as any; s.statusWrongHost = false; s.statusFail = true; });
  await page.getByRole("button", { name: "重新读取", exact: true }).click();
  await expect(page.getByRole("alert")).toBeVisible();
  await page.evaluate(() => { const s = window.tailscaleFixture.state as any; s.statusFail = false; s.wrongHost = true; });
  await page.getByRole("button", { name: "重新读取", exact: true }).click();
  await settings(page, "tailscale");
  await page.getByRole("button", { name: "开启 Tailscale 访问", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("请先启动当前电脑上的主机");
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual(["status"]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
});

test("disconnected Tailscale and older hosts do not imply a working remote connection", async ({ page }) => {
  await page.evaluate(() => { const f = window.tailscaleFixture as any; f.state.local.tailscale = { enabled: true, listening: false }; f.renderSettings(); });
  await settings(page, "tailscale");
  await expect(page.getByText("本机入口已就绪", { exact: true })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "重新准备线路", exact: true }).first()).toBeVisible();
  await expect(page.getByRole("button", { name: "刷新状态", exact: true })).toBeVisible();
  await page.evaluate(() => { (window.tailscaleFixture.state as any).local.tailscale.listening = true; });
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await expect(page.getByText("本机入口已就绪", { exact: true })).toBeVisible();
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual([]);
  await page.evaluate(() => { const f = window.tailscaleFixture as any; f.state.legacy = true; f.renderSettings(); });
  await expect(page.getByRole("button", { name: "开启局域网访问", exact: true })).toBeVisible();
  await expect(page.getByText("本机入口已就绪", { exact: true })).toHaveCount(0);
});


test("host addresses include the port, stay discoverable on reopen, and copy with honest feedback", async ({ page }) => {
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.local.tailscale = { enabled: true, listening: true };
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (text: string) => { f.copied = text; if (f.copyFail) throw Error("denied"); } } });
    f.renderSettings();
  });
  await expect(page.getByLabel("连接地址 1", { exact: true })).toHaveText("https://192.168.10.20:8788");
  await settings(page, "tailscale");
  await expect(page.getByLabel("连接地址 1", { exact: true })).toHaveText("https://100.101.102.103:8788");
  await page.getByRole("button", { name: "复制主机地址 1", exact: true }).click();
  await expect(page.getByRole("button", { name: "复制主机地址 1", exact: true })).toHaveText("已复制");
  expect(await page.evaluate(() => (window.tailscaleFixture as any).copied)).toBe("https://100.101.102.103:8788");
  await page.evaluate(() => { (window.tailscaleFixture as any).copyFail = true; });
  await page.getByRole("button", { name: "复制主机地址 1", exact: true }).click();
  await expect(page.getByRole("alert")).toHaveText("复制失败，请选择地址手动复制。");
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await expect(page.getByRole("status")).toContainText("状态已刷新");
  await expect(page.getByRole("status")).toContainText("不代表其他设备已连接");
  await page.getByRole("button", { name: "关闭本机对外连接", exact: true }).click();
  await page.evaluate(() => (window.tailscaleFixture as any).renderSettings());
  await settings(page, "tailscale");
  await expect(page.getByLabel("连接地址 1", { exact: true })).toHaveText("https://100.101.102.103:8788");
  await page.evaluate(() => { (window.tailscaleFixture.state as any).statusFail = true; });
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await expect(page.getByRole("alert")).toHaveText("未能读取本机入口状态，请重试。");
  await expect(page.getByLabel("连接地址 1", { exact: true })).toHaveCount(0);
  await expect(page.getByText("本机入口已就绪", { exact: true })).toHaveCount(0);
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual([]);
});


test("bridge-only LAN candidates require an explicit choice before creating a QR or publishing a route", async ({ page }, testInfo) => {
  await page.evaluate(keepTailscale => {
    const fixture = window.tailscaleFixture as any;
    if (!keepTailscale) fixture.shared.splice(0);
    fixture.state.lanAddresses = ["192.168.50.2", "172.17.0.1"];
    fixture.state.candidates = [
      { url: "https://192.168.50.2:8788", address: "192.168.50.2", interfaceName: "bridge0", adapterKind: "bridge", virtualBridge: true, demoted: true },
      { url: "https://172.17.0.1:8788", address: "172.17.0.1", interfaceName: "docker0", adapterKind: "docker", virtualBridge: true, demoted: true },
    ];
    fixture.renderNetwork("pairing");
  });
  await page.getByRole("button", { name: "生成局域网二维码", exact: true }).click();
  const selector = page.getByRole("combobox", { name: /^选择电脑所在网络/ });
  await expect(selector).toHaveValue("-1");
  await expect(page.getByText("仅检测到虚拟网桥或代理地址，请手动选择与另一台设备在同一网络的地址。", { exact: true })).toBeVisible();
  await expect(page.locator(".pair-qr")).toHaveCount(0);
  await expect(page.getByLabel("连接地址", { exact: true })).toHaveCount(0);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).invites.calls.filter((call: { method: string }) => call.method === "POST"))).toEqual([]);
  for (const width of [320, 390, 1360]) {
    await page.setViewportSize({ width, height: 900 });
    await selector.scrollIntoViewIfNeeded();
    await expect(selector).toBeInViewport();
    expect(await page.locator(".desktop-host-invite").evaluate(element => element.scrollWidth <= element.clientWidth)).toBe(true);
  }
  await page.screenshot({ path: testInfo.outputPath("lan-explicit-choice.png"), animations: "disabled" });
  await selector.selectOption("1");
  await expect(page.getByLabel("连接地址", { exact: true })).toHaveValue("https://172.17.0.1:8788");
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await expect.poll(async () => parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()))).toMatchObject({
    kind: "connect", routes: [{ url: "https://172.17.0.1:8788" }],
  });
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture as any).networkCalls.length)).toBe(1);
  // Remembering the chosen bridge keeps it selected on refresh while present,
  // and resets if that remembered bridge disappears on a network change.
  await page.evaluate(() => {
    const fixture = window.tailscaleFixture as any;
    fixture.state.lanAddresses = ["192.168.50.2", "172.18.0.1"];
    fixture.state.candidates = [
      { url: "https://192.168.50.2:8788", address: "192.168.50.2", interfaceName: "bridge0", adapterKind: "bridge", virtualBridge: true, demoted: true },
      { url: "https://172.18.0.1:8788", address: "172.18.0.1", interfaceName: "br-1234", adapterKind: "docker", virtualBridge: true, demoted: true },
    ];
  });
  await page.getByRole("button", { name: "网络变了？重新准备线路", exact: true }).click();
  await expect(selector).toHaveValue("-1");
  await expect(page.locator(".pair-qr")).toHaveCount(0);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls.length)).toBe(1);
});

test("network preparation waits for an explicit choice among bridge-only candidates and translates its prompt", async ({ page }) => {
  await page.evaluate(keepTailscale => {
    const fixture = window.tailscaleFixture as any;
    if (!keepTailscale) fixture.shared.splice(0);
    fixture.state.lanAddresses = ["192.168.50.2", "172.17.0.1"];
    fixture.state.candidates = [
      { url: "https://192.168.50.2:8788", address: "192.168.50.2", interfaceName: "bridge0", adapterKind: "bridge", virtualBridge: true, demoted: true },
      { url: "https://172.17.0.1:8788", address: "172.17.0.1", interfaceName: "docker0", adapterKind: "docker", virtualBridge: true, demoted: true },
    ];
    fixture.renderNetwork();
  });
  await page.getByRole("button", { name: "准备局域网线路", exact: true }).click();
  const selector = page.getByRole("combobox", { name: /^选择电脑所在网络/ });
  await expect(selector).toHaveValue("-1");
  await expect(selector).toBeEnabled();
  await expect(page.getByText("本机线路已共享，可以继续确认加入。", { exact: true })).toHaveCount(0);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  await page.evaluate(() => window.tailscaleFixture.setLocale("en"));
  await expect(page.getByText("Only virtual bridge or proxy addresses were detected. Manually choose the address on the same network as the other device.", { exact: true })).toBeVisible();
  await page.getByRole("combobox", { name: /^Select the host network/ }).selectOption("1");
  await expect(page.getByText("This computer’s route is shared. You can continue joining.", { exact: true })).toBeVisible();
});

test("connection settings auto-select a plausible candidate and require consent only when bridges exist alone", async ({ page }) => {
  await page.evaluate(() => {
    const fixture = window.tailscaleFixture as any;
    fixture.state.lanAddresses = ["192.168.50.2", "172.17.0.1"];
    fixture.state.candidates = [
      { url: "https://192.168.50.2:8788", address: "192.168.50.2", interfaceName: "bridge0", adapterKind: "bridge", virtualBridge: true, demoted: true },
      { url: "https://172.17.0.1:8788", address: "172.17.0.1", interfaceName: "docker0", adapterKind: "docker", virtualBridge: true, demoted: true },
    ];
    fixture.state.local.lan = { enabled: false, listening: false };
    fixture.renderSettings();
  });
  await page.getByRole("button", { name: "开启局域网访问", exact: true }).click();
  const selector = page.getByRole("combobox", { name: /^选择连接地址/ });
  await expect(selector).toHaveValue("-1");
  await expect(selector).toBeEnabled();
  await expect(page.getByRole("button", { name: "关闭本机对外连接", exact: true })).toBeEnabled();
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  await selector.selectOption("1");
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture as any).selectLanCalls.length)).toBe(1);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  await expect(page.locator(".pair-qr")).toHaveCount(0);
});

test("a partial readiness warning persists through publication and clears on a healthy retry", async ({ page }) => {
  await page.evaluate(() => {
    const state = window.tailscaleFixture.state as any;
    state.unavailableRouteCount = 2;
    state.candidates = [{ url: "https://192.168.10.20:8788", address: "192.168.10.20", interfaceName: "en0", adapterKind: "wifi", hasDefaultRoute: true }];
  });
  await page.getByRole("button", { name: "生成局域网二维码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await expect(page.getByText("2 个地址暂未就绪，已显示可用地址。", { exact: true })).toBeVisible();
  await page.evaluate(() => window.tailscaleFixture.setLocale("en"));
  await expect(page.getByText("Addresses not ready: 2. Showing available addresses.", { exact: true })).toBeVisible();
  await page.evaluate(() => { window.tailscaleFixture.state.unavailableRouteCount = 0; });
  await page.getByRole("button", { name: "Network changed? Prepare routes again", exact: true }).click();
  await expect(page.getByRole("img", { name: "Connection QR code", exact: true })).toBeVisible();
  await expect(page.getByText("Addresses not ready: 2. Showing available addresses.", { exact: true })).toHaveCount(0);
});


test("a LAN choice can change while the host is reconnecting before publication starts", async ({ page }) => {
  await page.evaluate(keepTailscale => {
    const fixture = window.tailscaleFixture as any;
    if (!keepTailscale) fixture.shared.splice(0);
    fixture.state.lanAddresses = ["192.168.50.2", "192.168.10.20"];
    fixture.state.networkStatus = "connecting";
    fixture.renderNetwork("pairing");
  });
  await page.getByRole("button", { name: "生成局域网二维码", exact: true }).click();
  const selector = page.getByRole("combobox", { name: /^选择电脑所在网络/ });
  await selector.selectOption("0");
  await expect(selector).toBeEnabled();
  await selector.selectOption("1");
  await expect(selector).toHaveValue("1");
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  await page.evaluate(() => (window.tailscaleFixture as any).setNetworkStatus("online"));
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture as any).networkCalls.length)).toBe(1);
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  expect(parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()))).toMatchObject({ v: 1, routes: [{ url: "https://192.168.10.20:8788" }] });
});

test("a sole surviving LAN candidate is automatically selected even when other candidates failed", async ({ page }) => {
  await page.evaluate(() => {
    const fixture = window.tailscaleFixture as any;
    fixture.state.unavailableRouteCount = 1;
    fixture.state.candidates = [{ url: "https://192.168.10.20:8788", address: "192.168.10.20", interfaceName: "en0", adapterKind: "wifi", hasDefaultRoute: true }];
    fixture.renderNetwork("pairing");
  });
  await page.getByRole("button", { name: "生成局域网二维码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture as any).selectLanCalls.length)).toBe(1);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
});

for (const keepTailscale of [false, true]) for (const locale of ["zh", "en"] as const) test(`reopened LAN settings finish address selection (${locale}, Tailscale=${keepTailscale})`, async ({ page }) => {
  await page.evaluate(keepTailscale => {
    const fixture = window.tailscaleFixture as any;
    if (!keepTailscale) fixture.shared.splice(0);
    fixture.state.lanAddresses = ["192.168.50.2", "172.17.0.1"];
    fixture.state.candidates = [
      { url: "https://192.168.50.2:8788", address: "192.168.50.2", interfaceName: "bridge0", adapterKind: "bridge", virtualBridge: true, demoted: true },
      { url: "https://172.17.0.1:8788", address: "172.17.0.1", interfaceName: "docker0", adapterKind: "docker", virtualBridge: true, demoted: true },
    ];
    fixture.state.local.lan = { enabled: false, listening: false };
    fixture.state.lanSelectionRequired = true;
    fixture.renderSettings();
  }, keepTailscale);
  await page.getByRole("button", { name: "开启局域网访问", exact: true }).click();
  await expect(page.getByRole("combobox", { name: /^选择连接地址/ })).toHaveValue("-1");
  await page.getByRole("button", { name: "关闭本机对外连接", exact: true }).click();
  await page.evaluate(locale => { const f = window.tailscaleFixture as any; f.setLocale(locale); f.renderSettings(); }, locale);
  const body = page.locator(".local-access-body");
  const next = body.getByRole("button", { name: locale === "zh" ? "选择连接地址" : "Choose a connection address", exact: true });
  await expect(next).toBeVisible();
  await expect(page.getByText(locale === "zh" ? "本机入口已就绪" : "Host endpoint ready", { exact: true })).toHaveCount(0);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  await next.click();
  const selector = page.getByRole("combobox");
  await expect(selector).toHaveValue("-1");
  await selector.selectOption("1");
  await expect.poll(() => page.evaluate(keep => keep
    ? (window.tailscaleFixture as any).selectLanCalls.length
    : (window.tailscaleFixture as any).networkCalls.length, keepTailscale)).toBe(1);
  if (keepTailscale) expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  const ready = locale === "zh" ? "本机入口已就绪" : "Host endpoint ready";
  await expect(body.getByText(ready, { exact: true })).toBeVisible();
  await expect(body.locator("code").filter({ hasText: "https://172.17.0.1:8788" })).toBeVisible();
  const routes = await page.evaluate(() => (window.tailscaleFixture as any).shared);
  expect(routes[0].name).toBe(keepTailscale ? "Tailscale" : "Direct");
  await page.getByRole("button", { name: "关闭本机对外连接", exact: true }).click();
  await page.evaluate(() => (window.tailscaleFixture as any).renderSettings());
  await expect(page.getByText(ready, { exact: true })).toBeVisible();
  await expect(next).toHaveCount(0);
});


test("an older host with Tailscale explains manual pairing instead of repeating a LAN selection it cannot save", async ({ page }) => {
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.lanSelectionRequired = true; f.state.selectionAvailable = false; f.renderSettings();
  });
  await expect(page.getByText(/此主机暂不支持同时保存局域网选择与 Tailscale/)).toBeVisible();
  await expect(page.getByRole("button", { name: "选择连接地址", exact: true })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "重新准备线路", exact: true })).toHaveCount(0);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
});

test("WindowsFirewallNotice stacks vertically inside LocalConnectionSettings and invokes desktop_network_settings with fallback", async ({ page }) => {
  await page.evaluate(() => {
    Object.assign(window, { isTauri: true });
    const f = window.tailscaleFixture as any;
    f.state.local.lan = { enabled: false, listening: false };
    f.state.candidates = [{ url: "https://192.168.10.20:8788", address: "192.168.10.20", interfaceName: "Wi-Fi", adapterKind: "wifi", hasDefaultRoute: true }];
    f.state.windowsFirewall = {
      supported: true,
      port: 8788,
      networkCategory: "public",
      privateFirewallEnabled: true,
      ruleAllowed: false,
      blockingRuleDetected: false,
      inspectionAvailable: true,
    };
    f.renderSettings();
  });
  await page.getByRole("button", { name: "开启局域网访问", exact: true }).click();
  const notice = page.locator(".local-access-body .windows-firewall-notice");
  await expect(notice).toBeVisible();
  const layout = await notice.evaluate(el => {
    const head = el.querySelector(".windows-firewall-notice-head")!.getBoundingClientRect();
    const paragraph = el.querySelector("p")!.getBoundingClientRect();
    const button = el.querySelector("button")!.getBoundingClientRect();
    return {
      display: getComputedStyle(el).display,
      headBottom: head.bottom,
      paragraphTop: paragraph.top,
      paragraphBottom: paragraph.bottom,
      buttonTop: button.top,
    };
  });
  expect(layout.display).toBe("grid");
  expect(layout.headBottom).toBeLessThanOrEqual(layout.paragraphTop + 1);
  expect(layout.paragraphBottom).toBeLessThanOrEqual(layout.buttonTop + 1);

  const openButton = notice.getByRole("button", { name: "打开 Windows 网络设置", exact: true });
  await openButton.click();
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture.state as any).networkSettingsCalls)).toBe(1);
  await expect(notice.getByRole("alert")).toHaveCount(0);

  await page.evaluate(() => { (window.tailscaleFixture.state as any).networkSettingsFail = true; });
  await openButton.click();
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture.state as any).networkSettingsCalls)).toBe(2);
  await expect(notice.getByRole("alert")).toContainText("无法自动打开设置");

  // Private network needing an inbound rule also renders as a stacked vertical grid with command row.
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.windowsFirewall = {
      supported: true,
      port: 8788,
      networkCategory: "private",
      privateFirewallEnabled: true,
      ruleAllowed: false,
      blockingRuleDetected: false,
      inspectionAvailable: true,
    };
  });
  await page.getByText("连接说明与排查", { exact: true }).click();
  await page.getByRole("button", { name: "重新准备线路", exact: true }).click();
  const commandBox = notice.locator(".windows-firewall-command");
  await expect(commandBox).toBeVisible();
  const privateLayout = await notice.evaluate(el => {
    const head = el.querySelector(".windows-firewall-notice-head")!.getBoundingClientRect();
    const paragraph = el.querySelector("p")!.getBoundingClientRect();
    const cmd = el.querySelector(".windows-firewall-command")!.getBoundingClientRect();
    return { display: getComputedStyle(el).display, headBottom: head.bottom, paragraphTop: paragraph.top, paragraphBottom: paragraph.bottom, cmdTop: cmd.top };
  });
  expect(privateLayout.display).toBe("grid");
  expect(privateLayout.headBottom).toBeLessThanOrEqual(privateLayout.paragraphTop + 1);
  expect(privateLayout.paragraphBottom).toBeLessThanOrEqual(privateLayout.cmdTop + 1);
});

test("Issue #369: preparing Tailscale in DeviceInviteCode preserves signed [LAN, VPS] across reopen without writing directory", async ({ page }) => {
  await page.evaluate(ca => {
    const f = window.tailscaleFixture as any;
    f.shared.splice(0, f.shared.length,
      { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority: ca },
      { name: "VPS", url: "https://relay.example.test" },
    );
    f.state.local = { lan: { enabled: true, listening: true }, tailscale: { enabled: false, listening: false } };
    f.renderDeviceInvite();
  }, certificateAuthority);
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await page.getByText("其他连接方式", { exact: true }).click();
  await page.getByRole("button", { name: "设置其他连接方式", exact: true }).click();
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await expect.poll(async () => parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()))).toMatchObject({
    v: 1,
    kind: "connect",
    routes: [
      { name: "Tailscale", url: "https://100.101.102.103:8788", certificateAuthority },
      { name: "VPS", url: "https://relay.example.test" },
    ],
  });
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).selectLanCalls)).toEqual([]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared)).toEqual([
    { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority },
    { name: "VPS", url: "https://relay.example.test" },
  ]);
  const routeSelect = page.getByRole("combobox", { name: "新设备通过什么网络连接？" });
  await expect(routeSelect.locator("option")).toHaveCount(3);

  // Reopen DeviceInviteCode: both LAN and Tailscale remain discoverable, and signed [LAN, VPS] stays intact.
  await page.evaluate(() => (window.tailscaleFixture as any).renderDeviceInvite());
  await expect(page.getByRole("combobox", { name: "新设备通过什么网络连接？" }).locator("option")).toHaveCount(3);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared)).toEqual([
    { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority },
    { name: "VPS", url: "https://relay.example.test" },
  ]);
});

test("Issue #369: older host without host-routes preserves signed [LAN, VPS] while still showing a Tailscale QR", async ({ page }) => {
  await page.evaluate(ca => {
    const f = window.tailscaleFixture as any;
    f.shared.splice(0, f.shared.length,
      { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority: ca },
      { name: "VPS", url: "https://relay.example.test" },
    );
    f.state.legacy = true;
    f.renderNetwork("pairing");
  }, certificateAuthority);
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await expect(page.getByRole("alert")).toContainText("自动同步局域网与 Tailscale 多条线路需要先更新本机主机");
  const payload = parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()));
  expect(payload).toMatchObject({
    v: 1,
    kind: "connect",
    routes: [
      { name: "Tailscale", url: "https://100.101.102.103:8788", certificateAuthority },
      { name: "VPS", url: "https://relay.example.test" },
    ],
  });
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared)).toEqual([
    { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority },
    { name: "VPS", url: "https://relay.example.test" },
  ]);
});

test("Issue #369: LocalConnectionSettings preserves [LAN, VPS] on Tailscale enable and allows deliberate owner switch preserving VPS", async ({ page }) => {
  await page.evaluate(ca => {
    const f = window.tailscaleFixture as any;
    f.shared.splice(0, f.shared.length,
      { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority: ca },
      { name: "VPS", url: "https://relay.example.test" },
    );
    f.state.local = { lan: { enabled: true, listening: true }, tailscale: { enabled: false, listening: false } };
    f.renderSettings();
  }, certificateAuthority);
  await expect(page.getByText("本机入口已就绪", { exact: true })).toBeVisible();
  await settings(page, "tailscale");
  await page.getByRole("button", { name: "开启 Tailscale 访问", exact: true }).click();
  await expect(page.getByText("本机入口已就绪", { exact: true })).toBeVisible();
  await expect(page.getByLabel("连接地址 1", { exact: true })).toHaveText("https://100.101.102.103:8788");
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).selectLanCalls)).toEqual([]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared)).toEqual([
    { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority },
    { name: "VPS", url: "https://relay.example.test" },
  ]);

  const switchToTs = page.getByRole("button", { name: "改为向网络共享 Tailscale 线路", exact: true });
  await expect(switchToTs).toBeVisible();
  for (const width of [320, 390, 1360]) {
    await page.setViewportSize({ width, height: 820 });
    await switchToTs.scrollIntoViewIfNeeded();
    await expect(switchToTs).toBeInViewport();
    expect(await page.locator(".local-connection-settings").evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  }

  // Deliberate owner switch to Tailscale uses atomic share-direct and preserves VPS fallback.
  await switchToTs.click();
  await expect(page.getByText("已将向网络共享的直连线路切换为 Tailscale，备用中转保持不变。", { exact: true })).toBeVisible();
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared)).toEqual([
    { name: "Tailscale", url: "https://100.101.102.103:8788", certificateAuthority },
    { name: "VPS", url: "https://relay.example.test" },
  ]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([{
    operation: "share-direct",
    networkId: "network-fixture",
    route: { name: "Tailscale", url: "https://100.101.102.103:8788", certificateAuthority },
  }]);

  // Switch back deliberately to LAN while preserving VPS.
  await settings(page, "network");
  const switchToLan = page.getByRole("button", { name: "改为向网络共享局域网线路", exact: true });
  await expect(switchToLan).toBeVisible();
  await switchToLan.click();
  await expect(page.getByText("已将向网络共享的直连线路切换为局域网，备用中转保持不变。", { exact: true })).toBeVisible();
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared)).toEqual([
    { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority },
    { name: "VPS", url: "https://relay.example.test" },
  ]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toHaveLength(2);
});

test("Issue #369 R2: blocks switching during replacement_pending, shows waiting notice on non-coordinator, preserves concurrent VPS and [VPS, LAN] order", async ({ page }) => {
  // 1. replacement_pending hides the switch button so stale addresses cannot be published.
  await page.evaluate(ca => {
    const f = window.tailscaleFixture as any;
    f.shared.splice(0, f.shared.length,
      { name: "VPS", url: "https://relay.example.test" },
      { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority: ca },
    );
    f.state.local = { lan: { enabled: true, listening: true }, tailscale: { enabled: true, listening: true } };
    f.state.replacementPending = true;
    f.renderSettings();
  }, certificateAuthority);
  await settings(page, "tailscale");
  await expect(page.getByText("主机地址正在更新，以下地址可能尚未生效。", { exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "改为向网络共享 Tailscale 线路", exact: true })).toHaveCount(0);

  // 2. Re-preparing LAN when signed directory order is [VPS, LAN] performs ZERO directory writes.
  await settings(page, "network");
  await page.getByText("连接说明与排查", { exact: true }).click();
  await page.getByRole("button", { name: "重新准备线路", exact: true }).click();
  await expect(page.getByText("本机入口已就绪", { exact: true })).toBeVisible();
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared)).toEqual([
    { name: "VPS", url: "https://relay.example.test" },
    { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority },
  ]);

  // 3. If address becomes stale between render and click (or server rejects managed_direct_route_unavailable),
  //    refreshes cleanly with honest guidance and leaves directory untouched.
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.replacementPending = false;
  });
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await settings(page, "tailscale");
  const switchBtn = page.getByRole("button", { name: "改为向网络共享 Tailscale 线路", exact: true });
  await expect(switchBtn).toBeVisible();
  await page.evaluate(() => { (window.tailscaleFixture.state as any).replacementPending = true; });
  await switchBtn.click();
  await expect(page.getByRole("alert")).toContainText("本机连接地址已变化或尚未就绪");
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);

  // 4. Non-coordinator Hub returning sync="waiting" reports waiting-for-coordinator rather than network-wide completion,
  //    and atomic share-direct preserves a VPS added concurrently while the request is held.
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.replacementPending = false;
    f.state.syncStatus = "waiting";
    f.holdRoutes();
  });
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await page.getByRole("button", { name: "改为向网络共享 Tailscale 线路", exact: true }).click();
  await expect.poll(() => page.evaluate(() => (window.tailscaleFixture as any).networkCalls.length)).toBe(1);
  // Another owner updates VPS while switch is in flight:
  await page.evaluate(ca => {
    const f = window.tailscaleFixture as any;
    f.shared.splice(0, f.shared.length,
      { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority: ca },
      { name: "VPS", url: "https://relay-concurrent.example.test" },
    );
    f.releaseRoutes();
  }, certificateAuthority);
  await expect(page.getByText("本机已将首选共享直连线路保存为 Tailscale（备用中转保持不变），正在等待协调主机同步给其他网络成员。", { exact: true })).toBeVisible();
  expect(await page.evaluate(() => (window.tailscaleFixture as any).shared)).toEqual([
    { name: "Tailscale", url: "https://100.101.102.103:8788", certificateAuthority },
    { name: "VPS", url: "https://relay-concurrent.example.test" },
  ]);
});

test("Issue #369 R3: older Host without share-direct hides switch button with upgrade guidance, and lost ack reconciles honestly", async ({ page }) => {
  // 1. Older Host with host-routes.v1 but without host-routes.share-direct.v1:
  //    never offers the non-atomic switch button; shows honest upgrade guidance.
  await page.evaluate(ca => {
    const f = window.tailscaleFixture as any;
    f.shared.splice(0, f.shared.length,
      { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority: ca },
      { name: "VPS", url: "https://relay.example.test" },
    );
    f.state.local = { lan: { enabled: true, listening: true }, tailscale: { enabled: true, listening: true } };
    f.state.sharedDirectAvailable = false;
    f.renderSettings();
  }, certificateAuthority);
  await settings(page, "tailscale");
  await expect(page.getByRole("button", { name: "改为向网络共享 Tailscale 线路", exact: true })).toHaveCount(0);
  await expect(page.getByText(/请先更新本机主机，或在「同步主机地址」中核对后确认/)).toBeVisible();
  expect(await page.evaluate(() => (window.tailscaleFixture as any).networkCalls)).toEqual([]);

  // 2. Lost ack after Hub commit when reconciliation read succeeds -> reports switched, NEVER "原线路保持不变".
  await page.getByRole("button", { name: "关闭本机对外连接", exact: true }).click();
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.sharedDirectAvailable = true;
    f.state.dropAckAfterCommit = true;
    f.state.failRefreshAfterDrop = false;
    f.renderSettings();
  });
  await settings(page, "tailscale");
  await page.getByRole("button", { name: "改为向网络共享 Tailscale 线路", exact: true }).click();
  await expect(page.getByText("已将向网络共享的直连线路切换为 Tailscale，备用中转保持不变。", { exact: true })).toBeVisible();
  await expect(page.getByText(/原线路保持不变/)).toHaveCount(0);

  // 3. Lost ack after Hub commit when reconciliation read also fails -> reports uncertain with refresh guidance, NEVER "原线路保持不变".
  await settings(page, "network");
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.dropAckAfterCommit = true;
    f.state.failRefreshAfterDrop = true;
  });
  await page.getByRole("button", { name: "改为向网络共享局域网线路", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("未收到完整确认，暂无法确认共享直连线路是否已切换");
  await expect(page.getByText(/原线路保持不变/)).toHaveCount(0);
  await expect(page.getByRole("button", { name: "刷新状态", exact: true })).toBeVisible();
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await expect(page.getByRole("button", { name: "改为向网络共享局域网线路", exact: true })).toHaveCount(0);

  // 4. Post-commit 401 device_revoked (session invalidated between commit and reply) -> reconciles / stays uncertain, NEVER claims "原线路保持不变".
  await settings(page, "tailscale");
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.switchHttpError = { status: 401, code: "device_revoked", afterCommit: true };
    f.state.failRefreshAfterDrop = true;
  });
  await page.getByRole("button", { name: "改为向网络共享 Tailscale 线路", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("未收到完整确认，暂无法确认共享直连线路是否已切换");
  await expect(page.getByText(/原线路保持不变/)).toHaveCount(0);
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await expect(page.getByRole("button", { name: "改为向网络共享 Tailscale 线路", exact: true })).toHaveCount(0);

  // 5. Proxy returns 502 early before delayed forwarded commit -> first reconciliation still sees old route;
  //    MUST NOT assert "原线路保持不变", and a later refresh sees the delayed commit cleanly.
  await settings(page, "network");
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.switchHttpError = { status: 502, code: "bad_gateway", afterCommit: false };
  });
  await page.getByRole("button", { name: "改为向网络共享局域网线路", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("未收到完整确认，当前读到的共享直连线路尚未切换");
  await expect(page.getByText(/原线路保持不变/)).toHaveCount(0);
  // Delayed forwarded POST commits on Hub afterwards:
  await page.evaluate(ca => {
    const f = window.tailscaleFixture as any;
    f.shared.splice(0, f.shared.length,
      { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority: ca },
      { name: "VPS", url: "https://relay.example.test" },
    );
  }, certificateAuthority);
  await page.getByRole("button", { name: "刷新状态", exact: true }).click();
  await expect(page.getByRole("button", { name: "改为向网络共享局域网线路", exact: true })).toHaveCount(0);
});

for (const entry of [{ name: "adding a device", render: "render", open: "生成局域网二维码" }, { name: "the connection settings", render: "renderSettings", method: "tailscale", open: "开启 Tailscale 访问" }])
  test(`opening the connection from ${entry.name} asks before it interrupts running work`, async ({ page }) => {
    const opened = () => page.evaluate(() => (window.tailscaleFixture as any).state.opened as unknown[]);
    await page.evaluate(({ render, method }) => { const f = window.tailscaleFixture as any; f.state.busy = { bots: 1, needsAnswer: false }; f[render](method); }, entry);
    await page.getByRole("button", { name: entry.open, exact: true }).click();
    const question = page.getByRole("dialog", { name: "有 Bot 正在工作", exact: true });
    await expect(question).toContainText("1 个 Bot 正在工作。");
    await question.getByRole("button", { name: "返回", exact: true }).click();
    await expect(question).toHaveCount(0);
    expect(await opened()).toEqual([]);

    // The work ends while the window waits: the connection opens by itself.
    await page.getByRole("button", { name: entry.open, exact: true }).click();
    await question.getByRole("button", { name: "等手头任务跑完再开启", exact: true }).click();
    const waiting = page.getByRole("dialog", { name: "正在等手头任务跑完", exact: true });
    await expect(waiting).toContainText("做完后会自动开启。");
    await page.evaluate(() => { (window.tailscaleFixture as any).state.busy = undefined; });
    await expect(waiting).toHaveCount(0, { timeout: 15_000 });
    expect(await opened()).toEqual([{ ifBusy: "report" }]);
  });

test("manual Tailscale: empty input omits tailscaleAddress and shows no manual readiness note", async ({ page }) => {
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  const disclosure = page.locator("details", { hasText: "使用 Surge 等内置 Tailscale？手动填写地址" });
  await expect(disclosure).toBeVisible();
  await expect(disclosure).not.toHaveAttribute("open", "");
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  const requests = await page.evaluate(() => (window.tailscaleFixture as any).state.requests as Array<{ action: string; device?: Record<string, unknown> }>);
  expect(requests).toHaveLength(1);
  expect(requests[0]!.action).toBe("tailscale");
  expect(requests[0]!.device).toEqual({ ifBusy: "report" });
  expect("tailscaleAddress" in (requests[0]!.device ?? {})).toBe(false);
  await expect(page.getByText("已确认本机入口就绪；手机能否连上，还取决于代理是否允许接入，请用手机扫码确认。", { exact: true })).toHaveCount(0);
});

test("manual Tailscale: saved manual address without input shows proxy readiness note", async ({ page }) => {
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.manualTailscale = true;
    f.state.tailscaleAddress = "100.64.0.1";
  });
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await expect(page.getByText("已确认本机入口就绪；手机能否连上，还取决于代理是否允许接入，请用手机扫码确认。", { exact: true })).toBeVisible();
  const savedRequests = await page.evaluate(() => (window.tailscaleFixture as any).state.requests as Array<{ action: string; device?: Record<string, unknown> }>);
  expect(savedRequests).toEqual([{ action: "tailscale", device: { ifBusy: "report" } }]);
});

test("manual Tailscale: no_tailscale auto-expands disclosure, fills address, decodes QR with CA, and fits 320/390/1360", async ({ page }) => {
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.evaluate(() => { (window.tailscaleFixture as any).state.failError = "desktop_host_operation_failed|exit=1|reason=no_tailscale"; });
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  const disclosure = page.locator("details", { hasText: "使用 Surge 等内置 Tailscale？手动填写地址" });
  await expect(disclosure).toHaveAttribute("open", "");
  await expect(page.getByRole("alert")).toContainText("没有检测到 Tailscale 网卡");
  const input = page.getByLabel("本机的 Tailscale 地址", { exact: true });
  await expect(input).toBeVisible();
  await expect(input).toHaveAttribute("placeholder", "100.x.x.x 或 *.ts.net 域名");
  await expect(disclosure).toContainText("allow-peer-access");

  for (const width of [320, 390, 1360]) {
    await page.setViewportSize({ width, height: 900 });
    await input.scrollIntoViewIfNeeded();
    await expect(input).toBeInViewport();
    expect(await page.locator(".desktop-host-invite").evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  }

  await page.evaluate(() => { (window.tailscaleFixture as any).state.failError = ""; });
  await input.fill("  100.64.0.1  ");
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await expect(page.getByText("已确认本机入口就绪；手机能否连上，还取决于代理是否允许接入，请用手机扫码确认。", { exact: true })).toBeVisible();
  const payload = parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()));
  expect(payload).toMatchObject({
    kind: "connect",
    deployment: "computer",
    routes: [{ name: "Tailscale", url: "https://100.64.0.1:8788", certificateAuthority }],
  });
  const requests = await page.evaluate(() => (window.tailscaleFixture as any).state.requests as Array<{ action: string; device?: Record<string, unknown> }>);
  expect(requests.at(-1)).toEqual({ action: "tailscale", device: { ifBusy: "report", tailscaleAddress: "100.64.0.1" } });

  for (const width of [320, 390, 1360]) {
    await page.setViewportSize({ width, height: 900 });
    await page.locator(".pair-qr").scrollIntoViewIfNeeded();
    await expect(page.locator(".pair-qr")).toBeInViewport();
    expect(await page.locator(".desktop-host-invite").evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  }
});

test("manual Tailscale: invalid address blocks request with alert and aria-invalid; switching method or host clears error", async ({ page }) => {
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByText("使用 Surge 等内置 Tailscale？手动填写地址", { exact: true }).click();
  const input = page.getByLabel("本机的 Tailscale 地址", { exact: true });
  await input.fill("192.168.1.2");
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(input).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByRole("alert")).toBeVisible();
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual([]);

  // Switching method clears the validation error.
  await page.getByRole("button", { name: "同一 Wi-Fi", exact: true }).click();
  await expect(page.getByRole("alert")).toHaveCount(0);

  // Switching back and triggering an error, then switching host clears error and QR.
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByText("使用 Surge 等内置 Tailscale？手动填写地址", { exact: true }).click();
  await input.fill("100.64.0.1:8788");
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(input).toHaveAttribute("aria-invalid", "true");
  await expect(page.getByRole("alert")).toBeVisible();
  await page.evaluate(() => (window.tailscaleFixture as any).render(`MCowBQYDK2VwAyEA${"k".repeat(44)}`));
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(page.locator(".pair-qr")).toHaveCount(0);
});

test("manual Tailscale: busy wait-for-idle forwards the normalized address", async ({ page }) => {
  const tsDomain = "MacMini.TailNet." + "ts.net.";
  const normalizedDomain = "macmini.tailnet." + "ts.net";

  await page.evaluate(() => { (window.tailscaleFixture as any).state.busy = { bots: 1, needsAnswer: false }; });
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByText("使用 Surge 等内置 Tailscale？手动填写地址", { exact: true }).click();
  await page.getByLabel("本机的 Tailscale 地址", { exact: true }).fill(`  ${tsDomain}  `);
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  const question = page.getByRole("dialog", { name: "有 Bot 正在工作", exact: true });
  await question.getByRole("button", { name: "等手头任务跑完再开启", exact: true }).click();
  const waiting = page.getByRole("dialog", { name: "正在等手头任务跑完", exact: true });
  await expect(waiting).toBeVisible();
  await page.evaluate(() => { (window.tailscaleFixture as any).state.busy = undefined; });
  await expect(waiting).toHaveCount(0, { timeout: 15_000 });
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  const waitOpened = await page.evaluate(() => (window.tailscaleFixture as any).state.opened as unknown[]);
  expect(waitOpened).toEqual([{ ifBusy: "report", tailscaleAddress: normalizedDomain }]);
});

test("manual Tailscale: busy interrupt forwards the normalized address", async ({ page }) => {
  await page.evaluate(() => { (window.tailscaleFixture as any).state.busy = { bots: 1, needsAnswer: false }; });
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByText("使用 Surge 等内置 Tailscale？手动填写地址", { exact: true }).click();
  await page.getByLabel("本机的 Tailscale 地址", { exact: true }).fill(" 100.64.0.1 ");
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  const interruptDialog = page.getByRole("dialog", { name: "有 Bot 正在工作", exact: true });
  await interruptDialog.getByRole("button", { name: "不等了，现在就开启（会中断当前任务）", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  const interruptOpened = await page.evaluate(() => (window.tailscaleFixture as any).state.opened as unknown[]);
  expect(interruptOpened).toEqual([{ tailscaleAddress: "100.64.0.1" }]);
});

test("manual Tailscale: changePort screen omits tailscaleAddress", async ({ page }) => {
  await page.evaluate(() => { (window.tailscaleFixture as any).renderChangePort(); });
  await page.getByRole("button", { name: "确认更换端口", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  const portRequests = await page.evaluate(() => (window.tailscaleFixture as any).state.requests as Array<{ action: string; device?: Record<string, unknown> }>);
  expect(portRequests).toEqual([{ action: "tailscale", device: { ifBusy: "report", reallocatePort: true } }]);
});

test("manual Tailscale: tailscale_interface_present guidance and English translations", async ({ page }) => {
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByText("使用 Surge 等内置 Tailscale？手动填写地址", { exact: true }).click();
  await page.getByLabel("本机的 Tailscale 地址", { exact: true }).fill("100.64.0.1");
  await page.evaluate(() => { (window.tailscaleFixture as any).state.failError = "desktop_host_operation_failed|exit=1|reason=tailscale_interface_present"; });
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("alert")).toHaveText("检测到本机的官方 Tailscale，请清空手动地址后重试。");

  // English translations for disclosure, error, and manual readiness note.
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.setLocale("en");
    f.state.failError = "desktop_host_operation_failed|exit=1|reason=no_tailscale";
    f.render();
  });
  await page.getByRole("button", { name: "Remote access with Tailscale", exact: true }).click();
  await page.getByRole("button", { name: "Generate Tailscale QR code", exact: true }).click();
  await expect(page.getByRole("alert")).toHaveText("No Tailscale network interface was detected. If you use built-in Tailscale in Surge or similar, enter this computer’s Tailscale address under \"Enter address manually\".");
  const enDisclosure = page.locator("details[open]");
  await expect(enDisclosure).toBeVisible();
  await expect(enDisclosure.locator("summary")).toHaveText("Using built-in Tailscale in Surge or similar? Enter address manually");
  await expect(enDisclosure).toContainText("For Tailscale setups without a system network interface. Your proxy must allow inbound access from other devices and forward connections to this computer (enable allow-peer-access in Surge).");
  const enInput = page.getByLabel("This computer’s Tailscale address", { exact: true });
  await expect(enInput).toBeVisible();
  await expect(enInput).toHaveAttribute("placeholder", "100.x.x.x or *.ts.net domain");
  await page.evaluate(() => { (window.tailscaleFixture as any).state.failError = ""; });
  await enInput.fill("100.64.0.1");
  await page.getByRole("button", { name: "Generate Tailscale QR code", exact: true }).click();
  await expect(page.getByRole("img", { name: "Connection QR code", exact: true })).toBeVisible();
  await expect(page.getByText("This computer’s endpoint is ready. Whether your phone can connect also depends on whether your proxy allows inbound access—scan the QR code on your phone to verify.", { exact: true })).toBeVisible();
});

test("manual Tailscale rework: DeviceInviteCode handoff shows proxy readiness note only for prepared App route", async ({ page }) => {
  await page.evaluate(ca => {
    const f = window.tailscaleFixture as any;
    f.shared.splice(0, f.shared.length,
      { name: "Direct", url: "https://192.168.10.20:8788", certificateAuthority: ca },
      { name: "VPS", url: "https://relay.example.test" },
    );
    f.state.local = { lan: { enabled: true, listening: true }, tailscale: { enabled: false, listening: false } };
    f.renderDeviceInvite();
  }, certificateAuthority);
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await page.getByText("其他连接方式", { exact: true }).click();
  await page.getByRole("button", { name: "设置其他连接方式", exact: true }).click();
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByText("使用 Surge 等内置 Tailscale？手动填写地址", { exact: true }).click();
  await page.getByLabel("本机的 Tailscale 地址", { exact: true }).fill("100.64.0.1");
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();

  const noteText = "已确认本机入口就绪；手机能否连上，还取决于代理是否允许接入，请用手机扫码确认。";
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  await expect(page.getByText(noteText, { exact: true })).toBeVisible();
  await expect.poll(async () => parsePairingLink(await page.evaluate(() => window.tailscaleFixture.decode()))).toMatchObject({
    kind: "connect",
    routes: [
      { name: "Tailscale", url: "https://100.64.0.1:8788", certificateAuthority },
      { name: "VPS", url: "https://relay.example.test" },
    ],
  });

  // Switching to another route hides the manual Tailscale note.
  const routeSelect = page.getByRole("combobox", { name: "新设备通过什么网络连接？" });
  await routeSelect.selectOption("https://192.168.10.20:8788");
  await expect(page.getByText(noteText, { exact: true })).toHaveCount(0);

  // Switching back to the prepared route restores the note; switching target to browser hides it.
  await routeSelect.selectOption("https://100.64.0.1:8788");
  await expect(page.getByText(noteText, { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "浏览器", exact: true }).click();
  await expect(page.getByText(noteText, { exact: true })).toHaveCount(0);
});

test("manual Tailscale rework: invalid address while disclosure collapsed auto-expands, focuses input, and links alert via aria-describedby", async ({ page }) => {
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  const disclosure = page.locator("details", { hasText: "使用 Surge 等内置 Tailscale？手动填写地址" });
  await disclosure.locator("summary").click();
  const input = page.getByLabel("本机的 Tailscale 地址", { exact: true });
  await input.fill("192.168.1.2");
  // Collapse the disclosure before clicking generate.
  await disclosure.locator("summary").click();
  await expect(disclosure).not.toHaveAttribute("open", "");
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();

  await expect(disclosure).toHaveAttribute("open", "");
  const alert = page.getByRole("alert");
  await expect(alert).toBeVisible();
  await expect(input).toHaveAttribute("aria-invalid", "true");
  await expect(input).toBeFocused();
  const describedBy = await input.getAttribute("aria-describedby");
  expect(describedBy).toBeTruthy();
  await expect(alert).toHaveAttribute("id", describedBy!);
  expect(await page.evaluate(() => window.tailscaleFixture.state.calls)).toEqual([]);
});

test("manual Tailscale rework: switching method clears the entered manual address so next generate omits tailscaleAddress", async ({ page }) => {
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByText("使用 Surge 等内置 Tailscale？手动填写地址", { exact: true }).click();
  await page.getByLabel("本机的 Tailscale 地址", { exact: true }).fill("100.64.0.1");
  await page.getByRole("button", { name: "同一 Wi-Fi", exact: true }).click();
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
  const requests = await page.evaluate(() => (window.tailscaleFixture as any).state.requests as Array<{ action: string; device?: Record<string, unknown> }>);
  expect(requests).toEqual([{ action: "tailscale", device: { ifBusy: "report" } }]);
});

test("manual Tailscale rework: LocalConnectionSettings keeps generic error on no_tailscale without mentioning manual input", async ({ page }) => {
  await page.evaluate(() => {
    const f = window.tailscaleFixture as any;
    f.state.failError = "desktop_host_operation_failed|exit=1|reason=no_tailscale";
    f.renderSettings();
  });
  await settings(page, "tailscale");
  await page.getByRole("button", { name: "开启 Tailscale 访问", exact: true }).click();
  const alert = page.getByRole("alert");
  await expect(alert).toHaveText("未能建立 Tailscale 连接。请确认电脑已安装并连接 Tailscale，然后重试。");
});

test("manual Tailscale rework: runtime_update_required with manual address shows host runtime upgrade guidance", async ({ page }) => {
  await page.getByRole("button", { name: "Tailscale 异地连接", exact: true }).click();
  await page.getByText("使用 Surge 等内置 Tailscale？手动填写地址", { exact: true }).click();
  await page.getByLabel("本机的 Tailscale 地址", { exact: true }).fill("100.64.0.1");
  await page.evaluate(() => { (window.tailscaleFixture as any).state.failError = "desktop_host_operation_failed|exit=1|reason=runtime_update_required"; });
  await page.getByRole("button", { name: "生成 Tailscale 二维码", exact: true }).click();
  await expect(page.getByRole("alert")).toHaveText("正在运行的主机组件与此 App 不兼容，请更新主机组件。原身份、授权和聊天记录保留。");
});
