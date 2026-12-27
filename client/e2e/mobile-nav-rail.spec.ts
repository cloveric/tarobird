import { expect, test, type Locator, type Page } from '@playwright/test';
import { mkdtemp, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { HubServer } from '../../src/hub/server.js';
import { expectMobilePage, mobileHome, mobileNavItem, openMobilePage, openMobileViewMenu, showAllRailPages, showMobileRail, waitForClientOnline } from './fixtures/mobile.js';
import { preparePairing } from './fixtures/pairing-invite.js';
import { closeSettings, openSettings } from './fixtures/settings.js';

test.use({ serviceWorkers: 'block', hasTouch: true });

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

/** Two computers named like the ones people own; Kimi has no conversation yet. */
async function twoHosts(run: (hubs: { a: HubServer; b: HubServer; review: string }) => Promise<void>) {
  const root = await mkdtemp(path.join(os.tmpdir(), 'mobile-nav-rail-'));
  const a = await HubServer.start({ stateDir: path.join(root, 'a'), clientDir: path.resolve('dist') });
  const b = await HubServer.start({ stateDir: path.join(root, 'b'), origins: [a.url] });
  try {
    for (const [hub, id, name] of [[a, 'claude', 'Claude'], [b, 'codex', 'Codex'], [b, 'kimi', 'Kimi']] as const) {
      await hub.store.db.run('INSERT INTO bots(id,name,secret_hash,online) VALUES(?,?,?,1)', [id, name, 'fixture']);
    }
    let review = '';
    for (const [hub, bot, title] of [[a, 'claude', '官网改版'], [b, 'codex', '审阅群组']] as const) {
      const chat = await hub.store.createConversation('owner', [bot], title, bot + '-chat');
      await hub.store.publishBotMessage(bot, { conversationId: chat.id, blocks: [{ type: 'text', text: '已完成' }], status: 'complete' });
      review = chat.id;
    }
    await run({ a, b, review });
  } finally { await a.close(); await b.close(); await rm(root, { recursive: true, force: true }); }
}

/** Every filter stays on one line and inside the screen. */
const filterRow = (page: Page) => mobileHome(page).evaluate(home => {
  const items = [...home.querySelectorAll('.mh-chip, .mh-list-more')].map(node => node.getBoundingClientRect());
  return { items: items.length, lines: new Set(items.map(box => Math.round(box.top + box.height / 2))).size, inside: items.every(box => box.right <= innerWidth) && document.documentElement.scrollWidth <= innerWidth };
});

test('the phone rail names pages by icon, keeps the Host choice as the title and says where everything runs', async ({ page }) => {
  await twoHosts(async ({ a, b, review }) => {
    await page.setViewportSize({ width: 344, height: 780 });
    await pairHost(page, a, 'macmini');
    await pairHost(page, b, 'MacBook Pro', true);
    await openMobilePage(page, 'chats');
    await showAllRailPages(page);
    const home = mobileHome(page), rail = home.getByRole('navigation', { name: '主导航', exact: true });
    const hosts = home.locator('.mh-host-trigger');
    await expect(home.locator('.mh-tabbar')).toHaveCount(0);
    const pages = rail.locator('.mh-rail-item');
    expect(await pages.evaluateAll(items => items.map(item => [item.getAttribute('aria-label'), item.textContent!.replace(/\d.*/, '')])))
      .toEqual([['按对话', ''], ['按 Bot', ''], ['按项目', ''], ['最近', ''], ['全览', ''], ['TeamWork', ''], ['我的', '']]);
    for (const item of await pages.all()) {
      const box = (await item.boundingBox())!;
      expect(box.width).toBeGreaterThanOrEqual(44); expect(box.height).toBeGreaterThanOrEqual(44);
    }
    // The bird is level with the title; every page sits at the foot of the rail.
    const centre = async (item: Locator) => { const box = (await item.boundingBox())!; return box.y + box.height / 2; };
    const bird = await rail.evaluate(node => {
      const style = getComputedStyle(node, '::before'), px = (value: string) => Number.parseFloat(value);
      return { image: style.backgroundImage, centre: px(getComputedStyle(node).paddingTop) + px(style.marginTop) + px(style.height) / 2 };
    });
    expect(bird.image).toContain('apple-touch-icon');
    expect(Math.abs(bird.centre - await centre(hosts))).toBeLessThanOrEqual(2);
    expect(await centre(mobileNavItem(page, 'chats'))).toBeGreaterThan(780 / 2);
    expect(await centre(mobileNavItem(page, 'me'))).toBeGreaterThan(780 - 60);
    const spacing = async () => [
      await centre(mobileNavItem(page, 'byBot')) - await centre(mobileNavItem(page, 'chats')),
      await centre(mobileNavItem(page, 'overview')) - await centre(mobileNavItem(page, 'recent')),
    ];
    // Centre the collapse handle alongside the first row and tap inside its right edge.
    for (const width of [320, 360, 390]) {
      await page.setViewportSize({ width, height: 620 });
      expect(await spacing()).toEqual([44, 50]);
      const row = (await mobileNavItem(page, 'chats').boundingBox())!;
      const y = await centre(home.locator('.mh-rail-toggle'));
      expect(Math.abs(row.y + row.height / 2 - y)).toBeLessThan(10);
      await page.touchscreen.tap(row.x + row.width - 2, y);
      await expect(home).toHaveAttribute('data-rail', 'open');
    }
    // A short screen scrolls the rail instead of squeezing or hiding a page.
    await page.setViewportSize({ width: 344, height: 340 });
    expect(await spacing()).toEqual([50, 62]);
    await mobileNavItem(page, 'me').scrollIntoViewIfNeeded();
    await expect(mobileNavItem(page, 'me')).toBeInViewport({ ratio: 1 });
    expect((await mobileNavItem(page, 'me').boundingBox())!.height).toBe(44);
    await page.setViewportSize({ width: 344, height: 780 });
    // The count sits on its icon, inside the rail.
    const badge = mobileNavItem(page, 'chats').locator('.mh-tab-badge');
    await expect(badge).toHaveText('2');
    await expect(mobileNavItem(page, 'chats')).toHaveAccessibleDescription('2 条未读');
    const edge = (await rail.boundingBox())!, mark = (await badge.boundingBox())!;
    expect(mark.x + mark.width).toBeLessThanOrEqual(edge.x + edge.width);

    // Every list is titled by the Host choice and labels each item with its Host.
    const sources = { chats: '.folder-heading .host-source-badge', byBot: '.mh-bot-toggle .host-source-badge', recent: '.mh-row .host-source-badge', overview: '.overview-host' };
    for (const [place, selector] of Object.entries(sources) as Array<[keyof typeof sources, string]>) {
      await openMobilePage(page, place);
      await expect(hosts).toHaveText('全部主机');
      await expect(hosts.locator('svg.lucide-globe')).toHaveCount(0);
      for (const name of ['macmini', 'MacBook Pro']) await expect(home.locator(selector).filter({ hasText: name }).first()).toBeVisible();
      if (place !== 'overview') expect(await filterRow(page)).toEqual({ items: 5, lines: 1, inside: true });
    }
    await openMobilePage(page, 'me');
    await expect(hosts).toHaveCount(0);
    await expect(home.locator('.mh-titlebar')).toHaveCount(0);

    // 按 Bot also looks after the Bots: state, settings, and one that has no conversation yet.
    await openMobilePage(page, 'byBot');
    await expect(home.locator('.mh-bot-group')).toHaveCount(3);
    const kimi = home.locator('.mh-bot-group').filter({ hasText: 'Kimi' });
    await expect(kimi.locator('.mh-bot-count')).toHaveText('0');
    await b.store.publishBotMessage('codex', { conversationId: review, blocks: [{ type: 'text', text: '继续' }], status: 'streaming' });
    await expect(home.locator('.mh-bot-group').filter({ hasText: 'Codex' }).locator('.mh-bot-state')).toHaveText('工作中');
    // Choosing a Host keeps the page.
    await hosts.click();
    await home.getByRole('menuitemradio', { name: 'MacBook Pro', exact: true }).click();
    await expect(hosts).toHaveText('MacBook Pro');
    await expectMobilePage(page, 'byBot');
    await expect(home.locator('.mh-bot-group')).toHaveCount(2);
    await kimi.getByRole('button', { name: 'Kimi 的 Bot 设置', exact: true }).click();
    await expect(page.getByRole('dialog').filter({ hasText: 'Kimi' }).first()).toBeVisible();
    await page.keyboard.press('Escape');
    await expectMobilePage(page, 'byBot');

    // Holding an icon says its name without going there.
    const overview = (await mobileNavItem(page, 'overview').boundingBox())!;
    await page.mouse.move(overview.x + 20, overview.y + 20); await page.mouse.down();
    await expect(home.locator('.mh-rail-name')).toHaveText('全览');
    await page.mouse.up();
    await expect(home.locator('.mh-rail-name')).toHaveCount(0);
    await expectMobilePage(page, 'byBot');

    // English needs the most room.
    await openSettings(page); await page.locator('#language').selectOption('en'); await closeSettings(page, true);
    await openMobilePage(page, 'chats');
    expect(await filterRow(page)).toEqual({ items: 5, lines: 1, inside: true });
  });
});

test('collapsing the phone rail brings the bottom bar and turns the top-left corner into a key', async ({ page }) => {
  await twoHosts(async ({ a, b }) => {
    await page.setViewportSize({ width: 390, height: 780 });
    await pairHost(page, a, 'macmini');
    await pairHost(page, b, 'MacBook Pro', true);
    await openMobilePage(page, 'chats');
    const home = mobileHome(page), bar = home.locator('.mh-tabbar'), key = home.locator('.mh-key');
    await home.getByRole('button', { name: '收起左侧导航栏', exact: true }).tap();
    await expect(home.locator('.mh-rail')).toHaveCount(0);
    await expect(bar.getByRole('button')).toHaveText(['最近', 'Bot', '全览', '我的']);
    const tops = await bar.getByRole('button').evaluateAll(items => items.map(item => Math.round(item.getBoundingClientRect().top)));
    expect(new Set(tops).size).toBe(1);

    // The key holds every list and TeamWork; the globe chooses the Host.
    const menu = await openMobileViewMenu(page);
    await expect(menu.getByRole('menuitemradio')).toHaveText(['按对话', '按 Bot', '按项目', '最近', 'TeamWork']);
    await menu.getByRole('menuitemradio', { name: '按 Bot', exact: true }).click();
    await expect(home.locator('.mh-bot-group')).toHaveCount(2);
    await expect(home.locator('.mh-host-trigger svg.lucide-globe')).toBeVisible();

    // 最近 is a list like the others, so the corner names it and opens the same menu.
    // Its button is a switch: pressed again it returns to the list it opened over.
    const view = home.locator('.mh-view-trigger');
    await mobileNavItem(page, 'recent').click();
    await expectMobilePage(page, 'recent');
    await expect(view).toHaveAccessibleName('最近');
    await expect(key).toHaveCount(0);
    await mobileNavItem(page, 'recent').click();
    await expect(view).toHaveAccessibleName('按 Bot');
    await expect(home.locator('.mh-bot-group')).toHaveCount(2);
    await (await openMobileViewMenu(page)).getByRole('menuitemradio', { name: '最近', exact: true }).click();
    await expectMobilePage(page, 'recent');
    const lists = await openMobileViewMenu(page);
    await expect(lists.getByRole('menuitemradio', { name: '最近', exact: true })).toBeChecked();
    await lists.getByRole('menuitemradio', { name: '按对话', exact: true }).click();
    await mobileNavItem(page, 'recent').click();
    await mobileNavItem(page, 'recent').click();
    await expect(view).toHaveAccessibleName('按对话');
    // The open rail has the same switch.
    await showMobileRail(page);
    await mobileNavItem(page, 'recent').click();
    await expectMobilePage(page, 'recent');
    await mobileNavItem(page, 'recent').click();
    await expectMobilePage(page, 'chats');
    await showMobileRail(page, false);
    await (await openMobileViewMenu(page)).getByRole('menuitemradio', { name: '按 Bot', exact: true }).click();

    // On the other pages of the bottom bar the corner is the way back, not a title.
    for (const place of ['bots', 'overview', 'me'] as const) {
      await mobileNavItem(page, place).click();
      await expectMobilePage(page, place);
      await expect(home.locator('.mh-view-trigger')).toHaveCount(0);
      await expect(key.locator('.mh-key-name')).toHaveText('按 Bot');
      await key.click();
      await expect(home.locator('.mh-view-trigger')).toHaveAccessibleName('按 Bot');
      await expect(bar.locator('[aria-current=page]')).toHaveCount(0);
    }

    // This device remembers it. Opening the rail on the status page lands on 按 Bot.
    await mobileNavItem(page, 'bots').click();
    await expect(home.getByRole('button', { name: '与 Kimi 新建对话', exact: true })).toBeVisible();
    await page.reload(); await waitForClientOnline(page);
    await expect(home).toHaveAttribute('data-rail', 'collapsed');
    await mobileNavItem(page, 'bots').click();
    await home.getByRole('button', { name: '展开左侧导航栏', exact: true }).tap();
    await expect(bar).toHaveCount(0);
    await expectMobilePage(page, 'byBot');
    await showMobileRail(page, false);
    await expect(home.locator('.mh-view-trigger')).toHaveAccessibleName('按 Bot');
  });
});

test('the phone rail can be reduced to the pages this device keeps', async ({ page }) => {
  await twoHosts(async ({ a, b }) => {
    await page.setViewportSize({ width: 360, height: 792 });
    await pairHost(page, a, 'macmini');
    await pairHost(page, b, 'MacBook Pro', true);
    await openMobilePage(page, 'chats');
    const home = mobileHome(page), rail = home.locator('.mh-rail'), arrow = rail.locator('.mh-rail-reduce');
    const shown = () => rail.locator('.mh-rail-item').evaluateAll(items => items.filter(item => getComputedStyle(item).visibility === 'visible').map(item => (item as HTMLElement).dataset.place));
    const heights = () => rail.locator('.mh-rail-item:not([data-away])').evaluateAll(items => items.map(item => item.getBoundingClientRect().height));
    const all = ['chats', 'byBot', 'projects', 'recent', 'overview', 'teamwork', 'me'];
    // A new device starts with four pages, and one that brought back the others keeps them.
    await expect.poll(shown).toEqual(['chats', 'recent', 'teamwork', 'me']);
    await arrow.tap();
    await expect.poll(shown).toEqual(all);
    await page.reload(); await waitForClientOnline(page);
    await expect.poll(shown).toEqual(all);
    const top = async () => (await arrow.boundingBox())!.y, open = await top();

    // Reduced, four pages keep their full size and an even distance.
    await expect(arrow).toHaveAccessibleName('缩小图标');
    await arrow.tap();
    await expect.poll(shown).toEqual(['chats', 'recent', 'teamwork', 'me']);
    await expect(arrow).toHaveAccessibleName('展开全部图标');
    await expect(arrow).toHaveAttribute('aria-expanded', 'false');
    await expect.poll(async () => await top() - open).toBeGreaterThan(130);
    expect(await heights()).toEqual([44, 44, 44, 44]);
    const rows = await rail.locator('.mh-rail-item:not([data-away])').evaluateAll(items => items.map(item => Math.round(item.getBoundingClientRect().top)));
    expect(rows.map(row => row - rows[0]!)).toEqual([0, 44, 88, 132]);
    await expect(rail.getByRole('button', { name: '全览', exact: true })).toHaveCount(0);
    await expect(arrow.locator('i')).toHaveCount(0);
    await mobileNavItem(page, 'recent').tap();
    await expectMobilePage(page, 'recent');
    expect(await shown()).toEqual(['chats', 'recent', 'teamwork', 'me']);

    // The page that is open stays visible until another one opens.
    await arrow.tap();
    await expect.poll(shown).toEqual(all);
    await mobileNavItem(page, 'overview').tap();
    await expectMobilePage(page, 'overview');
    await arrow.tap();
    await expect.poll(shown).toEqual(['chats', 'recent', 'overview', 'teamwork', 'me']);
    await mobileNavItem(page, 'chats').tap();
    await expect.poll(shown).toEqual(['chats', 'recent', 'teamwork', 'me']);

    // Settings choose which pages stay: at most four, at least one.
    await openSettings(page);
    const picker = page.locator('.rail-kept-picker'), choice = (name: string) => picker.getByRole('checkbox', { name, exact: true });
    await picker.scrollIntoViewIfNeeded();
    await expect(picker.locator('legend small')).toHaveText('4 / 4');
    await expect(picker.getByRole('checkbox')).toHaveCount(7);
    await expect(choice('全览')).toBeDisabled();
    await choice('按对话').uncheck();
    await choice('TeamWork').uncheck();
    await choice('按项目').check();
    await expect(picker.locator('legend small')).toHaveText('3 / 4');
    await choice('最近').uncheck();
    await choice('按项目').uncheck();
    await expect(choice('我的')).toBeChecked();
    await expect(choice('我的')).toBeDisabled();
    await choice('按项目').check();
    await closeSettings(page);
    await expectMobilePage(page, 'me');
    await expect.poll(shown).toEqual(['projects', 'me']);

    // A count on a hidden page moves to the arrow, and this device remembers both choices.
    await page.reload(); await waitForClientOnline(page);
    await expect.poll(shown).toEqual(['chats', 'projects', 'me']);
    await mobileNavItem(page, 'me').tap();
    await expect.poll(shown).toEqual(['projects', 'me']);
    await expect(arrow.locator('i')).toBeVisible();
    await expect(arrow).toHaveAccessibleDescription('2 条未读');
    await arrow.tap();
    await expect.poll(shown).toEqual(all);
    await expect(arrow.locator('i')).toHaveCount(0);
  });
});

test('the rail handle sits on the edge while the icons are reduced and steps aside for all of them', async ({ page }) => {
  await twoHosts(async ({ a }) => {
    await page.setViewportSize({ width: 360, height: 792 });
    await pairHost(page, a, 'macmini');
    await openMobilePage(page, 'chats');
    const home = mobileHome(page), rail = home.locator('.mh-rail'), arrow = rail.locator('.mh-rail-reduce'), handle = home.locator('.mh-rail-toggle');
    /** How far the middle of the handle is from the line between rail and list. */
    const off = async () => {
      const box = (await handle.boundingBox())!, edge = (await rail.boundingBox())!;
      return { x: Math.round((box.x + box.width / 2 - (edge.x + edge.width - .5)) * 10) / 10, y: Math.round(box.y + box.height / 2) };
    };
    const reduced = async (on: boolean) => {
      if ((await arrow.getAttribute('aria-expanded') === 'false') !== on) await arrow.tap();
      await expect(arrow).toHaveAttribute('aria-expanded', String(!on));
    };
    for (const [width, aside] of [[320, 6], [360, 4], [390, 2]] as const) {
      await page.setViewportSize({ width, height: 792 });
      await reduced(true);
      await expect.poll(off).toEqual({ x: 0, y: 396 });
      await reduced(false);
      await expect.poll(off).toEqual({ x: aside, y: 396 });
    }
    // It glides there, sideways only.
    const path = () => handle.evaluate(async node => {
      const seen: Array<{ x: number; y: number }> = [];
      (node.closest('.mobile-home')!.querySelector('.mh-rail-reduce') as HTMLElement).click();
      await new Promise(requestAnimationFrame);
      const move = node.getAnimations().find(item => (item as CSSTransition).transitionProperty === 'transform');
      if (!move) return seen;
      move.pause();
      for (const time of [0, 90, 180, 280]) { move.currentTime = time; const box = node.getBoundingClientRect(); seen.push({ x: box.x, y: box.y }); }
      move.finish();
      return seen;
    });
    await page.setViewportSize({ width: 360, height: 792 });
    const steps = await path();
    expect(steps).toHaveLength(4);
    expect(new Set(steps.map(step => step.y)).size).toBe(1);
    expect(steps[0]!.x).toBeGreaterThan(steps[1]!.x);
    expect(steps[1]!.x).toBeGreaterThan(steps[3]!.x);
    await expect.poll(off).toEqual({ x: 0, y: 396 });
  });
});
