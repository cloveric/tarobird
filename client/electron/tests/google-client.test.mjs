import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { randomUUID } from 'node:crypto';
import { mkdir, mkdtemp, rm, writeFile, readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { addGoogleClient, addMicrosoftClient, packCalendarClients, requireReleaseGoogleClient, verifyCalendarClients, verifyGoogleClient } from '../../../scripts/google-client.mjs';

test('Google desktop client checks accept optional clients but reject invalid or missing required clients', async t => {
  const root = await mkdtemp(path.join(tmpdir(), 'desktop-client-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const input = path.join(root, 'desktop'), file = 'dist/src/google-client.json';
  const target = path.join(root, file), packaged = path.join(root, 'package');
  assert.equal(await addGoogleClient(undefined, target), false);
  assert.equal(await verifyGoogleClient(root), undefined);
  await assert.rejects(addGoogleClient(undefined, target, true), /TAROBIRD_GOOGLE_CLIENT_FILE/);
  await assert.rejects(verifyGoogleClient(root, true), /TAROBIRD_GOOGLE_CLIENT_FILE/);
  await assert.rejects(addGoogleClient(input, target), /Cannot read TAROBIRD_GOOGLE_CLIENT_FILE/);
  for (const invalid of ['{"installed": "sensitive', '{"web":{}}', '{"installed":{"client_id":"example.apps.googleusercontent.com"}}']) {
    await writeFile(input, invalid);
    await assert.rejects(addGoogleClient(input, target), e => /Invalid Google/.test(e.message) && !e.message.includes('sensitive'));
  }
  const installed = { client_id: 'example.apps.googleusercontent.com', client_secret: randomUUID() };
  await writeFile(input, JSON.stringify({ installed: { ...installed, extra: 'ignored' } }));
  await addGoogleClient(input, target);
  await assert.rejects(addGoogleClient(input, target), { code: 'EEXIST' });
  const ui = path.join(root, 'client/dist'), flags = path.join(ui, 'calendar-login.json');
  await mkdir(ui, { recursive: true });
  await writeFile(flags, JSON.stringify({ google: true, microsoft: false }));
  assert.deepEqual((await verifyCalendarClients(root)).google, installed);
  await writeFile(flags, JSON.stringify({ google: false, microsoft: true }));
  await assert.rejects(packCalendarClients(packaged, root), /TAROBIRD_MICROSOFT_CLIENT_ID/);
  await addMicrosoftClient(randomUUID(), path.join(root, 'dist/src/microsoft-client.json'));
  await packCalendarClients(packaged, root);
  await assert.rejects(packCalendarClients(packaged, root), { code: 'EEXIST' });
  assert.deepEqual(await verifyGoogleClient(packaged, true), installed);
  assert.ok(!(await readFile(path.join(packaged, file), 'utf8')).includes('ignored'));
  await writeFile(target, '{}');
  await assert.rejects(verifyGoogleClient(root, true), /Invalid Google/);
  await assert.rejects(packCalendarClients(packaged, root), /Invalid Google/);
});

test('public, provider-specific and strict calendar requirements survive separate packaging', async t => {
  const root = await mkdtemp(path.join(tmpdir(), 'calendar-package-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  const ui = path.join(root, 'renderer'), flags = path.join(ui, 'calendar-login.json');
  await mkdir(ui);
  assert.deepEqual(await verifyCalendarClients(root), { google: undefined, microsoft: undefined });
  await packCalendarClients(path.join(root, 'public'), root);
  const verify = fileURLToPath(new URL('../../../scripts/verify-standalone-package.mjs', import.meta.url));
  // A released package has the Google client unless it is left out on purpose.
  for (const [flag, error] of [['', /TAROBIRD_GOOGLE_CLIENT_FILE/], ['0', /host_package_windows_launcher_missing/]]) {
    const official = spawnSync(process.execPath, [verify, root, '--official'], { encoding: 'utf8', env: { ...process.env, VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN: flag } });
    assert.notEqual(official.status, 0);
    assert.match(official.stderr, error);
  }
  assert.throws(() => requireReleaseGoogleClient(undefined, {}), /TAROBIRD_GOOGLE_CLIENT_FILE/);
  requireReleaseGoogleClient({ client_id: 'example' }, {}); requireReleaseGoogleClient(undefined, { VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN: '0' });
  for (const [flag, error] of [
    ['VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN', /TAROBIRD_GOOGLE_CLIENT_FILE/],
    ['VITE_TAROBIRD_MICROSOFT_CALENDAR_LOGIN', /TAROBIRD_MICROSOFT_CLIENT_ID/],
    ['TAROBIRD_REQUIRE_CALENDAR_CLIENTS', /TAROBIRD_GOOGLE_CLIENT_FILE/],
  ]) {
    const before = process.env[flag];
    process.env[flag] = '1';
    try { await assert.rejects(verifyCalendarClients(root), error); }
    finally { if (before === undefined) delete process.env[flag]; else process.env[flag] = before; }
  }
  await writeFile(flags, '{');
  await assert.rejects(verifyCalendarClients(root, undefined, ui), /Invalid calendar login/);
  await writeFile(flags, JSON.stringify({ google: false, microsoft: true }));
  await assert.rejects(verifyCalendarClients(root, undefined, ui), /TAROBIRD_MICROSOFT_CLIENT_ID/);
  const ms = path.join(root, 'dist/src/microsoft-client.json');
  await addMicrosoftClient(randomUUID(), ms);
  assert.ok((await verifyCalendarClients(root, undefined, ui)).microsoft);
  await assert.rejects(verifyCalendarClients(root, true), /TAROBIRD_GOOGLE_CLIENT_FILE/);
  await writeFile(ms, '{');
  await assert.rejects(verifyCalendarClients(root), /Invalid Microsoft/);
});
