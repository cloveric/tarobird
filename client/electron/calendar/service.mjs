import { randomUUID } from 'node:crypto';
import { readFile, writeFile, mkdir, rm, rename } from 'node:fs/promises';
import path from 'node:path';
import { z } from 'zod';
import { googleCalendarRangeSchema, calendarTimeSchema } from '../../../src/client-protocol/calendar.ts';
import { desktopClient, microsoftClient } from '../../../scripts/google-client.mjs';
import { secureVaultStatus } from '../cloud-account.mjs';
import { localCalendarHost } from '../screen-host-control.mjs';
import { CalendarError, checkedCalendars, fail, fileCalendar, hash, nativeCommand, small } from './base.mjs';
import { Enterprise, endpoint } from './enterprise.mjs';
import { authorize, cloudCalendars, cloudEvents, exchange } from './cloud.mjs';

const id = z.string().regex(/^[a-f0-9]{64}$/);
const base = { host: z.string().min(1).max(1024), user: z.literal('owner'), request: z.uuid() };
const provider = z.enum(['local', 'file', 'google', 'microsoft', 'exchange', 'caldav']);
const request = z.discriminatedUnion('action', [
  z.strictObject({ ...base, action: z.literal('cancel') }),
  z.strictObject({ ...base, action: z.literal('list') }),
  z.strictObject({ ...base, action: z.literal('events'), range: googleCalendarRangeSchema }),
  z.strictObject({ ...base, action: z.literal('connect'), provider, account: id.optional(),
    username: z.string().trim().min(1).max(256).regex(/^[^:\x00-\x1f]+$/).optional(),
    password: z.string().min(1).max(4096).optional(), server: z.string().trim().max(2048).optional(),
    text: z.string().max(1000000).optional(), name: z.string().max(256).optional() }),
  z.strictObject({ ...base, action: z.literal('select'), account: id, calendar: id, selected: z.boolean() }),
  z.strictObject({ ...base, action: z.literal('remove'), account: id }),
  z.strictObject({ ...base, action: z.literal('refresh'), account: id }),
]);
const cloud = kind => ['google','microsoft'].includes(kind);
const enterprise = kind => ['caldav','exchange'].includes(kind);
const describe = ({ id, provider, label, server, username, calendars, selected }) => ({
  id, provider, label: small(label), ...(server ? { server, username } : {}),
  calendars: calendars.map(row => ({ id: hash(id, row.id), name: row.name, selected: selected.includes(row.id) })),
});
async function clientFor(resources, kind) {
  try {
    const raw = await readFile(path.join(resources, 'host', 'dist/src', kind + '-client.json'), 'utf8');
    return kind === 'google' ? desktopClient(raw) : microsoftClient(JSON.parse(raw).client_id);
  } catch (error) { fail(error.code === 'ENOENT' ? 'missing' : 'config'); }
}

export class DesktopCalendar {
  constructor({ profile, store, platform, state, resources, open, fetcher = fetch,
    checkHost = () => localCalendarHost(state), client = kind => clientFor(resources, kind),
    native = (job, signal) => nativeCommand(path.join(resources, 'native', 'tarobird-calendar'), job, signal), transport }) {
    Object.assign(this, { profile, store, platform, open, fetcher, checkHost, client, native, transport });
    this.jobs = new Map();
    this.tail = Promise.resolve();
  }
  retire() { for (const job of this.jobs.values()) job.abort(); }
  async perform(input, active) {
    const parsed = request.safeParse(input);
    if (!parsed.success) return { error: 'invalid' };
    const args = parsed.data, key = hash(args.host, args.user, args.request);
    if (args.action === 'cancel') { this.jobs.get(key)?.abort(); return {}; }
    if (this.jobs.has(key) || this.jobs.size >= 8) return { error: 'busy' };
    const job = new AbortController();
    this.jobs.set(key, job);
    const timeout = AbortSignal.timeout(args.action === 'connect' ? 180000 : 45000);
    const signal = AbortSignal.any([job.signal, timeout]);
    const validate = async () => {
      signal.throwIfAborted();
      if (!active() || await this.checkHost() !== args.host || !active()) fail('host');
      signal.throwIfAborted();
    };
    // Serialize refresh-token rotation and writes. A retired request never saves its old snapshot.
    const run = this.tail.then(() => this.run(args, signal, validate));
    this.tail = run.catch(() => {});
    try { return await run; }
    catch (error) { return { error: job.signal.aborted ? 'cancelled' : timeout.aborted ? 'timeout' : error instanceof CalendarError ? error.message : 'network' }; }
    finally { this.jobs.delete(key); }
  }
  async run(args, signal, validate) {
    await validate();
    const scope = hash(args.host, args.user), directory = path.join(this.profile, 'private-calendars');
    const file = path.join(directory, scope + '.vault');
    const secure = () => { if (!secureVaultStatus(this.store, this.platform).secure) fail('vault'); };
    const raw = await readFile(file).catch(error => { if (error.code !== 'ENOENT') fail('vault'); });
    let accounts = [];
    if (raw) {
      secure();
      try {
        const persisted = JSON.parse(this.store.decryptString(raw));
        if (persisted.scope !== scope || persisted.version !== 1 || !Array.isArray(persisted.accounts)) fail('vault');
        accounts = persisted.accounts;
      } catch { fail('vault'); }
    }
    const save = async () => {
      secure();
      if (accounts.length > 12 || accounts.flatMap(row => row.selected).length > 24) fail('limit');
      const payload = JSON.stringify({ version: 1, scope, accounts });
      if (Buffer.byteLength(payload) > 6000000) fail('limit');
      await mkdir(directory, { recursive: true, mode: 0o700 });
      const tmp = file + '.' + randomUUID();
      try {
        await writeFile(tmp, this.store.encryptString(payload), { flag: 'wx', mode: 0o600 });
        await validate();
        await rename(tmp, file);
      } finally { await rm(tmp, { force: true }); }
    };
    const found = accounts.find(row => row.id === args.account);
    if (args.account && !found) fail('changed');
    const ctx = { signal, fetcher: this.fetcher, native: this.native, transport: this.transport };
    const login = async (row, interactive) => {
      const client = await this.client(row.provider);
      if (!interactive && (!row.refresh || row.client !== client.client_id)) fail('expired');
      const grant = interactive ? await authorize(row.provider, client, this.open, signal)
        : { grant_type: 'refresh_token', refresh_token: row.refresh };
      await validate();
      const { access, refresh, until } = await exchange(row.provider, client, grant, this.fetcher, signal);
      Object.assign(row, { client: client.client_id, refresh, until, access });
      if (!interactive) await save();
    };
    const ensure = async row => {
      if (cloud(row.provider) && (!row.access || row.until < Date.now() + 60000)) await login(row, false);
    };
    const discover = async (row, interactive) => {
      const { provider } = row;
      if ((provider === 'local' || enterprise(provider)) && this.platform !== 'darwin') fail('unavailable');
      if (cloud(provider)) {
        if (interactive) await login(row, true); else await ensure(row);
        Object.assign(row, await cloudCalendars({ ...ctx, ...row }));
      } else if (enterprise(provider)) {
        if (!row.password) fail(interactive ? 'address' : 'expired');
        if (!row.username || !row.server) fail('address');
        row.server = endpoint(row.server, provider);
        row.identity = hash(row.server, row.username);
        if (found && row.identity !== found.identity) fail('mismatch');
        row.label = row.username + ' · ' + new URL(row.server).host;
        row.calendars = await new Enterprise(row, ctx).discover();
      } else if (provider === 'local') {
        row.identity = 'local';
        row.calendars = await this.native({ action: interactive ? 'connect' : 'list' }, signal);
      } else {
        if (!row.text || Buffer.byteLength(row.text) > 1000000) fail('file');
        const parsed = fileCalendar(row.text);
        row.identity = hash(row.text.trim().replaceAll('\r\n', '\n'));
        row.label = parsed.name || row.name || 'ICS';
        row.calendars = [{ id: row.identity, name: row.label }];
      }
      row.calendars = checkedCalendars(row.calendars);
      row.id = hash(scope, provider, row.identity);
      if (args.account && args.account !== row.id) fail('mismatch');
      const previous = accounts.find(item => item.id === row.id);
      if (provider === 'file' && previous) fail('duplicate');
      row.selected = previous?.selected.filter(item => row.calendars.some(cal => cal.id === item)) ?? (provider === 'file' ? [row.identity] : []);
      if (previous) accounts[accounts.indexOf(previous)] = row;
      else accounts.push(row);
    };
    const expire = async row => {
      if (!row.access && !row.refresh && !row.password) return;
      // Stop unattended retries of rejected passwords to avoid corporate account lockout.
      delete row.access;
      delete row.refresh;
      delete row.password;
      await save();
    };
    if (args.action === 'list') {
      const clients = {};
      for (const kind of ['google','microsoft']) {
        try { await this.client(kind); clients[kind] = 'ready'; } catch (error) { clients[kind] = error instanceof CalendarError ? error.message : 'config'; }
      }
      await validate();
      return { clients, accounts: accounts.map(describe) };
    }
    if (args.action === 'connect') {
      secure();
      const { provider, server, username, password, text, name } = args;
      if (found && found.provider !== provider) fail('mismatch');
      await discover({ provider, ...(enterprise(provider) ? { server, username, password } : {}), ...(provider === 'file' ? { text, name } : {}) }, true);
    } else if (args.action === 'refresh') {
      if (found.provider === 'file') fail();
      try { await discover(found, false); }
      catch (error) {
        if (error instanceof CalendarError && error.message === 'expired') await expire(found);
        throw error;
      }
    } else if (args.action === 'select') {
      const calendar = found.calendars.find(item => hash(found.id, item.id) === args.calendar);
      if (!calendar) fail('changed');
      found.selected = found.selected.filter(item => item !== calendar.id);
      if (args.selected) found.selected.push(calendar.id);
    } else if (args.action === 'remove') {
      accounts.splice(accounts.indexOf(found), 1);
    } else {
      const events = new Map(), errors = [];
      for (const row of accounts) {
        if (!row.selected.length) continue;
        const collected = [];
        try {
          if (enterprise(row.provider) && !row.password) fail('expired');
          await ensure(row);
          for (const calendar of row.selected) {
            signal.throwIfAborted();
            let rows;
            if (cloud(row.provider)) rows = await cloudEvents({ ...ctx, ...row }, calendar, args.range);
            else if (enterprise(row.provider)) rows = await new Enterprise(row, ctx).events(calendar, args.range);
            else if (row.provider === 'local') rows = await this.native({ action: 'events', id: calendar, ...args.range }, signal);
            else {
              const result = fileCalendar(row.text).list(args.range.from, args.range.to, 1000);
              if (result.truncated) fail('limit');
              rows = result.events;
            }
            const source = row.calendars.find(item => item.id === calendar);
            if (!source || rows.length > 1000) fail('limit');
            for (const item of rows) {
              if (!item.key) fail();
              const time = calendarTimeSchema.parse(item.time);
              const id = 'private:' + (row.provider === 'file' ? hash('file', item.key) : hash(row.id, calendar, item.key, time.from));
              collected.push({ id, time, title: small(item.title), place: small(item.place), notes: '', repeats: !!item.repeats,
                privateSource: { provider: row.provider, account: row.id, name: source.name } });
              if (events.size + collected.length > 1500) fail('limit');
            }
          }
          for (const item of collected) events.set(item.id, item);
        } catch (error) {
          signal.throwIfAborted();
          const code = error instanceof CalendarError ? error.message : 'network';
          if (code === 'expired') await expire(row);
          errors.push({ account: row.id, code });
        }
      }
      await validate();
      return { events: [...events.values()], errors };
    }
    await save();
    return { accounts: accounts.map(describe) };
  }
}
