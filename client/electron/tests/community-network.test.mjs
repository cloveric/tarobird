import test from 'node:test';
import assert from 'node:assert/strict';
import { communityEndpoint, CommunityNetwork } from '../community-network.mjs';

test('approved HTTPS and WSS names are resolved once and pinned to public IPs', async () => {
  for (const [method, scheme] of [['network.fetch', 'https'], ['network.socket.open', 'wss']]) {
    const operation = { method, url: scheme + '://api.example.org/path' };
    const domains = ['api.example.org'];
    const answer = { address: '8.8.8.8', family: 4 };
    const endpoint = await communityEndpoint(operation, domains, async () => [answer]);
    endpoint.options.lookup('api.example.org', { all: true }, (error, addresses) => {
      assert.equal(error, null);
      assert.deepEqual(addresses, [answer]);
    });
    for (const address of ['127.0.0.1', '169.254.169.254', '10.0.0.1', '::1', '::ffff:127.0.0.1', 'fc00::1']) {
      await assert.rejects(communityEndpoint(operation, domains, async () => [answer, { address }]), /network_denied/);
    }
    for (const url of ['http://api.example.org', 'ws://api.example.org', scheme + '://api.example.org:8888',
      scheme + '://api.example.org.evil.example', scheme + '://user@api.example.org', scheme + '://127.0.0.1']) {
      await assert.rejects(communityEndpoint({ method, url }, domains, async () => [answer]), /network_denied/);
    }
  }
});

test('revocation cancels only the owning lease and closes its socket', () => {
  const broker = new CommunityNetwork();
  const stop = new AbortController(), sibling = new AbortController();
  broker.pending.add({ lease: 'one', stop });
  broker.pending.add({ lease: 'two', stop: sibling });
  let closed = false;
  broker.sockets.set('one/socket', { lease: 'one', close() { closed = true; } });
  broker.retire('one');
  assert.ok(stop.signal.aborted && closed);
  assert.ok(!sibling.signal.aborted);
  broker.retire();
  assert.ok(sibling.signal.aborted);
});

test('transport uses only the approved host, rejects redirects, and bounds the response', async t => {
  const https = (await import('node:https')).default;
  const dns = (await import('node:dns/promises')).default;
  const { syncBuiltinESMExports } = await import('node:module');
  const { Readable } = await import('node:stream');
  const { EventEmitter } = await import('node:events');
  const broker = new CommunityNetwork();
  const lease = crypto.randomUUID(), domains = ['api.example.org'];
  const fetch = (extra = {}) => broker.perform({ lease, domains, operation: {
    method: 'network.fetch', url: 'https://api.example.org/path', ...extra,
  } }, () => true);
  let status = 200, text = 'hello', requests = 0;
  t.mock.method(dns, 'lookup', async () => [{ address: '8.8.8.8', family: 4 }]);
  t.mock.method(https, 'request', (url, options, reply) => {
    requests++;
    assert.equal(url.host, domains[0]);
    assert.equal(options.agent, false);
    assert.equal(options.rejectUnauthorized, true);
    assert.deepEqual(options.headers, {});
    return Object.assign(new EventEmitter(), { end() {
      reply(Object.assign(Readable.from([Buffer.from(text)]), {
        statusCode: status, headers: { location: 'https://other.example.org' },
      }));
    } });
  });
  syncBuiltinESMExports();
  t.after(() => { t.mock.restoreAll(); syncBuiltinESMExports(); });
  await assert.rejects(fetch({ headers: { cookie: 'example' } }));
  await assert.rejects(fetch({ url: 'https://other.example.org' }));
  assert.equal(requests, 0);
  assert.deepEqual(await fetch(), { status: 200, text: 'hello' });
  status = 302;
  await assert.rejects(fetch(), /network_denied/);
  assert.equal(requests, 2);
  status = 200; text = 'x'.repeat(1024 * 1024 + 1);
  await assert.rejects(fetch(), /network_denied/);
  const pending = fetch();
  broker.retire(lease);
  await assert.rejects(pending, /network_denied/);
  assert.equal(requests, 3);
  assert.equal(broker.pending.size, 0);
});
