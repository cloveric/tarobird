import { lookup } from 'node:dns/promises';
import { request } from 'node:https';
import { once } from 'node:events';
import { networkInterfaces } from 'node:os';
import { WebSocket } from 'ws';
import { communityDomain, communityNetworkSchema, communityNetworkUrl } from '../../src/client-protocol/local-plugin-package.ts';
import { isPublicPreviewAddress } from '../../src/hub/public-web.ts';

const limit = 1024 * 1024;
function denied() { throw new Error('network_denied'); }

// Pin the validated address on the actual TLS connection. No second lookup,
// redirects, proxy, inherited cookies, credentials or arbitrary request headers.
export async function communityEndpoint(input, domains, resolve = lookup) {
  const url = communityNetworkUrl(input.url, input.method === 'network.fetch' ? 'https:' : 'wss:', domains);
  const answers = await resolve(url.hostname, { all: true });
  const local = new Set(Object.values(networkInterfaces()).flat().map(item => item?.address));
  if (!answers.length || answers.some(item => local.has(item.address) || !isPublicPreviewAddress(item.address))) denied();
  const pin = answers.find(item => item.family === 4) ?? answers[0];
  return { url, options: { agent: false, rejectUnauthorized: true, servername: url.hostname,
    lookup: (_host, options, done) => options.all ? done(null, [pin]) : done(null, pin.address, pin.family) } };
}

async function fetchText({ url, options }, body, signal) {
  const response = await new Promise((done, fail) => {
    const req = request(url, { ...options, signal, method: body === undefined ? 'GET' : 'POST',
      headers: body === undefined ? {} : { 'content-type': 'text/plain;charset=UTF-8' } }, done);
    req.on('error', fail);
    req.end(body);
  });
  if (response.statusCode >= 300 && response.statusCode < 400) {
    response.destroy();
    denied();
  }
  const chunks = [];
  let total = 0;
  for await (const chunk of response) {
    if ((total += chunk.length) > limit) denied();
    chunks.push(chunk);
  }
  return { status: response.statusCode, text: Buffer.concat(chunks).toString('utf8') };
}

// One broker per App window. Only its trusted main document supplies leases
// and approved domains. A guest cannot supply or name another panel's lease.
export class CommunityNetwork {
  pending = new Set();
  sockets = new Map();
  retire(lease) {
    for (const job of this.pending) if (!lease || job.lease === lease) job.stop.abort();
    for (const channel of this.sockets.values()) if (!lease || channel.lease === lease) channel.close();
  }
  async perform({ lease, domains, operation }, active) {
    if (typeof lease !== 'string' || !/^[a-f0-9-]{36}$/.test(lease)) denied();
    if (operation === 'retire') { this.retire(lease); return true; }
    if (!active() || !Array.isArray(domains) || domains.length > 12 || !domains.every(d => typeof d === 'string' && communityDomain(d))) denied();
    const op = communityNetworkSchema.parse(operation);
    const key = lease + '/' + op.socket;
    if (!('url' in op)) {
      const channel = this.sockets.get(key);
      if (!channel || !domains.includes(channel.host) || !channel.active() || channel.ws.readyState !== WebSocket.OPEN) denied();
      if (op.method === 'network.socket.close') { channel.close(); return true; }
      if (op.method === 'network.socket.send') {
        if (channel.ws.bufferedAmount > limit) denied();
        channel.ws.send(op.text);
        return true;
      }
      const text = channel.queue.shift();
      if (text === undefined) return null;
      channel.bytes -= Buffer.byteLength(text);
      return text;
    }
    if (this.pending.size >= 8 || this.sockets.has(key)) denied();
    const job = { lease, stop: new AbortController() };
    const signal = AbortSignal.any([job.stop.signal, AbortSignal.timeout(15000)]);
    this.pending.add(job);
    try {
      // OS lookups cannot be aborted. Release the panel immediately and never
      // use a late answer after timeout or retirement.
      const endpoint = await Promise.race([
        communityEndpoint(op, domains),
        once(signal, 'abort').then(denied),
      ]);
      if (!active() || signal.aborted) denied();
      if (op.method === 'network.fetch') return await fetchText(endpoint, op.body, signal);
      if (this.sockets.size >= 8 || this.sockets.has(key)) denied();
      return await new Promise((done, fail) => {
        const ws = new WebSocket(endpoint.url, { ...endpoint.options, perMessageDeflate: false, maxPayload: limit,
          followRedirects: false, handshakeTimeout: 10000 });
        const close = () => {
          if (this.sockets.get(key) !== channel) return;
          this.sockets.delete(key);
          clearTimeout(channel.deadline);
          ws.terminate();
          fail(new Error('socket_closed'));
        };
        const channel = { lease, active, ws, deadline: setTimeout(close, 300000), host: endpoint.url.hostname, close, queue: [], bytes: 0 };
        this.sockets.set(key, channel);
        ws.on('error', close).on('close', close).once('open', () => active() && !signal.aborted ? done(true) : close());
        ws.on('message', (data, binary) => {
          if (!active() || binary || channel.queue.length >= 64 || channel.bytes + data.length > limit) return close();
          const text = data.toString('utf8');
          channel.bytes += data.length;
          channel.queue.push(text);
        });
      });
    } finally { this.pending.delete(job); }
  }
}
