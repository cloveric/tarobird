import { lookup } from 'node:dns';
import { request } from 'node:https';
import { getCACertificates } from 'node:tls';
import { isLoopbackOrUnspecified } from '../../../src/client-protocol/loopback-address.ts';
import { CalendarError, dates, fail, readText, zone } from './base.mjs';
import { IcsCalendar } from '../../../src/ics/calendar.ts';

function allowed(host) {
  return !isLoopbackOrUnspecified(host) && !/^(?:0\.|169\.254\.|\[?(?:fe[89ab]|ff|::ffff:))/i.test(host);
}
export function endpoint(raw, provider, base) {
  const url = URL.parse(raw, base);
  if (!url || url.protocol !== 'https:' || url.username || url.password || url.hash || url.search ||
    !allowed(url.hostname) || base && url.origin !== new URL(base).origin) fail('address');
  if (provider === 'exchange') {
    if (url.pathname === '/') url.pathname = '/EWS/Exchange.asmx';
    if (!/\/EWS\/Exchange\.asmx$/i.test(url.pathname) || /(^|\.)(outlook\.com|office365\.com|office\.com)$/i.test(url.hostname)) fail('address');
  }
  return url.href;
}

// Enterprise DNS may legitimately point at an intranet. Check the actual address at connect time.
// No redirects, proxy credentials, ambient cookies, client certificate or TLS exceptions.
export function httpsCalendar(url, { method, headers, body, signal }) {
  return new Promise((resolve, reject) => {
    const req = request(url, { method, signal: AbortSignal.any([signal, AbortSignal.timeout(12000)]), agent: false,
      rejectUnauthorized: true, ca: [...getCACertificates('bundled'), ...getCACertificates('system')],
      headers: { ...headers, 'content-length': Buffer.byteLength(body) },
      lookup(host, opts, callback) {
        lookup(host, opts, (err, result, family) => {
          if (err) return callback(err);
          if (!(Array.isArray(result) ? result : [{ address: result }]).every(row => allowed(row.address))) return callback(new CalendarError('address'));
          callback(null, result, family);
        });
      },
    }, response => resolve({ status: response.statusCode, headers: new Headers(response.headers), body: response }));
    req.once('error', reject);
    req.end(body);
  });
}
const children = (row, name) => row?.children.filter(item => item.name === name) ?? [];
const first = (row, name) => children(row, name)[0];
const text = (row, name) => first(row, name)?.text?.trim();
const descendants = (node, name) => node.name === name ? [node] : node.children.flatMap(child => descendants(child, name));
const iso = time => new Date(time).toISOString();
const stamp = time => iso(time).replace(/[-:]/g, '').replace('.000', '');
const escape = text => text.replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('"', '&quot;');
const davProps = '<d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:current-user-principal/><c:calendar-home-set/><d:resourcetype/><d:displayname/><c:supported-calendar-component-set/></d:prop></d:propfind>';

export class Enterprise {
  constructor(account, { signal, native, transport = httpsCalendar }) {
    this.account = account;
    this.signal = signal;
    this.native = native;
    this.transport = transport;
  }
  async send(url, method, body, extra) {
    const { provider, server, username, password } = this.account;
    const target = endpoint(url, provider, server);
    const send = auth => this.transport(target, { method, body, signal: this.signal,
      headers: { 'content-type': 'text/xml; charset=utf-8', ...extra,
        ...(auth ? { Authorization: 'Basic ' + Buffer.from(username + ':' + password).toString('base64') } : {}) } });
    // Only send the explicitly chosen credentials after this endpoint offers Basic over TLS.
    const probe = await send(false);
    probe.body?.destroy?.();
    if (probe.status !== 401 || !/(^|,)\s*Basic(?:\s|$)/i.test(probe.headers.get('www-authenticate') || '')) fail('method');
    this.signal.throwIfAborted();
    const result = await send(true);
    if (![200,207].includes(result.status)) {
      result.body?.destroy?.();
      fail([401,403].includes(result.status) ? 'expired' : result.status === 429 ? 'busy' : 'network');
    }
    return this.native({ xml: await readText(result) }, this.signal);
  }
  async dav(url, depth, query) {
    const tree = await this.send(url, query ? 'REPORT' : 'PROPFIND', query || davProps, { Depth: String(depth) });
    if (tree.name !== 'multistatus') fail();
    return children(tree, 'response').flatMap(row => {
      const href = text(row, 'href');
      if (!href) fail();
      return children(row, 'propstat').filter(part => /\s200\b/.test(text(part, 'status'))).map(part =>
        ({ href: endpoint(href, 'caldav', url), props: first(part, 'prop') }));
    });
  }
  async discover() {
    if (this.account.provider === 'exchange') return this.folders();
    const entry = this.account.server;
    const homes = (rows, base, key) => rows.map(row => text(first(row.props, key), 'href')).filter(Boolean).map(href => endpoint(href, 'caldav', base));
    const collect = rows => rows.filter(({ props }) => {
      const types = children(first(props, 'supported-calendar-component-set'), 'comp');
      return first(first(props, 'resourcetype'), 'calendar') && (!types.length || types.some(type => type.attrs.name === 'VEVENT'));
    }).map(({ href, props }) => ({ id: href, name: text(props, 'displayname') || new URL(href).pathname }));
    const start = await this.dav(entry, 0);
    if (collect(start).length) return collect(start);
    let home = homes(start, entry, 'calendar-home-set')[0];
    if (!home) {
      const principal = homes(start, entry, 'current-user-principal')[0];
      if (principal) home = homes(await this.dav(principal, 0), principal, 'calendar-home-set')[0];
    }
    return collect(await this.dav(home || entry, 1));
  }
  async soap(name, content) {
    const body = `<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types"><s:Header><t:RequestServerVersion Version="Exchange2013"/><t:TimeZoneContext><t:TimeZoneDefinition Id="UTC"/></t:TimeZoneContext></s:Header><s:Body><m:${name} Traversal="${name === 'FindFolder' ? 'Deep' : 'Shallow'}">${content}</m:${name}></s:Body></s:Envelope>`;
    const tree = await this.send(this.account.server, 'POST', body, { SOAPAction: '"http://schemas.microsoft.com/exchange/services/2006/messages/' + name + '"' });
    const message = descendants(tree, name + 'ResponseMessage')[0];
    if (text(message, 'ResponseCode') !== 'NoError' || !first(message, 'RootFolder')) fail('denied');
    return first(message, 'RootFolder');
  }
  async folders() {
    const list = [];
    for (let offset = 0, page = 0; page < 8; page++) {
      const root = await this.soap('FindFolder', `<m:FolderShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="folder:DisplayName"/></t:AdditionalProperties></m:FolderShape><m:IndexedPageFolderView MaxEntriesReturned="100" Offset="${offset}" BasePoint="Beginning"/><m:Restriction><t:IsEqualTo><t:FieldURI FieldURI="folder:FolderClass"/><t:FieldURIOrConstant><t:Constant Value="IPF.Appointment"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="msgfolderroot"/></m:ParentFolderIds>`);
      for (const row of children(first(root, 'Folders'), 'CalendarFolder')) list.push({ id: first(row, 'FolderId')?.attrs.Id, name: text(row, 'DisplayName') });
      if (root.attrs.IncludesLastItemInRange !== 'false') return list;
      const next = Number(root.attrs.IndexedPagingOffset);
      if (!Number.isSafeInteger(next) || next <= offset) fail('limit');
      offset = next;
    }
    fail('limit');
  }
  async events(id, { from, to }) {
    if (this.account.provider === 'exchange') {
      const fields = ['item:Subject','calendar:Start','calendar:End','calendar:IsAllDayEvent','calendar:Location','calendar:CalendarItemType','calendar:IsCancelled']
        .map(key => `<t:FieldURI FieldURI="${key}"/>`).join('');
      const root = await this.soap('FindItem', `<m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>${fields}</t:AdditionalProperties></m:ItemShape><m:CalendarView MaxEntriesReturned="1000" StartDate="${iso(from)}" EndDate="${iso(to)}"/><m:ParentFolderIds><t:FolderId Id="${escape(id)}"/></m:ParentFolderIds>`);
      if (root.attrs.IncludesLastItemInRange === 'false') fail('limit');
      return children(first(root, 'Items'), 'CalendarItem').filter(item => text(item, 'IsCancelled') !== 'true').map(item => ({
        key: first(item, 'ItemId')?.attrs.Id, title: text(item, 'Subject'), place: text(item, 'Location'),
        time: dates(text(item, 'Start'), text(item, 'End'), text(item, 'IsAllDayEvent') === 'true'),
        repeats: ['Occurrence','Exception'].includes(text(item, 'CalendarItemType')),
      }));
    }
    const reply = await this.dav(id, 1, `<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"><c:time-range start="${stamp(from)}" end="${stamp(to)}"/></c:comp-filter></c:comp-filter></c:filter></c:calendar-query>`);
    if (reply.length > 1000) fail('limit');
    const result = [];
    for (const { props } of reply) {
      const calendar = IcsCalendar.read(text(props, 'calendar-data') || '', zone());
      if (!calendar) fail();
      const range = calendar.list(from, to, 1000 - result.length);
      if (range.truncated) fail('limit');
      result.push(...range.events);
    }
    return result;
  }
}
