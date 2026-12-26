import { test } from 'node:test';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdtemp, rm, writeFile, readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { addGoogleClient, addMicrosoftClient, packCalendarClients, verifyGoogleClient } from '../../../scripts/google-client.mjs';

test('Google desktop client checks allow unconfigured source builds and fail closed for official builds', async t => {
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
  await addMicrosoftClient(randomUUID(), path.join(root, 'dist/src/microsoft-client.json'));
  await packCalendarClients(packaged, root);
  await assert.rejects(packCalendarClients(packaged, root), { code: 'EEXIST' });
  assert.deepEqual(await verifyGoogleClient(packaged, true), installed);
  assert.ok(!(await readFile(path.join(packaged, file), 'utf8')).includes('ignored'));
  await writeFile(target, '{}');
  await assert.rejects(verifyGoogleClient(root, true), /Invalid Google/);
});
