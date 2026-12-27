import { expect, test, type Locator, type Page } from '@playwright/test';
import { mkdtemp, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { HubServer } from '../../src/hub/server.js';
import { mobileHome, mobileNavItem, openMobileHome, openMobilePage, showAllRailPages, showMobileRail, waitForClientOnline } from './fixtures/mobile.js';
import { preparePairing } from './fixtures/pairing-invite.js';

test.use({ serviceWorkers: 'block', hasTouch: true, viewport: { width: 390, height: 780 } });

async function pairHost(page: Page, hub: HubServer, name: string, add = false) {
  await hub.profile.update({ name, revision: (await hub.profile.read()).revision });
  if (add) {
    await openMobilePage(page, 'me');
    await mobileHome(page).getByRole('button', { name: '设备与网络', exact: true }).click();
    await page.getByRole('button', { name: '连接另一台电脑', exact: true }).click();
  } else await page.goto(hub.url);
  await page.getByLabel('Hub 地址', { exact: true }).fill(hub.url);
  await preparePairing(page, hub);
  await page.getByRole('button', { name: '配对此设备', exact: true }).click();
  await hub.auth.approve(await page.getByLabel('配对码', { exact: true }).innerText(), 'local-owner');
  await page.getByLabel('配对码', { exact: true }).waitFor({ state: 'hidden' });
  await waitForClientOnline(page);
}

const sheet = (page: Page) => page.getByRole('dialog', { name: '对话操作', exact: true });
/** A finger that rests on the target until its actions open. */
async function hold(page: Page, target: Locator) {
  const pointer = { pointerId: 7, pointerType: 'touch', isPrimary: true, button: 0 };
  await target.dispatchEvent('pointerdown', { ...pointer, clientX: 30, clientY: 200 });
  await expect(sheet(page)).toBeVisible();
  await target.dispatchEvent('pointerup', pointer);
}
const row = (page: Page, title: string) => mobileHome(page).locator('.mh-row').filter({ has: page.getByText(title, { exact: true }) });

test('holding a conversation keeps it in the phone rail, and holding it there takes it out', async ({ page }) => {
  const root = await mkdtemp(path.join(os.tmpdir(), 'mobile-rail-pins-'));
  const a = await HubServer.start({ stateDir: path.join(root, 'a'), clientDir: path.resolve('dist') });
  const b = await HubServer.start({ stateDir: path.join(root, 'b'), origins: [a.url] });
  const titles = ['官网改版', '三语翻译校对', '人工智能周报', 'Windows 安装包', 'TaroBird 发布', '修输入框残留', '周末计划', '读书笔记'];
  try {
    await a.store.db.run("INSERT INTO bots(id,name,secret_hash,online) VALUES('claude','Claude','fixture',1)");
    await b.store.db.run("INSERT INTO bots(id,name,secret_hash,online) VALUES('codex','Codex','fixture',1)");
    const chat = async (hub: HubServer, bot: string, title: string) => {
      const created = await hub.store.createConversation('owner', [bot], title, title);
      await hub.store.publishBotMessage(bot, { conversationId: created.id, blocks: [{ type: 'text', text: '已完成' }], status: 'complete' });
    };
    for (const title of titles) await chat(a, 'claude', title);
    await chat(b, 'codex', '审阅群组功能');
    await pairHost(page, a, 'macmini');
    await pairHost(page, b, 'MacBook Pro', true);
    await openMobilePage(page, 'chats');
    const home = mobileHome(page), pins = home.locator('.mh-rail-pin'), names = home.locator('.mh-rail-pin-name');
    await expect(home.locator('.mh-rail-pins')).toHaveCount(0);

    await hold(page, row(page, '审阅群组功能'));
    await sheet(page).getByRole('button', { name: '放到侧栏', exact: true }).tap();
    await expect(sheet(page)).toHaveCount(0);
    await expect(pins).toHaveCount(1);
    await expect(names).toHaveText('审阅');
    await expect(pins).toHaveAccessibleName('审阅群组功能（MacBook Pro） · 1 条未读');
    await expect(pins.locator('.mh-badge')).toHaveText('1');
    // The pin, its count and its name stay clear of both edges of the rail and above its pages.
    const rail = (await home.locator('.mh-rail').boundingBox())!;
    for (const part of ['.mh-avatar', '.mh-badge', '.mh-rail-pin-name']) {
      const box = (await pins.locator(part).boundingBox())!;
      expect(box.x).toBeGreaterThanOrEqual(rail.x + 3); expect(box.x + box.width).toBeLessThanOrEqual(rail.x + rail.width - 3);
    }
    const pin = (await pins.boundingBox())!;
    expect(pin.width).toBeGreaterThanOrEqual(44); expect(pin.height).toBeGreaterThanOrEqual(44);
    expect(pin.y + pin.height).toBeLessThanOrEqual((await mobileNavItem(page, 'chats').boundingBox())!.y);

    // Kept on this device, on every page of the rail; a tap opens it and reads it.
    await page.reload(); await waitForClientOnline(page); await openMobileHome(page);
    await openMobilePage(page, 'me');
    await hold(page, pins.first());
    await expect(sheet(page).getByRole('button', { name: '多选', exact: true })).toHaveCount(0);
    await expect(sheet(page).getByRole('button', { name: '移出侧栏', exact: true })).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(sheet(page)).toHaveCount(0);
    await pins.tap();
    await expect(page.getByRole('heading', { name: '审阅群组功能', exact: true, level: 1 })).toBeVisible();
    // Read once it has been on screen for a moment with its Host connected.
    await expect.poll(async () => (await b.store.db.all('SELECT seq FROM reads')).length, { timeout: 20_000 }).toBe(1);
    await openMobileHome(page);
    await expect(pins).toHaveAccessibleName('审阅群组功能（MacBook Pro）');
    await expect(pins.locator('.mh-badge')).toHaveCount(0);

    // Without a rail on screen there is nowhere to keep it.
    await openMobilePage(page, 'chats');
    await home.locator('.mh-host-trigger').click();
    await home.getByRole('menuitemradio', { name: 'macmini', exact: true }).click();
    await hold(page, pins.first());
    await expect(sheet(page).getByRole('button', { name: '多选', exact: true })).toHaveCount(0);
    await page.keyboard.press('Escape');
    await home.locator('.mh-host-trigger').click();
    await home.getByRole('menuitemradio', { name: '全部主机', exact: true }).click();
    await hold(page, pins.first());
    await sheet(page).getByRole('button', { name: '多选', exact: true }).tap();
    await expect(home.locator('.conversation-bulk-actions')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(home.locator('.conversation-bulk-actions')).toBeHidden();
    await showMobileRail(page, false);
    await hold(page, row(page, '审阅群组功能'));
    await expect(sheet(page).getByRole('button', { name: '全局置顶', exact: true })).toBeVisible();
    await expect(sheet(page).getByRole('button', { name: /侧栏/ })).toHaveCount(0);
    await page.keyboard.press('Escape');
    await showMobileRail(page);

    // More pins than room scroll by themselves; every page stays in reach.
    for (const title of titles) {
      await hold(page, row(page, title));
      await sheet(page).getByRole('button', { name: '放到侧栏', exact: true }).tap();
      await expect(sheet(page)).toHaveCount(0);
    }
    await expect(names).toHaveText(['审阅', '官网', '三语', '人工', 'Win', 'Taro', '修输入', '周末', '读书']);
    await showAllRailPages(page);
    for (const place of ['chats', 'byBot', 'recent', 'overview', 'teamwork', 'me'] as const) await expect(mobileNavItem(page, place)).toBeInViewport({ ratio: 1 });
    // The end that hides more of them fades out, as in the desktop rail.
    const list = home.locator('.mh-rail-pins'), more = () => list.evaluate(node => [node.hasAttribute('data-more-up'), node.hasAttribute('data-more-down')]);
    await list.evaluate(node => { node.scrollTop = 0; });
    await expect.poll(more).toEqual([false, true]);
    await list.evaluate(node => { node.scrollTop = 60; });
    await expect.poll(more).toEqual([true, true]);
    await list.evaluate(node => { node.scrollTop = node.scrollHeight; });
    await expect.poll(more).toEqual([true, false]);
    await expect(pins.last()).toBeInViewport({ ratio: 1 });
    await list.evaluate(node => { node.scrollTop = 0; });

    await hold(page, pins.first());
    await expect(sheet(page).locator('.mobile-conversation-action-title')).toHaveText('审阅群组功能');
    await sheet(page).getByRole('button', { name: '移出侧栏', exact: true }).tap();
    await expect(sheet(page)).toHaveCount(0);
    await expect(names).toHaveText(['官网', '三语', '人工', 'Win', 'Taro', '修输入', '周末', '读书']);
    await expect(row(page, '审阅群组功能')).toBeVisible();
  } finally { await a.close(); await b.close(); await rm(root, { recursive: true, force: true }); }
});
