import { test, expect, type Page } from "@playwright/test";
import { randomBytes } from "node:crypto";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { createCoreServiceRuntime } from "../../src/core/runtime.js";
import { attachGateway } from "../../src/gateway/service.js";
import { hashSecret } from "../../src/hub/auth.js";
import { HOST_PROFILE_KEY } from "../../src/hub/host-profile.js";
import { HubServer } from "../../src/hub/server.js";
import { clickAppAction } from "./fixtures/desktop-actions.js";
import { isPhone, mobileHome, openWorkspacePage, waitForClientOnline } from "./fixtures/mobile.js";
import { preparePairing } from "./fixtures/pairing-invite.js";
import { openSettings } from "./fixtures/settings.js";

test.use({ serviceWorkers: "block" });

const workspace = (page: Page) => page.locator(".host-workspace:not([hidden])");

function utcKeys(now = new Date()) {
  const year = now.getUTCFullYear();
  const month = now.getUTCMonth(); // 0-based
  const prevYear = month === 0 ? year - 1 : year;
  const prevMonth = month === 0 ? 12 : month;
  const thisMonth = `${String(year).padStart(4, "0")}-${String(month + 1).padStart(2, "0")}`;
  const lastMonth = `${String(prevYear).padStart(4, "0")}-${String(prevMonth).padStart(2, "0")}`;
  const day1 = `${thisMonth}-01`;
  const day2 = `${thisMonth}-02`;
  return { thisMonth, lastMonth, day1, day2 };
}

async function pairHost(page: Page, hub: HubServer, name: string, add = false) {
  await hub.store.db.run(
    "INSERT INTO meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    [HOST_PROFILE_KEY, JSON.stringify({ name, revision: 1 })],
  );
  if (add) {
    if (isPhone(page)) {
      await openWorkspacePage(page, "设备与网络");
      await page.getByRole("dialog", { name: "设备与网络", exact: true }).getByRole("button", { name: /^此设备连接另一台主机/ }).click();
    } else {
      await clickAppAction(page, "连接另一台主机", workspace(page).getByRole("button", { name: "连接另一台主机", exact: true }));
    }
  } else {
    await page.goto(hub.url);
  }
  await page.getByLabel("主机名称", { exact: true }).fill(name);
  await page.getByLabel("Hub 地址", { exact: true }).fill(hub.url);
  await preparePairing(page, hub);
  await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
  await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" });
  await waitForClientOnline(page);
}

async function setLanguage(page: Page, value: "zh" | "en" | "ja") {
  if (isPhone(page)) {
    const home = mobileHome(page);
    if (await home.isVisible()) {
      const tab = await home.getAttribute("data-tab");
      if (tab !== "me") {
        await home.locator(".mh-tabbar button").last().click();
      }
      await home.locator('[data-settings-entry="settings"]').click();
    }
  } else {
    await workspace(page).locator('[data-settings-entry="settings"]').click();
  }
  const generalNav = page.locator("nav").getByRole("button", { name: /^(通用|General|一般)/ });
  if (await generalNav.isVisible()) await generalNav.click();
  const select = page.locator("select").filter({ has: page.locator('option[value="ja"]') }).first();
  await select.selectOption(value);
  const backBtn = page.getByRole("button", { name: /^(返回设置分类|Back to settings categories|設定カテゴリに戻る)$/, exact: false });
  if (await backBtn.isVisible()) await backBtn.click();
  await page.getByRole("button", { name: /^(关闭设置|Close settings|設定を閉じる)$/ }).click();
}

test("cross-host usage overview sums existing per-Bot ledgers across desktop and phone in zh, en, and ja", async ({ browser }, info) => {
  test.setTimeout(90_000);
  const root = await mkdtemp(path.join(os.tmpdir(), "usage-overview-e2e-"));
  const { thisMonth, lastMonth, day1, day2 } = utcKeys();
  const at = `${day2}T10:00:00.000Z`;
  const saveJson = (dir: string, file: string, data: unknown) =>
    writeFile(path.join(dir, file), JSON.stringify(data));

  const alphaDir = path.join(root, "bot-alpha");
  const betaDir = path.join(root, "bot-beta");
  const brokenDir = path.join(root, "bot-broken");
  const gammaDir = path.join(root, "bot-gamma");
  await Promise.all([alphaDir, betaDir, brokenDir, gammaDir].map((dir) => mkdir(dir, { recursive: true })));

  // Host A ("macmini"):
  // 1) alpha (Claude, recorded $ + 1 unmetered turn)
  const alphaDay1 = { totalInputTokens: 4000, totalOutputTokens: 1000, totalCachedTokens: 1500, totalCostUsd: 0.1, requestCount: 2, unmeteredRequestCount: 0, lastUpdatedAt: `${day1}T09:00:00.000Z` };
  const alphaDay2 = { totalInputTokens: 6000, totalOutputTokens: 1000, totalCachedTokens: 1500, totalCostUsd: 0.15, requestCount: 2, unmeteredRequestCount: 1, lastUpdatedAt: at };
  const alphaThisMonth = { totalInputTokens: 10000, totalOutputTokens: 2000, totalCachedTokens: 3000, totalCostUsd: 0.25, requestCount: 4, unmeteredRequestCount: 1, lastUpdatedAt: at };
  const alphaLastMonth = { totalInputTokens: 4000, totalOutputTokens: 1000, totalCachedTokens: 500, totalCostUsd: 0.1, requestCount: 2, unmeteredRequestCount: 0, lastUpdatedAt: `${lastMonth}-15T08:00:00.000Z` };
  const alphaTotal = { totalInputTokens: 14000, totalOutputTokens: 3000, totalCachedTokens: 3500, totalCostUsd: 0.35, requestCount: 6, unmeteredRequestCount: 1, lastUpdatedAt: at };
  await saveJson(alphaDir, "config.json", { engine: "claude", model: "sonnet", effort: "high", locale: "zh" });
  await saveJson(alphaDir, "usage.json", { ...alphaTotal, daily: { [day1]: alphaDay1, [day2]: alphaDay2 }, monthly: { [thisMonth]: alphaThisMonth, [lastMonth]: alphaLastMonth } });

  // 2) beta (Codex, token-only -> costUsd = 0, NEVER estimated!)
  const betaThisMonth = { totalInputTokens: 5000, totalOutputTokens: 1500, totalCachedTokens: 500, totalCostUsd: 0, requestCount: 3, unmeteredRequestCount: 0, lastUpdatedAt: at };
  await saveJson(betaDir, "config.json", { engine: "codex", model: "gpt-5", effort: "high", locale: "zh" });
  await saveJson(betaDir, "usage.json", { ...betaThisMonth, daily: { [day2]: betaThisMonth }, monthly: { [thisMonth]: betaThisMonth } });

  // 3) broken (corrupt usage.json, no backup -> unreadable, NEVER counted as 0!)
  await saveJson(brokenDir, "config.json", { engine: "claude", model: "sonnet", effort: "high", locale: "zh" });
  await writeFile(path.join(brokenDir, "usage.json"), "{corrupt-ledger");

  // Host B ("workstation"):
  // 4) gamma (Claude, recorded $)
  const gammaDay1 = { totalInputTokens: 8000, totalOutputTokens: 2000, totalCachedTokens: 1000, totalCostUsd: 0.2, requestCount: 5, unmeteredRequestCount: 0, lastUpdatedAt: `${day1}T11:00:00.000Z` };
  const gammaLastMonth = { totalInputTokens: 2000, totalOutputTokens: 500, totalCachedTokens: 0, totalCostUsd: 0.05, requestCount: 1, unmeteredRequestCount: 0, lastUpdatedAt: `${lastMonth}-12T08:00:00.000Z` };
  const gammaTotal = { totalInputTokens: 10000, totalOutputTokens: 2500, totalCachedTokens: 1000, totalCostUsd: 0.25, requestCount: 6, unmeteredRequestCount: 0, lastUpdatedAt: `${day1}T11:00:00.000Z` };
  await saveJson(gammaDir, "config.json", { engine: "claude", model: "opus", effort: "high", locale: "zh" });
  await saveJson(gammaDir, "usage.json", { ...gammaTotal, daily: { [day1]: gammaDay1 }, monthly: { [thisMonth]: gammaDay1, [lastMonth]: gammaLastMonth } });

  const hubA = await HubServer.start({ stateDir: path.join(root, "hub-a"), clientDir: path.resolve("dist") });
  const hubB = await HubServer.start({ stateDir: path.join(root, "hub-b"), origins: [hubA.url] });
  const sAlpha = randomBytes(32).toString("base64url");
  const sBeta = randomBytes(32).toString("base64url");
  const sBroken = randomBytes(32).toString("base64url");
  const sGamma = randomBytes(32).toString("base64url");

  await hubA.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('alpha','Frontend Bot',?),('beta','Code Bot',?),('broken','Broken Bot',?)", [hashSecret(sAlpha), hashSecret(sBeta), hashSecret(sBroken)]);
  await hubB.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('gamma','Backend Bot',?)", [hashSecret(sGamma)]);

  const bridge = { handleAuthorizedMessage: async () => ({ text: "unused" }) };
  const channels = await Promise.all([
    attachGateway({ stateDir: alphaDir, botId: "alpha", secret: sAlpha, engine: "claude", url: hubA.url.replace("http", "ws") + "/instance", runtime: createCoreServiceRuntime(), bridge }),
    attachGateway({ stateDir: betaDir, botId: "beta", secret: sBeta, engine: "codex", url: hubA.url.replace("http", "ws") + "/instance", runtime: createCoreServiceRuntime(), bridge }),
    attachGateway({ stateDir: brokenDir, botId: "broken", secret: sBroken, engine: "claude", url: hubA.url.replace("http", "ws") + "/instance", runtime: createCoreServiceRuntime(), bridge }),
    attachGateway({ stateDir: gammaDir, botId: "gamma", secret: sGamma, engine: "claude", url: hubB.url.replace("http", "ws") + "/instance", runtime: createCoreServiceRuntime(), bridge }),
  ]);

  const desktopContext = await browser.newContext({ viewport: { width: 1280, height: 820 } });
  const phoneContext = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  const desktop = await desktopContext.newPage();
  const phone = await phoneContext.newPage();
  const errors: string[] = [];
  for (const page of [desktop, phone]) page.on("pageerror", (error) => errors.push(error.message));

  try {
    await pairHost(desktop, hubA, "macmini");
    await pairHost(desktop, hubB, "workstation", true);
    await pairHost(phone, hubA, "macmini");
    await pairHost(phone, hubB, "workstation", true);

    // 1. Verify existing per-Bot BotDashboard still works unchanged and shows workstation/gamma's exact monthly total.
    await openWorkspacePage(desktop, "运行状态");
    await desktop.locator(".operation-bot").filter({ hasText: "Backend Bot" }).getByRole("button", { name: "详细概览", exact: true }).click();
    await desktop.getByRole("button", { name: "日/月用量", exact: true }).click();
    await desktop.getByLabel("统计周期", { exact: true }).selectOption("monthly");
    await desktop.getByLabel("统计期间（UTC）", { exact: true }).selectOption(thisMonth);
    await expect(desktop.locator(".dashboard-metrics")).toContainText("8,000");
    await expect(desktop.locator(".dashboard-metrics")).toContainText("$0.2000");
    await desktop.getByRole("button", { name: "关闭运行状态", exact: true }).click();

    // 2. Desktop: open 用量汇总 directly from left sidebar entry (Scheme C full workspace).
    await workspace(desktop).locator(".sidebar").getByRole("button", { name: "用量汇总", exact: true }).click();
    const overview = desktop.getByTestId("usage-overview-workspace");
    await expect(overview).toBeVisible();
    const totalRow = overview.getByTestId("usage-overview-total-row");

    // Multi-host this_month total: alpha (15,000, $0.25, +1 unmetered) + beta (7,000, token-only) + gamma (11,000, $0.20) = 33,000 tokens, $0.4500 (部分金额)
    await expect(totalRow).toContainText("23,000");
    await expect(totalRow).toContainText("5,500");
    await expect(totalRow).toContainText("4,500");
    await expect(totalRow).toContainText("33,000");
    await expect(totalRow).toContainText("$0.4500");
    await expect(totalRow).toContainText("部分金额");
    await expect(totalRow).toContainText("+1 未上报");
    await expect(overview.getByTestId("usage-unavailable-banner")).toContainText("Broken Bot");
    await expect(overview.getByTestId("usage-unavailable-banner")).toContainText("暂未获取（不计为 0）");

    // Token-only row shows 仅统计 token, never $0.
    const betaTableRow = overview.locator("tbody tr").filter({ hasText: "Code Bot" });
    await expect(betaTableRow).toContainText("仅统计 token");
    await expect(betaTableRow).not.toContainText("$0");

    // Zero horizontal overflow on desktop.
    expect(await overview.evaluate((node) => node.scrollWidth <= node.clientWidth)).toBe(true);

    // macOS overlay title bar reserves left room at wide desktop (>=761px) and only top inset at narrow (<=760px).
    await desktop.evaluate(() => {
      document.documentElement.dataset.windowChrome = "mac-overlay";
    });
    const widePadding = await overview.locator(".usage-overview-topbar").evaluate((node) => {
      const style = getComputedStyle(node);
      return { paddingLeft: style.paddingLeft, paddingTop: style.paddingTop };
    });
    expect(widePadding.paddingLeft).toBe("96px");
    await desktop.setViewportSize({ width: 760, height: 820 });
    const narrowPadding = await overview.locator(".usage-overview-topbar").evaluate((node) => {
      const style = getComputedStyle(node);
      return { paddingLeft: style.paddingLeft, paddingTop: style.paddingTop };
    });
    expect(narrowPadding.paddingTop).toBe("40px");
    expect(narrowPadding.paddingLeft).toBe("10px");
    await desktop.setViewportSize({ width: 1280, height: 820 });
    await desktop.evaluate(() => {
      delete document.documentElement.dataset.windowChrome;
    });

    await desktop.screenshot({ path: info.outputPath("usage-overview-desktop-zh-light.png") });

    // 3. Ticking a subset updates totals immediately; saving & applying a named project group works.
    await overview.getByRole("checkbox", { name: "计入汇总：macmini · Frontend Bot", exact: true }).click();
    await overview.getByRole("checkbox", { name: "计入汇总：macmini · Code Bot", exact: true }).click();
    await overview.getByRole("checkbox", { name: "计入汇总：macmini · Broken Bot", exact: true }).click();
    await expect(totalRow).toContainText("11,000");
    await expect(totalRow).toContainText("$0.2000");
    await expect(overview.locator('[data-kpi="cost"]')).not.toContainText("部分金额");

    await overview.getByRole("button", { name: "保存当前勾选为项目组", exact: true }).click();
    await overview.getByLabel("新项目组名称", { exact: true }).fill("核心后端");
    await overview.getByRole("button", { name: "保存项目组", exact: true }).click();
    await expect(overview.getByRole("button", { name: /^核心后端/ })).toBeVisible();

    await overview.getByRole("button", { name: /^全部 Bot/ }).click();
    await expect(totalRow).toContainText("33,000");
    await overview.getByRole("button", { name: /^核心后端/ }).click();
    await expect(totalRow).toContainText("11,000");
    await overview.getByRole("button", { name: /^全部 Bot/ }).click();

    // 4. Switch ranges: 上月 / 日期范围 / 全部.
    const rangeGroup = overview.getByRole("group", { name: "时间范围", exact: true });
    await rangeGroup.getByRole("button", { name: "上月", exact: true }).click();
    // Last month: alpha (5,500, $0.10) + gamma (2,500, $0.05) = 8,000 tokens, $0.1500
    await expect(totalRow).toContainText("8,000");
    await expect(totalRow).toContainText("$0.1500");

    await rangeGroup.getByRole("button", { name: "日期范围", exact: true }).click();
    await overview.getByLabel("开始日期", { exact: true }).fill(day1);
    await overview.getByLabel("结束日期", { exact: true }).fill(day1);
    // day1: alphaDay1 (6,500, $0.10) + gammaDay1 (11,000, $0.20) = 17,500 tokens, $0.3000
    await expect(totalRow).toContainText("17,500");
    await expect(totalRow).toContainText("$0.3000");

    await rangeGroup.getByRole("button", { name: "全部", exact: true }).click();
    // All-time: alphaTotal (20,500, $0.35) + beta (7,000, $0) + gammaTotal (13,500, $0.25) = 41,000 tokens, $0.6000
    await expect(totalRow).toContainText("41,000");
    await expect(totalRow).toContainText("$0.6000");
    await rangeGroup.getByRole("button", { name: "本月", exact: true }).click();

    // 5. Phone (390x844): open 用量汇总 from 我的 tab, verify layout + collapsible picker + screenshots in zh/en/ja.
    await openWorkspacePage(phone, "用量汇总");
    const phoneOverview = phone.getByTestId("usage-overview-workspace");
    await expect(phoneOverview).toBeVisible();
    await expect(phoneOverview.getByTestId("usage-overview-total-row")).toContainText("33,000");
    expect(await phoneOverview.evaluate((node) => node.scrollWidth <= node.clientWidth)).toBe(true);
    await phone.screenshot({ path: info.outputPath("usage-overview-phone-zh.png") });

    // Open mobile collapsible Bot picker drawer and verify hosts/groups are reachable.
    await phoneOverview.getByRole("button", { name: "选择项目 / Bot", exact: true }).click();
    await expect(phoneOverview.getByRole("complementary", { name: "项目分组与 Bot 选择", exact: true })).toBeVisible();
    await phoneOverview.getByRole("button", { name: "选择项目 / Bot", exact: true }).click();

    // Phone keyboard overlay resizes the workspace shell cleanly via --shell-top / --shell-height.
    const keyboardBox = await phoneOverview.evaluate((node) => {
      const root = document.documentElement;
      root.dataset.keyboardOpen = "true";
      root.style.setProperty("--app-height", "500px");
      root.style.setProperty("--app-top", "12px");
      const style = getComputedStyle(node);
      const result = { top: style.top, height: style.height };
      delete root.dataset.keyboardOpen;
      root.style.removeProperty("--app-height");
      root.style.removeProperty("--app-top");
      return result;
    });
    expect(keyboardBox).toEqual({ top: "12px", height: "500px" });

    await phoneOverview.getByRole("button", { name: "返回", exact: true }).click();

    // 6. Dark theme + English & Japanese verification + screenshots on desktop and phone.
    await overview.getByRole("button", { name: "返回", exact: true }).click();
    await openSettings(desktop, "general");
    await desktop.getByLabel("主题", { exact: true }).selectOption("dark");
    await desktop.getByRole("button", { name: "关闭设置", exact: true }).click();
    await workspace(desktop).locator(".sidebar").getByRole("button", { name: "用量汇总", exact: true }).click();
    await expect(totalRow).toContainText("33,000");
    await desktop.screenshot({ path: info.outputPath("usage-overview-desktop-zh-dark.png") });
    await overview.getByRole("button", { name: "返回", exact: true }).click();

    // Switch back to light + English
    await openSettings(desktop, "general");
    await desktop.getByLabel("主题", { exact: true }).selectOption("light");
    await desktop.getByRole("button", { name: "关闭设置", exact: true }).click();
    await setLanguage(desktop, "en");
    await workspace(desktop).locator(".sidebar").getByRole("button", { name: "Usage overview", exact: true }).click();
    await expect(overview).toContainText("Recorded cost");
    await expect(overview).toContainText("Partial");
    await expect(overview).toContainText("Token-only");
    await desktop.screenshot({ path: info.outputPath("usage-overview-desktop-en.png") });
    await overview.getByRole("button", { name: "Back", exact: true }).click();

    // Japanese desktop
    await setLanguage(desktop, "ja");
    await workspace(desktop).locator(".sidebar").getByRole("button", { name: "使用量サマリー", exact: true }).click();
    await expect(overview).toContainText("記録済み金額");
    await expect(overview).toContainText("一部のみ");
    await expect(overview).toContainText("トークンのみ");
    await desktop.screenshot({ path: info.outputPath("usage-overview-desktop-ja.png") });
    await overview.getByRole("button", { name: "戻る", exact: true }).click();

    // English & Japanese phone screenshots
    await setLanguage(phone, "en");
    await mobileHome(phone).getByRole("button", { name: "Usage overview", exact: true }).click();
    await expect(phoneOverview).toContainText("Recorded cost");
    expect(await phoneOverview.evaluate((node) => node.scrollWidth <= node.clientWidth)).toBe(true);
    await phone.screenshot({ path: info.outputPath("usage-overview-phone-en.png") });
    await phoneOverview.getByRole("button", { name: "Back", exact: true }).click();

    await setLanguage(phone, "ja");
    await mobileHome(phone).getByRole("button", { name: "使用量サマリー", exact: true }).click();
    await expect(phoneOverview).toContainText("記録済み金額");
    expect(await phoneOverview.evaluate((node) => node.scrollWidth <= node.clientWidth)).toBe(true);
    await phone.screenshot({ path: info.outputPath("usage-overview-phone-ja.png") });
    await phoneOverview.getByRole("button", { name: "戻る", exact: true }).click();

    // 7. Take Host B ("workstation") offline -> must show as unavailable (never 0) and drop cleanly from totals.
    await setLanguage(desktop, "zh");
    await workspace(desktop).locator(".sidebar").getByRole("button", { name: "用量汇总", exact: true }).click();
    await expect(totalRow).toContainText("33,000");

    await channels[3]!.disconnect();
    await hubB.close();
    await expect(overview.getByTestId("usage-unavailable-banner")).toContainText("workstation", { timeout: 15_000 });
    await expect(overview.locator("tbody tr").filter({ hasText: "Backend Bot" })).toContainText("暂未获取");
    // Remaining available bots: alpha (15,000, $0.25) + beta (7,000, token-only) = 22,000 tokens, $0.2500
    await expect(totalRow).toContainText("22,000");
    await expect(totalRow).toContainText("$0.2500");

    expect(errors).toEqual([]);
  } finally {
    await desktopContext.close().catch(() => undefined);
    await phoneContext.close().catch(() => undefined);
    await Promise.all(channels.map((channel) => channel.disconnect().catch(() => undefined)));
    await hubA.close().catch(() => undefined);
    await hubB.close().catch(() => undefined);
    await rm(root, { recursive: true, force: true });
  }
});
