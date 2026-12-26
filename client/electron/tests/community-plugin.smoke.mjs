// Run after both builds, with explicit physical .noindex directories.
// Exercise the real marketplace, preload, two windows and guest. No helper,
// account, system clipboard, network endpoint or signed artifact required.
import { _electron, expect } from '@playwright/test';
import { build } from 'esbuild';
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { copyFile, mkdir, mkdtemp, readFile, readdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { desktopMainBundleOptions } from '../../scripts/electron-package.mjs';
import { buildPreload } from '../../scripts/electron-preload.mjs';
import { electronRuntime } from '../../scripts/electron-runtime.mjs';
import { helperEnvironment } from '../helper-rpc.mjs';
import { isolatedRoot } from '../isolation.mjs';

const args = process.argv.slice(2);
if (args.length !== 4 || args[0] !== '--lab' || args[2] !== '--cache-root') throw new Error('pass --lab and --cache-root');
const client = fileURLToPath(new URL('../../', import.meta.url));
const run = await mkdtemp(path.join(await isolatedRoot(args[1]), 'community-'));
const assets = path.join(run, 'assets');
await mkdir(assets);
const sample = path.join(run, 'counter.tarobird-plugin');
execFileSync(process.execPath, ['scripts/pack-local-plugin.mjs', 'pack', '--manifest', 'docs/client/community-counter/manifest.json',
  '--bundle', 'docs/client/community-counter/index.html', '--out', sample], { cwd: path.dirname(path.resolve(client)) });
const pkg = JSON.parse(await readFile(sample, 'utf8'));
pkg.manifest.version = '1.1.0';
pkg.bundleHtml += '<!-- updated -->';
pkg.manifest.artifact = { sizeBytes: Buffer.byteLength(pkg.bundleHtml), sha256: createHash('sha256').update(pkg.bundleHtml).digest('hex') };
pkg.manifest.capabilities.push('network.domains', 'bot.bridge', 'runtime.wasm');
pkg.manifest.domains = ['api.example.org', 'example.org'];
const upgrade = path.join(run, 'upgrade.tarobird-plugin');
await writeFile(upgrade, JSON.stringify(pkg));
const css = (await readdir(path.join(client, 'dist/assets'))).find(name => /^index-.*\.css$/.test(name));
await copyFile(path.join(client, 'dist/assets', css), path.join(assets, 'app.css'));
await copyFile(path.join(client, 'dist/community-sandbox.html'), path.join(assets, 'community-sandbox.html'));
await writeFile(path.join(assets, 'index.html'), '<!doctype html><meta charset="utf-8"><link rel="stylesheet" href="/app.css"><link rel="stylesheet" href="/market.css"><div id="root"></div><script type="module" src="/market.js"></script>');
await buildPreload(path.join(run, 'preload'));
const main = path.join(run, 'main.mjs');
await build({ ...desktopMainBundleOptions, outfile: main, stdin: { resolveDir: client, contents: `
  import { app, protocol, ipcMain } from 'electron';
  import { randomUUID } from 'node:crypto';
  import { createDesktopWindow } from './electron/window.mjs';
  import { installNativeIPC } from './electron/native-owner.mjs';
  import { developmentPaths } from './electron/isolation.mjs';
  import { SCHEMES } from './electron/assets.mjs';
  app.enableSandbox();
  protocol.registerSchemesAsPrivileged(SCHEMES);
  app.commandLine.appendSwitch('disable-background-networking');
  app.commandLine.appendSwitch('use-mock-keychain');
  const root = ${JSON.stringify(run)}, paths = await developmentPaths(root);
  app.setName('TaroBird Community Acceptance');
  app.setPath('userData', paths.profile);
  app.setPath('sessionData', paths.cache);
  const owners = new Map();
  installNativeIPC(ipcMain, owners);
  // This run's private on-disk partition survives an actual process restart.
  const partition = 'persist:community-acceptance';
  globalThis.openMarket = async () => {
    const win = await createDesktopWindow({ assets: root + '/assets', preload: root + '/preload/preload.cjs', partition, owners,
      nativePlugins: { snapshot: () => ({ supported: false, plugins: [] }) },
      nativeConfig: { ...paths, executable: root + '/unused', keyringService: 'com.tarobot.client.device.test-' + randomUUID() } });
    win.setContentSize(1160, 790);
  };
  app.whenReady().then(globalThis.openMarket).catch(error => { console.error(error); app.exit(1); });
  app.on('before-quit', () => { for (const owner of owners.values()) owner.dispose(); });
` } });
await build({ bundle: true, format: 'esm', platform: 'browser', target: 'chrome140', jsx: 'automatic',
  define: { 'import.meta.env.DEV': 'false', 'import.meta.env.PROD': 'true', 'process.env.NODE_ENV': '"production"' },
  loader: { '.svg': 'dataurl', '.png': 'dataurl', '.woff2': 'dataurl' },
  outfile: path.join(assets, 'market.js'), stdin: { resolveDir: client, loader: 'tsx', contents: `
  import { createRoot } from 'react-dom/client';
  import { useState, useSyncExternalStore } from 'react';
  import { PluginsView } from './src/PluginsPanel.tsx';
  import { DesktopPluginPanel } from './src/DesktopPluginPanel.tsx';
  import { getPluginRegistry, DEVICE_PLUGIN_SCOPE } from './src/plugin-registry.ts';
  import { setLocale } from './src/i18n.ts';
  const registry = getPluginRegistry(DEVICE_PLUGIN_SCOPE);
  setLocale('zh');
  window.registry = registry;
  // Deliberately no transport. The only recipient is this in-memory array.
  window.inbox = [];
  const connection = {
    state: { status: 'online', user: { id: 'me' }, bots: [{ id: 'demo', name: '测试助手', online: true }] },
    cache: {
      conversations: async () => [{ id: 'chat', ownerId: 'me', title: '模拟收件箱', type: 'direct', botIds: ['demo'] }],
      messages: async () => [],
    },
    subscribe: () => () => {}, subscribeConversationHistory: () => () => {},
    send: async message => { window.inbox.push(message); },
  };
  function Market() {
    const [panel, select] = useState(null);
    useSyncExternalStore(registry.subscribe, registry.getSnapshot);
    const close = () => select(null);
    return <div style={{display:'flex',height:'100vh',padding:40}}>
      <div style={{flex:1,minWidth:0,overflow:'auto'}}><PluginsView platform="desktop" registry={registry}
        onOpenContribution={id => select(registry.getPlugin(id))}/></div>
      {panel && registry.isCommunityActive(panel) && <aside style={{width:320}}>
        <DesktopPluginPanel plugin={panel} registry={registry} connection={connection} conversationId="chat" label="Counter" pluginAgentVisible closePanel={close} hidePanel={close}/>
      </aside>}
    </div>;
  }
  createRoot(document.querySelector('#root')).render(<Market/>);
` } });
const executablePath = await electronRuntime(args[3]);
const launch = () => _electron.launch({ args: [main, '--lang=zh-CN'], executablePath, env: helperEnvironment() });
async function singleBundle(page, stage) {
  const read = () => page.evaluate(async id => {
    const request = req => new Promise((resolve, reject) => {
      req.onsuccess = () => resolve(req.result);
      req.onerror = () => reject(req.error);
    });
    const db = await request(indexedDB.open('tarobird.plugin.store.v1'));
    try {
      const record = window.registry.getPlugin(id);
      const scope = window.registry.dataScopeFor(record);
      const expected = [scope, id, record.communityApproval].join(String.fromCharCode(0));
      const store = db.transaction('bundles').objectStore('bundles');
      const [keys, html] = await Promise.all([request(store.getAllKeys()), request(store.get(expected))]);
      return { count: keys.length, current: keys.includes(expected) && !!html && html === record.bundleHtml,
        hash: record.communityApproval, version: record.manifest.version };
    } finally { db.close(); }
  }, pkg.manifest.id);
  await expect.poll(read).toMatchObject({ count: 1, current: true });
  const { hash, version } = await read();
  console.log(stage, version, hash.slice(0, 12), '1 matching HTML');
  return hash;
}
const app = await launch();
let winner;
try {
  const page = await app.firstWindow();
  page.setDefaultTimeout(6500);
  const capture = name => page.screenshot({ path: path.join(run, name + '.png'), scale: 'css' });
  console.log('Evidence', run);
  const button = (p, name) => p.getByRole('button', { name, exact: true });
  const input = page.locator('input[accept*="tarobird-plugin"]');
  const toggle = p => p.getByRole('checkbox', { name: '允许第三方插件' });
  const enable = async p => { await toggle(p).click(); await button(p, '已知晓，开启第三方插件').click(); };
  const guest = page.frameLocator('iframe.plugin-sandbox-frame').frameLocator('iframe');
  const open = async () => { await button(page, '打开').first().click(); await expect(guest.locator('#plus')).toBeEnabled(); };
  const check = text => page.locator('label.community-grant').filter({ hasText: text }).locator('input').check();
  await input.setInputFiles(sample);
  await expect(page.locator('.plugins-warning-card')).toBeVisible();
  await expect(page.locator('.plugins-feedback.is-error')).toHaveCount(0);
  await expect(page.locator('.plugins-warning-card')).toContainText('手动打开插件会沿用原授权，包括联网权限');
  await capture('risk');
  await button(page, '保持关闭').click();
  await enable(page);
  await input.setInputFiles(sample);
  await expect(page.locator('.community-grant input')).toHaveCount(4);
  await expect(page.locator('.community-grant input:checked')).toHaveCount(0);
  await check('存储'); await check('剪贴板');
  await button(page, '确认并安装').click();
  await open();
  const original = await singleBundle(page, 'install');
  expect(await guest.locator('body').evaluate(() => [self.origin, typeof window.tarobotDesktop, typeof RTCPeerConnection]))
    .toEqual(['null', 'undefined', 'undefined']);
  await guest.locator('#plus').click();
  await expect(guest.locator('output')).toHaveText('1');
  await guest.locator('#save').click();
  await expect(guest.locator('[role=status]')).toHaveText('capability_denied');
  await page.reload();
  await expect(toggle(page)).toBeChecked();
  await expect(page.locator('iframe')).toHaveCount(0);
  await page.getByRole('tab', { name: /已安装/ }).click();
  await open();
  await expect(guest.locator('output')).toHaveText('1');
  const manage = () => button(page, '管理权限').click();
  for (const allowed of [true, false]) {
    await manage();
    await page.locator('label.community-grant').filter({ hasText: '主题' }).locator('input').setChecked(allowed);
    await button(page, '保存权限').click();
    await expect(page.locator('iframe')).toHaveCount(0);
    await open();
    expect((await singleBundle(page, 'theme=' + allowed)) === original).toBe(!allowed);
  }
  await input.setInputFiles(upgrade);
  await expect(page.locator('.community-grant b')).toHaveCount(4);
  await expect(page.locator('.community-file-details code').first()).toBeHidden();
  await expect(page.locator('.community-grant input:checked')).toHaveCount(2);
  await check(/^api\.example\.org/);
  await button(page, '确认并更新').click();
  await expect(page.locator('iframe')).toHaveCount(0);
  await open();
  expect(await singleBundle(page, 'upgrade')).not.toBe(original);
  const wasm = () => guest.locator('body').evaluate(async () =>
    WebAssembly.compile(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])).then(() => true, () => false));
  const bot = (id, attachment = false) => guest.locator('body').evaluate((_, { id, attachment }) => {
    parent.postMessage({ protocol: 'tarobird.plugin.v1', id, method: 'bot.turn.send', conversationId: 'chat', botId: 'demo',
      prompt: '请总结附件，列出重点。' + '这是供演示使用的模拟请求。'.repeat(28) + '最后一行',
      attachments: attachment ? [{ filename: 'demo.txt', mime: 'text/plain', content: new Uint8Array([65]) }] : [] }, '*');
  }, { id, attachment });
  expect(await wasm()).toBe(false);
  await bot('blocked');
  await expect(guest.locator('[role=status]')).toHaveText('capability_denied');
  await manage();
  await check('WebAssembly');
  await page.locator('.plugin-consent-actions').getByText('取消').click();
  expect(await wasm()).toBe(false);
  await manage();
  await expect(page.locator('.community-grant input:checked')).toHaveCount(3);
  await check('WebAssembly'); await check('Bot');
  await capture('permissions');
  await button(page, '保存权限').click();
  await expect(page.locator('iframe')).toHaveCount(0);
  await capture('installed');
  await open();
  expect(await wasm()).toBe(true);
  await bot('deny', true);
  const prompt = page.locator('dialog.plugin-turn-prompt');
  await expect(prompt).toContainText('demo.txt');
  await expect(prompt).toContainText('测试助手');
  await expect(prompt).toContainText('最后一行');
  await capture('bot');
  await button(page, '取消').click();
  expect(await page.evaluate(() => window.inbox.length)).toBe(0);
  await bot('allow');
  await button(page, '发送一次').click();
  await expect.poll(() => page.evaluate(() => window.inbox.length)).toBe(1);
  await manage();
  await page.locator('label.community-grant').filter({ hasText: 'Bot' }).locator('input').uncheck();
  await button(page, '保存权限').click();
  await open();
  await bot('revoked');
  await expect(guest.locator('[role=status]')).toHaveText('capability_denied');
  await manage(); await check('Bot');
  await button(page, '保存权限').click();
  await open();
  await input.setInputFiles(upgrade);
  await expect(button(page, '保存权限')).toBeVisible();
  const second = app.waitForEvent('window');
  await app.evaluate(() => globalThis.openMarket());
  const other = await second;
  await toggle(other).click();
  await expect(page.locator('iframe, .plugin-consent-box')).toHaveCount(0);
  await enable(other);
  await expect(page.locator('iframe')).toHaveCount(0);
  await page.bringToFront();
  await open();
  await expect(guest.locator('output')).toHaveText('1');
  await bot('pending');
  await expect(prompt).toBeVisible();
  await toggle(other).click();
  await expect(page.locator('iframe, dialog.design-export-prompt')).toHaveCount(0);
  expect(await page.evaluate(() => window.inbox.length)).toBe(1);
  await manage();
  await expect(toggle(page)).not.toBeChecked();
  await expect(page.locator('.plugins-warning-card')).toBeVisible();
  await enable(other);
  await page.getByRole('tab', { name: /已安装/ }).click();
  await open();
  await guest.locator('#copy').click();
  await expect(page.locator('dialog.design-export-prompt')).toBeVisible();
  await toggle(other).click();
  await expect(page.locator('iframe, dialog.design-export-prompt')).toHaveCount(0);
  await enable(other);
  await expect(button(page, '打开')).toBeEnabled();
  const windows = [page, other];
  // Hold the real lock until both windows have queued a save against one approval.
  const lock = 'tarobird.community.write:device:v1';
  await page.evaluate(name => new Promise(ready => {
    void navigator.locks.request(name, () => new Promise(release => { window.release = release; ready(); }));
  }), lock);
  try {
    await Promise.all(windows.map((win, index) => win.evaluate(async ({ id, index }) => {
      const r = window.registry;
      const entry = await r.prepareCommunityPermissions(r.getPlugin(id));
      window.saving = r.installFilePackage(entry, {
        grantedCapabilities: index ? ['storage.device', 'runtime.wasm'] : ['storage.device'],
      }).then(record => record.communityApproval, error => error.message);
    }, { id: pkg.manifest.id, index })));
    await expect.poll(() => page.evaluate(async name =>
      (await navigator.locks.query()).pending.filter(item => item.name === name).length, lock)).toBe(2);
  } finally { await page.evaluate(() => window.release()); }
  const outcomes = await Promise.all(windows.map(win => win.evaluate(() => window.saving)));
  expect(outcomes.filter(value => value === 'plugin_install_cancelled')).toHaveLength(1);
  winner = outcomes.find(value => /^[a-f0-9]{64}$/.test(value));
  expect(winner).toBeTruthy();
  for (const win of windows) expect(await singleBundle(win, 'concurrent save')).toBe(winner);
  await app.evaluate(({ session }) => session.fromPartition('persist:community-acceptance').flushStorageData());
} finally { await app.close(); }

const restarted = await launch();
try {
  const page = await restarted.firstWindow();
  await page.getByRole('tab', { name: /已安装/ }).click();
  await expect(page.locator('iframe')).toHaveCount(0);
  await page.getByRole('button', { name: '打开', exact: true }).first().click();
  const guest = page.frameLocator('iframe.plugin-sandbox-frame').frameLocator('iframe');
  await expect(guest.locator('output')).toHaveText('1');
  expect(await singleBundle(page, 'process restart')).toBe(winner);
  console.log('PASS community consent, guest, reload, update, cross-window revocation, prompt cancellation and storage', process.platform);
} finally { await restarted.close(); }
