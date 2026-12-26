import { randomBytes, createHash } from 'node:crypto';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { CalendarError, dates, fail, readText } from './base.mjs';

const graph = 'https://graph.microsoft.com/v1.0/me/calendars';
const google = 'https://www.googleapis.com/calendar/v3';
const microsoft = 'https://login.microsoftonline.com/common/oauth2/v2.0/';
const scopes = {
  google: 'https://www.googleapis.com/auth/calendar.calendarlist.readonly https://www.googleapis.com/auth/calendar.events.readonly',
  microsoft: 'offline_access https://graph.microsoft.com/Calendars.ReadBasic',
};
const random = () => randomBytes(32).toString('base64url');

// The renderer never receives a URL, callback, code or token. One listener per attempt.
export async function authorize(provider, client, open, signal) {
  const ms = provider === 'microsoft', state = random(), verifier = random();
  const server = createServer({ maxHeaderSize: 16384, requestTimeout: 10000, headersTimeout: 5000 });
  const stop = () => { server.close(); server.closeAllConnections(); };
  try {
    signal.throwIfAborted();
    server.listen(0, '127.0.0.1');
    await once(server, 'listening', { signal });
    const base = 'http://' + (ms ? 'localhost' : '127.0.0.1') + ':' + server.address().port;
    const redirect = new URL(ms ? '/calendar' : '/', base);
    const code = await new Promise((resolve, reject) => {
      let settled = false;
      const finish = (error, value) => {
        if (settled) return;
        settled = true;
        signal.removeEventListener('abort', cancel);
        if (error) reject(new CalendarError(error)); else resolve(value);
      };
      const cancel = () => finish('cancelled');
      signal.addEventListener('abort', cancel, { once: true });
      server.on('error', () => finish('network'));
      server.on('request', (req, res) => {
        res.setHeader('Cache-Control', 'no-store');
        res.setHeader('Content-Security-Policy', "default-src 'none'");
        res.setHeader('Referrer-Policy', 'no-referrer');
        res.setHeader('Content-Type', 'text/plain; charset=utf-8');
        res.setHeader('Connection', 'close');
        const url = URL.parse(req.url, base);
        if (settled || req.method !== 'GET' || req.headers.host !== redirect.host || url?.origin !== base ||
          url.pathname !== redirect.pathname || url.searchParams.getAll('state').length !== 1 ||
          url.searchParams.get('state') !== state) { res.writeHead(400).end(); return; }
        const codes = url.searchParams.getAll('code');
        res.end('Return to TaroBird · 请返回 TaroBird · TaroBird に戻ってください');
        if (url.searchParams.has('error') || codes.length !== 1 || !codes[0]) finish('denied');
        else finish(null, codes[0]);
      });
      const params = new URLSearchParams({
        client_id: client.client_id, redirect_uri: redirect.href, response_type: 'code',
        scope: scopes[provider], state, code_challenge_method: 'S256',
        code_challenge: createHash('sha256').update(verifier).digest('base64url'),
        ...(ms ? { prompt: 'select_account', response_mode: 'query' } : { prompt: 'consent select_account', access_type: 'offline' }),
      });
      const target = ms ? microsoft + 'authorize' : 'https://accounts.google.com/o/oauth2/v2/auth';
      Promise.resolve(open(target + '?' + params)).catch(() => finish('network'));
    });
    return { grant_type: 'authorization_code', code, code_verifier: verifier, redirect_uri: redirect.href };
  } finally { stop(); }
}

export async function exchange(provider, client, grant, fetcher, signal) {
  const ms = provider === 'microsoft';
  const response = await fetcher(ms ? microsoft + 'token' : 'https://oauth2.googleapis.com/token', {
    method: 'POST', redirect: 'error', signal: AbortSignal.any([signal, AbortSignal.timeout(15000)]),
    body: new URLSearchParams({ ...client, ...grant, ...(ms ? { scope: scopes.microsoft } : {}) }),
  });
  if (!response.ok) {
    await response.body?.cancel();
    fail(response.status === 400 || response.status === 401 ? 'expired' : 'network');
  }
  const token = JSON.parse(await readText(response, 65536));
  if (!token.access_token || !(token.refresh_token || grant.refresh_token) || !(token.expires_in > 0)) fail('expired');
  if (token.scope) {
    const granted = token.scope.toLowerCase().split(/\s+/);
    if (ms ? !granted.some(item => ['calendars.readbasic', 'https://graph.microsoft.com/calendars.readbasic'].includes(item))
      : !scopes.google.split(' ').every(item => granted.includes(item))) fail('denied');
  }
  return { access: token.access_token, refresh: token.refresh_token || grant.refresh_token, until: Date.now() + token.expires_in * 1000 };
}

async function pages(ctx, url, limit) {
  const { signal, fetcher, access, provider } = ctx, ms = provider === 'microsoft';
  const original = new URL(url), records = [], seen = new Set();
  while (url && seen.size < 12) {
    const next = new URL(url);
    if (next.origin !== original.origin || next.pathname !== original.pathname || next.username || next.password ||
      next.hash || seen.has(next.href)) fail();
    seen.add(next.href);
    const res = await fetcher(next.href, { signal: AbortSignal.any([signal, AbortSignal.timeout(12000)]),
      redirect: 'error', headers: { authorization: 'Bearer ' + access, ...(ms ? { Prefer: 'outlook.timezone="UTC"' } : {}) } });
    if (!res.ok) {
      await res.body?.cancel();
      fail(res.status === 401 ? 'expired' : res.status === 403 ? 'denied' : res.status === 429 ? 'busy' : 'network');
    }
    const json = JSON.parse(await readText(res)), rows = ms ? json.value : json.items;
    if (!Array.isArray(rows)) fail();
    records.push(...rows.slice(0, limit + 1));
    if (records.length > limit) fail('limit');
    if (ms) url = json['@odata.nextLink'];
    else if (json.nextPageToken) {
      next.searchParams.set('pageToken', json.nextPageToken);
      url = next.href;
    } else url = undefined;
  }
  if (url) fail('limit');
  return records;
}
export async function cloudCalendars(ctx) {
  const ms = ctx.provider === 'microsoft';
  const rows = await pages(ctx, ms ? graph + '?$select=id,name,isDefaultCalendar,owner&$top=100'
    : google + '/users/me/calendarList?minAccessRole=reader&maxResults=200&fields=nextPageToken,items(id,summary,summaryOverride,primary,deleted)', 200);
  const primary = rows.find(row => ms ? row.isDefaultCalendar : row.primary);
  if (!primary?.id) fail('empty');
  return { identity: primary.id, label: ms ? primary.owner?.address || primary.name : primary.id,
    calendars: rows.filter(row => !row.deleted).map(row => ({ id: row.id, name: ms ? row.name : row.summaryOverride || row.summary })) };
}
function utc(value) {
  if (value.timeZone !== 'UTC' && !/(Z|[+-]\d\d:\d\d)$/.test(value.dateTime)) fail();
  const iso = value.dateTime.replace(/(\.\d{3})\d+/, '$1');
  return /(Z|[+-]\d\d:\d\d)$/.test(iso) ? iso : iso + 'Z';
}
export async function cloudEvents(ctx, id, { from, to }) {
  const ms = ctx.provider === 'microsoft', start = new Date(from).toISOString(), end = new Date(to).toISOString();
  const query = new URLSearchParams(ms ?
    { startDateTime: start, endDateTime: end, $top: '200', $select: 'id,subject,start,end,isAllDay,location,type,isCancelled' } :
    { singleEvents: 'true', timeMin: start, timeMax: end, maxResults: '250', orderBy: 'startTime',
      fields: 'nextPageToken,items(id,status,summary,start,end,location,recurringEventId)' });
  const key = encodeURIComponent(id);
  const rows = await pages(ctx, (ms ? graph + '/' + key + '/calendarView?' : google + '/calendars/' + key + '/events?') + query, 1000);
  return rows.filter(row => !row.isCancelled && row.status !== 'cancelled').map(row => ms
    ? { key: row.id, title: row.subject, place: row.location?.displayName, repeats: ['occurrence','exception'].includes(row.type),
      time: dates(utc(row.start), utc(row.end), row.isAllDay) }
    : { key: row.id, title: row.summary, place: row.location, repeats: !!row.recurringEventId,
      time: dates(row.start.date || row.start.dateTime, row.end.date || row.end.dateTime, !!row.start.date) });
}
