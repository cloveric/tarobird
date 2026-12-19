import { test, expect } from "@playwright/test";
import { parsePairingLink } from "../src/pairing-link.js";
import { noviceNetworkFixture } from "./fixtures/novice-network.js";
import { preparePairing } from "./fixtures/pairing-invite.js";
import { openSettings } from "./fixtures/settings.js";
import { waitForClientOnline } from "./fixtures/mobile.js";

test.use({ serviceWorkers: "block" });

for (const ownerWidth of [390, 1360]) test(`invitation survives moving the owner wizard to approval before a new device submits (${ownerWidth}px owner)`, async ({ page, browser }, info) => {
  test.setTimeout(90_000);
  // Real disposable HTTPS Hubs behind the existing browser transport fixture:
  // no fake owner API, capability, invitation, enrollment or approval response.
  const fixture = await noviceNetworkFixture();
  const secondContext = await browser.newContext({ viewport: { width: 390, height: 844 }, serviceWorkers: "block" });
  const second = await secondContext.newPage();
  const hub = fixture.hubs[0]!;
  let pairPosts = 0;
  second.on("request", request => { if (request.method() === "POST" && new URL(request.url()).pathname.endsWith("/api/pair")) pairPosts++; });
  try {
    await page.setViewportSize({ width: ownerWidth, height: 900 });
    await page.goto(fixture.phoneOrigin + "__novice?phone=1");
    await page.getByLabel("设备名称", { exact: true }).fill("邀请管理设备");
    await page.getByLabel("Hub 地址", { exact: true }).fill(hub.url);
    await preparePairing(page, hub);
    await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await expect(page.getByLabel("配对码", { exact: true })).toBeHidden({ timeout: 20_000 });
    await waitForClientOnline(page);
    await openSettings(page, "devices");
    await page.getByRole("button", { name: "添加设备", exact: true }).click();
    await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
    await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { configurable: true,
      value: { writeText: async (text: string) => { Object.assign(window, { wizardCopiedInvitation: text }); } } }));
    await page.getByRole("button", { name: "复制连接信息", exact: true }).click();
    const link = await page.evaluate(() => (window as unknown as { wizardCopiedInvitation: string }).wizardCopiedInvitation);
    const payload = parsePairingLink(link);
    expect(payload.kind).toBe("connect");
    expect(payload.kind === "connect" && payload.invite).toMatch(/^[A-Za-z0-9_-]{43}$/);

    await second.goto(fixture.phoneOrigin + "__novice?phone=1");
    await second.getByLabel("设备名称", { exact: true }).fill("稍后提交的新手机");
    await second.getByRole("button", { name: "粘贴连接信息", exact: true }).click();
    await second.getByLabel("配对信息", { exact: true }).fill(link);
    await second.getByRole("button", { name: "使用配对信息", exact: true }).click();
    // The important ordering: importing/scanning is not yet a POST. The owner
    // changes wizard step while this invitation is still unused on the Host.
    expect(pairPosts).toBe(0);
    await page.getByRole("button", { name: "已扫码，输入配对码", exact: true }).click();
    await expect(page.getByLabel("新设备配对码", { exact: true })).toBeVisible();
    await expect(page.getByRole("img", { name: "连接二维码", exact: true })).toBeHidden();
    const admission = second.waitForResponse(response => response.request().method() === "POST" && new URL(response.url()).pathname.endsWith("/api/pair"));
    await second.getByRole("button", { name: "配对此设备", exact: true }).click();
    const response = await admission;
    expect(response.status()).toBe(201);
    const code = await second.getByLabel("配对码", { exact: true }).innerText();
    expect(code).toMatch(/^\d{8}$/);
    expect(pairPosts).toBe(1);
    await page.getByLabel("新设备配对码", { exact: true }).fill(code);
    await page.getByRole("button", { name: "确认配对", exact: true }).click();
    await expect(page.getByRole("status").filter({ hasText: /已在.+确认新设备/ })).toBeVisible();
    await expect(second.getByLabel("配对码", { exact: true })).toBeHidden({ timeout: 20_000 });
    await waitForClientOnline(second);
    const registered = (await hub.store.devices("owner")).filter(device => device.name === "稍后提交的新手机");
    expect(registered).toHaveLength(1);
    expect(registered[0]?.revoked).toBe(0);
    // The receipt is above the settings page the wizard returned to, so it can
    // be seen and used there.
    const receipt = page.locator(".device-approved-notice");
    await expect(receipt).toBeVisible(); await expect(page.getByRole("dialog", { name: "添加设备", exact: true })).toHaveCount(0);
    await page.screenshot({ path: info.outputPath(`wizard-approval-owner-${ownerWidth}.png`) });
    await receipt.getByRole("button", { name: "关闭提示", exact: true }).click(); await expect(receipt).toHaveCount(0);
    await second.screenshot({ path: info.outputPath(`wizard-joined-phone-${ownerWidth}.png`) });
  } finally { await secondContext.close(); await page.close(); await fixture.close(); }
});

test("an invitation is issued with its code, read only in the foreground, and moves the owner on once", async ({ page, browser }) => {
  test.setTimeout(120_000);
  const fixture = await noviceNetworkFixture(), hub = fixture.hubs[0]!;
  const secondContext = await browser.newContext({ viewport: { width: 390, height: 844 }, serviceWorkers: "block" });
  const second = await secondContext.newPage();
  const wizard = page.getByRole("dialog", { name: "添加设备", exact: true });
  const qr = wizard.getByRole("img", { name: "连接二维码", exact: true }), codeField = wizard.getByLabel("新设备配对码", { exact: true });
  const calls: string[] = [];
  page.on("request", request => { const { pathname } = new URL(request.url()); if (/\/api\/devices\/invites(\/revoke)?$/.test(pathname)) calls.push(`${request.method()} ${pathname.endsWith("revoke") ? "revoke" : "invites"}`); });
  const count = (call: string) => calls.filter(item => item === call).length;
  const visibility = (value: string) => page.evaluate(state => { Object.defineProperty(document, "visibilityState", { configurable: true, get: () => state }); document.dispatchEvent(new Event("visibilitychange")); }, value);
  try {
    await page.setViewportSize({ width: 1360, height: 900 });
    await page.goto(fixture.phoneOrigin + "__novice?phone=1");
    await page.getByLabel("设备名称", { exact: true }).fill("邀请管理设备");
    await page.getByLabel("Hub 地址", { exact: true }).fill(hub.url);
    await preparePairing(page, hub);
    await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await expect(page.getByLabel("配对码", { exact: true })).toBeHidden({ timeout: 20_000 });
    await waitForClientOnline(page);
    await openSettings(page, "devices");

    // Entering a code the new device already shows needs no invitation.
    await page.getByRole("button", { name: "输入配对码确认", exact: true }).click();
    await expect(codeField).toBeVisible();
    await page.waitForTimeout(800);
    expect(calls).toEqual([]);
    await wizard.getByRole("button", { name: "上一步", exact: true }).click();
    await expect(qr).toBeVisible();
    expect(count("POST invites")).toBe(1);

    // Nobody reads the code in the background; coming back asks at once.
    await expect.poll(() => count("GET invites")).toBeGreaterThan(0);
    await visibility("hidden");
    const before = count("GET invites");
    await page.waitForTimeout(4_500);
    expect(count("GET invites")).toBe(before);
    await visibility("visible");
    await expect.poll(() => count("GET invites"), { timeout: 2_000 }).toBe(before + 1);

    await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { configurable: true,
      value: { writeText: async (text: string) => { Object.assign(window, { wizardCopiedInvitation: text }); } } }));
    await wizard.getByRole("button", { name: "复制连接信息", exact: true }).click();
    const link = await page.evaluate(() => (window as unknown as { wizardCopiedInvitation: string }).wizardCopiedInvitation);
    await second.goto(fixture.phoneOrigin + "__novice?phone=1");
    await second.getByRole("button", { name: "粘贴连接信息", exact: true }).click();
    await second.getByLabel("配对信息", { exact: true }).fill(link);
    await second.getByRole("button", { name: "使用配对信息", exact: true }).click();
    await second.getByRole("button", { name: "配对此设备", exact: true }).click();
    await expect(second.getByLabel("配对码", { exact: true })).toHaveText(/^\d{8}$/);

    // The new device shows its code now, so the owner is asked for it.
    await expect(codeField).toBeVisible({ timeout: 8_000 });
    await expect(wizard.getByRole("heading", { name: "输入新设备上的 8 位配对码", exact: true })).toBeFocused();
    await expect(codeField).toHaveValue("");
    // Once per invitation: going back stays back.
    await wizard.getByRole("button", { name: "上一步", exact: true }).click();
    await expect(wizard.getByText("已有新设备提交申请，请核对它的 8 位配对码后确认。", { exact: true })).toBeVisible();
    await page.waitForTimeout(4_500);
    await expect(codeField).toHaveCount(0);
    // A new code is a new invitation, and closing the flow revokes it.
    await wizard.getByRole("button", { name: "重新生成二维码", exact: true }).click();
    await expect(qr).toBeVisible();
    expect(count("POST invites")).toBe(2);
    await wizard.getByRole("button", { name: "关闭添加设备", exact: true }).click();
    await expect.poll(() => count("POST revoke")).toBe(1);
  } finally { await secondContext.close(); await page.close(); await fixture.close(); }
});

test("the workbench menu adds a device without opening settings, and its receipt can undo that", async ({ page, browser }) => {
  test.setTimeout(90_000);
  const fixture = await noviceNetworkFixture(), hub = fixture.hubs[0]!;
  const secondContext = await browser.newContext({ viewport: { width: 390, height: 844 }, serviceWorkers: "block" });
  const second = await secondContext.newPage(), wizard = page.getByRole("dialog", { name: "添加设备", exact: true });
  try {
    await page.setViewportSize({ width: 1280, height: 820 });
    await page.goto(fixture.phoneOrigin + "__novice?phone=1");
    await page.getByLabel("设备名称", { exact: true }).fill("邀请管理设备");
    await page.getByLabel("Hub 地址", { exact: true }).fill(hub.url);
    await preparePairing(page, hub);
    await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await expect(page.getByLabel("配对码", { exact: true })).toBeHidden({ timeout: 20_000 });
    await waitForClientOnline(page);
    const menu = page.getByRole("button", { name: /^工作台：/ });
    await menu.click(); await page.getByRole("button", { name: "添加设备", exact: true }).click();
    await expect(wizard.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
    // Everything fits a small laptop window: nothing to scroll for.
    expect(await wizard.evaluate(element => element.scrollHeight <= element.clientHeight)).toBe(true);
    await page.setViewportSize({ width: 1024, height: 640 });
    const forward = wizard.getByRole("button", { name: "已扫码，输入配对码", exact: true });
    await expect(forward).toBeInViewport({ ratio: 1 });
    await wizard.getByRole("button", { name: "关闭添加设备", exact: true }).click();
    await expect(page.locator("dialog:modal")).toHaveCount(0);

    await menu.click(); await page.getByRole("button", { name: "添加设备", exact: true }).click();
    await forward.click();
    await second.goto(fixture.phoneOrigin + "__novice?phone=1");
    await second.getByLabel("设备名称", { exact: true }).fill("认错的手机");
    await second.getByLabel("Hub 地址", { exact: true }).fill(hub.url);
    await preparePairing(second, hub);
    await second.getByRole("button", { name: "配对此设备", exact: true }).click();
    const code = await second.getByLabel("配对码", { exact: true }).innerText();
    await expect(wizard.getByRole("region", { name: "等待确认的设备" })).toContainText("认错的手机", { timeout: 12_000 });
    await wizard.getByLabel("新设备配对码", { exact: true }).fill(code);
    await wizard.getByRole("button", { name: "确认配对", exact: true }).click();
    const receipt = page.locator(".device-approved-notice");
    await expect(receipt.getByRole("status")).toContainText("已在「家里的 Mac mini」确认新设备「认错的手机」");
    await expect(page.locator("dialog:modal")).toHaveCount(0);
    const registered = async () => (await hub.store.devices("owner")).find(device => device.name === "认错的手机");
    expect((await registered())?.revoked).toBe(0);
    await receipt.getByRole("button", { name: "撤销授权", exact: true }).click();
    const confirmation = page.getByRole("dialog", { name: "撤销设备授权？", exact: true });
    await expect(confirmation).toContainText("认错的手机"); expect((await registered())?.revoked).toBe(0);
    await confirmation.getByRole("button", { name: "撤销授权", exact: true }).click();
    await expect.poll(async () => (await registered())?.revoked ?? 1).not.toBe(0);
  } finally { await secondContext.close(); await page.close(); await fixture.close(); }
});
