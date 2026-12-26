import test from 'node:test';
import assert from 'node:assert/strict';
import { EventEmitter } from 'node:events';
import { readFile, rm, stat } from 'node:fs/promises';
import path from 'node:path';
import { validateViewRequest } from '../contract.mjs';
import { DesktopServices } from '../desktop-services.mjs';
import { projectLoginService } from '../project-login.mjs';

const command = 'desktop_project_login', publicKey = 'a'.repeat(60), args = { publicKey };
const active = () => true;
test('only the focused controller for this local Host may request project sign-in', async t => {
  assert.throws(() => validateViewRequest({ command, args }), /native_controller_required/);
  assert.doesNotThrow(() => validateViewRequest({ command, args }, { controller: true }));
  let focused = true, calls = 0, status, after = () => {};
  const window = Object.assign(new EventEmitter(), { isFocused: () => focused, isDestroyed: () => false, webContents: { send() {} } });
  const service = new DesktopServices(window, {}, { localHostStatus: async () => { after(); return status; },
    projectLogin: async check => { assert.ok(check()); calls++; return 'opened'; } });
  t.after(() => service.dispose());
  for (const input of [{}, { publicKey: '' }, { ...args, command: 'gh' }, { ...args, hostname: 'example.org' }, { ...args, scopes: [] }]) {
    await assert.rejects(service.request(command, input, active), /invalid_desktop_args/);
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
  const first = login(active);
  assert.equal(await login(active), 'busy');
  assert.equal(await first, 'opened');
  assert.equal(calls.length, 2);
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
