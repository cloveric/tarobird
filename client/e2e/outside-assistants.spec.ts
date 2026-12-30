import { expect, test } from "@playwright/test";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { assistantsHost, callTool, signIn, TAILSCALE } from "./fixtures/outside-assistants.js";
import { closeSettings } from "./fixtures/settings.js";
import { mobileNavItem, openMobileHome } from "./fixtures/mobile.js";

test.use({ serviceWorkers: "block", actionTimeout: 12_000 });
const GROK = { name: "Grok", redirect: "https://grok.com/connectors/callback" };

test("an owner connects Grok Bot, sees its task as a normal conversation and ends it again", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const relay = "https://relay.example.com:8443", h = await assistantsHost(page, { fixedOrigins: async () => [{ way: "relay", url: relay }] });
  try {
    await h.open();
    const toggle = page.getByRole("switch", { name: "外部助手", exact: true }), rows = h.panel.locator(".oa-row");
    // Off: no address exists and nothing else is offered.
    await expect(toggle).toHaveAttribute("aria-checked", "false"); await expect(rows).toHaveCount(0);
    await toggle.click(); await expect(toggle).toHaveAttribute("aria-checked", "true");
    await expect(rows).toHaveCount(5);
    await expect(h.panel.locator('[data-way="relay"]')).toContainText(`${relay}/mcp`);
    await expect(h.panel.locator('[data-way="tailscale"]')).toContainText("只开放这一个地址");

    const sheet = page.getByRole("dialog", { name: "连接助手", exact: true });
    await h.panel.getByRole("button", { name: "连接助手", exact: true }).click();
    await expect(sheet.getByRole("radio", { name: "Grok Bot", exact: true })).toBeChecked();
    await sheet.getByRole("button", { name: "复制", exact: true }).click();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(`${relay}/mcp`);
    // Claude's servers reach port 443 only: this relay does not do.
    await sheet.getByText("Claude", { exact: true }).click();
    await expect(sheet).toContainText("Claude 只能连 443 端口的地址"); await expect(sheet).not.toContainText(relay);
    // Icon, words and button of an address stay on one line inside the steps.
    const offer = sheet.locator('.oa-row[data-way="tailscale"]'), tile = (await offer.locator(".oa-tile").boundingBox())!, action = (await offer.getByRole("button").boundingBox())!;
    expect(Math.abs(tile.y + tile.height / 2 - action.y - action.height / 2)).toBeLessThan(2);
    await sheet.getByRole("button", { name: "开启 Tailscale 地址", exact: true }).click();
    await expect(sheet.locator(".oa-copy code")).toHaveText(`${TAILSCALE}/mcp`);
    // Muse needs the same port, so it gets this address and not the relay.
    await sheet.getByText("Muse", { exact: true }).click();
    await expect(sheet.locator(".oa-copy code")).toContainText(`URL: ${TAILSCALE}/mcp`);
    const local = await h.local();
    await sheet.getByText("Claude Code", { exact: true }).click();
    await expect(sheet.locator(".oa-copy code")).toHaveText(`claude mcp add --scope user --transport http tarobird ${local}/mcp\nclaude mcp login tarobird`);

    // The assistant opens its page; the question appears here by itself.
    const grok = await signIn(local, GROK), approval = page.getByRole("dialog", { name: "Grok Bot 想连接 macmini", exact: true });
    await expect(approval.locator(".oa-code strong")).toHaveText(`${grok.code.slice(0, 3)} ${grok.code.slice(3)}`);
    await expect(approval.getByRole("radio", { name: /^派活/ })).toBeChecked(); await expect(approval.getByRole("checkbox", { name: "全部 Bot", exact: true })).toBeChecked();
    await expect(approval.locator(".oa-level").last()).toContainText("改 Bot 设置（模型、权限等）、建 Bot");
    await approval.locator(".oa-bot", { hasText: "全部 Bot" }).click();
    await expect(approval.locator(".oa-level").last()).toContainText("改所选 Bot 的设置（模型、权限等）");
    await expect(approval.locator(".oa-level").last()).not.toContainText("建 Bot");
    await expect(approval).toContainText("所有 Bot 都必须在所选范围内");
    await expect(approval.getByRole("button", { name: "允许", exact: true })).toBeDisabled();
    await approval.locator(".oa-bot", { hasText: "小凤凰" }).click();
    await approval.getByRole("button", { name: "允许", exact: true }).click();
    // Both close once it signed in; the list behind them has the new assistant.
    await expect(approval).toHaveCount(0); const token = await grok.token(); await expect(sheet).toHaveCount(0);
    const row = h.panel.locator("button.oa-row"); await expect(row).toContainText("Grok Bot派活"); await expect(row).toContainText("还没用过");
    expect((await callTool(local, token, "list_bots")).result.bots.map((bot: { name: string }) => bot.name)).toEqual(["小凤凰"]);
    await callTool(local, token, "start_conversation", { bot_id: "alpha", title: "付款页修复", text: "付款页在小屏上，底部按钮会被挡住。帮我修好。" });

    await closeSettings(page);
    const entry = page.locator(".conversation-row", { hasText: "付款页修复" }).first();
    await expect(entry.getByRole("img", { name: "来自 Grok Bot", exact: true })).toBeVisible();
    await entry.click();
    const message = page.locator(".host-workspace:not([hidden])").getByRole("region", { name: "Grok Bot 派来的任务", exact: true });
    await expect(message).toContainText("底部按钮会被挡住"); await expect(page.locator(".assistant-message-source")).toHaveText("来自 Grok Bot");
    await message.getByRole("button", { name: "展开 Grok Bot 派来的任务", exact: true }).click();
    await expect(message.getByRole("button", { name: "收起 Grok Bot 派来的任务", exact: true })).toBeVisible();

    await h.open(); await expect(row).toContainText("开了新对话"); await row.click();
    const card = page.getByRole("dialog", { name: "Grok Bot", exact: true });
    await card.locator(".oa-level", { hasText: "只读" }).click(); await card.getByRole("button", { name: "保存", exact: true }).click();
    await expect(card).toHaveCount(0); await expect(row).toContainText("只读");
    await expect(callTool(local, token, "start_conversation", { bot_id: "alpha", text: "再来一个" })).rejects.toThrow();
    await row.click(); await card.getByRole("button", { name: "断开连接", exact: true }).click(); await card.getByRole("button", { name: "断开", exact: true }).click();
    await expect(card).toHaveCount(0); await expect(row).toHaveCount(0);
    expect((await callTool(local, token, "list_bots")).status).toBe(401);
    expect(h.errors).toEqual([]);
  } finally { await h.close(); }
});

test("Muse first gets an address it can reach: not a bare IP address, even on port 443", async ({ page }) => {
  const relay = "https://203.0.113.9", CONSENT = "https://login.tailscale.com/f/funnel?node=example"; let allowed = false, on = false;
  const h = await assistantsHost(page, { fixedOrigins: async () => [{ way: "relay", url: relay }], funnel: {
    status: async () => on ? { state: "ready", url: TAILSCALE } : { state: "off" }, stop: async () => { on = false; },
    start: async () => { on = allowed; return on ? { state: "ready", url: TAILSCALE } : { state: "failed", problem: "permission_needed", helpUrl: CONSENT }; } } });
  try {
    await h.open(); await page.getByRole("switch", { name: "外部助手", exact: true }).click();
    await expect(h.panel.getByRole("region", { name: "连接地址", exact: true })).toContainText("Muse 只支持带域名的网址，端口要是 443");
    await h.panel.getByRole("button", { name: "连接助手", exact: true }).click();
    const sheet = page.getByRole("dialog", { name: "连接助手", exact: true }), offered = sheet.locator(".oa-copy code");
    await sheet.getByText("Claude", { exact: true }).click(); await expect(offered).toHaveText(`${relay}/mcp`);
    await sheet.getByText("Muse", { exact: true }).click();
    // The first step is the address; the message for Muse comes after it.
    const steps = sheet.locator(".oa-steps > li"), tailscale = steps.first().locator('.oa-row[data-way="tailscale"]');
    await expect(steps.first()).toContainText("先准备一个 Muse 连得上的地址"); await expect(steps.first()).toContainText("有域名就填上"); await expect(steps).toHaveCount(5); await expect(offered).toHaveCount(0);
    // Tailscale asks for consent once: the page says where, and to come back.
    await tailscale.getByRole("button", { name: "开启 Tailscale 地址", exact: true }).click();
    await expect(tailscale).toContainText("再回来点「开启」"); await expect(tailscale.getByRole("link", { name: "去允许", exact: true })).toHaveAttribute("href", CONSENT);
    allowed = true;
    await tailscale.getByRole("button", { name: "开启 Tailscale 地址", exact: true }).click();
    await expect(offered).toContainText(`URL: ${TAILSCALE}/mcp`); await expect(steps).toHaveCount(4); await expect(steps.first()).toContainText("把这段话发给 Muse");
    expect(h.errors).toEqual([]);
  } finally { await h.close(); }
});

test("the owner enters their own domain name, sees whether it leads here and gives it to Muse", async ({ page }) => {
  let leadsHere = false; const h = await assistantsHost(page, { leadsHere: async () => leadsHere });
  try {
    await h.open(); await page.getByRole("switch", { name: "外部助手", exact: true }).click();
    await h.panel.getByRole("button", { name: "连接助手", exact: true }).click();
    const sheet = page.getByRole("dialog", { name: "连接助手", exact: true }), row = sheet.locator('[data-way="own"]'), field = row.getByRole("textbox", { name: "我的域名", exact: true }), local = await h.local();
    await sheet.getByText("Muse", { exact: true }).click(); await expect(row).toContainText("比如 mcp.example.com");
    const enter = row.getByRole("button", { name: "填写我的域名", exact: true }), save = row.getByRole("button", { name: "保存", exact: true });
    await enter.click(); await expect(field).toBeFocused(); await expect(row).toContainText(`转到 ${local}`); await expect(save).toBeDisabled();
    // Escape leaves the field, not the whole dialog.
    await field.press("Escape"); await expect(field).toHaveCount(0); await expect(sheet).toBeVisible(); await expect(enter).toBeFocused();
    await enter.click(); await field.fill("203.0.113.9:8443"); await field.press("Enter");
    await expect(row.getByRole("alert")).toContainText("要填带域名的 https 网址"); await expect(field).toHaveValue("203.0.113.9:8443");
    await field.fill("mcp.example.com"); await expect(row.getByRole("alert")).toHaveCount(0); await save.click();
    await expect(row).toContainText("https://mcp.example.com/mcp"); await expect(row).toContainText("这个网址还没连到这台电脑"); await expect(row).toContainText(`转到 ${local}`);
    await expect(sheet.locator(".oa-copy code")).toHaveCount(0);
    // The page notices by itself when the domain works.
    leadsHere = true;
    await expect(sheet.locator(".oa-copy code")).toContainText("URL: https://mcp.example.com/mcp", { timeout: 45_000 }); await expect(sheet.locator(".oa-copy")).toContainText("我的域名");
    await sheet.getByRole("button", { name: "关闭", exact: true }).click();
    const listed = h.panel.locator('[data-way="own"]'); await expect(listed).toContainText("可用");
    await listed.getByRole("button", { name: "修改我的域名", exact: true }).click(); await expect(listed.getByRole("textbox")).toHaveValue("mcp.example.com");
    await listed.getByRole("button", { name: "移除", exact: true }).click(); await expect(listed).toContainText("比如 mcp.example.com");
    expect(h.errors).toEqual([]);
  } finally { await h.close(); }
});

test("Muse uses a relay with its own domain name on port 443 as it is", async ({ page }) => {
  const h = await assistantsHost(page, { fixedOrigins: async () => [{ way: "relay", url: "https://relay.example.com" }] });
  try {
    await h.open(); await page.getByRole("switch", { name: "外部助手", exact: true }).click();
    await h.panel.getByRole("button", { name: "连接助手", exact: true }).click();
    const sheet = page.getByRole("dialog", { name: "连接助手", exact: true });
    await sheet.getByText("Muse", { exact: true }).click();
    await expect(sheet.locator(".oa-copy code")).toContainText("URL: https://relay.example.com/mcp"); await expect(sheet.locator(".oa-steps > li")).toHaveCount(4);
    expect(h.errors).toEqual([]);
  } finally { await h.close(); }
});

test.describe("on a phone", () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
  test("Grok Bot using Cursor’s hosted callback shows the same identity through approval and task delivery", async ({ page }) => {
    const h = await assistantsHost(page);
    try {
      await h.open(); await page.getByRole("switch", { name: "外部助手", exact: true }).tap();
      await expect(h.panel.locator('[data-way="local"]')).toContainText("可用");
      const local = await h.local(), shared = await signIn(local, { name: "Cursor", redirect: "https://www.cursor.com/agents/mcp/oauth/callback" });
      const question = page.getByRole("dialog", { name: "Grok Bot / Cursor 想连接 macmini", exact: true });
      await expect(question).toContainText("允许后会回到 www.cursor.com");
      await expect(question.locator(".oa-code strong")).toHaveText(`${shared.code.slice(0, 3)} ${shared.code.slice(3)}`);
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390);
      await question.getByRole("button", { name: "允许", exact: true }).tap();
      await callTool(local, await shared.token(), "start_conversation", { bot_id: "beta", title: "共享回调", text: "打开登录页" });
      await expect(h.panel.locator("button.oa-row")).toContainText("Grok Bot / Cursor");
      await closeSettings(page); await openMobileHome(page); await mobileNavItem(page, "chats").tap();
      await expect(page.locator(".mh-row", { hasText: "共享回调" }).getByRole("img", { name: "来自 Grok Bot / Cursor", exact: true })).toBeVisible();
      expect(h.errors).toEqual([]);
    } finally { await h.close(); }
  });
  test("the question reaches the owner on any page, can wait and shows whom it is about", async ({ page }) => {
    const h = await assistantsHost(page);
    try {
      await h.open(); await page.getByRole("switch", { name: "外部助手", exact: true }).tap();
      await expect(h.panel.locator('[data-way="local"]')).toContainText("可用"); const local = await h.local();
      await closeSettings(page); await openMobileHome(page);
      const unknown = await signIn(local, { name: "Home Helper", redirect: "https://helper.example.net/back" }), question = page.getByRole("dialog", { name: "Home Helper 想连接 macmini", exact: true });
      await expect(question).toContainText("允许后会回到 helper.example.net");
      const box = (await question.boundingBox())!; expect([Math.round(box.x), Math.round(box.width)]).toEqual([0, 390]);
      expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390);
      await question.getByRole("button", { name: "稍后再说", exact: true }).tap(); await expect(question).toHaveCount(0);
      expect((await unknown.status()).state).toBe("waiting");
      await h.open(); const waiting = h.panel.getByRole("region", { name: "等你确认", exact: true });
      await expect(waiting).toContainText("Home Helper 想连接"); await waiting.getByRole("button", { name: "确认", exact: true }).tap();
      await question.getByRole("button", { name: "拒绝", exact: true }).tap();
      await expect(question).toHaveCount(0); await expect(waiting).toHaveCount(0);
      expect((await unknown.status()).location).toContain("error=access_denied");

      const grok = await signIn(local, GROK);
      await page.getByRole("dialog", { name: "Grok Bot 想连接 macmini", exact: true }).getByRole("button", { name: "允许", exact: true }).tap();
      await callTool(local, await grok.token(), "start_conversation", { bot_id: "beta", title: "登录页改版", text: "登录页改成新版" });
      await expect(h.panel.locator("button.oa-row")).toContainText("Grok Bot");
      await closeSettings(page); await openMobileHome(page); await mobileNavItem(page, "chats").tap();
      await expect(page.locator(".mh-row", { hasText: "登录页改版" }).getByRole("img", { name: "来自 Grok Bot", exact: true })).toBeVisible();
      expect(h.errors).toEqual([]);
    } finally { await h.close(); }
  });
});

test("a new Cloudflare address is offered only once it can be reached", async ({ page }) => {
  let published = false;
  const spawnProcess = (() => {
    const child = Object.assign(new EventEmitter(), { stdout: new PassThrough(), stderr: new PassThrough(), exitCode: null as number | null, signalCode: null, killed: false, kill() { child.exitCode = 0; child.emit("exit", 0); return true; } });
    setImmediate(() => child.stderr.write("INF |  https://new-name.trycloudflare.com  |\n"));
    return child;
  }) as never;
  const h = await assistantsHost(page, { cloudflare: { detect: async () => ({ installed: true, path: "cloudflared" }), spawnProcess }, addressExists: async () => published, nameCheckMs: 50 });
  try {
    await h.open(); await page.getByRole("switch", { name: "外部助手", exact: true }).click();
    const row = h.panel.locator('.oa-row[data-way="cloudflare"]');
    await row.getByRole("button", { name: "开启 Cloudflare 地址", exact: true }).click();
    await expect(row).toContainText("新地址有时要等几分钟才生效"); await expect(row).not.toContainText("trycloudflare.com");
    if (process.env.SHOTS) { await page.mouse.move(2, 2); await h.panel.screenshot({ path: `${process.env.SHOTS}/waiting.png` }); await page.setViewportSize({ width: 390, height: 844 }); await row.scrollIntoViewIfNeeded(); await page.screenshot({ path: `${process.env.SHOTS}/waiting-phone.png` }); await page.setViewportSize({ width: 1280, height: 800 }); }
    published = true;
    await expect(row).toContainText("https://new-name.trycloudflare.com/mcp"); await expect(row).toContainText("可用");
    expect(h.errors).toEqual([]);
  } finally { await h.close(); }
});
