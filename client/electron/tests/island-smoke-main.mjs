import * as electron from 'electron';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { SCHEMES } from '../assets.mjs';
import { DesktopIsland, ISLAND_EVENT, islandPlace } from '../island.mjs';

const { app, protocol, screen, BrowserWindow } = electron;
const flag = name => process.argv.find(arg => arg.startsWith(`--${name}=`))?.slice(name.length + 3);
const result = flag('smoke-result'), profile = flag('smoke-profile'), frames = flag('smoke-frames'), pictures = flag('smoke-pictures'), mac = flag('smoke-screen')?.split('x').map(Number);
protocol.registerSchemesAsPrivileged(SCHEMES); app.enableSandbox(); app.setPath('userData', profile);
const failures = [], notes = {}, wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const check = (name, value) => { if (!value) failures.push(name); };
const hostA = `hub_${'a'.repeat(64)}`, hostB = `hub_${'b'.repeat(64)}`, registrationId = '00000000-0000-4000-8000-000000000001';
// A plain square: the smoke checks behaviour. --smoke-pictures supplies mascots for looking at frames.
const dot = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8Dwn4EIwDiqkL4KAZ4SC/2VmZqKAAAAAElFTkSuQmCC';
const faces = pictures ? JSON.parse(readFileSync(pictures, 'utf8')) : {};
const labels = { approval: '等你批准', question: '等你回答', failed: '出错了', done: '做完了', working: '工作中', allow: '允许一次', allowed: '已允许', deny: '拒绝', open: '打开对话', answer: '去回答', read: '标为已读',
  replyPlaceholder: '回一句…', reply: '回复', send: '发送', all: '查看全部', expand: '展开小岛', hello: '小岛已打开', justNow: '刚开始', minutes: '{0} 分钟', hours: '{0} 小时 {1} 分', more: '还有 {0} 个对话，在 TaroBird 里查看', left: '剩 {0}%', readFirst: '内容较长，请打开对话看完再决定。', actionFailed: '没有成功，请打开对话处理。' };
const row = (id, hostId, avatar, title, botName, state, extra = {}) => ({ hostId, registrationId, conversationId: id, title, botName, hostName: hostId === hostA ? 'macmini' : 'MacBook Air', state, since: Date.now() - 6 * 60_000, avatar, text: '', ...extra });
const work = { fox: row('fox', hostA, 'pastel-fox', '发布说明', 'Codex', 'working', { text: '正在整理更新说明' }), phoenix: row('phoenix', hostA, 'pastel-phoenix', '官网改版', 'Claude Code', 'working', { text: '正在改首页的三张图', since: Date.now() - 12 * 60_000 }),
  bunny: row('bunny', hostA, 'cream-bunny', '调研笔记', 'Kimi', 'working', { text: '正在读第三家的价格页', since: Date.now() - 4 * 60_000 }), whale: row('whale', hostB, 'mini-whale', '发布检查', 'DeepSeek Harness', 'working', { text: '正在检查安装包', since: Date.now() - 2 * 60_000 }) };
const ask = (extra = {}) => ({ ...work.fox, state: 'approval', since: Date.now() - 20_000, text: '更新说明写好了，要推送到 main 吗？', detail: 'git push origin main', requestId: 'request-1', allow: true, deny: true, ...extra });
const done = { ...work.bunny, state: 'done', since: Date.now(), text: '三家的价格整理好了，企业版差得最多。', reply: true };
const hours = value => Date.now() + value * 3_600_000;
const quotas = [{ name: 'Claude Code', label: '7 天', left: 21, resetsAt: hours(90), emptyAt: hours(42), note: '约 周六 15:00 用完' }, { name: 'Codex', label: '7 天', left: 51, resetsAt: hours(65), emptyAt: hours(127), note: '够用到 周日 14:00' }];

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
  const press = async selector => { const at = await page(`(()=>{const r=document.querySelector(${JSON.stringify(selector)})?.getBoundingClientRect();return r&&[r.x+r.width/2-innerWidth/2,r.y+r.height/2]})()`); if (!at) { failures.push(`missing:${selector}`); return; }
    mouse('mouseMove', ...at); await wait(60); mouse('mouseDown', ...at, { button: 'left', clickCount: 1 }); mouse('mouseUp', ...at, { button: 'left', clickCount: 1 }); };
  const views = () => page(`[...document.querySelectorAll('.isl-clip>.v')].filter(n=>!n.inert).map(n=>n.className.replace('v v-','')).join()`), text = () => page(`document.querySelector('.isl-clip>.v:not([inert])')?.innerText??''`);
  const size = () => page(`(()=>{const n=document.querySelector('.isl-clip>.v:not([inert])');return [n.offsetWidth,n.offsetHeight]})()`), within = ([w, h], width, height) => w <= width && h <= height;
  let shot = 0; const capture = async name => { if (!frames) return; mkdirSync(frames, { recursive: true }); writeFileSync(path.join(frames, `${String(++shot).padStart(2, '0')}-${name}.png`), (await window().webContents.capturePage()).toPNG()); };
  const film = async (name, ms) => { if (!frames) return wait(ms); const end = Date.now() + ms; let i = 0; while (Date.now() < end) { await capture(`${name}-${String(i++).padStart(3, '0')}`); await wait(30); } };

  island.start();
  check('off_by_default', island.state().enabled === false && island.menuItems()[0].checked === false);
  await request({ action: 'get' }); await update([work.fox]); await wait(100); check('off_opens_nothing', !window());
  await request({ action: 'set', enabled: true }); check('switch_reported', events.at(-1)?.name === ISLAND_EVENT && events.at(-1).payload.enabled === true && island.menuItems()[0].checked === true && calls.includes('menu-refresh'));
  await update([]); await wait(1300); check('hello', (await views()) === 'pill hello' && window().isVisible()); await capture('hello');
  notes.bounds = window().getBounds(); check('top_edge', notes.bounds.y === place.bounds.y && window().isAlwaysOnTop());
  if (notch?.top) { const at = await page(`(()=>{const r=document.querySelector('.isl-clip').getBoundingClientRect();return [r.y,r.height,r.x+r.width/2-innerWidth/2]})()`); check('floats_around_the_camera', Math.abs(at[0] - notch.top) < 1 && at[1] >= notch.height && Math.abs(at[2]) < 1); }
  await wait(3400); check('hello_leaves', !window().isVisible());
  for (const key of ['pastel-fox', 'pastel-phoenix', 'cream-bunny', 'mini-whale']) { const face = faces[key]; await request({ action: 'avatar', key, src: face?.plain ?? dot, foot: face?.foot ?? .945, round: !face, ...(face ? { eyes: face.eyes, ink: face.ink } : {}) }); }
  const everyone = Object.values(work); await update(everyone, { quotas }); await film('enter', 900); await wait(700);
  check('visible_with_work', window().isVisible()); check('pill', (await views()) === 'pill' && /工作中\s*4/.test(await text())); await capture('pill');
  check('no_focus_taken', owner.isFocused() === before && !window().isFocused()); notes.dock = app.dock?.isVisible?.();
  mouse('mouseMove', 0, 0); await film('list', 900); await wait(900); check('hover_opens_list', (await views()) === 'list' && (await text()).includes('MacBook Air') && (await text()).includes('12 分钟')); notes.list = await size(); check('list_stays_small', within(notes.list, 296, 300 + (notch ? 45 : 0))); await capture('list');
  mouse('mouseMove', 460, 600); await wait(1500); check('leave_folds', (await views()) === 'pill');
  await update([ask(), work.phoenix, work.bunny, work.whale], { quotas }); await film('peek', 700); await wait(900); check('request_stands_out', (await views()) === 'peek' && (await text()).includes('等你批准')); await capture('peek');
  mouse('mouseMove', 0, 14); await film('ask', 800); await wait(900); check('ask_card', (await views()) === 'ask' && (await text()).includes('git push origin main')); notes.ask = await size(); check('card_stays_small', within(notes.ask, notch?.top ? 308 : 304, 132 + (notch ? 45 : 0))); await capture('ask');
  await update([ask(), { ...work.phoenix, text: '换了一步' }, work.bunny, work.whale], { quotas }); await wait(80); check('update_keeps_card', (await views()) === 'ask');
  await press('[data-act=allow]'); await wait(120); const allow = events.at(-1).payload; check('allow_sent', allow.act === 'allow' && allow.requestId === 'request-1' && allow.conversationId === 'fox' && allow.registrationId === registrationId);
  await request({ action: 'result', id: allow.id, ok: true }); await film('allowed', 700); check('tick', true); await capture('allowed'); await wait(900); check('allowed_row_works', (await views()) !== 'ask');
  mouse('mouseMove', 460, 600); await wait(700);
  await update([ask({ requestId: 'request-2' }), work.phoenix]); await wait(1300); mouse('mouseMove', 0, 14); await wait(1100); await press('[data-act=deny]'); await wait(120); const deny = events.at(-1).payload; check('deny_sent', deny.act === 'deny' && deny.requestId === 'request-2');
  await request({ action: 'result', id: deny.id, ok: false }); await wait(300); check('failure_is_shown', (await text()).includes('没有成功')); await capture('failed-action');
  mouse('mouseMove', 460, 600); await wait(1400);
  await update([ask({ requestId: 'request-3', allow: false, detail: 'x'.repeat(200) }), work.phoenix]); await wait(1300); mouse('mouseMove', 0, 14); await wait(1300); check('no_blind_approval', !(await page(`!!document.querySelector('[data-act=allow]')`)) && (await text()).includes('看完再决定')); await capture('read-first');
  const forged = events.length; await page(`window.tarobirdIsland.send({type:'act',id:'forged',act:'allow',hostId:'${hostA}',conversationId:'fox',requestId:'request-3'})`); await wait(120); check('main_refuses_unoffered', events.length === forged);
  mouse('mouseMove', 460, 600); await wait(1200);
  await update([ask({ requestId: 'request-5', detail: 'git tag -a v1.15.0 -m "TaroBird 1.15.0" && git push origin v1.15.0 && gh release create v1.15.0 --title "TaroBird 1.15.0" --notes-file notes.md --verify-tag' }), work.phoenix]); await wait(900); mouse('mouseMove', 0, 14); await wait(1300); check('several_lines_stay_approvable', (await text()).includes('--verify-tag') && await page(`!!document.querySelector('.isl-clip>.v:not([inert]) [data-act=allow]')`)); await capture('several-lines');
  mouse('mouseMove', 460, 600); await wait(1200);
  await update([ask({ requestId: 'request-4', detail: Array.from({ length: 30 }, (_, i) => `echo ${i}`).join('\n') }), work.phoenix]); await wait(900); mouse('mouseMove', 0, 14); await wait(1300); check('unseen_part_not_approvable', (await views()) === 'ask' && !(await page(`!!document.querySelector('.isl-clip>.v:not([inert]) [data-act=allow]')`)) && (await text()).includes('看完再决定')); await capture('too-long');
  mouse('mouseMove', 460, 600); await wait(1200);
  await update([work.phoenix, work.bunny, work.whale]); await wait(1200); await update([done, work.phoenix, work.whale]); await film('done', 1000); await wait(500); check('finished_stands_out', (await views()) === 'peek' && (await text()).includes('做完了')); await capture('done-peek');
  mouse('mouseMove', 0, 14); await wait(1500); check('reply_card', (await views()) === 'reply'); await capture('reply');
  await press('.field input'); await wait(250); check('typing_takes_keyboard', window().isFocused()); for (const char of '好的，谢谢') window().webContents.sendInputEvent({ type: 'char', keyCode: char }); await wait(200); await capture('typing');
  mouse('mouseMove', 460, 600); await wait(900); check('typing_keeps_card', (await views()) === 'reply');
  window().webContents.sendInputEvent({ type: 'keyDown', keyCode: 'Escape' }); window().webContents.sendInputEvent({ type: 'keyUp', keyCode: 'Escape' }); await wait(900); check('escape_folds', (await views()) !== 'reply' && !window().isFocused());
  await page(`document.querySelector('.isl-hit').click()`); await wait(1100); if ((await views()) === 'list') { await press('.item[data-state=done]'); await wait(900); } check('draft_survives', (await page(`document.querySelector('.isl-clip>.v:not([inert]) input')?.value`)) === '好的，谢谢'); await press('.isl-clip>.v:not([inert]) .field input'); await wait(200);
  window().webContents.sendInputEvent({ type: 'keyDown', keyCode: 'Enter' }); window().webContents.sendInputEvent({ type: 'keyUp', keyCode: 'Enter' }); await wait(200); const reply = events.at(-1).payload; check('reply_sent', reply.act === 'reply' && reply.text === '好的，谢谢');
  await request({ action: 'result', id: reply.id, ok: true }); await wait(1500); check('keyboard_returned', !window().isFocused()); check('reply_folds', (await views()) === 'pill');
  mouse('contextMenu', 0, 14); mouse('mouseMove', 0, 14); await wait(60); mouse('mouseDown', 0, 14, { button: 'right', clickCount: 1 }); mouse('mouseUp', 0, 14, { button: 'right', clickCount: 1 }); await wait(200);
  const menu = menus.at(-1); check('right_click_menu', calls.includes('popup') && menu?.at(-1)?.type === 'checkbox' && menu.at(-1).checked === true);
  mouse('mouseMove', 460, 600); await wait(1500);
  // cost while Bots work and nobody looks
  app.getAppMetrics(); await wait(5000); const metrics = app.getAppMetrics(); notes.cpu = Object.fromEntries(metrics.map(item => [`${item.type}${item.serviceName ? `:${item.serviceName}` : ''}:${item.pid === window().webContents.getOSProcessId() ? 'island' : item.pid}`, Number(item.cpu.percentCPUUsage.toFixed(2))]));
  menu.at(-1).click(); await wait(1800); check('menu_turns_off', !window() && island.state().enabled === false && events.at(-1).payload.enabled === false && JSON.parse(readFileSync(path.join(profile, 'desktop-island.json'), 'utf8')).enabled === false);
  const again = new DesktopIsland({ electron, root: '', preload: '', profile }); check('remembers_off', again.enabled === false);
  island.dispose(); owner.destroy();
}
// The person's own pointer must neither steer the check nor be blocked by it.
app.on('browser-window-created', (_event, w) => { const set = w.setIgnoreMouseEvents.bind(w); w.setIgnoreMouseEvents = () => set(true);
  // macOS reports that pointer as gone from the window at any time; here only the sent input counts.
  w.webContents.on('dom-ready', () => { void w.webContents.executeJavaScript(`addEventListener('mouseleave', event => event.stopPropagation(), true)`); }); });
app.on('window-all-closed', () => {});
app.whenReady().then(run).catch(error => failures.push(`crash:${error?.stack ?? error}`)).then(() => { writeFileSync(result, JSON.stringify({ failures, notes }, null, 1)); app.exit(failures.length ? 1 : 0); });
