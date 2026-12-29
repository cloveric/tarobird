import { test, expect, type Page } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import type { ViteDevServer } from "vite";
import { desktopTls } from "../../src/hub/desktop-tls.js";
import { HOST_ROUTES_PATH } from "../../src/client-protocol/host-routes.js";
import { PAIRING_INVITES_PATH, PAIRING_INVITE_REVOKE_PATH } from "../../src/client-protocol/pairing-invites.js";
import { parsePairingLink } from "../src/pairing-link.js";
import type { HostSpec } from "./fixtures/device-invite.js";
import { createServer } from "./fixtures/vite.js";

// The invitation belongs to the dialog, not to what it currently shows: only
// closing it or asking for a new code may end one.
const keyA = `MCowBQYDK2VwAyEA${"a".repeat(44)}`, keyB = `MCowBQYDK2VwAyEA${"b".repeat(44)}`;
const lan = "https://192.168.10.20:8788", tailnet = "https://100.64.0.1:8788";
let server: ViteDevServer, directory: string, ca: string;
test.beforeAll(async () => {
  directory = await mkdtemp(path.join(os.tmpdir(), "device-invite-columns-"));
  ({ certificateAuthority: ca } = await desktopTls(directory, ["192.168.10.20", "100.64.0.1"]));
  server = await createServer({ server: { host: "127.0.0.1", port: 0 } }); await server.listen();
});
test.afterAll(async () => { await server?.close(); await rm(directory, { recursive: true, force: true }); });
test.beforeEach(async ({ page }) => {
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/device-invite.html");
  await page.waitForFunction(() => !!window.inviteFixture);
  await page.evaluate(value => window.inviteFixture.configure(value), ca);
});
const add = (page: Page, label: string, spec: HostSpec) => page.evaluate(([l, s]) => window.inviteFixture.add(l, s), [label, spec] as const);
const show = (page: Page, label: string, localHost = false) => page.evaluate(([l, local]) => window.inviteFixture.show(l, local), [label, localHost] as const);
const requests = async (page: Page) => (await page.evaluate(() => window.inviteFixture.calls())).http;
const invitations = async (page: Page) => (await requests(page)).filter(call => call.method === "POST").map(call => call.path);
const invite = async (page: Page) => {
  const [link] = await page.evaluate(() => window.inviteFixture.decodeAll());
  const payload = parsePairingLink(link!); if (payload.kind !== "connect") throw new Error("expected a connection code");
  return payload;
};
const qr = (page: Page) => page.getByRole("img", { name: "连接二维码", exact: true });
const target = (page: Page, name: string) => page.getByRole("group", { name: "新设备类型", exact: true }).getByRole("button", { name, exact: true });
const route = (name: "Direct" | "Tailscale", url: string) => ({ source: "managed" as const, route: { name, url, certificateAuthority: ca } });

test("choosing another kind of device or re-reading routes keeps the one invitation", async ({ page }) => {
  await add(page, "A", { key: keyA, hostRouteSelfCheckAvailable: true,
    view: { routes: [route("Direct", lan), route("Tailscale", tailnet)], lan: { enabled: true, listening: true }, tailscale: { enabled: true, listening: true } },
    selfCheck: { results: [{ url: lan, name: "Direct", port: 8788, ok: true, reason: "ok", conflict: false }, { url: tailnet, name: "Tailscale", port: 8788, ok: true, reason: "ok", conflict: false }] } });
  await show(page, "A");
  await expect(qr(page)).toBeVisible();
  const first = (await invite(page)).invite; expect(first).toMatch(/^[A-Za-z0-9_-]{43}$/);

  await target(page, "另一台电脑").click();
  await expect(page.locator(".device-invite-guide")).toContainText("粘贴连接信息");
  expect((await invite(page)).invite).toBe(first);
  // No browser trusts these routes, so there is nothing to show here. The code
  // a phone may already have scanned must not be revoked by a look around.
  await target(page, "浏览器").click();
  await expect(page.locator(".device-invite-browser-cert")).toBeVisible();
  await expect(page.locator(".pair-qr")).toHaveCount(0);
  await expect(page.getByRole("button", { name: /^复制/ })).toHaveCount(0);
  await target(page, "手机或平板").click();
  await expect(qr(page)).toBeVisible(); expect((await invite(page)).invite).toBe(first);

  const before = await requests(page);
  await page.getByRole("button", { name: "重新读取线路", exact: true }).click();
  await expect.poll(async () => (await requests(page)).filter(call => call.path === HOST_ROUTES_PATH).length).toBe(before.filter(call => call.path === HOST_ROUTES_PATH).length + 1);
  await expect(qr(page)).toBeVisible(); expect((await invite(page)).invite).toBe(first);
  expect((await requests(page)).slice(before.length).every(call => call.method === "GET")).toBe(true);
  expect(await invitations(page)).toEqual([PAIRING_INVITES_PATH]);
  expect((await page.evaluate(() => window.inviteFixture.calls())).ipc).toEqual([]);

  // Another host is another invitation, and leaving this one ends its own.
  await add(page, "B", { key: keyB, view: { routes: [route("Direct", lan)], lan: { enabled: true, listening: true } } });
  await show(page, "B"); await expect(qr(page)).toBeVisible();
  expect((await invite(page)).hubPublicKey).toBe(keyB); expect((await invite(page)).invite).not.toBe(first);
  await expect.poll(async () => (await invitations(page)).filter(path => path === PAIRING_INVITE_REVOKE_PATH).length).toBe(1);
});

test("the network list shows its one arrow, clear of the text", async ({ page }) => {
  await add(page, "A", { key: keyA, view: { routes: [route("Direct", lan), route("Tailscale", tailnet)], lan: { enabled: true, listening: true }, tailscale: { enabled: true, listening: true } } });
  await show(page, "A");
  const list = page.locator(".device-invite-route-row select"); await expect(list).toBeVisible();
  const style = await list.evaluate(element => { const css = getComputedStyle(element);
    return { image: css.backgroundImage, repeat: css.backgroundRepeat, end: parseFloat(css.paddingRight) }; });
  expect(style.image).not.toBe("none");
  expect(style.repeat.split(", ").every(value => value === "no-repeat")).toBe(true);
  expect(style.end).toBeGreaterThanOrEqual(24);
});

test("the page shows only a masked link; the real one reaches the clipboard and nothing else", async ({ page }) => {
  await add(page, "A", { key: keyA, view: { routes: [route("Direct", lan)], lan: { enabled: true, listening: true } } });
  await show(page, "A"); await expect(qr(page)).toBeVisible();
  const secret = (await invite(page)).invite!;
  await expect(page.locator(".pair-link-bar code")).toHaveText(/^tarocub:\/\/pair\?data=•+$/);
  await expect(page.locator(".pair-link-bar code")).toHaveAttribute("aria-hidden", "true");
  await page.getByRole("button", { name: "复制连接信息", exact: true }).click();
  const copied = await page.evaluate(() => window.inviteFixture.copied());
  expect(parsePairingLink(copied)).toMatchObject({ kind: "connect", invite: secret });
  const data = copied.slice(copied.indexOf("=") + 1);
  const leaks = await page.evaluate(([link, code]) => [...document.querySelectorAll<HTMLElement>("*")].flatMap(element => [
    ...[...element.attributes].filter(item => item.name !== "src").map(item => item.value), element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement ? element.value : "",
    ...[...element.childNodes].filter(node => node.nodeType === Node.TEXT_NODE && !["SCRIPT", "STYLE"].includes(element.tagName)).map(node => node.textContent ?? ""),
  ]).filter(text => text.includes(link!) || text.includes(code!)), [data, secret]);
  expect(leaks).toEqual([]);
  // Without clipboard access the link is offered for manual copying instead.
  await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async () => { throw new Error("denied"); } } }));
  await page.getByRole("button", { name: "复制连接信息", exact: true }).click();
  await expect(page.locator(".device-invite textarea")).toHaveValue(copied);
});

test("an ended code leaves a placeholder of the same size and nothing to scan or copy", async ({ page }) => {
  await add(page, "A", { key: keyA, inviteTtl: 4_000, view: { routes: [route("Direct", lan)], lan: { enabled: true, listening: true } } });
  await show(page, "A"); await expect(qr(page)).toBeVisible();
  const stage = page.locator(".device-invite-stage"), code = (await qr(page).boundingBox())!, before = (await stage.boundingBox())!;
  expect(code.width).toBeGreaterThanOrEqual(300); expect(code.width).toBe(code.height);
  await expect(page.locator(".pair-qr-placeholder")).toBeVisible({ timeout: 10_000 });
  await expect(page.locator(".pair-qr")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "复制连接信息", exact: true })).toHaveCount(0);
  await expect(page.locator(".pair-link-bar")).toHaveCount(0);
  const placeholder = (await page.locator(".pair-qr-placeholder").boundingBox())!, after = (await stage.boundingBox())!;
  expect(placeholder.width).toBe(code.width); expect(placeholder.height).toBe(code.height);
  expect(Math.abs(after.height - before.height)).toBeLessThanOrEqual(1);
  // It never renews by itself: a new code is a new invitation.
  expect(await invitations(page)).toEqual([PAIRING_INVITES_PATH]);
  await page.getByRole("button", { name: "重新生成二维码", exact: true }).click();
  await expect(qr(page)).toBeVisible(); expect(await invitations(page)).toEqual([PAIRING_INVITES_PATH, PAIRING_INVITES_PATH]);
});

test("two columns need both the width and the height; resizing never ends the invitation", async ({ page }) => {
  await add(page, "A", { key: keyA, view: { routes: [route("Direct", lan), route("Tailscale", tailnet)], lan: { enabled: true, listening: true }, tailscale: { enabled: true, listening: true } } });
  await show(page, "A");
  const box = page.locator(".device-invite"), steps = page.locator(".device-invite-guide > li");
  for (const [width, height, columns] of [[1280, 820, true], [761, 521, true], [760, 820, false], [1024, 520, false], [390, 844, false], [1280, 820, true]] as const) {
    await page.setViewportSize({ width, height });
    if (columns) await expect(box).toHaveAttribute("data-columns", "true"); else await expect(box).not.toHaveAttribute("data-columns");
    await expect(qr(page)).toBeVisible(); await expect(steps).toHaveCount(columns ? 3 : 0);
    const code = (await qr(page).boundingBox())!, copy = (await page.getByRole("button", { name: "复制连接信息", exact: true }).boundingBox())!;
    if (columns) expect(copy.x).toBeGreaterThan(code.x + code.width); else expect(copy.y).toBeGreaterThan(code.y + code.height - 1);
    // Enlarging really enlarges, in either layout and in a short window.
    await page.getByRole("button", { name: "放大二维码", exact: true }).click();
    const large = page.getByRole("dialog", { name: "放大二维码", exact: true });
    await expect.poll(async () => (await large.getByRole("img").boundingBox())?.width ?? 0, { message: `${width}x${height}` }).toBeGreaterThan(code.width + 20);
    await page.keyboard.press("Escape"); await expect(large).toHaveCount(0);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  }
  expect(await invitations(page)).toEqual([PAIRING_INVITES_PATH]);
});
