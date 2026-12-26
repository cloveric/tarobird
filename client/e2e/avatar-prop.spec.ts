import { preparePairing } from "./fixtures/pairing-invite.js";
import { test, expect, type Page } from "@playwright/test";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import { BOT_AVATAR_DEFAULT_PREFIX } from "../../src/hub/bot-avatar-default.js";
import type { Block } from "../../src/client-protocol/index.js";
import { closeSettings, openSettings } from "./fixtures/settings.js";
import { mobileHome, showDisconnectedBots, waitForClientOnline } from "./fixtures/mobile.js";

test.use({ serviceWorkers: "block" });

const started = Date.now() - 138_000;
let revision = 0;
const reply = (step?: { name: string; input?: unknown }, phase = step ? "working" : "thinking"): Block[] => [{
  type: "card", title: "运行中", elements: [{ type: "markdown", text: "" }, { type: "markdown", text: "登录失败是 token 过期引起的，我先把有效期改长，再跑一遍测试。" }],
  extra: { nativeRun: { version: 1, id: "run_prop", revision: ++revision, phase, startedAt: started, updatedAt: Date.now(), ...(phase === "done" ? { endedAt: Date.now() } : {}), count: 3, completed: 2, failed: 0, truncated: false,
    ...(step ? { current: { seq: 3, revision, kind: "tool", status: "running", at: Date.now(), name: step.name, input: JSON.stringify(step.input ?? {}) } } : {}) } },
}];

for (const [width, platform] of [[1360, "web"], [390, "ios"]] as const) test(`a working Bot holds what its current step needs on ${platform}`, async ({ browser }) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "avatar-prop-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist") });
  const phone = width < 760;
  const context = await browser.newContext({ viewport: { width, height: 844 }, deviceScaleFactor: 2, locale: "zh-CN", ...(phone ? { isMobile: true, hasTouch: true } : {}) });
  const page: Page = await context.newPage();
  try {
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,engine,online) VALUES('alpha','小狐狸','fixture','claude',1)");
    await hub.store.db.run("INSERT INTO meta(key,value) VALUES(?,?)", [BOT_AVATAR_DEFAULT_PREFIX + "alpha", "pastel-fox"]);
    const chat = await hub.store.createConversation("owner", ["alpha"], "登录修复", "fox");
    await page.goto(hub.url);
    await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
    await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" });
    await showDisconnectedBots(page); await waitForClientOnline(page);
    if (phone) await mobileHome(page).locator(`.mh-row[data-conversation-id="${chat.id}"]`).click();
    else await page.locator(".conversation-row").filter({ has: page.getByText("登录修复", { exact: true }) }).first().click();
    const message = await hub.store.publishBotMessage("alpha", { conversationId: chat.id, blocks: reply(), status: "streaming" });
    const put = (step?: { name: string; input?: unknown }, status: "streaming" | "complete" = "streaming") =>
      hub.store.publishBotMessage("alpha", { id: message.id, conversationId: chat.id, blocks: reply(step, status === "complete" ? "done" : undefined), status });
    // The Bot itself is not running here, so the fixture says it is online.
    const row = page.locator(`article[data-message-id="${message.id}"]`), prop = row.locator(".avatar-prop"), picture = row.locator(".message-avatar");
    await expect(picture).toHaveClass(/is-working/);
    await expect(prop).toHaveCount(0);
    const size = async () => { const [a, b] = [await row.boundingBox(), await picture.boundingBox()]; return [Math.round(a!.height), b!.width, b!.height]; };
    // The phone slide-in translates the entire chat and can skew the initial bounding box by a fraction of a pixel.
    if (phone) await expect.poll(() => page.locator(".conversation-main").evaluate(el => el.getAnimations().length)).toBe(0);
    const before = await size();

    for (const [name, kind, input] of [["Read", "read", { file_path: "/app/auth.ts" }], ["Edit", "write", { file_path: "/app/auth.ts" }], ["Bash", "run", { description: "npm test" }], ["WebSearch", "web", { query: "token 过期" }], ["generate_image", "paint", {}]] as const) {
      await put({ name, input });
      await expect(prop).toHaveAttribute("data-prop", kind);
      await expect(prop).toHaveCount(1);
      // It hangs on the picture: neither the message nor the picture changes size, and it takes no clicks.
      expect(await size()).toEqual(before);
      const [box, avatar] = [await prop.boundingBox(), await picture.boundingBox()];
      expect(box!.width).toBeCloseTo(16, 1);
      expect(box!.x).toBeGreaterThan(avatar!.x + avatar!.width / 2); expect(box!.y).toBeGreaterThan(avatar!.y + avatar!.height / 3);
      await expect(prop).toHaveCSS("pointer-events", "none");
      if (process.env.AVATAR_PROP_SHOTS) { await page.waitForTimeout(450); await row.screenshot({ path: `${process.env.AVATAR_PROP_SHOTS}/${platform}-${kind}.png` }); }
    }
    // A step of a few milliseconds does not flicker: the prop in hand stays for its hold, then the latest one follows.
    const seen = page.evaluate(id => new Promise<string[]>(resolve => {
      const found: string[] = [], node = document.querySelector(`article[data-message-id="${id}"] .message-avatar`)!;
      const read = () => { const kind = node.querySelector<HTMLElement>(".avatar-prop")?.dataset.prop ?? "none"; if (found.at(-1) !== kind) found.push(kind); };
      read(); const observer = new MutationObserver(read); observer.observe(node, { subtree: true, childList: true, attributes: true });
      setTimeout(() => { observer.disconnect(); resolve(found); }, 3200);
    }), message.id);
    await put({ name: "Read" }); await put({ name: "Bash" }); await put({ name: "Read" }); await put(); await put({ name: "Edit" });
    expect((await seen).length).toBeLessThanOrEqual(3);
    await expect(prop).toHaveAttribute("data-prop", "write");

    // Between steps it is put away.
    await put(); await expect(prop).toHaveCount(0);
    await put({ name: "Bash" }); await expect(prop).toHaveAttribute("data-prop", "run");
    // Reduced motion keeps the still picture of the step.
    await page.emulateMedia({ reducedMotion: "reduce" });
    expect(await prop.evaluate(node => node.getAnimations({ subtree: true }).length)).toBe(0);
    await page.emulateMedia({ reducedMotion: "no-preference" });
    expect(await prop.evaluate(node => node.getAnimations({ subtree: true }).length)).toBeGreaterThan(0);

    if (!phone) {
      // The avatar switch covers it.
      await openSettings(page); await page.getByRole("switch", { name: "动态头像", exact: true }).click(); await closeSettings(page);
      await expect(picture).toHaveClass(/is-working/); await expect(prop).toHaveCount(0);
      await openSettings(page); await page.getByRole("switch", { name: "动态头像", exact: true }).click(); await closeSettings(page);
      await expect(prop).toHaveCount(1);
      if (process.env.AVATAR_PROP_SHOTS) for (const [theme, palette] of [["dark", "mono"], ["light", "cli"], ["dark", "cli"]] as const) {
        await page.evaluate(([theme, palette]) => { document.documentElement.dataset.theme = theme; document.documentElement.dataset.palette = palette; }, [theme, palette] as const);
        await page.waitForTimeout(400); await row.screenshot({ path: `${process.env.AVATAR_PROP_SHOTS}/${platform}-${theme}-${palette}.png` });
      }
    }
    // The finished reply holds nothing.
    await put(undefined, "complete"); await expect(picture).not.toHaveClass(/is-working/); await expect(prop).toHaveCount(0);
  } finally {
    await context.close(); await hub.close(); await rm(root, { recursive: true, force: true });
  }
});
