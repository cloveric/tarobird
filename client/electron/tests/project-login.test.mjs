import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { readFile, rm, stat } from 'node:fs/promises';
import path from 'node:path';
import { validateViewRequest } from '../contract.mjs';
import { DesktopServices } from '../desktop-services.mjs';
import { projectLoginService } from '../project-login.mjs';

const command = 'desktop_project_login', cancel = 'desktop_project_login_cancel', publicKey = 'a'.repeat(60);
const args = { publicKey, requestId: crypto.randomUUID() };
const active = () => true;
test('only the focused controller for this local Host may request project sign-in', async t => {
  assert.throws(() => validateViewRequest({ command, args }), /native_controller_required/);
  assert.throws(() => validateViewRequest({ command: cancel, args }), /native_controller_required/);
  assert.doesNotThrow(() => validateViewRequest({ command, args }, { controller: true }));
  let focused = true, calls = 0, status, after = () => {};
  const window = Object.assign(new EventEmitter(), { isFocused: () => focused, isDestroyed: () => false, webContents: { send() {} } });
  const service = new DesktopServices(window, {}, { localHostStatus: async () => { after(); return status; },
    projectLogin: async check => { assert.ok(check()); calls++; return 'opened'; } });
  t.after(() => service.dispose());
  for (const input of [{}, { publicKey }, { ...args, publicKey: '' }, { ...args, requestId: 'bad' }, { ...args, command: 'gh' }, { ...args, hostname: 'example.org' }, { ...args, scopes: [] }]) {
    await assert.rejects(service.request(command, input, active), /invalid_desktop_args/);
    await assert.rejects(service.request(cancel, input, active), /invalid_desktop_args/);
  }
  await assert.rejects(service.request(command, args, () => false), /native_document_retired/);
  await assert.rejects(service.request(command, args, active), /local_host_required/);
  status = { publicKey: 'b'.repeat(60) };
  await assert.rejects(service.request(command, args, active), /local_host_required/);
  status = args; after = () => { focused = false; };
  await assert.rejects(service.request(command, args, active), /user_gesture_required/);
  after = () => {};
  await assert.rejects(service.request(command, args, active), /user_gesture_required/);
  assert.equal(calls, 0);
  focused = true;
  assert.equal(await service.request(command, args, active), 'opened');
  assert.equal(calls, 1);
});

test('configured accounts, failed or unknown checks, missing CLI and lost focus never start login', async () => {
  for (const stdout of ['1\n', '2', '', 'unexpected', null, '0']) {
    let calls = 0, current = true;
    const login = projectLoginService({ platform: 'darwin', exists: active, execute: async () => {
      calls++;
      if (stdout === null) throw new Error('private response');
      if (stdout === '0') current = false;
      return { stdout };
    } });
    assert.equal(await login(() => current), Number(stdout) > 0 ? 'configured' : 'unavailable');
    assert.equal(calls, 1);
  }
  let called = false;
  assert.equal(await projectLoginService({ platform: 'darwin', exists: () => false, execute: () => { called = true; } })(active), 'unavailable');
  assert.equal(called, false);
});

test('the macOS terminal receives a fixed command file only after a zero account count', async t => {
  const calls = [];
  const login = projectLoginService({ platform: 'darwin', exists: file => file.endsWith(path.join(path.sep, '.local', 'bin', 'gh')),
    execute: async (file, argv, options) => { calls.push({ file, argv, options }); return { stdout: '0\n' }; } });
  const controller = new AbortController();
  const first = login(active, controller.signal);
  assert.equal(await login(active), 'busy');
  assert.equal(await first, 'opened');
  assert.equal(calls.length, 2);
  assert.equal(calls[0].options.signal, controller.signal);
  assert.equal(calls[1].options.signal, undefined);
  assert.deepEqual(calls[0].argv, ['auth', 'status', '--hostname', 'github.com', '--json', 'hosts', '--jq', '.hosts["github.com"] | length']);
  for (const { options } of calls) {
    assert.equal(options.shell, false);
    for (const key of ['GH_TOKEN', 'GITHUB_TOKEN', 'GH_CONFIG_DIR', 'GH_DEBUG']) assert.equal(options.env[key], undefined);
  }
  const { file, argv } = calls[1];
  assert.equal(file, '/usr/bin/open');
  assert.deepEqual(argv.slice(0, 2), ['-b', 'com.apple.Terminal']);
  assert.equal(path.basename(argv[2]), 'GitHub.command');
  t.after(() => rm(path.dirname(argv[2]), { recursive: true, force: true }));
  if (process.platform !== 'win32') assert.equal((await stat(argv[2])).mode & 0o777, 0o700);
  assert.equal(await readFile(argv[2], 'utf8'), '#!/bin/sh\nunset GH_TOKEN GITHUB_TOKEN GH_CONFIG_DIR GH_DEBUG GH_HOST GH_PROMPT_DISABLED\nexec "$HOME/.local/bin/gh" auth login --hostname github.com --web --skip-ssh-key\n');
});

function controller(t, localHostStatus, projectLogin) {
  const window = Object.assign(new EventEmitter(), { isFocused: active, isDestroyed: () => false, webContents: { send() {} } });
  const service = new DesktopServices(window, {}, { localHostStatus, projectLogin });
  t.after(() => service.dispose());
  return service;
}

test('a second click cannot queue a Host lookup before or during launch, even from another window', async t => {
  const status = Promise.withResolvers(), started = Promise.withResolvers(), launch = Promise.withResolvers();
  let lookups = 0, calls = 0;
  const options = [() => { lookups++; return status.promise; }, () => { calls++; started.resolve(); return launch.promise; }];
  const first = controller(t, ...options), second = controller(t, ...options);
  const other = { publicKey, requestId: crypto.randomUUID() };
  const pending = first.request(command, args, active);
  assert.equal(await second.request(command, other, active), 'busy');
  assert.equal(lookups, 1);
  status.resolve({ publicKey }); await started.promise;
  assert.equal(await first.request(command, other, active), 'busy');
  assert.equal(lookups, 1); assert.equal(calls, 1);
  launch.resolve('opened'); assert.equal(await pending, 'opened');
});

for (const oldFirst of [true, false]) {
  test('after a Host switch only the new request launches when the old identity returns ' + (oldFirst ? 'first' : 'last'), async t => {
    const old = Promise.withResolvers(), fresh = Promise.withResolvers();
    let lookups = 0, calls = 0;
    const service = controller(t, () => (++lookups === 1 ? old : fresh).promise,
      async current => { assert.ok(current()); calls++; return 'opened'; });
    const stale = service.request(command, args, active);
    await service.request(cancel, args, active);
    assert.equal(await stale, 'unavailable');
    const next = service.request(command, { publicKey, requestId: crypto.randomUUID() }, active);
    await service.request(cancel, args, active); // delayed cancellation for the previous attempt
    if (oldFirst) { old.resolve({ publicKey }); await Promise.resolve(); assert.equal(calls, 0); }
    fresh.resolve({ publicKey });
    assert.equal(await next, 'opened');
    if (!oldFirst) { old.resolve({ publicKey }); await Promise.resolve(); }
    assert.equal(lookups, 2); assert.equal(calls, 1);
  });
}

test('only the originating controller, Host and request can cancel a pending CLI check', async t => {
  const started = Promise.withResolvers(), status = Promise.withResolvers();
  let opens = 0;
  const login = projectLoginService({ platform: 'darwin', exists: active, execute: async (file, argv, options) => {
    if (file === '/usr/bin/open') { opens++; return { stdout: '' }; }
    started.resolve(options.signal);
    return status.promise; // deliberately ignores abort and delivers a late successful response
  } });
  const service = controller(t, async () => ({ publicKey }), login);
  const other = controller(t, async () => ({ publicKey }), login);
  const pending = service.request(command, args, active);
  const signal = await started.promise;
  await other.request(cancel, args, active);
  await service.request(cancel, { ...args, publicKey: 'b'.repeat(60) }, active);
  await service.request(cancel, { ...args, requestId: crypto.randomUUID() }, active);
  assert.equal(signal.aborted, false);
  await service.request(cancel, args, active);
  assert.equal(signal.aborted, true);
  status.resolve({ stdout: '0\n' });
  assert.equal(await pending, 'unavailable'); assert.equal(opens, 0);
});

test('failed, retired and timed out Host checks release the lock for retry', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const old = Promise.withResolvers();
  const service = controller(t, async () => { throw new Error('offline'); }, async () => 'configured');
  await assert.rejects(service.request(command, args, active), /offline/);
  service.localHostStatus = () => old.promise;
  const timed = service.request(command, args, active);
  t.mock.timers.tick(10_000);
  assert.equal(await timed, 'unavailable');
  const retired = service.request(command, args, active);
  service.retire(); assert.equal(await retired, 'unavailable');
  service.localHostStatus = async () => ({ publicKey });
  assert.equal(await service.request(command, args, active), 'configured');
  old.resolve({ publicKey });
});
