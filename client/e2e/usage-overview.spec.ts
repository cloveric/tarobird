import { test, expect, type Locator, type Page } from "@playwright/test";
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
import { isPhone, mobileHome, openMobilePage, openWorkspacePage, waitForClientOnline } from "./fixtures/mobile.js";
import { preparePairing } from "./fixtures/pairing-invite.js";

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
      await page.getByRole("button", { name: "连接另一台电脑", exact: true }).click();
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
        await openMobilePage(page, "me");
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

test("usage across hosts: totals, chart, one Bot, groups and missing data on desktop and phone in zh, en and ja", async ({ browser }, info) => {
  test.setTimeout(120_000);
  const root = await mkdtemp(path.join(os.tmpdir(), "usage-overview-e2e-"));
  const { thisMonth, lastMonth, day1, day2 } = utcKeys();
  const at = `${day2}T10:00:00.000Z`;
  const saveJson = (dir: string, file: string, data: unknown) =>
    writeFile(path.join(dir, file), JSON.stringify(data));

  const codexDir = path.join(root, "bot-codex");
  const claudeDir = path.join(root, "bot-claude");
  const geminiDir = path.join(root, "bot-gemini");
  const kimiDir = path.join(root, "bot-kimi");
  const builderDir = path.join(root, "bot-builder");
  await Promise.all([codexDir, claudeDir, geminiDir, kimiDir, builderDir].map((dir) => mkdir(dir, { recursive: true })));

  // Host 1 ("macmini"):
  // 1) Codex 助手 (Codex, recorded $4.8200)
  const codexDay1 = { totalInputTokens: 600000, totalOutputTokens: 150000, totalCachedTokens: 200000, totalCostUsd: 2.3, requestCount: 12, unmeteredRequestCount: 0, lastUpdatedAt: `${day1}T09:00:00.000Z` };
  const codexDay2 = { totalInputTokens: 640000, totalOutputTokens: 160000, totalCachedTokens: 280000, totalCostUsd: 2.52, requestCount: 12, unmeteredRequestCount: 0, lastUpdatedAt: at };
  const codexThisMonth = { totalInputTokens: 1240000, totalOutputTokens: 310000, totalCachedTokens: 480000, totalCostUsd: 4.82, requestCount: 24, unmeteredRequestCount: 0, lastUpdatedAt: at };
  const codexLastMonth = { totalInputTokens: 400000, totalOutputTokens: 100000, totalCachedTokens: 150000, totalCostUsd: 1.5, requestCount: 8, unmeteredRequestCount: 0, lastUpdatedAt: `${lastMonth}-15T08:00:00.000Z` };
  const codexTotal = { totalInputTokens: 1640000, totalOutputTokens: 410000, totalCachedTokens: 630000, totalCostUsd: 6.32, requestCount: 32, unmeteredRequestCount: 0, lastUpdatedAt: at };
  await saveJson(codexDir, "config.json", { engine: "codex", model: "gpt-5", effort: "high", locale: "zh" });
  await saveJson(codexDir, "usage.json", { ...codexTotal, daily: { [day1]: codexDay1, [day2]: codexDay2 }, monthly: { [thisMonth]: codexThisMonth, [lastMonth]: codexLastMonth } });

  // 2) Claude 审校 (Claude, recorded $6.1500)
  const claudeDay1 = { totalInputTokens: 400000, totalOutputTokens: 120000, totalCachedTokens: 300000, totalCostUsd: 3.0, requestCount: 9, unmeteredRequestCount: 0, lastUpdatedAt: `${day1}T10:00:00.000Z` };
  const claudeDay2 = { totalInputTokens: 460000, totalOutputTokens: 120000, totalCachedTokens: 320000, totalCostUsd: 3.15, requestCount: 9, unmeteredRequestCount: 0, lastUpdatedAt: at };
  const claudeThisMonth = { totalInputTokens: 860000, totalOutputTokens: 240000, totalCachedTokens: 620000, totalCostUsd: 6.15, requestCount: 18, unmeteredRequestCount: 0, lastUpdatedAt: at };
  const claudeLastMonth = { totalInputTokens: 200000, totalOutputTokens: 60000, totalCachedTokens: 140000, totalCostUsd: 1.2, requestCount: 4, unmeteredRequestCount: 0, lastUpdatedAt: `${lastMonth}-12T08:00:00.000Z` };
  const claudeTotal = { totalInputTokens: 1060000, totalOutputTokens: 300000, totalCachedTokens: 760000, totalCostUsd: 7.35, requestCount: 22, unmeteredRequestCount: 0, lastUpdatedAt: at };
  await saveJson(claudeDir, "config.json", { engine: "claude", model: "sonnet", effort: "high", locale: "zh" });
  await saveJson(claudeDir, "usage.json", { ...claudeTotal, daily: { [day1]: claudeDay1, [day2]: claudeDay2 }, monthly: { [thisMonth]: claudeThisMonth, [lastMonth]: claudeLastMonth } });

  // Host 2 ("macmini-win"):
  // 3) Gemini 调研 (Antigravity, token-only + 2 unmetered turns -> NEVER estimated!)
  const geminiDay1 = { totalInputTokens: 220000, totalOutputTokens: 80000, totalCachedTokens: 50000, totalCostUsd: 0, requestCount: 6, unmeteredRequestCount: 1, lastUpdatedAt: `${day1}T11:00:00.000Z` };
  const geminiDay2 = { totalInputTokens: 300000, totalOutputTokens: 100000, totalCachedTokens: 60000, totalCostUsd: 0, requestCount: 8, unmeteredRequestCount: 1, lastUpdatedAt: at };
  const geminiThisMonth = { totalInputTokens: 520000, totalOutputTokens: 180000, totalCachedTokens: 110000, totalCostUsd: 0, requestCount: 14, unmeteredRequestCount: 2, lastUpdatedAt: at };
  await saveJson(geminiDir, "config.json", { engine: "antigravity", model: "gemini-2.5", effort: "high", locale: "zh" });
  await saveJson(geminiDir, "usage.json", { ...geminiThisMonth, daily: { [day1]: geminiDay1, [day2]: geminiDay2 }, monthly: { [thisMonth]: geminiThisMonth } });

  // 4) Kimi 写作 (Kimi, token-only + 1 unmetered turn)
  const kimiThisMonth = { totalInputTokens: 310000, totalOutputTokens: 95000, totalCachedTokens: 0, totalCostUsd: 0, requestCount: 9, unmeteredRequestCount: 1, lastUpdatedAt: at };
  await saveJson(kimiDir, "config.json", { engine: "kimi", model: "kimi-k2", effort: "high", locale: "zh" });
  await saveJson(kimiDir, "usage.json", { ...kimiThisMonth, daily: { [day2]: kimiThisMonth }, monthly: { [thisMonth]: kimiThisMonth } });

  // Host 3 ("macmini-2"):
  // 5) 构建助手 (Codex -> paired then taken offline so Host offline state is verified end to end!)
  const builderThisMonth = { totalInputTokens: 150000, totalOutputTokens: 50000, totalCachedTokens: 0, totalCostUsd: 0.5, requestCount: 3, unmeteredRequestCount: 0, lastUpdatedAt: at };
  await saveJson(builderDir, "config.json", { engine: "codex", model: "gpt-5", effort: "high", locale: "zh" });
  await saveJson(builderDir, "usage.json", { ...builderThisMonth, daily: { [day2]: builderThisMonth }, monthly: { [thisMonth]: builderThisMonth } });

  const hubA = await HubServer.start({ stateDir: path.join(root, "hub-a"), clientDir: path.resolve("dist") });
  const hubB = await HubServer.start({ stateDir: path.join(root, "hub-b"), origins: [hubA.url] });
  const hubC = await HubServer.start({ stateDir: path.join(root, "hub-c"), origins: [hubA.url] });

  const sCodex = randomBytes(32).toString("base64url");
  const sClaude = randomBytes(32).toString("base64url");
  const sGemini = randomBytes(32).toString("base64url");
  const sKimi = randomBytes(32).toString("base64url");
  const sBuilder = randomBytes(32).toString("base64url");

  await hubA.store.db.run(
    "INSERT INTO bots(id,name,secret_hash,engine) VALUES('codex','Codex 助手',?,'codex'),('claude','Claude 审校',?,'claude')",
    [hashSecret(sCodex), hashSecret(sClaude)],
  );
  await hubB.store.db.run(
    "INSERT INTO bots(id,name,secret_hash,engine) VALUES('gemini','Gemini 调研',?,'antigravity'),('kimi','Kimi 写作',?,'kimi')",
    [hashSecret(sGemini), hashSecret(sKimi)],
  );
  await hubC.store.db.run(
    "INSERT INTO bots(id,name,secret_hash,engine) VALUES('builder','构建助手',?,'codex')",
    [hashSecret(sBuilder)],
  );

  // Seed conversations so the desktop left sidebar displays real workspace entries alongside 工具.
  await hubA.store.createConversation("owner", ["codex"], "Codex 助手", "conv-codex", { type: "direct" });
  await hubA.store.createConversation("owner", ["claude"], "Claude 审校", "conv-claude", { type: "direct" });
  await hubB.store.createConversation("owner", ["gemini"], "Gemini 调研", "conv-gemini", { type: "direct" });

  const bridge = { handleAuthorizedMessage: async () => ({ text: "unused" }) };
  const channels = await Promise.all([
    attachGateway({ stateDir: codexDir, botId: "codex", secret: sCodex, engine: "codex", url: hubA.url.replace("http", "ws") + "/instance", runtime: createCoreServiceRuntime(), bridge }),
    attachGateway({ stateDir: claudeDir, botId: "claude", secret: sClaude, engine: "claude", url: hubA.url.replace("http", "ws") + "/instance", runtime: createCoreServiceRuntime(), bridge }),
    attachGateway({ stateDir: geminiDir, botId: "gemini", secret: sGemini, engine: "antigravity", url: hubB.url.replace("http", "ws") + "/instance", runtime: createCoreServiceRuntime(), bridge }),
    attachGateway({ stateDir: kimiDir, botId: "kimi", secret: sKimi, engine: "kimi", url: hubB.url.replace("http", "ws") + "/instance", runtime: createCoreServiceRuntime(), bridge }),
    attachGateway({ stateDir: builderDir, botId: "builder", secret: sBuilder, engine: "codex", url: hubC.url.replace("http", "ws") + "/instance", runtime: createCoreServiceRuntime(), bridge }),
  ]);

  const desktopContext = await browser.newContext({ viewport: { width: 1320, height: 800 } });
  const phoneContext = await browser.newContext({ viewport: { width: 390, height: 780 }, isMobile: true, hasTouch: true });
  const desktop = await desktopContext.newPage();
  const phone = await phoneContext.newPage();
  const errors: string[] = [];
  for (const page of [desktop, phone]) page.on("pageerror", (error) => errors.push(error.message));

  try {
    await pairHost(desktop, hubA, "macmini");
    await pairHost(desktop, hubB, "macmini-win", true);
    await pairHost(desktop, hubC, "macmini-2", true);
    await pairHost(phone, hubA, "macmini");
    await pairHost(phone, hubB, "macmini-win", true);
    await pairHost(phone, hubC, "macmini-2", true);

    // Switch desktop sidebar to 按对话 and select macmini/Codex 助手 so the sidebar and the active host are known.
    const sidebar = workspace(desktop).locator(".sidebar");
    await sidebar.getByRole("button", { name: "按对话", exact: true }).click();
    await sidebar.locator(".conversation-row").filter({ hasText: "Codex 助手" }).first().click();

    // 1. The usage tab of one Bot shows the same page as a click on its row does later.
    await openWorkspacePage(desktop, "运行状态");
    await desktop.locator(".operation-bot").filter({ hasText: "Codex 助手" }).getByRole("button", { name: "详细概览", exact: true }).click();
    await desktop.getByRole("button", { name: "日/月用量", exact: true }).click();
    await expect(desktop.locator(".dashboard-usage .usage-kinds")).toContainText("1,240,000");
    await expect(desktop.locator('.dashboard-usage [data-usage-figure="amount"]')).toContainText("$4.82");
    await desktop.getByRole("button", { name: "关闭运行状态", exact: true }).click();

    // 2. Desktop: open 跨 Bot 用量汇总 from the 工作台 menu (#819); the
    //    sidebar no longer carries a separate 工具 section for it.
    await expect(sidebar.getByRole("button", { name: "跨 Bot 用量汇总", exact: true })).toHaveCount(0);
    await openWorkspacePage(desktop, "跨 Bot 用量汇总");

    const overview = desktop.getByTestId("usage-overview-workspace");
    await expect(overview).toBeVisible();

    // Assert left App sidebar stays visible & highlighted, and overview renders beside it (NOT position: fixed).
    await expect(sidebar).toBeVisible();
    const [sidebarBox, overviewBox, overviewPosition] = await Promise.all([
      sidebar.boundingBox(),
      overview.boundingBox(),
      overview.evaluate((node) => getComputedStyle(node).position),
    ]);
    expect(sidebarBox).not.toBeNull();
    expect(overviewBox).not.toBeNull();
    expect(sidebarBox!.width).toBeGreaterThan(180);
    expect(overviewBox!.x).toBeGreaterThanOrEqual(sidebarBox!.x + sidebarBox!.width - 2);
    expect(overviewPosition).not.toBe("fixed");

    const tokens = overview.locator('[data-usage-figure="tokens"]'), amount = overview.locator('[data-usage-figure="amount"]'), notices = overview.locator(".usage-notices");
    const pickerButton = overview.locator(".usage-picker-button");
    const fits = async (panel: Locator) => {
      expect(await panel.evaluate((node) => [node, ...node.querySelectorAll(".usage-overview-body, .usage-overview-page")].every((part) => part.scrollWidth <= part.clientWidth))).toBe(true);
    };
    // While all 3 hosts are online: total = 2,030,000 + 1,720,000 + 810,000 + 405,000 + 200,000 = 5,165,000
    await expect(tokens).toContainText("5,165,000");
    await expect(amount).toContainText("$11.47");
    await expect(notices).toHaveCount(0);

    // 3. Take Host 3 ("macmini-2") offline: its Bot is missing, not zero.
    await channels[4]!.disconnect();
    await hubC.close();
    await expect(overview.locator("tbody tr").filter({ hasText: "构建助手" })).toContainText("暂未获取（主机离线，未计为 0）", { timeout: 15_000 });
    await expect(notices).toHaveText("macmini-2 离线，没有计入合计");
    await expect(tokens).toContainText("4,965,000");
    await expect(amount).toContainText("$10.97");
    await expect(overview.locator(".usage-footnotes")).toContainText("3 次没有计入金额");
    const geminiRow = overview.locator("tbody tr").filter({ hasText: "Gemini 调研" });
    await expect(geminiRow).toContainText("未上报");
    await expect(geminiRow).not.toContainText("$0");

    // Every day of the month has a column; the pointer and the arrow keys read one out.
    const day = overview.locator(`.usage-column[data-usage-day="${day2}"]`), tooltip = overview.locator(".usage-tooltip");
    await day.hover();
    // codex 1,080,000 + claude 900,000 + gemini 460,000 + kimi 405,000
    await expect(tooltip).toContainText("2,845,000");
    await expect(tooltip.locator("div")).toHaveText(["Codex 助手1,080,000", "Claude 审校900,000", "Gemini 调研460,000", "Kimi 写作405,000"]);
    await tokens.hover();
    await expect(tooltip).toHaveCount(0);
    const chart = overview.getByRole("slider", { name: "每天 · Tokens", exact: true });
    await chart.focus();
    await chart.press("Home");
    await expect(chart).toHaveAttribute("aria-valuetext", /2,120,000/);
    await chart.press("ArrowRight");
    await expect(tooltip).toContainText("2,845,000");
    await chart.press("Escape");
    await expect(tooltip).toHaveCount(0);
    await expect(overview).toBeVisible();
    await overview.getByRole("button", { name: "金额", exact: true }).click();
    await day.hover();
    await expect(tooltip).toContainText("$5.67");
    await overview.getByRole("button", { name: "Tokens", exact: true }).click();

    // A row opens its Bot; Escape comes back to the list.
    await overview.locator("tbody tr").filter({ hasText: "Claude 审校" }).click();
    await expect(overview.getByRole("heading", { level: 1 })).toHaveText("Claude 审校");
    await expect(tokens).toContainText("1,720,000占全部 34.6%");
    await expect(amount).toContainText("$6.15引擎上报");
    await expect(overview.locator(".usage-days tbody tr")).toHaveCount(2);
    await fits(overview);
    await desktop.screenshot({ path: info.outputPath("desktop-bot-zh.png"), animations: "disabled" });
    await desktop.keyboard.press("Escape");
    await expect(overview.getByRole("heading", { level: 1 })).toHaveText("用量");

    // 4. Choose Bots and keep the choice as a group ("发版小组" without Kimi 写作).
    await pickerButton.click();
    await overview.getByRole("checkbox", { name: "计入汇总：macmini-win · Kimi 写作", exact: true }).click();
    await expect(tokens).toContainText("4,560,000输入 2,620,000 · 输出 730,000");
    await overview.getByRole("button", { name: "把已选的 Bot 存为项目组", exact: true }).click();
    await overview.getByLabel("新项目组名称", { exact: true }).fill("发版小组");
    await overview.getByRole("button", { name: "保存项目组", exact: true }).click();
    await expect(pickerButton).toHaveText("发版小组4");
    await desktop.keyboard.press("Escape");
    await expect(overview.locator(".usage-picker-panel")).toHaveCount(0);
    await expect(overview.locator("[data-usage-row]")).toHaveCount(4);
    await fits(overview);
    await desktop.screenshot({ path: info.outputPath("desktop-zh.png"), animations: "disabled" });

    // 5. Verify mac-overlay chrome: visible sidebar means NO 78px topbar left pad; collapsed sidebar reserves 78px; <=760px reserves top inset.
    await desktop.evaluate(() => {
      document.documentElement.dataset.windowChrome = "mac-overlay";
    });
    const wideWithSidebar = await overview.locator(".usage-overview-topbar").evaluate((node) => getComputedStyle(node).paddingLeft);
    expect(wideWithSidebar).toBe("28px");
    await desktop.evaluate(() => {
      document.querySelector(".host-workspace:not([hidden]) .app-shell")?.classList.add("is-sidebar-collapsed");
    });
    const wideCollapsed = await overview.locator(".usage-overview-topbar").evaluate((node) => getComputedStyle(node).paddingLeft);
    expect(wideCollapsed).toBe("78px");
    await desktop.evaluate(() => {
      document.querySelector(".host-workspace:not([hidden]) .app-shell")?.classList.remove("is-sidebar-collapsed");
    });
    await desktop.setViewportSize({ width: 760, height: 800 });
    await expect(overview.locator(".usage-overview-topbar")).toHaveCSS("padding-top", "40px");
    await desktop.setViewportSize({ width: 1320, height: 800 });
    await desktop.evaluate(() => {
      delete document.documentElement.dataset.windowChrome;
    });

    // 6. Periods: another month, chosen dates, everything.
    await overview.getByRole("button", { name: "上个月", exact: true }).click();
    // Last month (发版小组): codexLastMonth (650,000, $1.50) + claudeLastMonth (400,000, $1.20)
    await expect(tokens).toContainText("1,050,000");
    await expect(amount).toContainText("$2.70");
    await expect(overview.locator(".usage-chart-empty")).toHaveText("这段时间没有按日期的记录");
    await expect(overview.getByRole("button", { name: "上个月", exact: true })).toBeDisabled();
    const rangeGroup = overview.getByRole("group", { name: "时间范围", exact: true });
    await rangeGroup.getByRole("button", { name: "日期", exact: true }).click();
    await overview.getByLabel("开始日期", { exact: true }).fill(day1);
    await overview.getByLabel("结束日期", { exact: true }).fill(day1);
    // day1 (发版小组): codexDay1 (950,000, $2.30) + claudeDay1 (820,000, $3.00) + geminiDay1 (350,000, $0)
    await expect(tokens).toContainText("2,120,000");
    await expect(amount).toContainText("$5.30");
    await rangeGroup.getByRole("button", { name: "全部", exact: true }).click();
    // All time (发版小组): codexTotal (2,680,000, $6.32) + claudeTotal (2,120,000, $7.35) + geminiThisMonth (810,000, $0)
    await expect(tokens).toContainText("5,610,000");
    await expect(amount).toContainText("$13.67");
    await rangeGroup.getByRole("button", { name: "按月", exact: true }).click();
    await overview.getByRole("button", { name: "下个月", exact: true }).click();
    await expect(tokens).toContainText("4,560,000");

    // 7. Clicking a conversation in the sidebar seamlessly switches away; Escape closes smoothly too.
    await sidebar.locator(".conversation-row").filter({ hasText: "Codex 助手" }).first().click();
    await expect(overview).toHaveCount(0);
    await expect(workspace(desktop).locator(".conversation-main")).toBeVisible();

    await openWorkspacePage(desktop, "跨 Bot 用量汇总");
    await expect(overview).toBeVisible();
    await desktop.keyboard.press("Escape");
    await expect(overview).toHaveCount(0);

    // 8. Desktop English & Japanese verification + screenshots (1320x800).
    await setLanguage(desktop, "en");
    await openWorkspacePage(desktop, "Cross-Bot usage");
    await expect(overview).toBeVisible();
    await pickerButton.click();
    await overview.locator(".usage-group").filter({ hasText: "发版小组" }).click();
    await pickerButton.click();
    await expect(amount).toContainText("Reference cost$10.97Reported by the engine");
    await expect(notices).toHaveText("macmini-2: offline, not counted");
    // A 900px window drops columns instead of cutting them off.
    for (const [width, name] of [[1320, "desktop-en"], [1280, "desktop-en-1280"], [900, "desktop-en-900"]] as const) {
      await desktop.setViewportSize({ width, height: 800 });
      await expect.poll(() => overview.locator(".usage-overview-page").evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
      await fits(overview);
      await desktop.screenshot({ path: info.outputPath(`${name}.png`), animations: "disabled" });
    }
    await desktop.setViewportSize({ width: 1320, height: 800 });

    await setLanguage(desktop, "ja");
    await expect(overview.getByRole("heading", { name: "使用量", exact: true })).toBeVisible();
    await expect(amount).toContainText("参考金額$10.97エンジン報告");
    await expect(notices).toHaveText("macmini-2 はオフラインのため合計に含みません");
    await fits(overview);
    await desktop.screenshot({ path: info.outputPath("desktop-ja.png"), animations: "disabled" });

    // 9. Phone (390x780): open 用量汇总 from the Me tab.
    await openWorkspacePage(phone, "用量汇总");
    const phoneOverview = phone.getByTestId("usage-overview-workspace"), phoneTokens = phoneOverview.locator('[data-usage-figure="tokens"]');
    await expect(phoneOverview).toBeVisible();
    await expect(phoneOverview.locator("[data-usage-row]").filter({ hasText: "构建助手" })).toContainText("暂未获取（主机离线，未计为 0）", { timeout: 15_000 });
    await phoneOverview.locator(".usage-picker-button").click();
    await phoneOverview.getByRole("checkbox", { name: "计入汇总：macmini-win · Kimi 写作", exact: true }).click();
    await phoneOverview.getByRole("button", { name: "把已选的 Bot 存为项目组", exact: true }).click();
    await phoneOverview.getByLabel("新项目组名称", { exact: true }).fill("发版小组");
    await phoneOverview.getByRole("button", { name: "保存项目组", exact: true }).click();
    await phoneOverview.locator(".usage-picker-button").click();
    await expect(phoneTokens).toContainText("4,560,000tokens · 参考金额 $10.97");
    await expect(phoneOverview.locator('[data-usage-figure="uncounted"]')).toContainText("2 次");
    await fits(phoneOverview);
    await phone.screenshot({ path: info.outputPath("mobile-zh.png"), animations: "disabled" });
    // A finger on a column shows its day and the numbers stay; a row opens its Bot.
    const phoneDay = phoneOverview.locator(`.usage-column[data-usage-day="${day2}"]`), box = (await phoneDay.boundingBox())!;
    await phone.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2);
    await expect(phoneOverview.locator(".usage-tooltip")).toContainText("2,440,000");
    await fits(phoneOverview);
    await phoneOverview.locator("[data-usage-row]").filter({ hasText: "Codex 助手" }).getByRole("button").click();
    await expect(phoneTokens).toContainText("2,030,000tokens · 占全部 44.5%");
    await expect(phoneOverview.locator(".usage-days tbody tr").first()).toContainText("1,080,000$2.52");
    await fits(phoneOverview);
    await phone.screenshot({ path: info.outputPath("mobile-bot-zh.png"), animations: "disabled" });
    await phoneOverview.getByRole("button", { name: "返回全部 Bot 的用量", exact: true }).click();

    // Phone keyboard overlay resizes the workspace shell cleanly via --shell-top / --shell-height.
    const keyboardBox = await phoneOverview.evaluate((node) => {
      const rootEl = document.documentElement;
      rootEl.dataset.keyboardOpen = "true";
      rootEl.style.setProperty("--app-height", "500px");
      rootEl.style.setProperty("--app-top", "12px");
      const style = getComputedStyle(node);
      const result = { top: style.top, height: style.height };
      delete rootEl.dataset.keyboardOpen;
      rootEl.style.removeProperty("--app-height");
      rootEl.style.removeProperty("--app-top");
      return result;
    });
    expect(keyboardBox).toEqual({ top: "12px", height: "500px" });

    // Switch mobile to English & Japanese and capture mobile-en.png + mobile-ja.png.
    await phoneOverview.getByRole("button", { name: "返回", exact: true }).click();
    await setLanguage(phone, "en");
    await mobileHome(phone).getByRole("button", { name: "Usage overview", exact: true }).click();
    await expect(phoneOverview).toBeVisible();
    await phoneOverview.locator(".usage-picker-button").click();
    await phoneOverview.locator(".usage-group").filter({ hasText: "发版小组" }).click();
    await phoneOverview.locator(".usage-picker-button").click();
    await expect(phoneTokens).toContainText("4,560,000tokens · Reference cost $10.97");
    await fits(phoneOverview);
    await phone.screenshot({ path: info.outputPath("mobile-en.png"), animations: "disabled" });

    await phoneOverview.getByRole("button", { name: "Back", exact: true }).click();
    await setLanguage(phone, "ja");
    await mobileHome(phone).getByRole("button", { name: "使用量サマリー", exact: true }).click();
    await expect(phoneOverview).toBeVisible();
    await phoneOverview.locator(".usage-picker-button").click();
    await phoneOverview.locator(".usage-group").filter({ hasText: "发版小组" }).click();
    await phoneOverview.locator(".usage-picker-button").click();
    await expect(phoneTokens).toContainText("4,560,000tokens · 参考金額 $10.97");
    await fits(phoneOverview);
    await phone.screenshot({ path: info.outputPath("mobile-ja.png"), animations: "disabled" });

    // Refresh both views with mixed coverage. The price estimate must
    // survive the host and remote dashboard schemas, separate from cost.
    const priced = { ...geminiThisMonth, estimatedCostUsd: 1.2345, estimateRatesDate: "2026-12-24", estimatedRequestCount: 1, unpricedRequestCount: 2 };
    await saveJson(geminiDir, "usage.json", { ...priced, monthly: { [thisMonth]: priced } });
    for (const panel of [overview, phoneOverview]) {
      await panel.getByRole("button", { name: "更新", exact: true }).click();
      await expect(panel.locator(`[data-usage-figure="${panel === overview ? "amount" : "tokens"}"]`)).toContainText("≈ $12.20");
      await expect(panel.locator("[data-usage-row]").filter({ hasText: "Gemini 调研" })).toContainText("≈ $1.23");
      const notes = panel.locator(".usage-footnotes details");
      await notes.locator("summary").click();
      await expect(notes).toContainText("金額に含まれない 4 回");
      await expect(notes).toContainText("2 回はトークン記録がありますが");
      // The other 11 of its 14 requests predate the split, like every request of the first two Bots.
      await expect(notes).toContainText("53 回は古い記録");
      await expect(notes).toContainText("2026-12-24");
      await fits(panel);
    }
    await expect(amount).toContainText("報告 $10.97 · 推定 $1.23");
    expect(errors).toEqual([]);
  } finally {
    await desktopContext.close().catch(() => undefined);
    await phoneContext.close().catch(() => undefined);
    await Promise.all(channels.map((channel) => channel.disconnect().catch(() => undefined)));
    await hubA.close().catch(() => undefined);
    await hubB.close().catch(() => undefined);
    await hubC.close().catch(() => undefined);
    await rm(root, { recursive: true, force: true });
  }
});
