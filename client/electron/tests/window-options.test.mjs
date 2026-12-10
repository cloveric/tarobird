import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import { build } from '../../../node_modules/esbuild/lib/main.js';
import { desktopWindowOptions } from '../window-options.mjs';

test('desktopWindowOptions enables acceptFirstMouse on macOS and preserves platform/security defaults', () => {
  const fakeSession = { id: 'sess' };
  const mac = desktopWindowOptions({ preload: '/preload.cjs', session: fakeSession, production: true, platform: 'darwin' });
  assert.equal(mac.acceptFirstMouse, true);
  assert.equal(mac.titleBarStyle, 'hiddenInset');
  assert.deepEqual(mac.trafficLightPosition, { x: 18, y: 21 });
  assert.equal(mac.autoHideMenuBar, false);
  assert.equal(mac.webPreferences.contextIsolation, true);
  assert.equal(mac.webPreferences.sandbox, true);
  assert.equal(mac.webPreferences.nodeIntegration, false);
  assert.equal(mac.webPreferences.devTools, false);
  assert.equal(mac.webPreferences.backgroundThrottling, false);

  for (const platform of ['win32', 'linux']) {
    const opts = desktopWindowOptions({ preload: '/preload.cjs', session: fakeSession, production: false, platform });
    assert.equal(opts.acceptFirstMouse, undefined, `${platform} must not set macOS-only acceptFirstMouse`);
    assert.equal(opts.titleBarStyle, undefined);
    assert.equal(opts.autoHideMenuBar, platform === 'win32');
    assert.equal(opts.webPreferences.devTools, true);
  }
});

test('createDesktopWindow passes acceptFirstMouse: true to BrowserWindow on darwin and omits it on win32', async () => {
  const bundled = await build({
    entryPoints: [fileURLToPath(new URL('../window.mjs', import.meta.url))],
    write: false,
    bundle: true,
    format: 'cjs',
    platform: 'node',
    target: 'node24',
    external: ['electron'],
    define: { 'import.meta.url': JSON.stringify(new URL('../window.mjs', import.meta.url).href) },
  });

  async function runCreate(platform) {
    const constructedOptions = [];
    const fakeSession = {
      protocol: {
        isProtocolHandled: async () => false,
        unhandle: () => {},
        handle: () => {},
      },
      setPermissionCheckHandler: () => {},
      setPermissionRequestHandler: () => {},
      setDevicePermissionHandler: () => {},
      on: () => {},
      webRequest: {
        onBeforeRequest: () => {},
        onBeforeSendHeaders: () => {},
        onHeadersReceived: () => {},
      },
    };
    class FakeBrowserWindow extends EventEmitter {
      constructor(options) {
        super();
        constructedOptions.push(options);
        this.webContents = Object.assign(new EventEmitter(), {
          id: 42,
          isDestroyed: () => false,
          setWindowOpenHandler: () => {},
          send: () => {},
        });
      }
      isFullScreen() { return false; }
      isDestroyed() { return false; }
      setTitle() {}
      async loadURL() {}
      show() {}
      destroy() {}
    }
    const fakeElectron = {
      BrowserWindow: FakeBrowserWindow,
      net: { fetch: async () => new Response('') },
      session: { fromPartition: () => fakeSession },
      app: { getPath: () => { throw new Error('no_path'); }, getLocale: () => 'en' },
      dialog: { showMessageBox: async () => ({ response: 0 }) },
      safeStorage: {},
      shell: {},
      systemPreferences: {},
    };
    const mod = { exports: {} };
    const fakeProcess = Object.create(process);
    Object.defineProperty(fakeProcess, 'platform', { value: platform, configurable: true });
    const ctx = vm.createContext({
      module: mod,
      exports: mod.exports,
      process: fakeProcess,
      Buffer,
      URL,
      Response,
      AbortController,
      fetch,
      TextEncoder,
      TextDecoder,
      crypto,
      setTimeout,
      clearTimeout,
      setInterval,
      clearInterval,
      console,
      require: name => (name === 'electron' ? fakeElectron : undefined),
    });
    // Allow node: built-ins bundled as external requires in CJS format.
    const nodeRequire = (await import('node:module')).createRequire(import.meta.url);
    ctx.require = name => (name === 'electron' ? fakeElectron : nodeRequire(name));
    vm.runInContext(bundled.outputFiles[0].text, ctx);

    const owners = new Map();
    const win = await mod.exports.createDesktopWindow({
      assets: '/tmp/assets',
      preload: '/tmp/preload.cjs',
      nativeConfig: {},
      partition: 'persist:test',
      owners,
      visible: false,
      production: true,
    });
    owners.get(win.webContents.id)?.dispose();
    return constructedOptions;
  }

  const macOptions = await runCreate('darwin');
  assert.equal(macOptions.length, 1);
  assert.equal(macOptions[0].acceptFirstMouse, true);
  assert.equal(macOptions[0].titleBarStyle, 'hiddenInset');

  const winOptions = await runCreate('win32');
  assert.equal(winOptions.length, 1);
  assert.equal(winOptions[0].acceptFirstMouse, undefined);
  assert.equal(winOptions[0].autoHideMenuBar, true);
});
