import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { DesktopIsland, ISLAND_COMMAND, islandAsset, islandPlace } from '../island.mjs';
import { ISLAND_CSP, ISLAND_FROM_PAGE, ISLAND_TO_PAGE } from '../island-contract.mjs';
import { applySettled, cardFor, FRESH_MS, listLayout, openView, orderRows, pillSummary, quotaCountdown, restView, rowKey, rowSignature, SETTLED_MS } from '../island-model.mjs';
import { validateViewRequest } from '../contract.mjs';

const hostId = `hub_${'a'.repeat(64)}`, registrationId = '00000000-0000-4000-8000-000000000001';
const row = (conversationId, state = 'working', extra = {}) => ({ hostId, registrationId, conversationId, title: conversationId, botName: 'Codex', hostName: 'macmini', state, since: 1000, avatar: 'preset:fox', text: '', ...extra });
const approval = (extra = {}) => row('c1', 'approval', { requestId: 'r1', allow: true, deny: true, detail: 'git push', ...extra });
const tick = () => new Promise(resolve => setImmediate(resolve));

async function fixture(t, { platform = 'darwin', saved } = {}) {
  const parent = path.join(tmpdir(), 'tarobot-electron-tests.noindex'); await mkdir(parent, { recursive: true });
  const profile = await mkdtemp(path.join(parent, 'island-')); t.after(() => rm(profile, { recursive: true, force: true }));
  if (saved !== undefined) await writeFile(path.join(profile, 'desktop-island.json'), saved);
  const windows = [], events = [], calls = [], menus = [];
  class BrowserWindow {
    constructor(options) {
      windows.push(this); this.options = options; this.sent = []; this.shown = false; this.gone = false; this.log = []; this.heights = [];
      const contents = this.webContents = Object.assign(new EventEmitter(), { mainFrame: {}, ipc: new EventEmitter(), setWindowOpenHandler: handler => { this.openHandler = handler; }, send: (channel, message) => { assert.equal(channel, ISLAND_TO_PAGE); this.sent.push(message); } });
      this.page = message => contents.ipc.emit(ISLAND_FROM_PAGE, { senderFrame: contents.mainFrame }, message);
    }
    isDestroyed() { return this.gone; } destroy() { this.gone = true; this.shown = false; } isVisible() { return this.shown; } showInactive() { this.shown = true; } hide() { this.shown = false; }
    setAlwaysOnTop(...value) { this.level = value; } setVisibleOnAllWorkspaces(...value) { this.spaces = value; } setIgnoreMouseEvents(value) { this.through = value; } setBounds(value) { this.bounds = value; this.heights.push(value.height); }
    setFocusable(value) { this.log.push(['focusable', value]); } focus() { this.log.push(['focus']); } blur() { this.log.push(['blur']); } async loadURL(url) { this.url = url; }
  }
  const session = { fromPartition: () => ({ webRequest: { onBeforeRequest() {} }, protocol: { handle() {} }, setPermissionRequestHandler() {}, setPermissionCheckHandler() {} }) };
  const powerMonitor = new EventEmitter(), screen = Object.assign(new EventEmitter(), { getPrimaryDisplay: () => ({ internal: false, bounds: { x: 0, y: 0, width: 1920, height: 1080 }, workArea: { x: 0, y: 30, width: 1920, height: 1050 } }) });
  const electron = { app: { getLocale: () => 'en-US' }, BrowserWindow, session, powerMonitor, screen, Menu: { buildFromTemplate: items => { menus.push(items); return { popup: () => calls.push('popup') }; } } };
  const island = new DesktopIsland({ electron, root: profile, preload: '/preload.cjs', profile, platform, reveal: async () => { calls.push('reveal'); }, changed: () => calls.push('changed') });
  island.start(); t.after(() => island.dispose());
  let alive = true; const document = {}, source = { window: document, active: () => alive, emit: (name, payload) => events.push([name, payload]) };
  const request = (args, from = source) => island.request(args, from);
  const update = (rows, extra = {}) => request({ action: 'update', rows, more: 0, quotas: [], labels: { open: 'Open' }, motion: true, lang: 'en', ...extra });
  return { island, profile, windows, events, calls, menus, request, update, document, powerMonitor, retireSource: () => { alive = false; } };
}
const on = async (t, rows = [row('c1')]) => { const f = await fixture(t); await f.request({ action: 'set', enabled: true }); await f.update(rows); f.windows[0].page({ type: 'ready' }); return f; };

test('a new Mac stays idle without a greeting or writing a preference until the user makes a choice', async t => {
  const f = await fixture(t);
  assert.deepEqual(await f.request({ action: 'get' }), { supported: true, enabled: true });
  await f.update([]); assert.equal(f.windows.length, 0);
  await f.update([row('c1')]); f.windows[0].page({ type: 'ready' });
  assert.equal(f.windows[0].shown, true);
  assert.equal(f.windows[0].sent.at(-1).hello, false);
  assert.deepEqual(await readdir(f.profile), []);
});
test('the macOS menu switch saves the off choice across launches and reports subsequent changes', async t => {
  const f = await fixture(t);
  const restart = () => new DesktopIsland({ electron: f.island.electron, profile: f.profile, platform: 'darwin' });
  const item = f.island.menuItems()[0]; assert.deepEqual([item.type, item.checked, item.label], ['checkbox', true, 'Show island at top of screen']);
  const changed = new Promise(resolve => { f.island.changed = resolve; });
  await f.request({ action: 'get' }); item.click(); await changed;
  assert.deepEqual(f.events.at(-1), ['desktop-island', { type: 'enabled', enabled: false }]);
  assert.equal(f.island.menuItems()[0].checked, false);
  assert.deepEqual(JSON.parse(await readFile(f.island.file, 'utf8')), { version: 1, enabled: false });
  assert.deepEqual(await readdir(f.profile), ['desktop-island.json'], 'no temporary file stays behind');
  assert.equal(restart().enabled, false);
  await f.update([row('c1')]); assert.equal(f.windows.length, 0, 'nothing opens while it is off');
  assert.deepEqual(await f.request({ action: 'set', enabled: true }), { supported: true, enabled: true });
  assert.deepEqual(f.events.at(-1)[1], { type: 'enabled', enabled: true });
  assert.equal(restart().enabled, true);
});
test('a damaged or unreadable macOS preference stays off without being overwritten', async t => {
  const f = await fixture(t);
  const read = () => new DesktopIsland({ electron: f.island.electron, profile: f.profile, platform: 'darwin' }).enabled;
  for (const saved of ['', 'null', '{}', '{"version":1,"enabled":"true"}', '{"version":2,"enabled":true}', '{"enabled":true}']) {
    await writeFile(f.island.file, saved);
    assert.equal(read(), false);
    assert.equal(await readFile(f.island.file, 'utf8'), saved);
  }
  await rm(f.island.file); await mkdir(f.island.file);
  assert.equal(read(), false);
});
test('a saved choice is read at start; damaged settings mean off; other systems have no island', async t => {
  assert.equal((await fixture(t, { saved: '{"version":1,"enabled":true}' })).island.enabled, true);
  assert.equal((await fixture(t, { saved: '{"enabled":' })).island.enabled, false);
  const f = await fixture(t, { platform: 'linux', saved: '{"version":1,"enabled":true}' });
  assert.deepEqual(await f.request({ action: 'get' }), { supported: false, enabled: false }); assert.deepEqual(f.island.menuItems(), []);
  await assert.rejects(f.request({ action: 'set', enabled: true }), /unavailable/);
});
test('Windows defaults on only for a missing file and remembers the menu choice across launches', async t => {
  const f = await fixture(t, { platform: 'win32' });
  assert.deepEqual(await f.request({ action: 'get' }), { supported: true, enabled: true });
  assert.deepEqual(await readdir(f.profile), []);
  await f.update([]); assert.equal(f.windows.length, 0, 'no greeting at startup');
  const restart = () => new DesktopIsland({ electron: f.island.electron, profile: f.profile, platform: 'win32' });
  assert.equal(f.island.menuItems()[0].checked, true);
  const changed = new Promise(resolve => { f.island.changed = resolve; });
  f.island.menuItems()[0].click();
  await changed;
  assert.equal(restart().enabled, false);
  assert.deepEqual(f.events, [['desktop-island', { type: 'enabled', enabled: false }]]);
  await f.request({ action: 'set', enabled: true });
  assert.equal(restart().enabled, true);
  for (const saved of ['{"enabled":', 'null', '{}', '{"version":1,"enabled":"true"}', '{"version":2,"enabled":true}']) {
    await writeFile(f.island.file, saved);
    assert.equal(restart().enabled, false);
    assert.equal(await readFile(f.island.file, 'utf8'), saved);
  }
  await rm(f.island.file); await mkdir(f.island.file);
  assert.equal(restart().enabled, false, 'a read error is not a missing file');
});
test('Windows follows the primary work area in DIP, without Mac camera or panel behavior', async t => {
  const f = await fixture(t, { platform: 'win32' }), { screen } = f.island.electron;
  await f.update([row('c1')]);
  const [w] = f.windows;
  w.page({ type: 'ready' });
  assert.equal(w.options.x, 480); assert.equal(w.options.y, 30);
  assert.deepEqual(w.bounds, { x: 480, y: 30, width: 960, height: 620 });
  assert.equal(w.options.type, undefined); assert.equal(w.spaces, undefined);
  assert.equal(w.options.focusable, false); assert.equal(w.options.skipTaskbar, true);
  assert.ok(w.shown && w.through);
  w.page({ type: 'hit', on: true }); assert.equal(w.through, false);
  w.page({ type: 'hit', on: false }); assert.equal(w.through, true);
  let display = { internal: true, scaleFactor: 1.5, bounds: { x: -1440, y: -200, width: 1440, height: 960 },
    workArea: { x: -1400, y: -152, width: 1400, height: 912 } };
  screen.getPrimaryDisplay = () => display;
  screen.emit('display-metrics-changed');
  assert.deepEqual(w.bounds, { x: -1180, y: -152, width: 960, height: 620 });
  assert.deepEqual(w.sent.at(-1), { type: 'place', notch: null });
  display = { bounds: { x: 0, y: 0, width: 800, height: 600 }, workArea: { x: 0, y: 52, width: 800, height: 548 } };
  screen.emit('display-removed');
  assert.deepEqual(w.bounds, display.workArea);
  assert.deepEqual(w.log, []);
});
test('Windows gets a size change every time the panel comes back, or no press would reach it', async t => {
  const back = async platform => {
    const f = await fixture(t, { platform }); await f.update([row('c1')]); const w = f.windows[0]; w.page({ type: 'ready' });
    await f.update([]); w.page({ type: 'idle', seq: w.sent.at(-1).seq }); assert.equal(w.shown, false);
    w.heights = []; await f.update([row('c1', 'done')]); assert.equal(w.shown, true); assert.equal(f.windows.length, 1);
    const sizes = w.heights;
    w.heights = []; await f.update([row('c1', 'done', { text: 'more' })]); assert.deepEqual(w.heights, [], 'a visible panel is left alone');
    return { sizes, height: w.options.height, bounds: w.bounds };
  };
  const win = await back('win32'); assert.deepEqual(win.sizes, [win.height - 1, win.height]); assert.equal(win.bounds.height, win.height);
  assert.deepEqual((await back('darwin')).sizes, []);
});
test('only the App document may use the command, and malformed input is refused', async t => {
  assert.throws(() => validateViewRequest({ command: ISLAND_COMMAND, args: { action: 'get' } }), /controller/);
  assert.doesNotThrow(() => validateViewRequest({ command: ISLAND_COMMAND, args: { action: 'get' } }, { controller: true }));
  const f = await on(t);
  for (const rows of [[row('c1'), row('c1')], [row('../x')], [row('c1', 'other')], [{ ...row('c1'), html: '<b>' }], Array.from({ length: 25 }, (_, i) => row(`c${i}`))]) await assert.rejects(f.update(rows), /invalid_desktop_args/);
  for (const src of ['https://example.com/a.png', 'data:image/svg+xml;base64,AA==', 'data:text/html;base64,AA==']) await assert.rejects(f.request({ action: 'avatar', key: 'a', src, foot: 1, round: false }), /invalid_desktop_args/);
});
test('the window never takes focus, stays click-through, and gives the keyboard back', async t => {
  const f = await on(t), w = f.windows[0];
  assert.equal(w.options.type, 'panel'); assert.equal(w.options.focusable, false); assert.equal(w.options.enableLargerThanScreen, true); assert.equal(w.options.webPreferences.sandbox, true);
  assert.equal(w.spaces[1].skipTransformProcessType, true, 'the Dock icon stays'); assert.equal(w.through, true); assert.equal(w.shown, true); assert.deepEqual(w.openHandler(), { action: 'deny' });
  w.page({ type: 'hit', on: true }); assert.equal(w.through, false); w.page({ type: 'hit', on: false }); assert.equal(w.through, true);
  w.page({ type: 'typing', on: true }); w.page({ type: 'typing', on: false }); assert.deepEqual(w.log, [['focusable', true], ['focus'], ['blur'], ['focusable', false]]);
  f.powerMonitor.emit('lock-screen'); assert.equal(w.shown, false); await f.update([approval()]); assert.equal(w.shown, false, 'nothing shows on a locked screen');
  f.powerMonitor.emit('resume'); assert.equal(w.sent.at(-1).type, 'clock'); assert.equal(w.shown, false);
  f.powerMonitor.emit('unlock-screen'); assert.equal(w.shown, true); const seq = () => w.sent.findLast(item => item.type === 'state').seq, old = seq();
  await f.update([]); await f.update([row('c1')]); w.page({ type: 'idle', seq: old }); w.page({ type: 'idle', seq: old + 1 }); assert.equal(w.shown, true, 'rows outrank a late idle report');
  await f.update([]); w.page({ type: 'idle', seq: seq() }); assert.equal(w.shown, false);
});
test('the greeting survives a page that reports itself empty before it has read anything', async t => {
  const f = await fixture(t, { saved: '{"version":1,"enabled":false}' }); await f.request({ action: 'set', enabled: true }); await f.update([]); const w = f.windows[0]; w.page({ type: 'ready' });
  assert.equal(w.sent.at(-1).hello, true); w.page({ type: 'idle', seq: 0 }); assert.equal(w.shown, true); w.page({ type: 'idle', seq: w.sent.at(-1).seq }); assert.equal(w.shown, false);
});
test('a press reaches the App only for what the shown row offers', async t => {
  const f = await on(t, [approval()]), w = f.windows[0]; f.events.length = 0; let n = 0;
  const act = (act, extra = {}) => { const id = `i${++n}`; w.page({ type: 'act', id, act, hostId, conversationId: 'c1', ...extra }); return w.sent.find(item => item.type === 'result' && item.id === id); };
  for (const [name, extra] of [['allow', {}], ['allow', { requestId: 'r0' }], ['reply', { text: 'hi' }], ['read', {}], ['allow', { requestId: 'r1', conversationId: 'c2' }]]) assert.equal(act(name, extra).ok, false, name);
  assert.deepEqual(f.events, []);
  assert.equal(act('allow', { requestId: 'r1' }), undefined, 'the App answers, not the main process');
  assert.deepEqual(f.events, [['desktop-island', { type: 'action', id: `i${n}`, act: 'allow', hostId, registrationId, conversationId: 'c1', requestId: 'r1' }]]);
  await f.request({ action: 'result', id: `i${n}`, ok: true }); assert.deepEqual(w.sent.at(-1), { type: 'result', id: `i${n}`, ok: true });
  await f.update([approval({ allow: false })]); assert.equal(act('allow', { requestId: 'r1' }).ok, false);
  assert.equal(act('open').ok, true); await tick(); assert.ok(f.calls.includes('reveal')); assert.deepEqual(f.events.at(-1), ['tray-conversation', { hostId, registrationId, conversationId: 'c1' }]);
  const before = f.events.length; w.webContents.ipc.emit(ISLAND_FROM_PAGE, { senderFrame: {} }, { type: 'act', id: 'x', act: 'open', hostId, conversationId: 'c1' }); await tick(); assert.equal(f.events.length, before, 'only the island frame is heard');
  f.retireSource(); assert.equal(act('allow', { requestId: 'r1' }).ok, false);
});
test('a closed or reloaded App document leaves no stale rows', async t => {
  const f = await on(t, [approval()]), w = f.windows[0];
  f.island.retire({}); assert.equal(w.sent.at(-1).rows.length, 1); f.island.retire(f.document); assert.deepEqual(w.sent.at(-1).rows, []);
});
test('the right-click menu carries the same switch', async t => {
  const f = await on(t); f.windows[0].page({ type: 'menu' });
  assert.ok(f.calls.includes('popup')); assert.deepEqual(f.menus[0].map(item => item.label ?? item.type), ['Open TaroBird', 'separator', 'Show island at top of screen']); assert.equal(f.menus[0][2].checked, true);
});
test('a page that keeps crashing stops coming back until it is switched on again', async t => {
  const f = await on(t);
  for (let i = 0; i < 5; i++) { f.windows.at(-1).webContents.emit('render-process-gone'); await f.update([row('c1')]); }
  assert.equal(f.windows.length, 3); assert.ok(f.windows.every(w => w.gone));
  await f.request({ action: 'set', enabled: false }); await f.request({ action: 'set', enabled: true }); await f.update([row('c1')]); assert.equal(f.windows.length, 4);
});
test('the island origin serves three files and no script from anywhere else', async t => {
  const f = await fixture(t); await writeFile(path.join(f.profile, 'island.html'), 'page'); await writeFile(path.join(f.profile, 'secret.txt'), 'no');
  const serve = islandAsset(f.profile), page = await serve({ url: 'tarobot-island://island/island.html' });
  assert.equal(await page.text(), 'page'); assert.equal(page.headers.get('content-security-policy'), ISLAND_CSP); assert.match(ISLAND_CSP, /default-src 'none'/);
  for (const url of ['tarobot-island://island/secret.txt', 'tarobot-island://island/../secret.txt', 'tarobot-island://other/island.html', 'tarobot-island://island/island.html?x=1', 'tarobot://island/island.html']) assert.equal((await serve({ url })).status, 404, url);
});
test('text flows around the notch on every notched Mac and the shape wraps a real Dynamic Island', () => {
  const macPlace = display => islandPlace(display, 'darwin');
  const display = (width, height, internal = true, bar = 33) => ({ internal, bounds: { x: 0, y: 0, width, height }, workArea: { x: 0, y: bar, width, height: height - bar } });
  // Panel pixels, the widths macOS offers, and the width of the cutout where one was measured.
  for (const [w, h, cutout, modes] of [[3024, 1964, 370, [1024, 1147, 1352, 1512, 1800]], [3456, 2234, 370, [1168, 1312, 1496, 1728, 2056]], [2560, 1664, 0, [1024, 1280, 1470, 1710]], [2880, 1864, 0, [1280, 1440, 1710, 1920]]]) for (const width of modes) {
    const { bounds, notch } = macPlace(display(width, Math.round(width * h / w)));
    assert.equal(bounds.y, 0, `${width}`); assert.equal(notch.height, 33); assert.equal(notch.top, 0); assert.ok(notch.width >= cutout * width / w, `${width}: ${notch.width}`);
  }
  assert.equal(macPlace(display(1728, 1117, true, 0)).notch.height, 43);
  for (const [w, h, modes] of [[3024, 1986, [1147, 1352, 1512, 1800]], [3472, 2266, [1168, 1496, 1736, 2056]]]) for (const width of modes) {
    // The menu bar grows and shrinks with the scaled mode, and Apple's island (52 x 28, 7 from the edge of a 40 high bar) with it.
    const height = Math.round(width * h / w), real = Math.round(40 * width / (w / 2));
    for (const bar of [real, 0]) {
      const { bounds, notch } = macPlace(display(width, height, true, bar)), k = (bar || height * .0385) / 40;
      assert.equal(bounds.y, 0, `${width}`); assert.ok(notch.top > 0 && notch.top <= 7 * k + .5 && notch.top + notch.height >= 35 * k - .5, `${width}: ${notch.top}+${notch.height}`);
      assert.ok(notch.width >= 52 * k + 4 && notch.top + notch.height <= 40 * k + 1, `${width}: ${notch.width}`);
    }
  }
  // No cutout: MacBook Neo, M1 Air, iMac, external screens and modes that stop below the camera.
  for (const other of [display(1204, 753), display(1440, 900), display(2240, 1260), display(1920, 1080, false), display(1512, 982, false), display(1512, 945), display(1728, 1080), display(1470, 918)]) { const place = macPlace(other); assert.equal(place.notch, null); assert.equal(place.bounds.y, 0); }
  assert.deepEqual(macPlace({ ...display(1920, 1080, false), bounds: { x: -1920, y: 200, width: 1920, height: 1080 } }).bounds, { x: -1440, y: 200, width: 960, height: 620 });
});

test('whoever needs you comes first; the tab shows them until answered and a finished reply for a moment', () => {
  const rows = [row('w'), row('d', 'done', { since: 5 }), row('f', 'failed'), row('q', 'question', { since: 9 }), row('a', 'approval', { since: 3 })];
  assert.deepEqual(orderRows(rows).map(item => item.conversationId), ['a', 'q', 'f', 'd', 'w']);
  assert.deepEqual(restView(rows, new Map(), 0), { view: 'peek', key: rowKey(rows[4]) });
  const calm = [rows[0], rows[1]], fresh = new Map([[rowKey(rows[1]), FRESH_MS]]);
  assert.equal(restView(calm, fresh, FRESH_MS - 1).view, 'peek'); assert.equal(restView(calm, fresh, FRESH_MS).view, 'pill'); assert.equal(restView([], fresh, 0).view, 'none');
  assert.deepEqual(openView(rows, { view: 'peek', key: rowKey(rows[4]) }), { view: 'ask', key: rowKey(rows[4]) }); assert.equal(openView(rows, { view: 'pill' }).view, 'list'); assert.equal(cardFor(rows[1]), 'reply');
  assert.deepEqual([pillSummary(rows), pillSummary([rows[1]]), pillSummary([rows[2]])], [{ label: 'working', count: 3 }, { label: 'done', count: 1 }, { label: 'failed', count: 1 }]);
});
test('a decision covers one request for a short time and never the next one', () => {
  const first = approval(), settled = () => new Map([[rowKey(first), { signature: rowSignature(first), as: 'working', since: 0 }]]);
  const shown = applySettled([first], settled(), 1000)[0]; assert.deepEqual([shown.state, shown.allow, shown.detail], ['working', undefined, undefined]);
  assert.equal(applySettled([approval({ requestId: 'r2' })], settled(), 1000)[0].state, 'approval'); assert.equal(applySettled([first], settled(), SETTLED_MS + 1)[0].state, 'approval', 'a lost answer brings the request back');
  assert.equal(rowSignature(row('d', 'done', { requestId: 'm1', since: 1 })), rowSignature(row('d', 'done', { requestId: 'm1', since: 2 })), 'a corrected clock is not a new reply');
});
test('a long list says how many conversations it leaves out', () => {
  const layout = listLayout(Array.from({ length: 20 }, (_, i) => row(`c${i}`)), 2, 3), shown = layout.groups.flatMap(group => group.rows).length;
  assert.ok(shown >= 5 && shown < 20); assert.equal(layout.more, 20 - shown + 3);
});

test('the open island counts down from the deadline and never guesses a new period', () => {
  const labels = { resetDay: 'one day', resetDays: '{0}d', resetHours: '{0}h', resetMinutes: '{0}m' };
  const reset = 1_800_000_000_000, minute = 60_000, hour = 60 * minute;
  const left = ms => quotaCountdown(reset, reset - ms, labels);
  assert.equal(left(48 * hour), '2d');
  assert.equal(left(24 * hour), 'one day');
  assert.equal(left(18 * hour), '18h');
  assert.equal(left(hour), '1h');
  assert.equal(left(45 * minute), '45m');
  assert.equal(left(1), '1m');
  assert.equal(left(0), '');
  assert.equal(left(-minute), '');
  assert.equal(quotaCountdown(NaN, reset, labels), '');
});
