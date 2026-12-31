import { setListOption } from './fixtures/mobile.js';
import { preparePairing } from "./fixtures/pairing-invite.js";
import { test, expect, type Page } from '@playwright/test';
import { sendChoiceFixture } from './fixtures/claude-send-choice.js';
import { enterMobileChat, mobileHome, mobileNavItem, openMobilePage, waitForClientOnline } from './fixtures/mobile.js';

// Xcode 27.1 iPhone Duo device profile: cover 1398x2034 @3,
// inner 2853x2007 @3. Insets below are asymmetric stress fixtures, not hardware claims.
test.use({ viewport: { width: 466, height: 678 }, isMobile: true, hasTouch: true, serviceWorkers: 'block' });
const iphoneUserAgent = 'Mozilla/5.0 (iPhone; CPU iPhone OS 27_1 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148';

async function simulatePlatform(page: Page, platform: 'ios' | 'android' | 'web', userAgent = iphoneUserAgent) {
  await page.evaluate(({platform, userAgent}) => {
    (window as any).Capacitor.getPlatform = () => platform;
    Object.defineProperty(navigator, 'userAgent', { configurable: true, value: userAgent });
    document.documentElement.dataset.platform = platform;
    window.dispatchEvent(new Event('resize'));
  }, {platform, userAgent});
}

async function safe(page: Page, top: number, right: number, bottom: number, left: number) {
  await page.evaluate(v => { for (const [k,n] of Object.entries(v)) document.documentElement.style.setProperty(`--safe-area-inset-${k}`,`${n}px`); }, {top,right,bottom,left});
}
async function pair(page: Page, f: Awaited<ReturnType<typeof sendChoiceFixture>>) {
  await f.hub.profile.update({ name: 'Mac mini', revision: (await f.hub.profile.read()).revision });
  await page.goto(f.hub.url);
  await preparePairing(page, f.hub); await page.getByRole('button',{name:'配对此设备',exact:true}).click();
  await f.hub.auth.approve(await page.getByLabel('配对码',{exact:true}).innerText(),'local-owner');
  await page.getByLabel('配对码',{exact:true}).waitFor({state:'hidden'});
  await expect(mobileHome(page)).toBeVisible();
  await simulatePlatform(page, 'ios');
  await setListOption(page, '显示未连接 Bot', true);
  await enterMobileChat(page,f.chats[0]!.title);
}

test('Duo fold, rotate and split preserve current chat, rich draft and queue choice',async({page}, info)=>{
  const f=await sendChoiceFixture();
  try {
    await f.appendHistory(); await pair(page,f);
    const input=page.getByRole('textbox',{name:'消息',exact:true});
    await input.fill('核对这段脚本'); await page.getByRole('button',{name:'发送消息',exact:true}).click();
    await page.getByRole('radio',{name:/^(排到下一轮|排队)$/}).check();
    await input.fill('下轮再整理镜头。保留这份草稿，折叠后继续编辑。');
    await page.locator('input.attachment-picker-input').setInputFiles({name:'镜头说明.txt',mimeType:'text/plain',buffer:Buffer.from('仅供布局回归，不会调用模型。')});
    for (const size of [{name:'cover',width:466,height:678,insets:[0,64,21,8]}, {name:'inner',width:951,height:669,insets:[0,64,21,8]}, {name:'rotated',width:669,height:951,insets:[24,8,21,64]}, {name:'split',width:320,height:669,insets:[0,8,21,48]}, {name:'return-cover',width:466,height:678,insets:[0,64,21,8]}]) {
      await page.setViewportSize({width:size.width,height:size.height}); await safe(page,...size.insets as [number,number,number,number]);
      await expect(input).toHaveValue('下轮再整理镜头。保留这份草稿，折叠后继续编辑。');
      await expect(page.locator('.attachment-draft')).toContainText('镜头说明.txt');
      // A desktop-only compactness update must not restyle expanded native iOS.
      await expect(page.getByRole('radio',{name:size.width <= 760 ? '排队' : '排到下一轮',exact:true})).toBeChecked();
      await expect(page.getByRole('heading',{name:f.chats[0]!.title,exact:true,level:1})).toBeVisible();
      if (size.name === 'inner') {
        const filters = mobileHome(page).locator('.mh-chip, .mh-list-more');
        await expect(mobileHome(page)).toHaveAttribute('data-rail', 'right');
        await expect.poll(() => filters.evaluateAll(items => new Set(items.map(item => Math.round(item.getBoundingClientRect().top))).size)).toBe(1);
      }
      for (const theme of ['light','dark']) {
        await page.evaluate(theme=>document.documentElement.dataset.theme=theme,theme);
        await page.screenshot({path:info.outputPath(`${size.name}-${theme}.png`),animations:'disabled'});
      }
      expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
      const title = page.locator('.chat-identity > span[title]').first();
      expect((await title.boundingBox())!.width).toBeGreaterThan(60);
      const send = page.getByRole('button',{name:'发送消息',exact:true});
      const box=(await send.boundingBox())!;
      expect(box.x).toBeGreaterThanOrEqual(size.insets[3]!);
      expect(box.x+box.width).toBeLessThanOrEqual(size.width-size.insets[1]!+1);
      expect(box.y+box.height).toBeLessThanOrEqual(size.height-size.insets[2]!+1);
      await page.locator('.send-choice-help').click();
      const dialog=page.getByRole('dialog',{name:'发送方式',exact:true});
      await expect(dialog).toBeVisible();
      const rect=(await dialog.boundingBox())!;
      expect(rect.x).toBeGreaterThanOrEqual(size.insets[3]!-1);
      expect(rect.x+rect.width).toBeLessThanOrEqual(size.width-size.insets[1]!+1);
      await dialog.getByRole('button',{name:'关闭发送方式说明',exact:true}).click();
    }
    // Wide iOS still offers the native camera/photo/file entry, and folding
    // while the system picker is open must not discard its result.
    await page.setViewportSize({width:951,height:669}); await safe(page,0,64,21,8);
    await page.locator('.composer-attachment-menu > button').click();
    const sheet=page.getByRole('dialog',{name:'添加附件',exact:true});
    await expect(sheet.getByRole('button',{name:'附加图片',exact:true})).toBeVisible();
    const chooserPromise=page.waitForEvent('filechooser');
    await sheet.getByRole('button',{name:'拍照',exact:true}).click();
    const chooser=await chooserPromise;
    expect(await chooser.element().getAttribute('capture')).toBe('environment');
    await page.setViewportSize({width:466,height:678});
    await chooser.setFiles({name:'现场照片.png',mimeType:'image/png',buffer:Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Y9Zl1sAAAAASUVORK5CYII=','base64')});
    await expect(page.locator('.attachment-draft')).toContainText('现场照片.png');
    expect(f.turns).toHaveLength(1); expect(f.inputs).toHaveLength(0); expect(f.controls).toHaveLength(0);
  } finally {await page.close();await f.close();}
});

for (const touch of [true, false]) test.describe(`native window ${touch ? 'touch' : 'pointer'}`, () => {
  test.use({ hasTouch: touch, isMobile: touch });
  test('keyboard reports follow fold and split without losing draft or covering Send',async({page},info)=>{
  const { createServer }=await import('./fixtures/vite.js');
  const { HubServer }=await import('../../src/hub/server.js');
  const { mkdtemp,rm }=await import('node:fs/promises');
  const path=await import('node:path'); const os=await import('node:os');
  const root=await mkdtemp(path.join(os.tmpdir(),'duo-window-'));
  // Only select the actual iOS viewport controller; networking stays on the
  // browser's isolated Hub. Native UIKit delivery is verified separately.
  const vite=await createServer({plugins:[{name:'ios-window-fixture',enforce:'pre',transform(code,id){
    if(id.endsWith('/src/MobileViewport.tsx')) return code.replace('const platform = Capacitor.getPlatform();',"const platform = 'ios' as string;");
  }}],server:{host:'127.0.0.1',port:0}});
  await vite.listen();const url=vite.resolvedUrls!.local[0]!;
  const hub=await HubServer.start({stateDir:root,origins:[new URL(url).origin]});
  try {
    await hub.profile.update({ name: 'Mac mini', revision: (await hub.profile.read()).revision });
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('duo','设计助手','fixture')");
    const chat=await hub.store.createConversation('owner',['duo'],'折叠后继续编辑','direct');
    await hub.store.publishBotMessage('duo',{conversationId:chat.id,blocks:[{type:'text',text:'打开大屏后可以并排浏览列表和聊天。折回小屏，继续在同一段对话中编辑。'}],status:'complete'});
    await page.addInitScript(()=>{
      (window as any).tarobotKeyboardInsets={supported:()=>true};
      (window as any).__tarobotKeyboard={height:0,at:Date.now(),duration:0};
    });
    await page.goto(url);await page.getByLabel('Hub 地址',{exact:true}).fill(hub.url);
    await preparePairing(page, hub); await page.getByRole('button',{name:'配对此设备',exact:true}).click();
    await hub.auth.approve(await page.getByLabel('配对码',{exact:true}).innerText(),'local-owner');
    await page.getByLabel('配对码',{exact:true}).waitFor({state:'hidden'});
    // Pairing can disappear before the home tab is initialized. Wait for the
    // message-list context before asking its menu for an option.
    await expect(mobileHome(page)).toHaveAttribute('data-tab', 'messages');
    await setListOption(page, '显示未连接 Bot', true);
    await enterMobileChat(page,chat.title);
    await simulatePlatform(page, 'ios');
    expect(await page.evaluate(()=>matchMedia('(pointer: coarse)').matches)).toBe(touch);
    const input=page.getByRole('textbox',{name:'消息',exact:true});
    await input.fill('保留这一段话\n第二段继续输入，切换屏幕后也不丢。');
    const keyboard=(height:number)=>page.evaluate(height=>{
      (window as any).__tarobotKeyboard={height,at:Date.now(),duration:0};
      window.dispatchEvent(new CustomEvent('tarobot-keyboard',{detail:(window as any).__tarobotKeyboard}));
    },height);
    for(const state of [{name:'cover-keyboard',width:466,height:678,ime:280},{name:'inner-keyboard',width:951,height:669,ime:260},{name:'split-keyboard',width:360,height:669,ime:260},{name:'floating-keyboard',width:951,height:669,ime:0}]){
      await page.setViewportSize({width:state.width,height:state.height});await safe(page,0,48,21,8);await keyboard(state.ime);
      await expect(page.locator('html')).toHaveAttribute('data-keyboard-open',state.ime?'true':'false');
      await expect(page.locator('.app-shell.duo-landscape')).toHaveCount(state.width === 951 ? 1 : 0);
      await expect.poll(()=>page.locator('.app-shell').evaluate(n=>n.getBoundingClientRect().height)).toBe(state.height-state.ime);
      await expect(input).toHaveValue('保留这一段话\n第二段继续输入，切换屏幕后也不丢。');
      const send=page.getByRole('button',{name:'发送消息',exact:true});
      await expect(send).toBeInViewport();
      const r=(await send.boundingBox())!;expect(r.y+r.height).toBeLessThanOrEqual(state.height-state.ime);
      expect(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth)).toBe(true);
      await page.screenshot({path:info.outputPath(`${state.name}.png`),animations:'disabled'});
    }
  }finally{await page.close();await hub.close();await vite.close();await rm(root,{recursive:true,force:true});}
  });
});

test('expanded iPhone landscape keeps the scoped phone inbox and pins beside the chat', async ({ page }, info) => {
  const { HubServer } = await import('../../src/hub/server.js');
  const { mkdtemp, rm } = await import('node:fs/promises');
  const { join, resolve } = await import('node:path');
  const { tmpdir } = await import('node:os');
  const root = await mkdtemp(join(tmpdir(), 'duo-landscape-'));
  const hostA = await HubServer.start({ stateDir: join(root, 'a'), clientDir: resolve('dist') });
  const hostB = await HubServer.start({ stateDir: join(root, 'b'), origins: [hostA.url] });
  const pairHost = async (hub: typeof hostA) => {
    await page.getByLabel('Hub 地址', { exact: true }).fill(hub.url);
    await preparePairing(page, hub);
    await page.getByRole('button', { name: '配对此设备', exact: true }).click();
    await hub.auth.approve(await page.getByLabel('配对码', { exact: true }).innerText(), 'local-owner');
    await page.getByLabel('配对码', { exact: true }).waitFor({ state: 'hidden' });
    await waitForClientOnline(page);
  };
  const titleA = '日常研究';
  const titleB = '工作站笔记';
  try {
    for (const [hub, name, bot, title] of [[hostA, 'Mac mini', 'Gemini', titleA], [hostB, '工作站', 'Codex', titleB]] as const) {
      await hub.profile.update({ name, revision: (await hub.profile.read()).revision });
      await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online) VALUES('design',?,'fixture',1)", [bot]);
      const chat = await hub.store.createConversation('owner', ['design'], title, 'research');
      await hub.store.publishBotMessage('design', { conversationId: chat.id, status: 'complete',
        blocks: [{ type: 'text', text: '板材和粘结片分别调价。展开后可同时浏览主机列表和对话。' }] });
    }
    await page.goto(hostA.url);
    await pairHost(hostA);
    await openMobilePage(page, 'me');
    await mobileHome(page).getByRole('button', { name: '设备与网络', exact: true }).click();
    await page.getByRole('button', { name: '连接另一台电脑', exact: true }).click();
    await pairHost(hostB);
    await openMobilePage(page, 'byBot');
    await enterMobileChat(page, titleA);
    const home = mobileHome(page);
    const chat = page.locator('.host-workspace:not([hidden]) > .app-shell > .conversation-main');
    const input = chat.getByRole('textbox', { name: '消息', exact: true });
    await input.fill('旋转后继续编辑');
    await simulatePlatform(page, 'ios');
    await page.setViewportSize({ width: 951, height: 669 });
    await safe(page, 12, 52, 21, 8);
    await expect(home).toHaveAttribute('data-rail', 'right');
    await expect(page.locator('.host-workspace:not([hidden]) > .app-shell > .sidebar')).toHaveCount(0);
    await expect(chat.getByRole('heading', { name: titleA, level: 1 })).toBeVisible();
    await expect(home.locator('.mh-row[aria-current=true]')).toContainText(titleA);
    await page.screenshot({ path: info.outputPath('expanded-inbox.png'), animations: 'disabled' });
    const rail = home.getByRole('navigation', { name: '主导航', exact: true });
    expect(await rail.locator('.mh-rail-item').evaluateAll(items => items.map(item => item.getAttribute('aria-label'))))
      .toEqual(['按对话', '按 Bot', '按项目', '最近', '全览', 'TeamWork', '屏幕控制', '我的']);
    const railBox = (await rail.boundingBox())!;
    const chatBox = (await chat.boundingBox())!;
    expect(railBox.x).toBeGreaterThanOrEqual(chatBox.x + chatBox.width);
    expect(railBox.x + railBox.width).toBeLessThanOrEqual(951 - 8);
    await safe(page, 0, 84, 21, 0);
    const aligned = (await rail.boundingBox())!;
    expect(Math.abs(aligned.x + aligned.width / 2 - (951 - 42))).toBeLessThan(2);
    expect(aligned.y).toBeGreaterThanOrEqual(116);
    await safe(page, 12, 52, 21, 8);
    // With Projects and Screen, only the first two buttons may extend above the lower half.
    const screen = rail.getByRole('button', { name: '屏幕控制', exact: true });
    await expect(screen).toBeInViewport({ ratio: 1 });
    expect((await screen.boundingBox())!.height).toBeGreaterThanOrEqual(44);
    const buttons = await rail.locator('.mh-rail-item').evaluateAll(items => items.map(item => {
      const { y, height } = item.getBoundingClientRect();
      return { y, height };
    }));
    expect(buttons.every(button => button.height >= 44)).toBe(true);
    expect(buttons[2].y).toBeGreaterThan(669 / 2);
    expect(railBox.height).toBe(28 + 8 * 44 + 2 * 10 + 12);
    expect(railBox.y + railBox.height).toBeCloseTo(669 - 34, 0);
    // The arrow leaves the kept pages and the open one, as in the phone's rail; the capsule keeps its foot.
    const arrow = rail.locator('.mh-rail-reduce');
    const shownPages = () => rail.locator('.mh-rail-item').evaluateAll(items => items.filter(item => getComputedStyle(item).visibility === 'visible').map(item => (item as HTMLElement).dataset.place));
    await expect(arrow).toHaveAccessibleName('缩小图标');
    await arrow.tap();
    await expect.poll(shownPages).toEqual(['chats', 'byBot', 'recent', 'teamwork', 'me']);
    await expect.poll(async () => (await rail.boundingBox())!.height).toBe(28 + 5 * 44 + 12);
    await mobileNavItem(page, 'chats').tap();
    await expect.poll(shownPages).toEqual(['chats', 'recent', 'teamwork', 'me']);
    await expect.poll(async () => (await rail.boundingBox())!.height).toBe(28 + 4 * 44 + 12);
    const small = (await rail.boundingBox())!;
    expect(small.y + small.height).toBeCloseTo(669 - 34, 0);
    expect(await rail.locator('.mh-rail-item:not([data-away])').evaluateAll(items => items.map(item => item.getBoundingClientRect().height))).toEqual([44, 44, 44, 44]);
    await expect(arrow).toHaveAccessibleName('展开全部图标');
    await arrow.tap();
    await mobileNavItem(page, 'byBot').tap();
    await expect.poll(async () => (await rail.boundingBox())!.height).toBe(railBox.height);
    await expect(rail).toHaveCSS('background-color', 'rgba(0, 0, 0, 0)');
    const filters = await home.locator('.mh-chip, .mh-list-more').evaluateAll(items => items.map(item => item.getBoundingClientRect().top));
    expect(filters).toHaveLength(5);
    expect(new Set(filters.map(value => Math.round(value))).size).toBe(1);
    const host = home.locator('.mh-host-trigger');
    await expect(host).toHaveText('全部主机');
    await host.click();
    await home.getByRole('menuitemradio', { name: 'Mac mini', exact: true }).click();
    await expect(host).toHaveText('Mac mini');
    const row = (title: string) => home.locator('.mh-row').filter({ hasText: title });
    await expect(row(titleB)).toHaveCount(0);
    await row(titleA).click({ button: 'right' });
    await page.getByRole('dialog', { name: '对话操作', exact: true }).getByRole('button', { name: '放到侧栏', exact: true }).click();
    const pin = rail.locator('.mh-rail-pin');
    await expect(pin).toHaveAccessibleName(/日常研究（Mac mini）/);
    expect((await pin.boundingBox())!.y).toBeLessThan((await mobileNavItem(page, 'chats').boundingBox())!.y);
    await home.getByRole('button', { name: '搜索会话或 Bot', exact: true }).click();
    await home.locator('.mh-search input').fill('日常');
    await expect(row(titleA)).toBeVisible();
    await home.getByRole('button', { name: '关闭搜索', exact: true }).click();
    await home.getByRole('button', { name: '新建', exact: true }).click();
    await expect(home.getByRole('menuitem', { name: '新建对话', exact: true })).toBeVisible();
    await page.keyboard.press('Escape');
    await mobileNavItem(page, 'teamwork').click();
    await expect(home).toHaveAttribute('data-tab', 'teamwork');
    await expect(input).toHaveValue('旋转后继续编辑');
    await mobileNavItem(page, 'byBot').click();
    await chat.getByRole('button', { name: '收起侧栏', exact: true }).click();
    await expect(home.locator('.mh-header')).toBeHidden();
    await expect(pin).toBeInViewport({ ratio: 1 });
    await screen.tap();
    await expect(page.getByRole('complementary', { name: '远程屏幕', exact: true })).toContainText('Mac mini');
    await page.getByRole('button', { name: '断开并关闭屏幕', exact: true }).click();
    await expect(home.locator('.mh-header')).toBeHidden();
    await expect(input).toHaveValue('旋转后继续编辑');
    await mobileNavItem(page, 'byBot').click();
    await expect(host).toBeVisible();

    for (const theme of ['light', 'dark']) {
      await page.evaluate(theme => document.documentElement.dataset.theme = theme, theme);
      await page.screenshot({ path: info.outputPath(`expanded-${theme}.png`), animations: 'disabled' });
    }
    for (const size of [{ width: 852, height: 393 }, { width: 669, height: 951 }, { width: 466, height: 678 }]) {
      await page.setViewportSize(size);
      await expect(page.locator('.app-shell.duo-landscape')).toHaveCount(0);
      await expect(input).toHaveValue('旋转后继续编辑');
    }
    await page.getByRole('button', { name: '打开会话列表', exact: true }).click();
    await expect(home).toHaveAttribute('data-rail', 'open');
    await expect(host).toHaveText('Mac mini');
    await enterMobileChat(page, titleA);
    await page.setViewportSize({ width: 951, height: 669 });
    await safe(page, 12, 8, 21, 52);
    await expect(pin).toBeInViewport({ ratio: 1 });
    await expect(host).toHaveText('Mac mini');
    for (const [platform, device] of [['android', iphoneUserAgent], ['web', iphoneUserAgent], ['ios', 'Mozilla/5.0 (iPad)']] as const) {
      await simulatePlatform(page, platform, device);
      await expect(page.locator('.app-shell.duo-landscape')).toHaveCount(0);
      await expect(page.locator('.host-workspace:not([hidden]) > .app-shell > .sidebar')).toBeVisible();
      await expect(input).toHaveValue('旋转后继续编辑');
    }
  } finally {
    await page.close();
    await hostA.close();
    await hostB.close();
    await rm(root, { recursive: true, force: true });
  }
});

test('image viewer follows cover and inner display while retaining the draft on return',async({page},info)=>{
  const { imageViewerFixture }=await import('./fixtures/image-viewer.js');
  const f=await imageViewerFixture(page);
  try {
    await page.evaluate(()=>document.documentElement.dataset.platform='ios');
    const input=page.getByRole('textbox',{name:'消息',exact:true});
    await input.fill('看完图片，继续写这条消息');
    await page.locator(`[data-message-id="${f.batch.id}"]`).getByRole('button',{name:'第一张',exact:true}).click();
    const viewer=page.getByRole('dialog',{name:'图片预览',exact:true});
    const img=viewer.locator('img');
    for (const size of [{name:'inner',width:951,height:669},{name:'cover',width:466,height:678},{name:'split',width:320,height:669}]) {
      await page.setViewportSize({width:size.width,height:size.height}); await safe(page,0,48,21,8);
      await expect(img).toBeVisible();
      await expect(img).toHaveAttribute('alt','第一张');
      await expect.poll(async()=>{const b=(await img.boundingBox())!;return b.width<=size.width+1&&b.height<=size.height+1;}).toBe(true);
      const close=viewer.getByRole('button',{name:'关闭',exact:true});
      await expect(close).toBeInViewport();
      const b=(await close.boundingBox())!; expect(b.x).toBeGreaterThanOrEqual(8);expect(b.x+b.width).toBeLessThanOrEqual(size.width-48+1);
      await page.screenshot({path:info.outputPath(`image-${size.name}.png`),animations:'disabled'});
    }
    await viewer.getByRole('button',{name:'关闭',exact:true}).click();
    await expect(input).toHaveValue('看完图片，继续写这条消息');
  }finally{await page.close();await f.close();}
});
