import { test, expect, type Page } from "@playwright/test";
import type { ViteDevServer } from "vite";
import { createServer } from "./fixtures/vite.js";
import { backToComputer, routeRow as row } from "./fixtures/settings.js";

let server: ViteDevServer;
test.beforeAll(async () => { server = await createServer({ server: { host: "127.0.0.1", port: 0 } }); await server.listen(); });
test.afterAll(async () => { await server?.close(); });

const layouts = [["desktop", 1280, 860], ["phone", 390, 844]] as const;
async function openComputer(page: Page, query = "") {
  page.setDefaultTimeout(15_000);
  await page.goto(`${server.resolvedUrls!.local[0]}e2e/fixtures/computer-routes.html${query}`);
  await page.locator(".network-page .network-member[data-host-key]").click();
  await expect(page.locator(".computer-routes")).toBeVisible();
}
const fixture = <T>(page: Page, read: string) => page.evaluate(read) as Promise<T>;

for (const [name, width, height] of layouts) {
  test(`this computer lists every way other devices reach it (${name})`, async ({ page }) => {
    await page.setViewportSize({ width, height }); await openComputer(page, "?local");
    await expect(page.getByRole("heading", { name: "其他设备怎么连到这台电脑", exact: true })).toBeVisible();
    await expect(row(page, "lan")).toContainText("已就绪"); await expect(row(page, "tailscale")).toContainText("去设置");
    await expect(row(page, "server")).toContainText("去设置"); await expect(row(page, "cloudflare")).toContainText("去设置");
    // Each row opens its own settings in the same pane, and comes back to the row.
    for (const [kind, text] of [["lan", "本机入口已就绪"], ["tailscale", "开启 Tailscale 访问"], ["server", "已有中转地址？"], ["cloudflare", "隧道模式"]] as const) {
      await row(page, kind).click();
      if (kind === "server") await expect(page.getByRole("button", { name: "添加 VPS 中转", exact: true })).toBeEnabled();
      await expect(page.locator(".computer-route")).toContainText(text); await expect(page.locator(".network-detail")).toBeHidden();
      await expect(page.getByRole("dialog")).toHaveCount(1);
      await expect(page.getByRole("group", { name: "本机连接方式" })).toHaveCount(0);
      await backToComputer(page).click(); await expect(row(page, kind)).toBeFocused();
    }
    // What changed on such a page is read again for the list.
    await fixture(page, "void (routesFixture.state.cloudflare.origins = ['https://hub.example.com'])");
    await row(page, "cloudflare").click(); await backToComputer(page).click();
    await expect(row(page, "cloudflare")).toContainText("已设置");
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  });

  test(`another computer shows its saved addresses and edits one kind (${name})`, async ({ page }) => {
    await page.setViewportSize({ width, height }); await openComputer(page);
    await expect(row(page, "lan")).toContainText("192.168.1.30:8788"); await expect(row(page, "lan")).toContainText("正在使用");
    await expect(row(page, "tailscale")).toContainText("100.64.0.1:8788"); await expect(row(page, "server")).toContainText("添加");
    await expect(page.getByRole("button", { name: /^扫码更新地址/ })).toBeVisible();
    // Outside a network there is nobody to share addresses with.
    await expect(page.getByRole("heading", { name: "共享给网络成员", exact: true })).toHaveCount(0);
    await row(page, "server").click();
    const form = page.locator(".computer-route form"), save = form.getByRole("button", { name: "保存线路", exact: true });
    await expect(save).toBeDisabled(); await expect(form.getByLabel(/直连地址|Tailscale 连接地址/)).toHaveCount(0);
    await form.getByLabel("中转地址", { exact: true }).fill("https://relay.example.com");
    // Neither the way back nor closing settings drops an address being typed.
    await backToComputer(page).click();
    const discard = page.getByRole("dialog", { name: "放弃未保存的修改？", exact: true });
    await discard.getByRole("button", { name: "继续编辑", exact: true }).last().click(); await expect(form.getByLabel("中转地址", { exact: true })).toHaveValue("https://relay.example.com");
    await save.click(); await expect(page.locator(".computer-route")).toContainText("线路已保存");
    expect(await fixture(page, "routesFixture.state.saves")).toEqual([[{ name: "Direct", url: "https://192.168.1.30:8788" }, { name: "Tailscale", url: "https://100.64.0.1:8788" }, { name: "VPS", url: "https://relay.example.com" }]]);
    await backToComputer(page).click(); await expect(row(page, "server")).toContainText("relay.example.com"); await expect(row(page, "server")).toBeFocused();
    await row(page, "tailscale").click();
    // The certificate warning is about an address typed here, not about the saved one.
    await expect(page.locator(".computer-route .settings-warning")).toHaveCount(0);
    await page.getByLabel("主机的 Tailscale 连接地址（可选）", { exact: true }).fill("https://100.64.0.1:9443");
    await expect(page.locator(".computer-route")).toContainText("不会携带主机的私有 TLS 证书");
    await page.keyboard.press("Escape"); await discard.getByRole("button", { name: "放弃修改", exact: true }).click();
    await expect(row(page, "tailscale")).toBeFocused(); expect(await fixture(page, "routesFixture.state.saves.length")).toBe(1);
  });
}

test("editing one kind keeps the others, their order and a later change", async ({ page }) => {
  await openComputer(page, "?many");
  await expect(row(page, "server")).toContainText("2 个地址");
  await row(page, "server").click();
  const form = page.locator(".computer-route form");
  await expect(form.getByLabel(/Cloudflare/)).toHaveCount(0);
  // The Cloudflare address between the two servers is neither shown nor lost.
  await expect(form.getByRole("button", { name: "上移中转 1", exact: true })).toBeDisabled(); await expect(form.getByRole("button", { name: "下移中转 2", exact: true })).toBeDisabled();
  await form.getByRole("button", { name: "上移中转 2", exact: true }).click(); await form.getByRole("button", { name: "保存线路", exact: true }).click();
  await expect(page.locator(".computer-route")).toContainText("线路已保存");
  expect((await fixture<{ url: string }[][]>(page, "routesFixture.state.saves"))[0]!.map(route => route.url)).toEqual(["https://192.168.1.30:8788", "https://100.64.0.1:8788", "https://relay-b.example.com", "https://hub.example.com", "https://relay-a.example.com"]);
  // Untouched, the form follows a change from elsewhere; with a draft it refuses to overwrite one.
  const replace = (url: string) => page.evaluate(url => { const f = (window as any).routesFixture, c = f.connection; c.identity = { ...c.identity, routes: c.identity.routes.map((route: { url: string }, index: number) => index === 2 ? { ...route, url } : route) }; f.publish({}); }, url);
  await replace("https://relay-c.example.com"); await expect(form.getByLabel("中转地址", { exact: true })).toHaveValue("https://relay-c.example.com");
  await form.getByLabel("中转地址", { exact: true }).fill("https://relay-d.example.com"); await replace("https://relay-e.example.com");
  await form.getByRole("button", { name: "保存线路", exact: true }).click();
  await expect(form.getByRole("alert")).toContainText("主机线路刚刚更新"); await expect(form.getByLabel("中转地址", { exact: true })).toHaveValue("https://relay-d.example.com");
  expect(await fixture(page, "routesFixture.state.saves.length")).toBe(1);
});

test("saving blocks the way back until the answer arrives", async ({ page }) => {
  await openComputer(page); await row(page, "cloudflare").click();
  await fixture(page, "void (routesFixture.state.hold = true)");
  await page.getByLabel("Cloudflare Tunnel 地址", { exact: true }).fill("https://hub.example.com");
  await page.getByRole("button", { name: "保存线路", exact: true }).click();
  await expect(backToComputer(page)).toBeDisabled(); await page.keyboard.press("Escape"); await expect(page.locator(".computer-route")).toBeVisible();
  await fixture(page, "routesFixture.state.release()");
  await expect(page.locator(".computer-route")).toContainText("线路已保存"); await backToComputer(page).click();
  await expect(row(page, "cloudflare")).toContainText("hub.example.com");
});

test("an unreachable computer says what to check where its routes are", async ({ page }) => {
  await openComputer(page, "?offline");
  const checks = page.getByRole("region", { name: "连不上时先检查" });
  await expect(checks).toContainText("连接超时"); await expect(checks).toContainText("确认目标电脑已开机");
  await checks.getByRole("button", { name: "重新连接", exact: true }).click();
  expect(await fixture(page, "routesFixture.state.resumed")).toBe(1);
  await expect(row(page, "lan")).toBeEnabled();
});

test("an address this computer has not confirmed is not called ready", async ({ page }) => {
  await openComputer(page, "?local");
  const read = (local: object, notices: string[]) => page.evaluate(async ({ local, notices }) => {
    const f = (window as any).routesFixture, frame = () => new Promise(resolve => requestAnimationFrame(() => setTimeout(resolve)));
    f.state.view = { ...f.state.view, local, notices }; f.publish({ hostRoutesAvailable: false }); await frame(); f.publish({ hostRoutesAvailable: true });
  }, { local, notices });
  const both = { lan: { enabled: true, listening: true }, tailscale: { enabled: true, listening: true } };
  const expectRows = async (lan: string, tailscale: string) => { await expect(row(page, "lan")).toContainText(lan); await expect(row(page, "tailscale")).toContainText(tailscale); };
  // The host keeps the old address while another one is already listening, and
  // a replacement notice does not say which of the two it is about.
  await read(both, ["replacement_pending"]); await expectRows("地址需确认", "地址需确认");
  // A notice about one way must not downgrade the other, healthy one.
  for (const notice of ["lan_selection_required", "lan_not_listening"]) { await read(both, [notice]); await expectRows("地址需确认", "已就绪"); }
  await read(both, ["tailscale_not_listening"]); await expectRows("已就绪", "地址需确认");
  await expect(row(page, "tailscale").locator(".network-member-status")).toHaveAttribute("data-tone", "warn");
  await read({ ...both, tailscale: { enabled: true, listening: false } }, ["tailscale_not_listening"]); await expectRows("已就绪", "等待网络连接");
  await read({ ...both, tailscale: { enabled: false, listening: false } }, []); await expectRows("已就绪", "去设置");
});

for (const [name, width, height] of layouts) {
  test(`LAN-only help opens existing route pages without changing routes (${name})`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/computer-routes.html?lanOnly");
    const member = page.locator(".network-member[data-host-key]");
    await expect(member).toContainText("仅局域网 · 3 ms");
    await expect(member.locator(".network-member-status")).toHaveText("已连接");
    await member.click();
    const help = page.locator(".network-lan-help"), summary = help.locator("summary");
    await expect(summary).toBeVisible();
    await expect(help.locator("p")).toBeHidden();
    await summary.click();
    await expect(help.locator("p")).toContainText("不会自动中转");
    await help.getByRole("button", { name: "暂不需要" }).click();
    await expect(summary).toBeFocused();
    await expect(help.locator("p")).toBeHidden();
    await summary.click();
    for (const [kind, title] of [["tailscale", "Tailscale"], ["server", "VPS 中转"]] as const) {
      await expect(help.locator("p")).toBeVisible();
      await help.getByRole("button", { name: title, exact: true }).click();
      const route = page.locator(".computer-route");
      await expect(route).toBeVisible();
      if (kind === "server") await expect(route).toContainText("点「局域网」填写直连地址即可，无需中转");
      else await expect(route).toContainText("主机的 Tailscale 连接地址");
      await backToComputer(page).click();
      await expect(row(page, kind)).toBeFocused();
    }
    expect(await fixture(page, "routesFixture.state.saves")).toEqual([]);
    expect(await fixture(page, "routesFixture.state.resumed")).toBe(0);
  });
}

test("offline status stays independent of saved addresses and follows edits without reconnecting", async ({ page }) => {
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/computer-routes.html?lanOnly&offline");
  const member = page.locator(".network-member[data-host-key]");
  const status = member.locator(".network-member-status");
  await expect(status).toHaveText("离线");
  await expect(member).toContainText("仅局域网");
  const change = (url: string) => page.evaluate(url => {
    const f = (window as any).routesFixture, c = f.connection;
    c.identity = { ...c.identity, routes: [{ name: "Direct", url }] };
    f.publish({});
  }, url);
  await change("https://host.example.com");
  await expect(member).not.toContainText(/仅局域网|已存远程线路/);
  await page.evaluate(() => {
    const f = (window as any).routesFixture;
    f.connection.identity = { ...f.connection.identity, deployment: "vps-direct" };
    f.publish({});
  });
  await expect(member).toContainText("已存直连地址");
  await expect(status).toHaveText("离线");
  await change("https://100.64.0.1");
  await expect(member).toContainText("已存远程线路");
  await expect(status).toHaveText("离线");
  await member.click();
  await expect(page.locator(".computer-routes")).toContainText("重新连接");
  await expect(page.locator(".network-lan-help")).toHaveCount(0);
  await change("https://192.168.1.30:8788");
  await expect(page.locator(".network-lan-help")).toBeVisible();
  expect(await fixture(page, "routesFixture.state.resumed")).toBe(0);
});
