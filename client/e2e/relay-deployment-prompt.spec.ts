import { test, expect } from "@playwright/test";
import type { ViteDevServer } from "vite";
import { routeRow } from "./fixtures/settings.js";
import { createServer } from "./fixtures/vite.js";
let server: ViteDevServer;
test.beforeAll(async () => { server = await createServer({ server: { host: "127.0.0.1", port: 0 } }); await server.listen(); });
test.afterAll(async () => { await server?.close(); });
test.beforeEach(async ({ page }) => { await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/local-relay.html"); });
test("local VPS setup copies a deployment Bot prompt with both choices and separate verification", async ({ page, context, browserName }) => {
  test.skip(browserName !== "chromium", "Reads the native browser clipboard with Chromium's Playwright permissions");
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await routeRow(page, "server").click();
  const setup = page.locator(".relay-project");
  await expect(setup.getByRole("combobox")).toHaveCount(0);
  await expect(setup.getByRole("button", { name: "生成部署草稿" })).toHaveCount(0);
  await setup.getByRole("button", { name: "复制说明", exact: true }).click();
  const quick = await page.evaluate(() => navigator.clipboard.readText());
  expect(quick).toContain("https://github.com/cloveric/tarobird-relay/blob/main/docs/agent.md");
  expect(quick).toContain("等我确认后再切换");
  expect(quick).toContain("没放行的告诉我是哪一个");
  expect(quick).not.toMatch(/ASUS|127\.0\.0\.1|100\.64\.0\.1/);
  await page.getByRole("button", { name: "添加 VPS 中转", exact: true }).click();
  await page.getByText("给部署 Bot 的 VPS 中转说明", { exact: true }).click();
  await page.getByRole("button", { name: "复制 VPS 中转部署说明" }).click();
  const readClipboard = () => page.evaluate(() => navigator.clipboard.readText());
  await expect.poll(readClipboard).toContain("仅 TCP（默认）");
  const zh = await readClipboard();
  expect(zh).toContain("https://github.com/cloveric/tarobird-relay/blob/main/docs/agent.md");
  expect(zh).not.toContain("docs/client/");
  expect(zh.startsWith(quick)).toBe(true);
  for (const part of ["TCP + 实验性屏幕 UDP", "等我确认再部署", "已有中转沿用现有设置", "共享隧道端口", "HTTPS 入口和原隧道继续用 TCP", "2K 和最高 3K", "无需填写 UDP 端口", "屏幕控制设置 → UDP 加速（实验性）", "… → 性能数据覆盖层 → 当前链路", "UDP 可达性、屏幕 UDP 媒体是否连通", "未测的项目标为未验证"]) expect(zh).toContain(part);
  for (const part of ["每一份 Nginx 配置模板", "每次模板切换后", "已核验的 SSH", "SHA-256 指纹一致", "到期时间向后推进", "原配对主机", "新证书的 SAN", "本机公网 TLS 私钥", "当前已签名线路和直连 CA", "不要写回旧地址"]) expect(zh).toContain(part);
  await page.evaluate(() => (window as any).localRelayFixture.setLocale("en"));
  await page.getByRole("button", { name: "Copy VPS relay setup instructions" }).click();
  await expect.poll(readClipboard).toContain("TCP + experimental screen UDP");
  expect(await readClipboard()).toContain("… → Performance overlay → Active route");
  expect(await readClipboard()).toContain("including HD UDP support for 2K and Up to 3K");
  expect(await readClipboard()).toContain("Otherwise viewing stays on TCP");
  const en = await readClipboard();
  expect(en).toContain("https://github.com/cloveric/tarobird-relay/blob/main/docs/agent.md");
  for (const part of ["every Nginx configuration template", "After each template switch", "verified SSH", "SHA-256 fingerprint", "expires later", "paired Hub identity", "selected public HTTPS origin", "certificate SAN", "local public TLS private key", "current signed routes and Direct CA", "without requiring or restoring the initial LAN address"]) expect(en).toContain(part);
  await page.evaluate(() => (window as any).localRelayFixture.setLocale("ja"));
  await page.getByRole("button", { name: "VPS リレーの構築手順をコピー" }).click();
  await expect.poll(readClipboard).toContain("すべての Nginx 設定テンプレート");
  const ja = await readClipboard();
  expect(ja).toContain("https://github.com/cloveric/tarobird-relay/blob/main/docs/agent.md");
  for (const part of ["テンプレートを切り替えるたびに", "検証済みの SSH", "SHA-256 フィンガープリント", "有効期限が延びた", "ペアリング済みの Hub", "公開 HTTPS オリジン", "証明書の SAN", "公開 TLS 用秘密鍵", "現在の署名済みルートと直接接続用 CA", "LAN アドレスを要求したり書き戻したりしない"]) expect(ja).toContain(part);
  expect(await page.evaluate(() => (window as any).localRelayFixture.state.writes)).toEqual([]);
});

test("saved relay management stays first and opening the guide never changes the route", async ({ page }) => {
  await routeRow(page, "server").click();
  await page.getByRole("button", { name: "添加 VPS 中转", exact: true }).click();
  await page.getByLabel("中转地址", { exact: true }).fill("https://relay.example.com:8445");
  await page.getByRole("button", { name: "验证并保存中转" }).click();
  await expect(page.getByRole("button", { name: "连接码", exact: true })).toBeVisible();
  const upgrades = page.getByRole("button", { name: /部署与升级/ });
  await expect(upgrades).toHaveAttribute("aria-expanded", "false");
  await expect(page.locator(".relay-banner")).toHaveCount(0);
  await upgrades.click();
  await expect(page.locator(".relay-banner")).toContainText("cloveric/tarobird-relay");
  await expect(page.getByRole("button", { name: "管理 VPS 中转" })).toBeEnabled();
  await upgrades.click();
  expect(await page.evaluate(() => (window as any).localRelayFixture.state.writes)).toHaveLength(1);
});

test("a late relay draft cannot replace text, attachments or a different pairing's composer", async ({ page }) => {
  const result = await page.evaluate(async () => {
    const modulePath = "/src/storage.ts";
    const { ClientCache } = await import(modulePath) as typeof import("../src/storage.js");
    const cache = new ClientCache("relay-setup-" + crypto.randomUUID());
    const identity = { deviceId: "one", publicKey: "device", hubPublicKey: "local", name: "Desktop", routes: [] };
    try {
      await cache.saveIdentity(identity);
      const races = await Promise.all([cache.seedDraft("chat", "first", identity), cache.seedDraft("chat", "second", identity)]);
      const text = await cache.draft("chat");
      await cache.saveConversationDraft("upload", { files: [new File(["example"], "draft.txt")], previewStyle: "card" }, identity);
      const attachment = await cache.seedDraft("upload", "request", identity);
      const file = (await cache.conversationDraft("upload", identity)).draft.files[0]!;
      const other = await cache.seedDraft("other", "request", { ...identity, hubPublicKey: "another" }).catch(error => error.message);
      await cache.markIdentityRevoked(identity);
      const revoked = await cache.seedDraft("revoked", "request", identity).catch(error => error.message);
      return { races, text, attachment, file: await file.text(), other, revoked, blank: await cache.draft("revoked") };
    } finally { cache.close(); }
  });
  expect(result).toEqual({
    races: [true, false], text: "first", attachment: false, file: "example",
    other: "draft_identity_changed", revoked: "draft_identity_revoked", blank: "",
  });
});
