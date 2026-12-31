import { parsePairingLink } from "../src/pairing-link.js";
import { invitedPairing, pairingRequestId, testDevice } from "../../tests/helpers/pairing-invite.js";
import { expect, test, type Page } from "@playwright/test";
import path from "node:path";
import { colorPalettes, monoAccents } from "../src/palettes.js";
import { clickAppAction } from "./fixtures/desktop-actions.js";
import { passCliCheck } from "./fixtures/first-run.js";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { newBotEngine } from "./fixtures/new-bot-engine.js";
import { openComputerPage, routeRow } from "./fixtures/settings.js";
import { noviceNetworkFixture } from "./fixtures/novice-network.js";

test.use({ serviceWorkers: "block", viewport: { width: 1240, height: 816 } });

const composer = (page: Page) => page.getByRole("textbox", { name: "消息", exact: true });
const cards = (page: Page) => page.getByRole("region", { name: "推荐顺手开启", exact: true });

type HostSystem = "darwin" | "win32" | "linux";
/** The fixture Hub reports the system the tests run on. The voice card depends
 * on it, so the page reads a chosen system instead. Source-only: nothing ships. */
async function pinHostSystem(page: Page, system: HostSystem) {
  await page.evaluate(async chosen => {
    const source = "/src/connection.ts", { HubConnection } = await import(source);
    const update = HubConnection.prototype.update, fixture = { system: chosen, connections: new Set<any>() };
    HubConnection.prototype.update = function(changes: Record<string, unknown> = {}, ...rest: unknown[]) {
      fixture.connections.add(this);
      return update.call(this, "hostPlatform" in changes ? { ...changes, hostPlatform: fixture.system } : changes, ...rest);
    };
    Object.assign(window, { hostSystemFixture: fixture });
  }, system);
}
const setHostSystem = (page: Page, system: HostSystem) => page.evaluate(chosen => {
  const fixture = (window as any).hostSystemFixture; fixture.system = chosen;
  for (const connection of fixture.connections) connection.update({ hostPlatform: chosen });
}, system);

async function withFirstChat(page: Page, run: (local: Awaited<ReturnType<typeof noviceNetworkFixture>>["hubs"][number]) => Promise<void>, system: HostSystem = "darwin") {
  const fixture = await noviceNetworkFixture({ entrypoint: path.resolve("../tests/fixtures/managed-bot-worker.mjs"), env: { ...process.env, CODEX_EXECUTABLE: process.execPath } });
  const errors: string[] = []; page.on("pageerror", error => errors.push(error.message));
  try {
    await page.goto(fixture.origin + "__novice");
    await pinHostSystem(page, system);
    await page.getByRole("button", { name: "第一次使用 TaroBird", exact: true }).click();
    await waitForClientOnline(page);
    await passCliCheck(page);
    const form = page.getByRole("dialog", { name: "创建你的第一个 Bot", exact: true });
    await form.getByLabel("Bot 名称", { exact: true }).fill("研究助手");
    await newBotEngine(form).selectOption("codex");
    await form.getByRole("button", { name: "创建并开始对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "与 研究助手 的新对话", exact: true })).toBeVisible();
    await run(fixture.hubs[1]!);
    expect(errors).toEqual([]);
  } finally { await page.close(); await fixture.close(); }
}

test("first chat opens the local relay once and prepares a separate unsent draft", async ({ page }) => {
  test.setTimeout(100_000);
  await withFirstChat(page, async local => {
    const shortcut = cards(page).getByRole("button", { name: /已有云服务器/ });
    await composer(page).fill("先保留这段文字");
    await shortcut.click();
    const setup = page.locator(".relay-project"), botWay = setup.getByRole("button", { name: /让 Bot 帮你搭建/ });
    await expect(page.getByLabel("服务器的公网 IP 或域名", { exact: true })).toBeVisible();
    await botWay.click();
    await expect(setup.getByText("TaroBird Relay", { exact: true })).toBeVisible();
    await page.getByRole("button", { name: "返回对话", exact: true }).click();
    await expect(composer(page)).toHaveValue("先保留这段文字");
    await shortcut.click(); await botWay.click();
    await setup.getByRole("button", { name: "添加 VPS 中转", exact: true }).click();
    const address = page.getByLabel("中转地址", { exact: true });
    await address.fill("https://relay.example.com");
    const back = page.getByRole("button", { name: "返回对话", exact: true });
    await back.click();
    await page.getByRole("button", { name: "继续编辑", exact: true }).click();
    await expect(address).toHaveValue("https://relay.example.com");
    await back.click();
    await page.getByRole("button", { name: "放弃修改", exact: true }).click();
    await expect(composer(page)).toHaveValue("先保留这段文字");
    expect(await local.store.conversations("owner")).toHaveLength(1);
    await shortcut.click(); await botWay.click();
    const [original] = await local.store.conversations("owner");
    await expect(setup.getByRole("combobox")).toHaveValue(original!.botIds[0]!);
    // A lost receipt unmounts the card while offline. Retrying even after
    // a subsequent local write failure must not create another conversation.
    await page.evaluate(() => {
      const connection = [...(window as any).hostSystemFixture.connections].find((item: any) => item.state.bots.length) as any;
      const create = connection.createConversation.bind(connection);
      connection.createConversation = async (request: unknown) => {
        connection.createConversation = create;
        await create(request);
        connection.update({ status: "offline" });
        throw Error("fixture_lost_receipt");
      };
      const seed = connection.cache.seedDraft.bind(connection.cache);
      connection.cache.seedDraft = async () => { connection.cache.seedDraft = seed; throw Error("fixture_draft_write"); };
    });
    const generate = setup.getByRole("button", { name: "生成部署草稿" });
    await generate.click();
    await expect(page.getByText("请等待本机连接恢复后设置中转。")).toBeVisible();
    await page.evaluate(() => {
      for (const connection of (window as any).hostSystemFixture.connections) {
        if (connection.state.bots.length) connection.update({ status: "online" });
      }
    });
    await generate.click();
    await expect(setup.getByRole("alert")).toContainText("草稿未能保存", { timeout: 25_000 });
    await generate.click();
    await expect(composer(page)).toHaveValue(/https:\/\/github.com\/cloveric\/tarobird-relay\/blob\/main\/docs\/agent.md/);
    await expect(composer(page)).not.toHaveValue(/先保留|研究助手/);
    const chats = await local.store.conversations("owner"); expect(chats).toHaveLength(2);
    for (const chat of chats) {
      expect(chat.botIds).toEqual(original!.botIds);
      expect((await local.store.snapshot("owner", chat.id)).messages).toHaveLength(0);
    }
    await page.getByText("与 研究助手 的新对话", { exact: true }).first().click();
    await expect(composer(page)).toHaveValue("先保留这段文字");
  });
});

test("a relay draft respects unsaved settings and opens once in the active ADHD board", async ({ page }) => {
  test.setTimeout(100_000);
  await withFirstChat(page, async local => {
    await page.getByRole("button", { name: "打开 ADHD 模式", exact: true }).click();
    await expect(page.locator(".adhd-shell")).toBeVisible({ timeout: 25_000 });
    await openComputerPage(page);
    const detail = page.locator(".network-detail");
    await detail.getByRole("button", { name: "修改主机名称", exact: true }).click();
    await detail.getByRole("textbox", { name: "主机名称", exact: true }).fill("未保存的名称");
    await routeRow(page, "server").click();
    await page.getByRole("button", { name: /让 Bot 帮你搭建/ }).click();
    const prepare = page.getByRole("button", { name: "生成部署草稿", exact: true });
    const confirm = page.getByRole("dialog", { name: "放弃未保存的修改？", exact: true });
    await prepare.click();
    await confirm.getByRole("button", { name: "继续编辑", exact: true }).click();
    await expect(prepare).toBeVisible();
    const chats = await local.store.conversations("owner");
    expect(chats).toHaveLength(2);
    const created = chats.find(chat => chat.title === "搭建中转 · 研究助手")!;
    await prepare.click();
    await confirm.getByRole("button", { name: "放弃修改", exact: true }).click();
    const pane = page.locator(`.adhd-card[data-pane-conversation="${created.id}"]`);
    await expect(pane.locator(".composer textarea")).toHaveValue(/tarobird-relay/, { timeout: 20_000 });
    expect(await local.store.conversations("owner")).toHaveLength(2);
    expect((await local.store.snapshot("owner", created.id)).messages).toHaveLength(0);
  });
});

test("the three first-chat options are peers and only the phone option is deferred", async ({ page }, info) => {
  test.setTimeout(100_000);
  await withFirstChat(page, async local => {
    const setup = cards(page), trio = setup.locator("article"), phone = setup.getByRole("button", { name: "连接手机", exact: true });
    await expect(phone).toBeVisible();
    await expect(composer(page)).toBeFocused();
    await expect(trio).toHaveCount(3);
    await expect(page.getByRole("img", { name: "连接二维码" })).toHaveCount(0);
    const boxes = await trio.evaluateAll(items => items.map(item => {
      const r = item.getBoundingClientRect(), action = item.querySelector(".primary")!.getBoundingClientRect();
      return [r.y, Math.round(r.width), r.height, action.bottom, action.height];
    }));
    expect(boxes[0]).toEqual(boxes[1]);
    expect(boxes[1]).toEqual(boxes[2]);
    await page.screenshot({ path: info.outputPath("peer-cards.png"), animations: "disabled" });
    await composer(page).fill("还没有发送");
    await phone.click();
    const dialog = page.getByRole("dialog", { name: "添加设备", exact: true });
    await expect(dialog.getByRole("button", { name: "手机或平板" })).toHaveAttribute("aria-pressed", "true");
    await dialog.getByRole("button", { name: "关闭添加设备", exact: true }).click();
    await expect(composer(page)).toHaveValue("还没有发送");
    await expect(phone).toBeVisible();
    await setup.getByRole("button", { name: "稍后再说" }).click();
    await expect(composer(page)).toBeFocused();
    await expect(trio).toHaveCount(2);
    await expect(phone).toHaveCount(0);
    await expect(setup.getByRole("button", { name: "配置搜索" })).toBeVisible();
    await expect(setup.getByRole("button", { name: "下载清语" })).toBeVisible();
    await page.reload(); await waitForClientOnline(page);
    await expect(trio).toHaveCount(2);
    await expect(phone).toHaveCount(0);
    expect(await local.store.conversations("owner")).toHaveLength(1);
  });
});

test("reopening an unused chat keeps three slots while the signed device list refreshes", async ({ page }) => {
  test.setTimeout(100_000);
  await withFirstChat(page, async () => {
    const setup = cards(page);
    await expect(setup.getByRole("button", { name: "连接手机", exact: true })).toBeEnabled();
    let release!: () => void;
    const refresh = new Promise<void>(resolve => { release = resolve; });
    await page.route(/\/__novice\/proxy\/[12]\/api\/network(\?.*)?$/, async route => {
      await refresh; await route.continue().catch(() => undefined);
    });
    try {
      await page.reload(); await waitForClientOnline(page);
      await expect(setup.getByRole("button", { name: "配置搜索" })).toBeEnabled();
      await expect(setup.locator("article")).toHaveCount(3);
      await expect(setup.getByRole("button", { name: "正在同步…", exact: true })).toBeDisabled();
    } finally { release(); }
    await expect(setup.getByRole("button", { name: "连接手机", exact: true })).toBeEnabled();
    await expect(setup.locator("article")).toHaveCount(3);
  });
});

test("phone setup uses the real invitation and waits for approval before hiding", async ({ page }) => {
  test.setTimeout(110_000);
  await withFirstChat(page, async local => {
    const setup = cards(page), phone = setup.getByRole("button", { name: "连接手机", exact: true });
    const wizard = page.getByRole("dialog", { name: "添加设备", exact: true });
    await expect(phone).toBeVisible();
    await phone.click();
    await expect(wizard.getByRole("button", { name: "手机或平板" })).toHaveAttribute("aria-pressed", "true");
    await wizard.getByRole("button", { name: "同一 Wi-Fi", exact: true }).click();
    await wizard.getByRole("button", { name: "生成局域网二维码", exact: true }).click();
    await expect(wizard.getByRole("img", { name: "连接二维码", exact: true })).toBeVisible();
    await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { configurable: true,
      value: { writeText: async (text: string) => { Object.assign(window, { firstInvitation: text }); } } }));
    await wizard.getByRole("button", { name: "复制连接信息", exact: true }).click();
    const invitation = parsePairingLink(await page.evaluate(() => (window as unknown as { firstInvitation: string }).firstInvitation));
    if (invitation.kind !== "connect" || !invitation.invite) throw new Error("Missing invite");
    const device = testDevice("first_phone", "测试手机"); device.platform = "ios";
    const pending = await local.auth.pairInvited(invitedPairing(device, invitation.invite, pairingRequestId()), "127.0.0.1");
    await expect(page.locator(".first-chat-trio")).toHaveCount(1);
    await wizard.getByLabel("新设备配对码", { exact: true }).fill(pending.code);
    await wizard.getByRole("button", { name: "确认配对", exact: true }).click();
    await expect(wizard).toHaveCount(0);
    await expect.poll(async () => (await local.store.devices("owner")).some(d => d.id === device.deviceId && !d.revoked)).toBe(true);
    await expect(setup.locator("article")).toHaveCount(2, { timeout: 20_000 });
    await expect(phone).toHaveCount(0);
    await page.reload(); await waitForClientOnline(page);
    await expect(setup.locator("article")).toHaveCount(2);
    await expect(phone).toHaveCount(0);
  });
});

test("the first chat offers voice and search once, through their existing entries", async ({ page }, info) => {
  test.setTimeout(120_000);
  const asrReads: string[] = []; page.on("request", request => { if (request.url().includes("/api/integrations/asr")) asrReads.push(request.url()); });
  await withFirstChat(page, async local => {
    await expect(cards(page)).toBeVisible();
    await expect(page.getByRole("button", { name: "附加文件", exact: true }).first()).toBeVisible();
    await expect(composer(page)).toBeFocused();
    expect(await page.locator(".direct-empty-actions .first-chat-setup, .first-chat-setup .direct-empty-actions").count()).toBe(0);
    // Showing the card must not start the voice service's status polling.
    expect(asrReads).toEqual([]);
    await page.screenshot({ path: info.outputPath("first-chat.png"), animations: "disabled" });

    // The download is the official release page, opened by the system browser.
    // It leaves the chat as it was and reads nothing from the host.
    await page.evaluate(() => {
      const internals = (window as any).__TAURI_INTERNALS__, invoke = internals.invoke, opened: string[] = [];
      internals.invoke = (command: string, args: any, options: unknown) => {
        if (command !== "plugin:opener|open_url") return invoke(command, args, options);
        opened.push(args.url); return Promise.resolve(null);
      };
      Object.assign(window, { openedLinks: opened, restoreInvoke: () => { internals.invoke = invoke; } });
    });
    const voice = cards(page).locator("article").filter({ has: page.locator("h4[id$='-voice']") });
    await expect(voice).toContainText("推荐清语 · Apple 芯片 Mac");
    await expect(voice).toContainText("启用兼容的本机识别服务");
    await expect(voice).not.toContainText(/千问|Qwen/);
    await voice.getByRole("button", { name: "下载清语", exact: true }).click();
    await expect.poll(() => page.evaluate(() => (window as any).openedLinks)).toEqual(["https://github.com/cloveric/tarovoice/releases/latest"]);
    await page.evaluate(() => (window as any).restoreInvoke());
    await expect(cards(page)).toBeVisible();
    await expect(page.getByRole("dialog")).toHaveCount(0);
    expect(asrReads).toEqual([]);
    expect(await local.store.conversations("owner")).toHaveLength(1);

    await expect(voice.getByRole("button")).toHaveCount(1);
    await cards(page).getByRole("button", { name: "更多能力（通义听悟 · Skills 与 MCP）", exact: true }).click();
    await expect(page.locator(".capabilities-panel")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.locator(".capabilities-panel")).toHaveCount(0);

    await cards(page).getByRole("button", { name: "配置搜索", exact: true }).click();
    const preview = page.getByRole("textbox", { name: "配置消息", exact: true });
    await expect(preview).toHaveValue(/Tavily \+ Brave/);
    await expect(preview).not.toHaveValue(/Qwen3-ASR/);
    const draft = await preview.inputValue();
    expect(await local.store.conversations("owner")).toHaveLength(1);
    await page.getByRole("button", { name: "打开配置对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "能力设置 · 研究助手", exact: true })).toBeVisible();
    await expect(composer(page)).toHaveValue(draft);
    // The setup chat is an ordinary one: nothing was sent and it offers nothing.
    await expect(cards(page)).toHaveCount(0);
    const chats = await local.store.conversations("owner"); expect(chats).toHaveLength(2);
    for (const chat of chats) expect((await local.store.snapshot("owner", chat.id)).messages).toHaveLength(0);

    // Back in the first chat the cards remain until its first message.
    await page.getByRole("button", { name: /^与 研究助手 的新对话/ }).filter({ visible: true }).first().click();
    await expect(cards(page)).toBeVisible();
    await page.reload(); await waitForClientOnline(page);
    await expect(cards(page)).toBeVisible();
    await composer(page).fill("先看看这个项目");
    await page.getByRole("button", { name: "发送消息", exact: true }).click();
    await expect(cards(page)).toHaveCount(0);
    await expect.poll(() => page.evaluate(() => localStorage.getItem("tarobird:first-chat:v1"))).toBeNull();
  });
});

test("the voice card follows the local host's system and never reads its speech state", async ({ page }, info) => {
  test.setTimeout(120_000);
  const asrReads: string[] = []; page.on("request", request => { if (request.url().includes("/api/integrations/asr")) asrReads.push(request.url()); });
  await withFirstChat(page, async local => {
    // Located by structure: the region's name changes with the language below.
    const section = page.locator(".first-chat-setup"), voice = section.locator("article").filter({ has: page.locator("h4[id$='-voice']") });
    const download = voice.getByRole("button", { name: "下载清语", exact: true });
    await expect(section.locator("article")).toHaveCount(2);
    await expect(voice).toHaveCount(0);
    await expect(section).not.toContainText(/千问|Qwen|清语|前往部署/);
    await expect(section.locator(".first-chat-trio")).toHaveCount(0);

    await setHostSystem(page, "darwin");
    await expect(voice).toContainText("推荐清语 · Apple 芯片 Mac");
    await expect(download).toBeVisible();
    await expect(voice.getByRole("button")).toHaveCount(1);
    await setHostSystem(page, "win32");
    await expect(voice).toContainText("推荐清语 · Windows x64");
    await expect(download).toBeVisible();
    for (const locale of ["ja", "en", "zh"]) {
      await page.evaluate(async value => { const modulePath = "/src/i18n.ts"; (await import(modulePath)).setLocale(value); }, locale);
      for (const width of [1240, 640]) {
        await page.setViewportSize({ width, height: 816 });
        await expect(voice.getByRole("button")).toHaveCount(1);
        await expect(voice).not.toContainText(/千问|Qwen|前往部署|协助配置/);
        await voice.scrollIntoViewIfNeeded();
        expect(await section.evaluate(node => node.scrollWidth <= node.clientWidth), `${locale}/${width}`).toBe(true);
        expect(await voice.evaluate(node => [...node.querySelectorAll("button")].every(button => {
          const box = button.getBoundingClientRect(), card = node.getBoundingClientRect();
          return box.left >= card.left - 0.5 && box.right <= card.right + 0.5;
        })), `${locale}/${width}`).toBe(true);
        await page.screenshot({ path: info.outputPath(`first-chat-windows-${locale}-${width}.png`), animations: "disabled" });
      }
    }
    // An unavailable browser must not silently start Bot configuration.
    await page.evaluate(() => {
      const ipc = (window as any).__TAURI_INTERNALS__, invoke = ipc.invoke;
      const urls: string[] = [];
      ipc.invoke = (command: string, args: any, options: unknown) => {
        if (command !== "plugin:opener|open_url") return invoke(command, args, options);
        urls.push(args.url);
        if (urls.length === 1) return Promise.reject(new Error("browser_unavailable"));
        return Promise.resolve(null);
      };
      Object.assign(window, { openedLinks: urls });
    });
    await download.click();
    await expect(voice.getByRole("alert")).toContainText("请重试");
    await download.click();
    await expect(voice.getByRole("alert")).toHaveCount(0);
    const url = "https://github.com/cloveric/tarovoice/releases/latest";
    await expect.poll(() => page.evaluate(() => (window as any).openedLinks)).toEqual([url, url]);
    await expect(page.getByRole("dialog")).toHaveCount(0);
    expect(await local.store.conversations("owner")).toHaveLength(1);
    expect(asrReads).toEqual([]);
  }, "linux");
});

test("dismissing the cards is final and later Bots never bring them back", async ({ page }) => {
  test.setTimeout(120_000);
  await withFirstChat(page, async () => {
    await cards(page).getByRole("button", { name: "收起", exact: true }).click();
    await expect(cards(page)).toHaveCount(0);
    await expect(page.getByRole("heading", { name: "和 研究助手 开始这段对话", exact: true })).toBeVisible();
    await page.reload(); await waitForClientOnline(page);
    await expect(page.getByRole("heading", { name: "和 研究助手 开始这段对话", exact: true })).toBeVisible();
    await expect(cards(page)).toHaveCount(0);
    await clickAppAction(page, "新建 Bot");
    const form = page.getByRole("dialog", { name: "新建 Bot", exact: true });
    await form.getByLabel("Bot 名称", { exact: true }).fill("代码助手");
    await newBotEngine(form).selectOption("codex");
    await form.getByRole("button", { name: "创建并对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "和 代码助手 开始这段对话", exact: true })).toBeVisible();
    await expect(cards(page)).toHaveCount(0);
  });
});

test("card buttons keep the palette's primary fill in every accent and theme", async ({ page }, info) => {
  test.setTimeout(120_000);
  await withFirstChat(page, async () => {
    await page.addStyleTag({ content: "*{transition:none!important}" });
    const button = cards(page).getByRole("button", { name: "配置搜索", exact: true });
    const paint = () => button.evaluate(node => {
      const style = getComputedStyle(node), probe = document.createElement("i");
      const resolve = (value: string) => { probe.style.color = value; node.append(probe); const colour = getComputedStyle(probe).color; probe.remove(); return colour; };
      return { fill: style.backgroundColor, ink: style.color, primary: resolve("var(--primary-bg)"), on: resolve("var(--on-primary)") };
    });
    const set = (values: Record<string, string>) => page.evaluate(next => { Object.assign(document.documentElement.dataset, next); }, values);
    for (const scheme of ["light", "dark"] as const) for (const theme of ["light", "dark", "system"]) {
      await page.emulateMedia({ colorScheme: scheme });
      for (const accent of ["none", ...monoAccents.map(item => typeof item === "string" ? item : (item as { id: string }).id)]) {
        await set({ palette: "mono", monoAccent: accent, theme });
        expect(await paint(), `mono/${accent}/${theme}/${scheme}`).toMatchObject({ fill: "rgb(231, 226, 220)", ink: "rgb(23, 23, 23)" });
      }
      for (const palette of colorPalettes.map(item => typeof item === "string" ? item : (item as { id: string }).id).filter(id => id !== "mono")) {
        await set({ palette, theme });
        const { fill, ink, primary, on } = await paint();
        expect({ fill, ink }, `${palette}/${theme}/${scheme}`).toEqual({ fill: primary, ink: on });
        expect(fill, `${palette}/${theme}/${scheme}`).not.toBe("rgb(17, 17, 17)");
      }
    }
    await page.emulateMedia({ colorScheme: "dark" });
    await set({ palette: "mono", monoAccent: "warm-gray", theme: "dark" });
    await page.screenshot({ path: info.outputPath("first-chat-dark.png"), animations: "disabled" });
    await set({ theme: "light" });
    await page.setViewportSize({ width: 640, height: 816 });
    await expect(cards(page)).toBeVisible();
    expect(await cards(page).evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    await page.screenshot({ path: info.outputPath("first-chat-narrow.png"), animations: "disabled" });
  });
});

test("a single GitHub invitation can be closed without dismissing setup or stealing focus", async ({ page }, info) => {
  test.setTimeout(90_000);
  await withFirstChat(page, async local => {
    const invite = page.locator(".project-invite");
    await expect(invite).toBeVisible();
    await expect(composer(page)).toBeFocused();
    await page.screenshot({ path: info.outputPath("first-invitation.png"), animations: "disabled" });
    await invite.getByRole("button", { name: "不再提醒加星" }).click();
    await expect(invite).toHaveCount(0);
    await expect(cards(page)).toBeVisible();
    await page.reload(); await waitForClientOnline(page);
    await expect(cards(page)).toBeVisible();
    await expect(invite).toHaveCount(0);
    // Another profile has no local receipt. The common Host still vetoes it.
    await page.evaluate(() => localStorage.removeItem("tarobird:project-invitation:v1"));
    await page.reload(); await waitForClientOnline(page);
    await expect(cards(page)).toBeVisible();
    await expect.poll(() => page.evaluate(() => localStorage.getItem("tarobird:project-invitation:v1"))).toBe("1");
    await expect(invite).toHaveCount(0);
    expect(await local.store.conversations("owner")).toHaveLength(1);
  });
});

test("an existing desktop gets one quiet invitation only when idle, and can still visit About", async ({ page }, info) => {
  test.setTimeout(120_000);
  // Model a pre-upgrade chat with a completed activity gate and no first-chat marker.
  await page.addInitScript(() => {
    const put = Storage.prototype.setItem;
    Storage.prototype.setItem = function(key, value) {
      if (key !== "tarobird:first-chat:v1") put.call(this, key, value);
    };
  });
  await withFirstChat(page, async local => {
    const chat = (await local.store.conversations("owner"))[0]!;
    await local.store.publishBotMessage(chat.botIds[0]!, { conversationId: chat.id, blocks: [{ type: "text", text: "测试回复" }] });
    await page.evaluate(() => localStorage.setItem("tarobird:project-activity:v1", JSON.stringify({ count: 10, days: ["2025-1-2", "2025-1-3", "2025-1-4"] })));
    await page.reload(); await waitForClientOnline(page); await page.bringToFront();
    await expect(page.getByText("测试回复", { exact: true }).first()).toBeVisible();
    await expect(cards(page)).toHaveCount(0);
    const invite = page.locator(".project-invite.is-idle");
    await composer(page).fill("还在输入");
    await expect(invite).toHaveCount(0);
    await composer(page).fill("");
    await expect(invite).toBeVisible({ timeout: 42_000 });
    await expect(composer(page)).toBeFocused();
    await page.screenshot({ path: info.outputPath("quiet-invitation.png"), animations: "disabled" });
    await page.keyboard.press("Escape");
    await expect(invite).toHaveCount(0);
    await page.getByRole("button", { name: "设置", exact: true }).filter({ visible: true }).click();
    await page.locator('.settings-navigation [data-section="about"]').click();
    const about = page.locator(".about-settings .project-star");
    await expect(about).toBeVisible();
    await page.evaluate(() => {
      const internals = (window as any).__TAURI_INTERNALS__, invoke = internals.invoke, opened: string[] = [];
      internals.invoke = (command: string, args: any, options: unknown) => {
        if (command !== "plugin:opener|open_url") return invoke(command, args, options);
        opened.push(args.url); return Promise.resolve(null);
      };
      Object.assign(window, { opened });
    });
    await about.click();
    await expect.poll(() => page.evaluate(() => (window as any).opened)).toEqual(["https://github.com/cloveric/tarobird"]);
  });
});
