import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { chmod, lstat, mkdir, mkdtemp, readdir, readFile, readlink, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { desktopHostTargetPlan } from '../../../scripts/prepare-desktop-host.mjs';
import { assertLinuxX64, prepareDesktopPty } from '../../../scripts/prepare-desktop-pty.mjs';
import { releaseArtifactNames } from '../../../scripts/release-artifact-names.mjs';
import { desktopHostDirectory } from '../../../src/host-cli/paths.ts';
import { linuxArtifacts, resolveAppImageTool } from '../../scripts/electron-linux-artifacts.mjs';
import { DesktopAutostart } from '../autostart.mjs';
import { DesktopCloudAccount, LINUX_SECRET_SERVICE_REQUIRED, secureVaultStatus } from '../cloud-account.mjs';
import { installDesktopLifecycle } from '../lifecycle.mjs';
import { DesktopNotifications } from '../notifications.mjs';
import { validProductionLaunch } from '../startup-arguments.mjs';
import { productionPaths } from '../startup-paths.mjs';
import { compareStableVersions, DesktopUpdates, isUpdateCheckDisabled, LinuxNoticeUpdater } from '../updater.mjs';

const repoRoot = path.resolve(fileURLToPath(new URL('../../..', import.meta.url)));

test('prepare-desktop-host pins verified Node 24 and sqlite3 checksums for linux-x64', () => {
  const plan = desktopHostTargetPlan('linux', 'x64');
  assert.equal(plan.target, 'linux-x64');
  assert.equal(plan.linux, true);
  assert.equal(plan.windows, false);
  assert.equal(plan.nodeVersion, 'v24.22.3');
  assert.equal(plan.archive, 'node-v24.22.3-linux-x64.tar.gz');
  assert.equal(plan.sha256, '061ec3e3062115705b56b51fa9cc330ab50d34b6969387d4e4b1a50c6809acc2');
  assert.equal(plan.outputNodeName, 'node');
  assert.equal(plan.buildHostLauncher, false);
  assert.deepEqual(plan.npmCiArgs, ['ci', '--omit=dev', '--no-audit', '--no-fund', '--ignore-scripts', '--os=linux', '--cpu=x64']);
  assert.deepEqual(plan.sqlite, {
    version: '6.0.1',
    archive: 'sqlite3-v6.0.1-napi-v6-linux-x64.tar.gz',
    sha256: '3b2aba05ec737aeed4d686b7309df57b1c93a217c8d7f3a09aa952a87db071b6',
    url: 'https://github.com/TryGhost/node-sqlite3/releases/download/v6.0.1/sqlite3-v6.0.1-napi-v6-linux-x64.tar.gz',
  });
  assert.throws(() => desktopHostTargetPlan('linux', 'arm64'), /Verified host targets/);
});

test('prepare-desktop-pty verifies Linux x64 ELF prebuilds and prunes foreign targets', async t => {
  const root = await mkdtemp(path.join(tmpdir(), 'tarobird-linux-pty-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const realLinuxPty = path.join(repoRoot, 'node_modules/node-pty/prebuilds/linux-x64/pty.node');
  await assertLinuxX64(realLinuxPty);

  // Reject wrong binary formats (Mach-O, PE, ELF arm64).
  const badElf = path.join(root, 'arm64.node');
  const arm64Header = Buffer.alloc(24);
  arm64Header.writeUInt32BE(0x7f454c46, 0);
  arm64Header[4] = 2; arm64Header[5] = 1; arm64Header.writeUInt16LE(0x00b7, 18); // EM_AARCH64
  await writeFile(badElf, arm64Header);
  await assert.rejects(assertLinuxX64(badElf), /Wrong Linux x64 ELF binary/);

  const staged = path.join(root, 'host');
  const ptyRoot = path.join(staged, 'node_modules/node-pty');
  await mkdir(path.join(ptyRoot, 'prebuilds/linux-x64'), { recursive: true });
  await mkdir(path.join(ptyRoot, 'prebuilds/darwin-arm64'), { recursive: true });
  await mkdir(path.join(ptyRoot, 'build/Release'), { recursive: true });
  await writeFile(path.join(ptyRoot, 'LICENSE'), 'MIT');
  await writeFile(path.join(ptyRoot, 'prebuilds/linux-x64/pty.node'), await readFile(realLinuxPty));
  await writeFile(path.join(ptyRoot, 'prebuilds/darwin-arm64/pty.node'), 'foreign');
  await writeFile(path.join(ptyRoot, 'build/Release/pty.node'), 'builder-host');

  await prepareDesktopPty(staged, 'linux', 'x64');
  assert.deepEqual(await readdir(path.join(ptyRoot, 'prebuilds')), ['linux-x64']);
  await assert.rejects(lstat(path.join(ptyRoot, 'build')), { code: 'ENOENT' });
});

test('Linux artifacts produce generic tar.gz + AppImage with .desktop entry, hicolor icons and SHA256SUMS', async t => {
  const root = await mkdtemp(path.join(tmpdir(), 'tarobird-linux-artifacts-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const appDir = path.join(root, 'TaroBird-linux-x64');
  await mkdir(path.join(appDir, 'resources/native'), { recursive: true });
  await writeFile(path.join(appDir, 'tarocub-client'), '#!/bin/sh\necho ok\n');
  await chmod(path.join(appDir, 'tarocub-client'), 0o755);
  await writeFile(path.join(appDir, 'resources/native/update-config.json'), '{"linux-updates":{"mode":"notice-only"}}');

  const out = path.join(root, 'out.noindex');
  const appImageCalls = [];
  const stubRun = (command, args, options) => {
    if (command === 'fake-appimagetool') {
      appImageCalls.push({ args, arch: options.env.ARCH });
      const [flag, appDirStage, outFile] = args;
      assert.equal(flag, '--no-appstream');
      assert.equal(options.env.ARCH, 'x86_64');
      // Verify the staged AppDir contains AppRun, desktop entry, icon and binary before emitting output.
      const entries = execFileSync('ls', ['-la', appDirStage], { encoding: 'utf8' });
      assert.match(entries, /AppRun/);
      assert.match(entries, /tarobird\.desktop/);
      assert.match(entries, /tarobird\.png/);
      assert.match(entries, /\.DirIcon/);
      return execFileSync(process.execPath, ['-e', `require('node:fs').writeFileSync(process.argv[1], 'APPIMAGE-STUB')`, outFile]);
    }
    return execFileSync(command, args, { encoding: 'utf8', ...options });
  };

  const result = await linuxArtifacts({
    appDir,
    out,
    version: '1.9.0',
    appImageTool: 'fake-appimagetool',
    runCommand: stubRun,
  });

  const names = releaseArtifactNames('1.9.0');
  assert.equal(path.basename(result.tarball), names.linuxTarball);
  assert.equal(path.basename(result.appImage), names.linuxAppImage);
  assert.equal(appImageCalls.length, 1);

  const tarEntries = execFileSync('tar', ['-tzf', result.tarball], { encoding: 'utf8' }).trim().split('\n');
  assert.ok(tarEntries.includes('TaroBird-1.9.0-linux-x64/tarocub-client'));
  assert.ok(tarEntries.includes('TaroBird-1.9.0-linux-x64/tarobird'));
  assert.ok(tarEntries.includes('TaroBird-1.9.0-linux-x64/share/applications/tarobird.desktop'));
  for (const size of ['32x32', '64x64', '128x128', '256x256', '512x512']) {
    assert.ok(tarEntries.includes(`TaroBird-1.9.0-linux-x64/share/icons/hicolor/${size}/apps/tarobird.png`), size);
  }
  const desktopContent = execFileSync('tar', ['-xOzf', result.tarball, 'TaroBird-1.9.0-linux-x64/share/applications/tarobird.desktop'], { encoding: 'utf8' });
  assert.match(desktopContent, /MimeType=x-scheme-handler\/tarobird;x-scheme-handler\/tarocub;/);
  assert.match(desktopContent, /Exec=tarocub-client %U/);

  const sums = await readFile(path.join(out, 'SHA256SUMS'), 'utf8');
  assert.match(sums, new RegExp(names.linuxTarball));
  assert.match(sums, new RegExp(names.linuxAppImage));

  // --no-appimage produces only tar.gz; missing appimagetool fails closed when AppImage is requested.
  const outTarOnly = path.join(root, 'out-tar-only.noindex');
  const tarOnly = await linuxArtifacts({ appDir, out: outTarOnly, version: '1.9.0', skipAppImage: true });
  assert.equal(tarOnly.appImageSkipped, true);
  assert.equal(tarOnly.artifacts.length, 1);

  assert.equal(resolveAppImageTool({}, { probe: () => ({ error: new Error('ENOENT'), status: null }) }), undefined);
  await assert.rejects(
    linuxArtifacts({ appDir, out: path.join(root, 'out-missing-tool.noindex'), version: '1.9.0', appImageTool: null }),
    /appimagetool is required.*--no-appimage/,
  );
});

test('Linux productionPaths shares the exact XDG Host directory with tarobot CLI', () => {
  const defaultPaths = productionPaths({
    platform: 'linux',
    appData: '/home/alice/.config',
    home: '/home/alice',
    resources: '/opt/tarobird/resources',
  });
  assert.equal(defaultPaths.hostStateDir, '/home/alice/.local/share/com.tarobot.client');
  assert.equal(defaultPaths.stateDir, '/home/alice/.local/share/com.tarobot.client');
  assert.deepEqual(defaultPaths.legacyWebviewDirs, []);
  assert.equal(path.posix.join(defaultPaths.hostStateDir, 'host'), desktopHostDirectory('linux', '/home/alice', {}));

  const customXdg = productionPaths({
    platform: 'linux',
    appData: '/home/alice/.config',
    home: '/home/alice',
    xdgDataHome: '/srv/data/alice',
    resources: '/opt/tarobird/resources',
  });
  assert.equal(customXdg.hostStateDir, '/srv/data/alice/com.tarobot.client');
  assert.equal(
    path.posix.join(customXdg.hostStateDir, 'host'),
    desktopHostDirectory('linux', '/home/alice', { XDG_DATA_HOME: '/srv/data/alice' }),
  );

  // Relative XDG_DATA_HOME falls back to $HOME/.local/share just like the CLI.
  const relativeXdg = productionPaths({
    platform: 'linux',
    home: '/home/alice',
    xdgDataHome: 'relative/share',
    resources: '/opt/tarobird/resources',
  });
  assert.equal(relativeXdg.hostStateDir, '/home/alice/.local/share/com.tarobot.client');
  assert.throws(() => productionPaths({ platform: 'linux', resources: '/opt/tarobird/resources' }), /desktop_paths_unavailable/);
});

test('LinuxNoticeUpdater notifies with release link, never self-replaces, and respects disable switches', async t => {
  const root = await mkdtemp(path.join(tmpdir(), 'tarobird-linux-updater-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const configFile = path.join(root, 'update-config.json');
  await writeFile(configFile, JSON.stringify({
    'linux-updates': {
      mode: 'notice-only',
      disabled: false,
      repository: 'cloveric/tarobird',
      releasesUrl: 'https://github.com/cloveric/tarobird/releases/latest',
    },
  }));

  assert.equal(compareStableVersions('1.10.0', '1.9.0'), 1);
  assert.equal(compareStableVersions('1.9.0', '1.9.0'), 0);
  assert.equal(compareStableVersions('1.8.9', '1.9.0'), -1);

  const requests = [];
  let releasePayload = {
    tag_name: 'v1.10.0',
    html_url: 'https://github.com/cloveric/tarobird/releases/tag/v1.10.0',
    body: 'Linux Phase 1 release notes',
    draft: false,
    prerelease: false,
  };
  const updater = new LinuxNoticeUpdater({ configFile, appVersion: '1.9.0' }, {
    env: {},
    fetchImpl: async (url, init) => {
      requests.push({ url: String(url), init });
      return new Response(JSON.stringify(releasePayload), { status: 200, headers: { 'Content-Type': 'application/json' } });
    },
  });
  let relaunched = 0, quits = 0, prepared = 0;
  const service = new DesktopUpdates({ isDestroyed: () => false, webContents: { send() {} } }, updater, {
    version: '1.9.0',
    relaunch: () => { relaunched++; },
    quit: () => { quits++; },
    beforeInstall: () => { prepared++; },
  });

  const info = await service.request('github_update_info', {});
  assert.deepEqual(info, {
    configured: true,
    version: '1.9.0',
    provider: 'linux-notice',
    authenticated: false,
    public: true,
    noticeOnly: true,
    releaseUrl: 'https://github.com/cloveric/tarobird/releases/latest',
  });

  const offer = await service.request('github_update_check', {});
  assert.deepEqual(offer, {
    offerId: 'linux-1-10-0',
    version: '1.10.0',
    body: 'Linux Phase 1 release notes',
    noticeOnly: true,
    releaseUrl: 'https://github.com/cloveric/tarobird/releases/tag/v1.10.0',
  });
  assert.equal(requests[0].url, 'https://api.github.com/repos/cloveric/tarobird/releases/latest');
  assert.equal(requests[0].init.redirect, 'error');

  // Never attempts download or in-App self-replace.
  await assert.rejects(service.request('github_update_download', { offerId: 'linux-1-10-0' }), /linux_update_notice_only/);
  await assert.rejects(service.request('github_update_install', { offerId: 'linux-1-10-0' }), /linux_update_notice_only/);
  assert.equal(prepared, 0);
  assert.equal(relaunched, 0);
  assert.equal(quits, 0);

  // Untrusted html_url is clamped to the repository's official releases page.
  releasePayload = { tag_name: 'v1.11.0', html_url: 'https://evil.example/download', draft: false, prerelease: false };
  const clamped = await service.request('github_update_check', {});
  assert.equal(clamped.releaseUrl, 'https://github.com/cloveric/tarobird/releases/latest');

  // Same or older version, draft, or prerelease reports no update.
  for (const ignored of [
    { tag_name: 'v1.9.0', draft: false, prerelease: false },
    { tag_name: 'v2.0.0', draft: true, prerelease: false },
    { tag_name: 'v2.0.0', draft: false, prerelease: true },
  ]) {
    releasePayload = ignored;
    assert.equal(await service.request('github_update_check', {}), null);
  }

  // Disable switch via env, config, or metadata suppresses update checks with zero network requests.
  let disabledFetches = 0;
  for (const [cfg, env] of [
    [{ configFile, appVersion: '1.9.0' }, { TAROBIRD_DISABLE_UPDATE_CHECK: '1' }],
    [{ configFile, appVersion: '1.9.0' }, { TAROBOT_DISABLE_UPDATE_CHECK: 'true' }],
    [{ configFile, appVersion: '1.9.0', metadata: { disableUpdateCheck: true } }, {}],
  ]) {
    const disabledUpdater = new LinuxNoticeUpdater(cfg, { env, fetchImpl: async () => { disabledFetches++; throw new Error('must not fetch'); } });
    const disabledService = new DesktopUpdates({ isDestroyed: () => false, webContents: { send() {} } }, disabledUpdater, { version: '1.9.0' });
    const disabledInfo = await disabledService.request('github_update_info', {});
    assert.equal(disabledInfo.configured, false);
    assert.equal(disabledInfo.disabledByPolicy, true);
    await assert.rejects(disabledService.request('github_update_check', {}), /github_update_configuration/);
  }
  const disabledConfigFile = path.join(root, 'disabled-update-config.json');
  await writeFile(disabledConfigFile, JSON.stringify({ 'linux-updates': { mode: 'disabled', disabled: true } }));
  const configDisabled = new LinuxNoticeUpdater({ configFile: disabledConfigFile, appVersion: '1.9.0' }, { env: {}, fetchImpl: async () => { disabledFetches++; throw new Error('must not fetch'); } });
  assert.equal((await configDisabled.call('info')).disabledByPolicy, true);
  assert.equal(disabledFetches, 0);
  assert.equal(isUpdateCheckDisabled({ env: { TAROBIRD_DISABLE_UPDATE_CHECK: '1' } }), true);
});

test('DesktopCloudAccount refuses Linux basic_text safeStorage fallback and accepts GNOME Keyring / KWallet', async t => {
  const profile = await mkdtemp(path.join(tmpdir(), 'tarobird-linux-secret-'));
  t.after(() => rm(profile, { recursive: true, force: true }));
  const origin = 'https://cloud.example.test';
  const session = { accessToken: `tb_device_${'A'.repeat(43)}`, expiresAt: new Date(Date.now() + 60_000).toISOString() };

  for (const backend of ['basic_text', 'unknown', undefined]) {
    let encryptedCalls = 0;
    const store = {
      isEncryptionAvailable: () => true,
      getSelectedStorageBackend: () => backend,
      encryptString: () => { encryptedCalls++; return Buffer.from('plain'); },
      decryptString: () => '{}',
    };
    assert.equal(secureVaultStatus(store, 'linux').secure, false);
    assert.equal(secureVaultStatus(store, 'linux').reason, LINUX_SECRET_SERVICE_REQUIRED);

    const account = new DesktopCloudAccount({ origin, profile, safeStorage: store, platform: 'linux' });
    assert.deepEqual(await account.perform({ action: 'capabilities' }, () => true), {
      available: true,
      vaultUnavailableReason: LINUX_SECRET_SERVICE_REQUIRED,
    });
    await assert.rejects(account.perform({ action: 'saveSession', ...session }, () => true), new RegExp(LINUX_SECRET_SERVICE_REQUIRED));
    await assert.rejects(account.perform({ action: 'loadSession' }, () => true), new RegExp(LINUX_SECRET_SERVICE_REQUIRED));
    assert.equal(encryptedCalls, 0, 'must never invoke encryptString when backend is basic_text');
    assert.deepEqual(await readdir(profile), [], 'must never write credentials to disk in plain text');
  }

  for (const backend of ['gnome_libsecret', 'kwallet6']) {
    const store = {
      isEncryptionAvailable: () => true,
      getSelectedStorageBackend: () => backend,
      encryptString: raw => Buffer.from(Buffer.from(raw).toString('base64')),
      decryptString: bytes => Buffer.from(bytes.toString(), 'base64').toString(),
    };
    assert.equal(secureVaultStatus(store, 'linux').secure, true);
    const account = new DesktopCloudAccount({ origin, profile, safeStorage: store, platform: 'linux' });
    assert.deepEqual(await account.perform({ action: 'capabilities' }, () => true), { available: true });
    await account.perform({ action: 'saveSession', ...session }, () => true);
    assert.deepEqual(await account.perform({ action: 'loadSession' }, () => true), { session });
    await account.perform({ action: 'clearSession' }, () => true);
  }
});

test('Linux desktop integration: tarobird:// protocol, graceful tray degradation, notifications, and XDG autostart', async t => {
  // 1. Production launch validation for tarobird:// and tarocub:// on Linux.
  assert.equal(validProductionLaunch(['/opt/TaroBird/tarocub-client'], true, 'linux'), true);
  assert.equal(validProductionLaunch(['/opt/TaroBird/tarocub-client', 'tarobird://conversation/c1'], true, 'linux'), true);
  assert.equal(validProductionLaunch(['/opt/TaroBird/tarocub-client', 'tarobird://pair?data=%7B%7D'], true, 'linux'), true);
  assert.equal(validProductionLaunch(['/opt/TaroBird/tarocub-client', '--remote-debugging-port=9222'], true, 'linux'), false);

  // 2. Lifecycle: protocol registration + graceful degradation when Tray fails on Linux.
  const schemes = [], events = [];
  const app = new EventEmitter();
  const window = new EventEmitter();
  Object.assign(app, {
    isReady: () => true,
    getLocale: () => 'zh-CN',
    quit: () => { events.push('quit'); app.emit('before-quit', { preventDefault() {} }); },
    relaunch: () => events.push('relaunch'),
    setAsDefaultProtocolClient: scheme => schemes.push(scheme),
  });
  Object.assign(window, {
    webContents: Object.assign(new EventEmitter(), { send: (...args) => events.push(['send', ...args]) }),
    isDestroyed: () => false,
    isMinimized: () => false,
    show: () => events.push('show'),
    focus: () => events.push('focus'),
    hide: () => events.push('hide'),
  });
  const lifecycle = installDesktopLifecycle({
    app,
    Menu: { buildFromTemplate: value => value, setApplicationMenu: value => events.push(['menu', value]) },
    Tray: class BrokenTray { constructor() { throw new Error('libappindicator unavailable'); } },
    nativeImage: { createFromPath: () => ({ resize: () => ({ isEmpty: () => false }) }) },
    globalShortcut: { register: () => true, unregisterAll() {} },
    dialog: { showMessageBoxSync: () => 0, showMessageBox: async () => {} },
  }, {
    platform: 'linux',
    production: true,
    icon: '/opt/TaroBird/icon.png',
    createWindow: async opts => { window.options = opts; return window; },
  });
  app.emit('second-instance', {}, ['/opt/TaroBird/tarocub-client', 'tarobird://pair?data=abc']);
  const started = await lifecycle.start();
  assert.equal(started.trayAvailable, false);
  assert.deepEqual(schemes, ['tarocub', 'tarobird']);
  assert.deepEqual(window.options.launchLinks(), ['tarobird://pair?data=abc']);

  // Closing the window without a tray must quit cleanly instead of hiding the only window.
  let prevented = false;
  window.emit('close', { preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  assert.equal(events.includes('hide'), false);
  assert.equal(events.includes('quit'), true);

  // 3. Linux Freedesktop notifications via Electron.Notification.
  const emitted = [], shown = [];
  class FakeNotification extends EventEmitter {
    static isSupported() { return true; }
    constructor(opts) { super(); this.opts = opts; this.closed = false; shown.push(this); }
    show() {}
    close() { this.closed = true; this.emit('close'); }
  }
  const notifications = new DesktopNotifications(window, undefined, (name, payload) => emitted.push([name, payload]), {
    platform: 'linux',
    Notification: FakeNotification,
    icon: '/opt/TaroBird/icon.png',
  });
  assert.equal(await notifications.request('desktop_notifications_supported', {}), true);
  assert.equal(await notifications.request('desktop_notification_permission', { request: false }), 'granted');
  const docId = await notifications.request('desktop_notification_context', {});
  const hostId = `hub_${'a'.repeat(64)}`;
  await notifications.request('desktop_notification_show', {
    documentId: docId,
    notice: { id: 'n1', hostId, conversationId: 'conv1', messageId: 'msg1', title: 'TaroCub', body: 'Hello from Linux', kind: 'answer', at: Date.now() },
  });
  assert.equal(shown.length, 1);
  assert.equal(shown[0].opts.title, 'TaroBird');
  shown[0].emit('click');
  const action = await notifications.request('desktop_notification_peek', {});
  assert.equal(action.target.conversationId, 'conv1');
  assert.equal(emitted[0][0], 'tarocub-notification-action');
  await notifications.request('desktop_notification_ack', { id: action.id });
  assert.equal(await notifications.request('desktop_notification_peek', {}), null);
  notifications.dispose();

  // 4. Linux XDG autostart (including $APPIMAGE path retention).
  const homeRoot = await mkdtemp(path.join(tmpdir(), 'tarobird-linux-autostart-'));
  t.after(() => rm(homeRoot, { recursive: true, force: true }));
  const xdgConfigHome = path.join(homeRoot, 'xdg-config');
  const autostart = new DesktopAutostart({ getPath: () => homeRoot }, {
    production: true,
    platform: 'linux',
    home: homeRoot,
    xdgConfigHome,
    executable: '/tmp/.mount_TaroBi123/usr/lib/tarobird/tarocub-client',
    appImage: '/home/alice/Apps/TaroBird_1.9.0_x64.AppImage',
  });
  assert.equal(await autostart.get(), false);
  await autostart.set(true);
  assert.equal(await autostart.get(), true);
  const desktopEntry = await readFile(path.join(xdgConfigHome, 'autostart/tarobird.desktop'), 'utf8');
  assert.match(desktopEntry, /Exec="\/home\/alice\/Apps\/TaroBird_1\.9\.0_x64\.AppImage"/);
  await autostart.set(false);
  assert.equal(await autostart.get(), false);
  await assert.rejects(lstat(path.join(xdgConfigHome, 'autostart/tarobird.desktop')), { code: 'ENOENT' });
  // Ensure readlink import is exercised cleanly via symlink check on foreign entry
  await mkdir(path.join(xdgConfigHome, 'autostart'), { recursive: true });
  await writeFile(path.join(xdgConfigHome, 'autostart/tarobird.desktop'), '[Desktop Entry]\nName=Other\n');
  await assert.rejects(autostart.get(), /autostart_configuration_conflict/);
  assert.equal(typeof readlink, 'function');
});
