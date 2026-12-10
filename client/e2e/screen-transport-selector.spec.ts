import { test, expect } from "@playwright/test";
import type { ViteDevServer } from "vite";
import { createServer } from "./fixtures/vite.js";

let server: ViteDevServer;
test.beforeAll(async () => {
  server = await createServer({ server: { host: "127.0.0.1", port: 0 } });
  await server.listen();
});
test.afterAll(async () => {
  await server?.close();
});

const desktopUrl = (query = "") => `${server.resolvedUrls!.local[0]}e2e/fixtures/remote-screen.html${query ? `?${query}` : ""}`;
const mobileUrl = (query = "") => `${server.resolvedUrls!.local[0]}e2e/fixtures/screen-mobile.html${query ? `?${query}` : ""}`;

test("desktop toolbar selector switches Auto / UDP / TCP live, preserves active control, and persists per Host across reload", async ({ page }, info) => {
  await page.goto(desktopUrl("udp=on&rtc=mock"));
  await page.getByRole("button", { name: "连接屏幕", exact: true }).click();
  await expect(page.getByRole("button", { name: "开始控制", exact: true })).toBeEnabled();

  const trigger = page.locator('button[data-screen-transport="trigger"]');
  await expect(trigger).toBeVisible();
  // Default auto mode connects UDP and updates badge to Auto · UDP.
  await expect(trigger).toContainText("自动 · UDP", { timeout: 5000 });
  await expect(trigger).toHaveAttribute("data-transport-mode", "auto");
  await expect(trigger).toHaveAttribute("data-transport-state", "udp_connected");

  // Start active control, then switch Auto -> UDP -> TCP -> UDP without dropping control.
  await page.getByRole("button", { name: "开始控制", exact: true }).click();
  await expect(page.getByRole("button", { name: "停止控制", exact: true })).toBeVisible();

  await trigger.click();
  const popover = page.getByRole("region", { name: "传输方式", exact: true });
  await expect(popover).toBeVisible();
  await expect(popover).toContainText("UDP · 局域网直连");
  await page.screenshot({ path: info.outputPath("desktop-transport-popover-light.png") });

  // Switch Auto -> UDP only (stays on active UDP without tearing down or releasing control).
  const closeBefore = await page.evaluate(() => (window as any).screenFixture.rtcRequestsLog.filter((r: any) => r.type === "close").length);
  await popover.locator('button[data-transport-option="udp"]').click();
  await expect(popover).toHaveCount(0);
  await expect(trigger).toHaveAttribute("data-transport-mode", "udp");
  await expect(trigger).toContainText("UDP · 局域网直连");
  await expect(page.getByRole("button", { name: "停止控制", exact: true })).toBeVisible();
  expect(await page.evaluate(() => (window as any).screenFixture.rtcRequestsLog.filter((r: any) => r.type === "close").length)).toBe(closeBefore);
  expect(await page.evaluate(() => (window as any).screenFixture.commands.filter((c: any) => c.type === "release").length)).toBe(0);

  // Switch UDP -> TCP while controlling: shuts down RTC, updates badge to TCP, keeps control active!
  await trigger.click();
  await popover.locator('button[data-transport-option="tcp"]').click();
  await expect(trigger).toHaveAttribute("data-transport-mode", "tcp");
  await expect(trigger).toHaveAttribute("data-transport-state", "tcp_forced");
  await expect(trigger).toContainText("TCP");
  await expect(page.getByRole("button", { name: "停止控制", exact: true })).toBeVisible();
  expect(await page.evaluate(() => document.activeElement === document.querySelector(".screen-viewport canvas"))).toBe(true);
  expect(await page.evaluate(() => (window as any).screenFixture.commands.filter((c: any) => c.type === "release").length)).toBe(0);

  // Open performance overlay and verify it reflects TCP route + viewer TCP-only status.
  await page.getByRole("button", { name: "显示性能数据", exact: true }).click();
  const overlay = page.getByRole("region", { name: "屏幕性能数据", exact: true });
  await expect(overlay).toContainText("TCP · 局域网直连");
  await expect(overlay).toContainText("查看端已设为仅 TCP");

  // Switch TCP -> UDP while still controlling: re-enables UDP cleanly without dropping control!
  await trigger.click();
  await popover.locator('button[data-transport-option="udp"]').click();
  await expect(trigger).toHaveAttribute("data-transport-mode", "udp");
  await expect(trigger).toContainText("UDP · 局域网直连", { timeout: 5000 });
  await expect(page.getByRole("button", { name: "停止控制", exact: true })).toBeVisible();
  await expect(overlay).toContainText("UDP · 局域网直连");
  expect(await page.evaluate(() => (window as any).screenFixture.commands.filter((c: any) => c.type === "release").length)).toBe(0);

  // Set Host A to TCP, switch to Host B (defaults to Auto), switch back and reload -> Host A stays TCP!
  await trigger.click();
  await popover.locator('button[data-transport-option="tcp"]').click();
  await expect(trigger).toHaveAttribute("data-transport-mode", "tcp");

  await page.evaluate(() => (window as any).screenSwitchHost());
  await expect(trigger).toHaveAttribute("data-transport-mode", "auto");

  await page.reload();
  await expect(trigger).toHaveAttribute("data-transport-mode", "tcp");
  await expect(trigger).toContainText("TCP");
});

test("desktop disables UDP with localized reason in zh / en / ja and offers quick settings link when manageable", async ({ page }, info) => {
  for (const [locale, triggerPrefix, reason, settingsLabel] of [
    ["zh", "传输方式", "此主机未开启 UDP 传输", "打开屏幕控制设置"],
    ["en", "Transport", "UDP transport is off on this Host", "Open Screen control settings"],
    ["ja", "転送方式", "このホストでは UDP 転送が無効です", "画面制御設定を開く"],
  ] as const) {
    await page.goto(desktopUrl(`udp=off&can-manage&settings&locale=${locale}${locale === "en" ? "&theme=dark" : ""}`));
    const trigger = page.locator('button[data-screen-transport="trigger"]');
    await expect(trigger).toBeVisible();
    await expect(trigger).toHaveAttribute("aria-label", new RegExp(`^${triggerPrefix}`));

    await trigger.click();
    const popover = page.locator(".screen-transport-popover");
    await expect(popover).toBeVisible();
    const udpOption = popover.locator('button[data-transport-option="udp"]');
    await expect(udpOption).toBeDisabled();
    await expect(udpOption).toContainText(reason);

    if (locale === "en") {
      await page.screenshot({ path: info.outputPath("desktop-transport-udp-off-dark-en.png") });
    }

    const settingsBtn = popover.getByRole("button", { name: settingsLabel, exact: true });
    await expect(settingsBtn).toBeVisible();
    await settingsBtn.click();
    expect(await page.evaluate(() => (window as any).screenFixture.settingsOpened)).toBe(1);
  }

  // Outdated Host explains update requirement without showing a broken UDP option.
  await page.goto(desktopUrl("udp-outdated"));
  await page.locator('button[data-screen-transport="trigger"]').click();
  const udpOption = page.locator('.screen-transport-popover button[data-transport-option="udp"]');
  await expect(udpOption).toBeDisabled();
  await expect(udpOption).toContainText("此主机需要更新后才能开启 UDP 传输");
});

test("UDP-only mode surfaces a clear notice with one-click fallback actions when UDP cannot connect", async ({ page }) => {
  await page.goto(desktopUrl("udp=on&rtc=fail"));
  await page.getByRole("button", { name: "连接屏幕", exact: true }).click();
  await expect(page.getByRole("button", { name: "开始控制", exact: true })).toBeEnabled();
  await page.getByRole("button", { name: "开始控制", exact: true }).click();
  await expect(page.getByRole("button", { name: "停止控制", exact: true })).toBeVisible();

  const trigger = page.locator('button[data-screen-transport="trigger"]');
  await trigger.click();
  await page.locator('.screen-transport-popover button[data-transport-option="udp"]').click();

  const notice = page.locator(".screen-transport-notice");
  await expect(notice).toBeVisible({ timeout: 5000 });
  await expect(notice).toContainText("已选择仅 UDP");
  await expect(notice.getByRole("button", { name: "重试 UDP", exact: true })).toBeVisible();
  await expect(notice.getByRole("button", { name: "切回自动", exact: true })).toBeVisible();
  await expect(notice.getByRole("button", { name: "改用 TCP", exact: true })).toBeVisible();

  // One-click switch to TCP hides the notice and keeps active control uninterrupted.
  await notice.getByRole("button", { name: "改用 TCP", exact: true }).click();
  await expect(notice).toHaveCount(0);
  await expect(trigger).toHaveAttribute("data-transport-mode", "tcp");
  await expect(page.getByRole("button", { name: "停止控制", exact: true })).toBeVisible();
  expect(await page.evaluate(() => (window as any).screenFixture.commands.filter((c: any) => c.type === "release").length)).toBe(0);
});

test("mobile portrait and landscape viewports expose transport selector with 44px targets, persistence, and Host UDP-off state", async ({ browser }, info) => {
  // Portrait phone (390x844) with Host UDP enabled.
  const portraitCtx = await browser.newContext({ viewport: { width: 390, height: 844 }, locale: "zh-CN", hasTouch: true, isMobile: true });
  const portrait = await portraitCtx.newPage();
  try {
    await portrait.goto(mobileUrl("platform=ios&udp=on&theme=app"));
    await portrait.getByRole("button", { name: "连接屏幕", exact: true }).click();
    await expect(portrait.getByRole("button", { name: "开始控制", exact: true })).toBeEnabled();

    const trigger = portrait.locator('button[data-screen-transport="trigger"]');
    await expect(trigger).toBeVisible();
    const box = await trigger.boundingBox();
    expect(box!.width).toBeGreaterThanOrEqual(44);
    expect(box!.height).toBeGreaterThanOrEqual(44);
    expect(await portrait.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);

    await trigger.click();
    const popover = portrait.locator(".screen-transport-popover");
    await expect(popover).toBeVisible();
    await portrait.screenshot({ path: info.outputPath("mobile-portrait-transport-popover.png") });
    await popover.locator('button[data-transport-option="tcp"]').click();
    await expect(trigger).toHaveAttribute("data-transport-mode", "tcp");
    await expect(trigger).toContainText("TCP");

    // Persistence survives reload.
    await portrait.reload();
    await expect(trigger).toHaveAttribute("data-transport-mode", "tcp");

    // Host UDP off disables UDP option with clear explanation on portrait phone.
    await portrait.goto(mobileUrl("platform=android&udp=off&can-manage&settings&theme=app"));
    await trigger.click();
    const udpOffBtn = popover.locator('button[data-transport-option="udp"]');
    await expect(udpOffBtn).toBeDisabled();
    await expect(udpOffBtn).toContainText("此主机未开启 UDP 传输");
    await expect(popover.getByRole("button", { name: "打开屏幕控制设置", exact: true })).toBeVisible();
  } finally {
    await portraitCtx.close();
  }

  // Landscape phone (844x390): selector lives cleanly inside More sheet with >=44px targets.
  const landscapeCtx = await browser.newContext({ viewport: { width: 844, height: 390 }, locale: "zh-CN", hasTouch: true, isMobile: true });
  const landscape = await landscapeCtx.newPage();
  try {
    await landscape.goto(mobileUrl("platform=ios&udp=on&theme=app"));
    await landscape.getByRole("button", { name: "连接屏幕", exact: true }).click();
    await expect(landscape.getByRole("button", { name: "开始控制", exact: true })).toBeEnabled();
    await landscape.getByRole("button", { name: "屏幕更多操作", exact: true }).click();

    const inline = landscape.locator(".screen-transport-inline");
    await expect(inline).toBeVisible();
    const optionSizesOk = await inline.locator("button[role=radio]").evaluateAll(nodes =>
      nodes.every(n => {
        const r = n.getBoundingClientRect();
        return r.height >= 44 && r.width >= 44;
      }),
    );
    expect(optionSizesOk).toBe(true);

    await inline.locator('button[data-transport-option="tcp"]').click();
    await expect(inline.locator('button[data-transport-option="tcp"]')).toHaveAttribute("aria-checked", "true");

    await landscape.reload();
    await landscape.getByRole("button", { name: "屏幕更多操作", exact: true }).click();
    await expect(inline.locator('button[data-transport-option="tcp"]')).toHaveAttribute("aria-checked", "true");
  } finally {
    await landscapeCtx.close();
  }
});
