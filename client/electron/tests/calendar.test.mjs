import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createHash, randomUUID } from 'node:crypto';
import { mkdtemp, rm, writeFile, readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { validateViewRequest } from '../contract.mjs';
import { DesktopCalendar } from '../calendar/service.mjs';
import { CalendarError } from '../calendar/base.mjs';
import { Enterprise, endpoint } from '../calendar/enterprise.mjs';
import { cloudEvents } from '../calendar/cloud.mjs';
import { addGoogleClient, addMicrosoftClient, packCalendarClients, verifyCalendarClients } from '../../../scripts/google-client.mjs';

const range = { from: Date.UTC(2027, 2, 1), to: Date.UTC(2027, 3, 1) };
const file = ['BEGIN:VCALENDAR','VERSION:2.0','BEGIN:VEVENT','UID:design','SUMMARY:Review','DTSTART;TZID=Asia/Shanghai:20270310T100000',
  'DTEND;TZID=Asia/Shanghai:20270310T110000','RRULE:FREQ=DAILY;COUNT=3','EXDATE;TZID=Asia/Shanghai:20270311T100000','END:VEVENT','END:VCALENDAR'].join('\r\n');
async function setup(t, options = {}) {
  const profile = await mkdtemp(path.join(tmpdir(), 'calendar-'));
  t.after(() => rm(profile, { recursive: true, force: true }));
  const store = { isEncryptionAvailable: () => true, encryptString: data => Buffer.from(data).reverse(), decryptString: data => data.reverse().toString() };
  const create = () => new DesktopCalendar({ profile, store, platform: 'darwin', checkHost: async () => 'local', client: async () => ({ client_id: 'test' }), ...options });
  let service = create();
  const call = (action, fields = {}) => service.perform({ host: 'local', user: 'owner', request: randomUUID(), action, ...fields }, () => true);
  return { profile, call, restart() { service.retire(); service = create(); } };
}
test('build distinguishes public source builds, official configuration and damaged packages without logging input', async t => {
  const { profile } = await setup(t);
  const input = path.join(profile, 'desktop'), directory = path.join(profile, 'dist/src');
  const target = path.join(directory, 'google-client.json'), packaged = path.join(profile, 'package');
  assert.equal(await addGoogleClient(undefined, target), false);
  assert.equal((await verifyCalendarClients(profile)).google, undefined);
  await assert.rejects(verifyCalendarClients(profile, true), /TAROBIRD_GOOGLE_CLIENT_FILE/);
  await writeFile(input, '{"installed": "sensitive');
  await assert.rejects(addGoogleClient(input, target), e => !e.message.includes('sensitive'));
  const installed = { client_id: 'example.apps.googleusercontent.com', client_secret: randomUUID() };
  await writeFile(input, JSON.stringify({ installed: { ...installed, privateField: 'ignored' } }));
  await addGoogleClient(input, target);
  await assert.rejects(addGoogleClient(input, target), { code: 'EEXIST' });
  await assert.rejects(verifyCalendarClients(profile, true), /TAROBIRD_MICROSOFT_CLIENT_ID/);
  await writeFile(target, '{');
  await assert.rejects(verifyCalendarClients(profile, true), /Invalid Google/);
  await writeFile(target, JSON.stringify({ installed }));
  const ms = path.join(directory, 'microsoft-client.json');
  await assert.rejects(addMicrosoftClient(undefined, ms, true), /TAROBIRD_MICROSOFT_CLIENT_ID/);
  await assert.rejects(addMicrosoftClient('invalid', ms), /Invalid TAROBIRD_MICROSOFT_CLIENT_ID/);
  await addMicrosoftClient(randomUUID(), ms);
  await assert.rejects(addMicrosoftClient(randomUUID(), ms), { code: 'EEXIST' });
  await packCalendarClients(packaged, profile);
  await writeFile(ms, '{');
  await assert.rejects(verifyCalendarClients(profile, true), /Invalid Microsoft/);
  assert.deepEqual((await verifyCalendarClients(packaged, true)).google, installed);
  assert.ok(!(await readFile(target, 'utf8')).includes('privateField'));
  await writeFile(target, '{}');
  await assert.rejects(verifyCalendarClients(profile, true), /Invalid Google/);
});

test('import is a scoped snapshot, keeps recurrence exceptions across restart and rejects bad input', async t => {
  const { call, restart } = await setup(t);
  assert.throws(() => validateViewRequest({ command: 'desktop_calendar', args: {} }), /controller_required/);
  for (const [fields, error] of [[{ host: 'remote' },'host'], [{ user: 'other' },'invalid']]) assert.equal((await call('list', fields)).error, error);
  const args = { provider: 'file', text: file };
  const result = await call('connect', args);
  assert.equal(result.error, undefined);
  const account = result.accounts[0];
  assert.equal((await call('connect', { ...args, text: 'not a calendar' })).error, 'file');
  assert.equal((await call('connect', { ...args, text: file.replaceAll('\r','') })).error, 'duplicate');
  restart();
  const { events } = await call('events', { range });
  assert.deepEqual(events.map(event => event.time.from), [Date.UTC(2027,2,10,2), Date.UTC(2027,2,12,2)]);
  await call('select', { account: account.id, calendar: account.calendars[0].id, selected: false });
  assert.deepEqual((await call('events', { range })).events, []);
  await call('remove', { account: account.id });
  restart();
  assert.deepEqual((await call('list')).accounts, []);
});

test('EventKit reads the selected ID only. A delayed answer cannot outlive cancellation or removal', async t => {
  let enabled = true, calls = 0;
  const { promise, resolve } = Promise.withResolvers(), started = Promise.withResolvers();
  const { call, restart } = await setup(t, { native: async job => {
    if (!enabled) throw new CalendarError('permission');
    if (job.action !== 'events') return ['work','personal'].map(id => ({ id, name: id }));
    calls++;
    assert.equal(job.id, 'work');
    started.resolve();
    return promise;
  } });
  const row = (await call('connect', { provider: 'local' })).accounts[0];
  assert.equal((await call('events', { range })).events.length, 0);
  assert.equal(calls, 0);
  await call('select', { account: row.id, calendar: row.calendars[0].id, selected: true });
  enabled = false;
  assert.equal((await call('events', { range })).errors[0].code, 'permission');
  enabled = true;
  await call('connect', { provider: 'local', account: row.id });
  const request = randomUUID(), reading = call('events', { range, request });
  await started.promise;
  await call('cancel', { request });
  const remove = call('remove', { account: row.id });
  resolve([{ key: 'old', title: 'Old event', time: { allDay: false, from: range.from, to: range.to } }]);
  assert.equal((await reading).error, 'cancelled');
  assert.deepEqual((await remove).accounts, []);
  restart();
  assert.deepEqual((await call('events', { range })).events, []);
});

test('enterprise addresses, same-origin discovery, refusal of other authentication methods before credentials', async () => {
  for (const url of ['http://example.org','https://localhost/','https://user@example.org/','https://example.org/?redirect=1','https://[::1]/']) assert.throws(() => endpoint(url,'caldav'));
  assert.throws(() => endpoint('https://elsewhere.example.org/','caldav','https://example.org/'));
  assert.throws(() => endpoint('https://outlook.office365.com/', 'exchange'));
  const seen = [];
  const service = new Enterprise({ provider: 'exchange', server: 'https://example.org/EWS/Exchange.asmx' },
    { signal: new AbortController().signal, transport: async (_, req) => { seen.push(req.headers.Authorization); return { status: 401, headers: new Headers({ 'www-authenticate': 'Negotiate, NTLM' }) }; } });
  await assert.rejects(service.discover(), /method/);
  assert.deepEqual(seen, [undefined]);
});

for (const provider of ['google','microsoft']) test(provider + ' loopback, PKCE, account binding, paging, expiry and reauthorization', async t => {
  const ms = provider === 'microsoft';
  let challenge, identity = 'account-one', parts = 0, revoked = false, refused = true, tokens = 0;
  const loopback = async url => {
    const auth = new URL(url), params = auth.searchParams;
    challenge = params.get('code_challenge');
    assert.equal(auth.hostname, ms ? 'login.microsoftonline.com' : 'accounts.google.com');
    assert.doesNotMatch(params.get('scope'), /documents|mail|files|write|User.Read/i);
    const back = new URL(params.get('redirect_uri'));
    back.searchParams.set('state', 'unrelated');
    assert.equal((await fetch(back)).status, 400);
    back.searchParams.set('state', params.get('state'));
    back.searchParams.set(refused ? 'error' : 'code', refused ? 'access_denied' : 'sample');
    await fetch(back);
  };
  const fetcher = async (url, options) => {
    if (url.endsWith('/token')) {
      tokens++;
      if (options.body.has('code_verifier')) assert.equal(createHash('sha256').update(options.body.get('code_verifier')).digest('base64url'), challenge);
      return Response.json({ access_token: randomUUID(), refresh_token: randomUUID(), expires_in: 40 });
    }
    if (revoked) return new Response(null, { status: 401 });
    if (/calendarList|calendars\?/.test(url)) return Response.json(ms ?
      { value: [{ id: identity, name: 'Office', isDefaultCalendar: true }] } : { items: [{ id: identity, summary: 'Office', primary: true }] });
    parts++;
    const row = ms ? { id: 'first', subject: 'Call', type: 'occurrence', start: { dateTime: '2027-03-01T15:00:00.0000000', timeZone: 'UTC' }, end: { dateTime: '2027-03-01T16:00:00.0000000', timeZone: 'UTC' } }
      : { id: 'first', summary: 'Call', recurringEventId: 'series', start: { date: '2027-03-01' }, end: { date: '2027-03-03' } };
    return Response.json(ms ? { value: [row], ...(parts === 1 ? { '@odata.nextLink': url + '&skip=2' } : {}) }
      : { items: [row], ...(parts === 1 ? { nextPageToken: 'next' } : {}) });
  };
  const { call, restart } = await setup(t, { open: loopback, fetcher });
  assert.equal((await call('connect', { provider })).error, 'denied');
  assert.equal(tokens, 0);
  refused = false;
  const connected = await call('connect', { provider });
  assert.equal(connected.error, undefined);
  const row = connected.accounts[0];
  assert.equal(JSON.stringify(connected).includes('refresh'), false);
  await call('select', { account: row.id, calendar: row.calendars[0].id, selected: true });
  restart();
  const answer = await call('events', { range });
  assert.equal(answer.events.length, 1);
  assert.equal(parts, 2);
  assert.equal(tokens, 2);
  assert.equal(answer.events[0].time.to, ms ? Date.UTC(2027,2,1,16) : '2027-03-02');
  identity = 'account-two';
  assert.equal((await call('connect', { provider, account: row.id })).error, 'mismatch');
  assert.equal((await call('connect', { provider })).accounts.length, 2);
  revoked = true;
  assert.equal((await call('events', { range })).errors[0].code, 'expired');
  identity = 'account-one'; revoked = false;
  assert.equal((await call('connect', { provider, account: row.id })).accounts.length, 2);
  assert.equal((await call('events', { range })).events.length, 1);
  await call('remove', { account: row.id });
  assert.deepEqual((await call('events', { range })).events, []);
});
test('Graph never sends a token to a foreign nextLink', async () => {
  let calls = 0;
  await assert.rejects(cloudEvents({ provider: 'microsoft', signal: AbortSignal.timeout(5000), fetcher: async () => {
    calls++; return Response.json({ value: [], '@odata.nextLink': 'https://example.org/untrusted' });
  } }, 'one', range));
  assert.equal(calls, 1);
});

test('closing an authorization attempt retires the listener before a late callback', async t => {
  const opened = Promise.withResolvers();
  let exchanges = 0;
  const { call } = await setup(t, { open: url => opened.resolve(url), fetcher: () => { exchanges++; throw Error(); } });
  const request = randomUUID();
  const pending = call('connect', { provider: 'google', request });
  const params = new URL(await opened.promise).searchParams;
  await call('cancel', { request });
  assert.equal((await pending).error, 'cancelled');
  const redirect = new URL(params.get('redirect_uri'));
  redirect.searchParams.set('state', params.get('state'));
  redirect.searchParams.set('code', 'late');
  await assert.rejects(fetch(redirect));
  assert.equal(exchanges, 0);
  assert.deepEqual((await call('list')).accounts, []);
});

test('non-local or insecure storage cannot start sign-in or access native calendars', async t => {
  let opened = 0;
  const { call } = await setup(t, { store: { isEncryptionAvailable: () => false }, open: () => opened++, native: () => opened++ });
  assert.equal((await call('connect', { provider: 'google' })).error, 'vault');
  assert.equal((await call('connect', { provider: 'local', host: 'elsewhere' })).error, 'host');
  assert.equal(opened, 0);
});

test('a host change before a pending result commits prevents credentials from being written', async t => {
  let host = 'local';
  const { call } = await setup(t, { checkHost: () => host, native: async () => {
    host = 'new';
    return [{ id: 'work', name: 'Team' }];
  } });
  assert.equal((await call('connect', { provider: 'local' })).error, 'host');
  host = 'local';
  assert.deepEqual((await call('list')).accounts, []);
});

test('enterprise list and event reads use the bundled XML reader and only the chosen collection', { skip: process.platform !== 'darwin' }, async t => {
  const { execFileSync } = await import('node:child_process');
  const { fileURLToPath } = await import('node:url');
  const { nativeCommand } = await import('../calendar/base.mjs');
  const scratch = await mkdtemp(path.join(tmpdir(), 'calendar-native-'));
  t.after(() => rm(scratch, { recursive: true, force: true }));
  const binary = path.join(scratch, 'calendar-helper');
  execFileSync('/usr/bin/xcrun', ['swiftc', fileURLToPath(new URL('../calendar/CalendarHelper.swift', import.meta.url)), '-o', binary]);
  const native = (args, signal) => nativeCommand(binary, args, signal);
  await assert.rejects(native({ xml: '<!DOCTYPE x><x/>' }, AbortSignal.timeout(5000)));
  const multistatus = (href, properties) => '<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:response><d:href>' + href +
    '</d:href><d:propstat><d:prop>' + properties + '</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>';
  let incorrect = false, attempts = 0;
  const transport = async (target, req) => {
    attempts++;
    if (!req.headers.Authorization) return new Response(null, { status: 401, headers: { 'www-authenticate': 'Basic realm="test"' } });
    if (incorrect) return new Response(null, { status: 401 });
    const pathname = new URL(target).pathname;
    if (req.method === 'POST') {
      const find = req.body.includes('FindFolder'), action = find ? 'FindFolder' : 'FindItem';
      const payload = find ? '<t:Folders><t:CalendarFolder><t:FolderId Id="folder"/><t:DisplayName>Office</t:DisplayName></t:CalendarFolder></t:Folders>'
        : '<t:Items><t:CalendarItem><t:ItemId Id="series"/><t:Subject>Review</t:Subject><t:Start>2027-03-01T12:00:00Z</t:Start><t:End>2027-03-01T13:00:00Z</t:End><t:CalendarItemType>Occurrence</t:CalendarItemType></t:CalendarItem></t:Items>';
      if (!find) assert.match(req.body, /CalendarView.*FolderId Id="folder"/);
      return new Response('<m:' + action + 'ResponseMessage xmlns:m="urn:m" xmlns:t="urn:t"><m:ResponseCode>NoError</m:ResponseCode><m:RootFolder>' + payload + '</m:RootFolder></m:' + action + 'ResponseMessage>');
    }
    if (req.method === 'REPORT') {
      assert.equal(pathname, '/team/');
      return new Response(multistatus('/team/item.ics', '<c:calendar-data><![CDATA[' + file + ']]></c:calendar-data>'), { status: 207 });
    }
    return new Response(pathname === '/' ? multistatus('/', '<d:current-user-principal><d:href>/principal/</d:href></d:current-user-principal>')
      : pathname === '/principal/' ? multistatus(pathname, '<c:calendar-home-set><d:href>/home/</d:href></c:calendar-home-set>')
      : multistatus('/team/', '<d:resourcetype><c:calendar/></d:resourcetype><d:displayname>Office</d:displayname>'), { status: 207 });
  };
  const { call, restart } = await setup(t, { native, transport });
  for (const provider of ['exchange', 'caldav']) {
    const credentials = { provider, server: 'https://example.org/', username: 'example', password: randomUUID() };
    const result = await call('connect', credentials);
    assert.equal(result.error, undefined);
    assert.ok(!JSON.stringify(result).includes(credentials.password));
    const row = result.accounts[0];
    assert.equal(row.calendars[0].name, 'Office');
    assert.equal(row.calendars[0].selected, false);
    await call('select', { account: row.id, calendar: row.calendars[0].id, selected: true });
    restart();
    assert.equal((await call('refresh', { account: row.id })).accounts[0].calendars[0].selected, true);
    assert.equal((await call('events', { range })).events.length, provider === 'caldav' ? 2 : 1);
    incorrect = true;
    assert.equal((await call('events', { range })).errors[0].code, 'expired');
    incorrect = false;
    const stopped = attempts;
    assert.equal((await call('events', { range })).errors[0].code, 'expired');
    assert.equal((await call('refresh', { account: row.id })).error, 'expired');
    assert.equal((await call('connect', { ...credentials, account: row.id, server: 'https://other.example.org/' })).error, 'mismatch');
    assert.equal(attempts, stopped);
    assert.equal((await call('connect', { ...credentials, account: row.id })).error, undefined);
    assert.ok(attempts > stopped);
    assert.equal((await call('remove', { account: row.id })).accounts.length, 0);
  }
});
