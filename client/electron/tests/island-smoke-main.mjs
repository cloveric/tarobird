import * as electron from 'electron';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { SCHEMES } from '../assets.mjs';
import { DesktopIsland, ISLAND_EVENT, islandPlace } from '../island.mjs';

const { app, protocol, screen, BrowserWindow } = electron;
const flag = name => process.argv.find(arg => arg.startsWith(`--${name}=`))?.slice(name.length + 3);
const result = flag('smoke-result'), profile = flag('smoke-profile'), frames = flag('smoke-frames'), pictures = flag('smoke-pictures'), mac = flag('smoke-screen')?.split('x').map(Number);
const noFocus = process.argv.includes('--smoke-no-focus');
if (noFocus) {
  app.setActivationPolicy('prohibited');
  app.commandLine.appendSwitch('disable-renderer-backgrounding');
  app.commandLine.appendSwitch('disable-backgrounding-occluded-windows');
}
protocol.registerSchemesAsPrivileged(SCHEMES); app.enableSandbox(); app.setPath('userData', profile);
const failures = [], notes = { noFocus }, wait = ms => new Promise(resolve => setTimeout(resolve, ms));
// Wait for the actual window, page or IPC transition. A busy Mac can take
// longer than an animation to create the renderer or deliver its first frame.
async function until(name, ready, timeout = 16000) {
  const end = Date.now() + timeout;
  while (!await ready()) {
    if (Date.now() >= end) throw new Error('timeout: ' + name);
    await wait(100);
  }
}
const check = (name, value) => { if (!value) failures.push(name); };
const hostA = `hub_${'a'.repeat(64)}`, hostB = `hub_${'b'.repeat(64)}`, registrationId = '00000000-0000-4000-8000-000000000001';
// A plain square: the smoke checks behaviour. --smoke-pictures supplies mascots for looking at frames.
const dot = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8Dwn4EIwDiqkL4KAZ4SC/2VmZqKAAAAAElFTkSuQmCC';
const faces = pictures ? JSON.parse(readFileSync(pictures, 'utf8')) : {};
const labels = { approval: '等你批准', question: '等你回答', failed: '出错了', done: '做完了', working: '工作中', allow: '允许一次', allowed: '已允许', deny: '拒绝', open: '打开对话', answer: '去回答', read: '标为已读',
  replyPlaceholder: '回一句…', reply: '回复', send: '发送', all: '查看全部', expand: '展开小岛', hello: '小岛已打开', justNow: '刚开始', minutes: '{0} 分钟', hours: '{0} 小时 {1} 分', more: '还有 {0} 个对话，在 TaroBird 里查看', left: '剩 {0}%',
  resetDay: '1 天后重置', resetDays: '{0} 天后重置', resetHours: '{0} 小时后重置', resetMinutes: '{0} 分钟后重置', readFirst: '内容较长，请打开对话看完再决定。', actionFailed: '没有成功，请打开对话处理。' };
const row = (id, hostId, avatar, title, botName, state, extra = {}) => ({ hostId, registrationId, conversationId: id, title, botName, hostName: hostId === hostA ? 'macmini' : 'MacBook Air', state, since: Date.now() - 6 * 60_000, avatar, text: '', ...extra });
const work = { fox: row('fox', hostA, 'pastel-fox', '发布说明', 'Codex', 'working', { text: '正在整理更新说明' }), phoenix: row('phoenix', hostA, 'pastel-phoenix', '官网改版', 'Claude Code', 'working', { text: '正在改首页的三张图', since: Date.now() - 12 * 60_000 }),
  bunny: row('bunny', hostA, 'cream-bunny', '调研笔记', 'Kimi', 'working', { text: '正在读第三家的价格页', since: Date.now() - 4 * 60_000 }), whale: row('whale', hostB, 'mini-whale', '发布检查', 'DeepSeek Harness', 'working', { text: '正在检查安装包', since: Date.now() - 2 * 60_000 }) };
const ask = (extra = {}) => ({ ...work.fox, state: 'approval', since: Date.now() - 20_000, text: '更新说明写好了，要推送到 main 吗？', detail: 'git push origin main', requestId: 'request-1', allow: true, deny: true, ...extra });
const done = { ...work.bunny, state: 'done', since: Date.now(), text: '三家的价格整理好了，企业版差得最多。', reply: true };
const hours = value => Date.now() + value * 3_600_000;
const quotas = [{ name: 'Claude Code', left: 21, resetsAt: hours(90), emptyAt: hours(42), note: '约 周六 15:00 用完' }, { name: 'Codex', left: 51, resetsAt: hours(65), emptyAt: hours(127), note: '预计够用' }];

async function run() {
  const events = [], menus = [], calls = [];
  const owner = new BrowserWindow({ show: false }), before = owner.isFocused();
  const Menu = { buildFromTemplate: items => { menus.push(items); return { popup: () => calls.push('popup') }; } };
  const testScreen = mac ? { getPrimaryDisplay: () => ({ ...screen.getPrimaryDisplay(), internal: true, bounds: { x: 0, y: 0, width: mac[0], height: mac[1] }, workArea: { x: 0, y: mac[2], width: mac[0], height: mac[1] - mac[2] } }), on() {}, removeListener() {} } : screen;
  const place = islandPlace(testScreen.getPrimaryDisplay()), notch = place.notch;
  const island = new DesktopIsland({ electron: { ...electron, Menu, screen: testScreen }, root: path.join(import.meta.dirname, 'island'), preload: path.join(import.meta.dirname, 'island-preload.cjs'), profile,
    reveal: async () => { calls.push('reveal'); }, changed: () => calls.push('menu-refresh'), log: error => failures.push(`log:${error?.message ?? error}`) });
  const source = { window: owner, active: () => true, emit: (name, payload) => events.push({ name, payload }) };
  const request = args => island.request(args, source);
  const update = (rows, extra = {}) => request({ action: 'update', rows, more: 0, quotas: [], labels, motion: true, lang: 'zh-CN', ...extra });
  const window = () => BrowserWindow.getAllWindows().find(item => item !== owner);
  const page = script => window().webContents.executeJavaScript(script);
  const mouse = (type, x, y, extra = {}) => window().webContents.sendInputEvent({ type, x: Math.round(window().getBounds().width / 2 + x), y: Math.round(y), ...extra });
  // On a busy Mac the first synthetic mouse move after showInactive can
  // be dropped. Wait for the shape's hit transition before testing the card.
  const hover = async inside => {
    let step = 0;
    await until(inside ? 'enter shape' : 'leave shape', async () => {
      mouse('mouseMove', inside ? step++ % 2 : 460, inside ? 14 : 600);
      await wait(80);
      return await page(`document.getElementById('island').hasAttribute('data-hit')`) === inside;
    });
  };
  // Outgoing cards remain in the DOM while they fade. Only press a live
  // control when its center is actually hit-testable inside the moving clip.
  const press = async selector => {
    let point;
    await until('hit ' + selector, async () => {
      point = await page(`(() => {
        const node = document.querySelector('.isl-clip>.v:not([inert])')?.querySelector(${JSON.stringify(selector)});
        if (!node) return;
        const r = node.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + r.height / 2;
        if (node.contains(document.elementFromPoint(x, y))) return [x - innerWidth / 2, y];
      })()`);
      return point;
    });
    mouse('mouseMove', ...point); await wait(60);
    mouse('mouseDown', ...point, { button: 'left', clickCount: 1 }); mouse('mouseUp', ...point, { button: 'left', clickCount: 1 });
  };
  const views = () => page(`[...document.querySelectorAll('.isl-clip>.v')].filter(n=>!n.inert).map(n=>n.className.replace('v v-','')).join()`), text = () => page(`document.querySelector('.isl-clip>.v:not([inert])')?.innerText??''`);
  const visibleView = async name => {
    let state;
    await until('visible ' + name, async () => {
      state = await page(`(() => {
        const n = document.querySelector('.isl-clip>.v:not([inert])');
        return { view: n?.className.replace('v v-', ''), opacity: Number(n?.style.opacity), hit: document.getElementById('island').hasAttribute('data-hit') };
      })()`);
      return state.view === name && state.opacity > .9;
    }).catch(error => { notes.lastView = state; throw error; });
  };
  const size = () => page(`(()=>{const n=document.querySelector('.isl-clip>.v:not([inert])');return [n.offsetWidth,n.offsetHeight]})()`), within = ([w, h], width, height) => w <= width && h <= height;
  let shot = 0; const capture = async name => { if (!frames) return; mkdirSync(frames, { recursive: true }); writeFileSync(path.join(frames, `${String(++shot).padStart(2, '0')}-${name}.png`), (await window().webContents.capturePage()).toPNG()); };
  const film = async (name, ms) => { if (!frames) return wait(ms); const end = Date.now() + ms; let i = 0; while (Date.now() < end) { await capture(`${name}-${String(i++).padStart(3, '0')}`); await wait(30); } };

  const action = async act => {
    await until(act + '_sent', () => events.at(-1)?.payload?.act === act);
    return events.at(-1).payload;
  };
  const key = async keyCode => {
    if (noFocus) return page(`document.querySelector('.isl-clip>.v:not([inert]) input').dispatchEvent(new KeyboardEvent('keydown', { key: ${JSON.stringify(keyCode)}, bubbles: true }))`);
    for (const type of ['keyDown', 'keyUp']) window().webContents.sendInputEvent({ type, keyCode });
  };
  island.start();
  check('on_by_default', island.state().enabled === true && island.menuItems()[0].checked === true);
  await request({ action: 'get' }); await update([]); await wait(120); check('idle_at_start', !window()?.isVisible());
  await update([work.fox]); await until('active_by_default', async () => window()?.isVisible() && (await views()) === 'pill');
  await request({ action: 'set', enabled: false }); await until('off_closes_window', () => !window());
  await update([work.fox]); await wait(100); check('off_opens_nothing', !window());
  await request({ action: 'set', enabled: true }); check('switch_reported', events.at(-1)?.name === ISLAND_EVENT && events.at(-1).payload.enabled === true && island.menuItems()[0].checked === true && calls.includes('menu-refresh'));
  await update([]); await until('hello', () => window()?.isVisible()); await visibleView('pill hello'); await capture('hello');
  notes.bounds = window().getBounds(); check('top_edge', notes.bounds.y === place.bounds.y && window().isAlwaysOnTop());
  if (notch?.top) { const at = await page(`(()=>{const r=document.querySelector('.isl-clip').getBoundingClientRect();return [r.y,r.height,r.x+r.width/2-innerWidth/2]})()`); check('floats_around_the_camera', Math.abs(at[0] - notch.top) < 1 && at[1] >= notch.height && Math.abs(at[2]) < 1); }
  await until('hello_leaves', () => window() && !window().isVisible());
  for (const key of ['pastel-fox', 'pastel-phoenix', 'cream-bunny', 'mini-whale']) { const face = faces[key]; await request({ action: 'avatar', key, src: face?.plain ?? dot, foot: face?.foot ?? .945, round: !face, ...(face ? { eyes: face.eyes, ink: face.ink } : {}) }); }
  const everyone = Object.values(work);
  if (notch && !notch.top) {
    // Keep the same conversations when switching languages. The longer label
    // must trigger a fresh measurement, even if the count did not change.
    notes.pills = [];
    const checkPill = async (count, lang, working, side) => {
      const name = `pill_${lang}_${count}`;
      const rows = Array.from({ length: count }, (_, i) => ({ ...everyone[i % everyone.length], conversationId: `work-${i}` }));
      await update(rows, { lang, labels: { ...labels, working } });
      await until(name, async () => (await text()).replace(/\s+/g, '') === working + (count === 1 ? '' : count));
      await visibleView('pill');
      await wait(550);
      const layout = await page(`(() => {
        const pill = document.querySelector('.v-pill:not([inert])'), label = pill.querySelector('b');
        const hole = pill.querySelector('.hole').getBoundingClientRect(), box = pill.getBoundingClientRect();
        const slots = [...pill.querySelectorAll('.slot')].map(n => n.getBoundingClientRect());
        const range = document.createRange(); range.selectNodeContents(label);
        const ink = range.getBoundingClientRect();
        return { width: box.width, hole: hole.width, center: (hole.left + hole.right - innerWidth) / 2,
          slots: slots.length, inner: ink.left - hole.right, outer: box.right - ink.right,
          fits: slots.every(s => s.left >= box.left + 9 && s.right <= hole.left - 9) };
      })()`);
      notes.pills.push({ name, ...layout });
      check(name + '_clear', layout.slots === Math.min(count, 3) && layout.fits && layout.inner >= 9 && layout.outer >= 7);
      check(name + '_center', Math.abs(layout.center) < 1 && layout.hole === notch.width);
      check(name + '_width', layout.width === notch.width + 2 * side);
      await capture(name);
    };
    await checkPill(1, 'zh-CN', '工作中', 60);
    await checkPill(1, 'en', 'Working', 72);
    await checkPill(1, 'ja', '作業中', 60);
    await checkPill(2, 'zh-CN', '工作中', 72);
    await checkPill(3, 'zh-CN', '工作中', 88);
    await checkPill(24, 'en', 'Working', 88);
    await checkPill(2, 'en', 'Working', 84);
    await checkPill(1, 'zh-CN', '工作中', 60);
    // After the completion preview expires, both faces are still present.
    const failed = { ...work.whale, state: 'failed', since: Date.now() };
    await update([done, failed, work.fox]); await visibleView('peek');
    await visibleView('pill');
    await update([done, failed]);
    await until('finished_count', async () => /做完了\s*2/.test(await text()) && (await size())[0] === notch.width + 144);
    await update([failed, work.fox]);
    await until('mixed_count', async () => /工作中\s*1/.test(await text()) && (await size())[0] === notch.width + 144);
    await visibleView('pill'); await wait(550); await capture('mixed');
    await update([failed]);
    await until('failed_status', async () => (await text()).trim() === '出错了' && (await size())[0] === notch.width + 120);
    await update([]); await until('pill_leaves', () => !window().isVisible());
  }
  await update(everyone, { quotas }); await film('enter', 900); await visibleView('pill');
  check('visible_with_work', window().isVisible()); check('pill', (await views()) === 'pill' && /工作中\s*4/.test(await text())); await capture('pill');
  check('no_focus_taken', owner.isFocused() === before && !window().isFocused()); notes.dock = app.dock?.isVisible?.();
  await hover(true); await film('list', 900); await visibleView('list'); check('hover_opens_list', (await views()) === 'list' && (await text()).includes('MacBook Air') && (await text()).includes('12 分钟')); notes.list = await size(); check('list_stays_small', within(notes.list, 336, 300 + (notch ? 45 : 0))); await capture('list');
  check('quota_labels_fit', await page(`[...document.querySelectorAll('.v-list:not([inert]) .q')].every(row => row.clientWidth >= row.scrollWidth && [...row.children].every(part => part.clientWidth >= part.scrollWidth))`));
  check('quota_countdown', (await text()).includes('2 天后重置 · 剩 51%') && (await text()).includes('约 周六 15:00 用完'));
  await hover(false); await visibleView('pill'); check('leave_folds', (await views()) === 'pill');
  await update([ask(), work.phoenix, work.bunny, work.whale], { quotas }); await film('peek', 700); await visibleView('peek'); check('request_stands_out', (await views()) === 'peek' && (await text()).includes('等你批准')); await capture('peek');
  await hover(true); await film('ask', 800); await visibleView('ask'); check('ask_card', (await views()) === 'ask' && (await text()).includes('git push origin main')); notes.ask = await size(); check('card_stays_small', within(notes.ask, notch?.top ? 308 : 304, 132 + (notch ? 45 : 0))); await capture('ask');
  await update([ask(), { ...work.phoenix, text: '换了一步' }, work.bunny, work.whale], { quotas }); await wait(80); check('update_keeps_card', (await views()) === 'ask');
  await press('[data-act=allow]'); const allow = await action('allow'); check('allow_sent', allow.act === 'allow' && allow.requestId === 'request-1' && allow.conversationId === 'fox' && allow.registrationId === registrationId);
  await request({ action: 'result', id: allow.id, ok: true }); await until('tick', () => page(`!!document.querySelector('.v:not([inert]) .tick')`)); await film('allowed', 700); await capture('allowed'); await until('allowed_row_works', async () => (await views()) !== 'ask');
  await hover(false); await visibleView('pill');
  await update([ask({ requestId: 'request-2' }), work.phoenix]); await visibleView('peek'); await hover(true); await visibleView('ask'); await press('[data-act=deny]'); const deny = await action('deny'); check('deny_sent', deny.act === 'deny' && deny.requestId === 'request-2');
  await request({ action: 'result', id: deny.id, ok: false }); await until('failure_is_shown', async () => (await text()).includes('没有成功')); await capture('failed-action');
  await hover(false); await visibleView('peek');
  await update([ask({ requestId: 'request-3', allow: false, detail: 'x'.repeat(200) }), work.phoenix]); await visibleView('peek'); await hover(true); await visibleView('ask'); check('no_blind_approval', !(await page(`!!document.querySelector('.v:not([inert]) [data-act=allow]')`)) && (await text()).includes('看完再决定')); await capture('read-first');
  const forged = events.length; await page(`window.tarobirdIsland.send({type:'act',id:'forged',act:'allow',hostId:'${hostA}',conversationId:'fox',requestId:'request-3'})`); await wait(120); check('main_refuses_unoffered', events.length === forged);
  await hover(false); await visibleView('peek');
  await update([ask({ requestId: 'request-5', detail: 'git tag -a v1.15.0 -m "TaroBird 1.15.0" && git push origin v1.15.0 && gh release create v1.15.0 --title "TaroBird 1.15.0" --notes-file notes.md --verify-tag' }), work.phoenix]); await visibleView('peek'); await hover(true); await visibleView('ask'); check('several_lines_stay_approvable', (await text()).includes('--verify-tag') && await page(`!!document.querySelector('.isl-clip>.v:not([inert]) [data-act=allow]')`)); await capture('several-lines');
  await hover(false); await visibleView('peek');
  await update([ask({ requestId: 'request-4', detail: Array.from({ length: 30 }, (_, i) => `echo ${i}`).join('\n') }), work.phoenix]); await visibleView('peek'); await hover(true); await visibleView('ask'); check('unseen_part_not_approvable', (await views()) === 'ask' && !(await page(`!!document.querySelector('.isl-clip>.v:not([inert]) [data-act=allow]')`)) && (await text()).includes('看完再决定')); await capture('too-long');
  await hover(false); await visibleView('peek');
  await update([work.phoenix, work.bunny, work.whale]); await visibleView('pill'); await update([done, work.phoenix, work.whale]); await film('done', 1000); await visibleView('peek'); check('finished_stands_out', (await views()) === 'peek' && (await text()).includes('做完了')); await capture('done-peek');
  await hover(true); await visibleView('reply'); await capture('reply');
  await press('.field input');
  if (noFocus) {
    await until('typing_requests_keyboard', () => window().requestedFocus && !window().isFocused());
    await page(`(()=>{const input=document.querySelector('.v:not([inert]) .field input');input.value='好的，谢谢';input.dispatchEvent(new Event('input',{bubbles:true}));})()`);
  } else {
    await until('typing_takes_keyboard', () => window().isFocused());
    for (const char of '好的，谢谢') window().webContents.sendInputEvent({ type: 'char', keyCode: char });
  }
  await wait(200); await capture('typing');
  await hover(false); await wait(900); check('typing_keeps_card', (await views()) === 'reply');
  await key('Escape'); await until('escape_folds', async () => (await views()) !== 'reply' && !window().isFocused() && !window().requestedFocus);
  await page(`document.querySelector('.isl-hit').click()`); await until('reopen', async () => ['list', 'reply'].includes(await views()));
  if ((await views()) === 'list') await press('.item[data-state=done]');
  await visibleView('reply');
  check('draft_survives', (await page(`document.querySelector('.isl-clip>.v:not([inert]) input')?.value`)) === '好的，谢谢'); await press('.field input'); await wait(200);
  await key('Enter'); const reply = await action('reply'); check('reply_sent', reply.act === 'reply' && reply.text === '好的，谢谢');
  await request({ action: 'result', id: reply.id, ok: true }); await visibleView('pill'); check('keyboard_returned', !window().isFocused() && !window().requestedFocus); check('reply_folds', (await views()) === 'pill');
  mouse('contextMenu', 0, 14); mouse('mouseMove', 0, 14); await wait(60); mouse('mouseDown', 0, 14, { button: 'right', clickCount: 1 }); mouse('mouseUp', 0, 14, { button: 'right', clickCount: 1 }); await wait(200);
  await until('menu', () => menus.length); const menu = menus.at(-1); check('right_click_menu', calls.includes('popup') && menu?.at(-1)?.type === 'checkbox' && menu.at(-1).checked === true);
  await hover(false); await wait(1500);
  // cost while Bots work and nobody looks
  app.getAppMetrics(); await wait(5000); const metrics = app.getAppMetrics(); notes.cpu = Object.fromEntries(metrics.map(item => [`${item.type}${item.serviceName ? `:${item.serviceName}` : ''}:${item.pid === window().webContents.getOSProcessId() ? 'island' : item.pid}`, Number(item.cpu.percentCPUUsage.toFixed(2))]));
  menu.at(-1).click(); await until('menu_closes_window', () => !window()); check('menu_turns_off', !window() && island.state().enabled === false && events.at(-1).payload.enabled === false && JSON.parse(readFileSync(path.join(profile, 'desktop-island.json'), 'utf8')).enabled === false);
  const again = new DesktopIsland({ electron, root: '', preload: '', profile }); check('remembers_off', again.enabled === false);
  island.dispose(); owner.destroy();
}
// The person's own pointer must neither steer the check nor be blocked by it.
app.on('browser-window-created', (_event, w) => { const set = w.setIgnoreMouseEvents.bind(w); w.setIgnoreMouseEvents = () => set(true);
  if (noFocus) {
    w.on('focus', () => failures.push('unexpected_native_focus'));
    w.setFocusable = () => {};
    w.focus = () => { w.requestedFocus = true; };
    w.blur = () => { w.requestedFocus = false; };
  }
  // macOS reports that pointer as gone from the window at any time; here only the sent input counts.
  w.webContents.on('dom-ready', () => { void w.webContents.executeJavaScript(`addEventListener('mouseleave', event => event.stopPropagation(), true)`); }); });
app.on('window-all-closed', () => {});
app.whenReady().then(run).catch(error => failures.push(`crash:${error?.stack ?? error}`)).then(() => { writeFileSync(result, JSON.stringify({ failures, notes }, null, 1)); app.exit(failures.length ? 1 : 0); });
