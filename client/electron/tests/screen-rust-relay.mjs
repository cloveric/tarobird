// Optional loopback fixture for the standalone Rust relay. Keep the real
// control connection and cut only the media path, without firewall changes.
import { spawn } from 'node:child_process';
import { createSocket } from 'node:dgram';
import { once } from 'node:events';
import { writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import path from 'node:path';

const local = '127.0.0.1';

async function ports() {
  const servers = [createServer(), createServer(), createServer()];
  try {
    for (const server of servers) {
      server.listen(0, local);
      await once(server, 'listening');
    }
    return servers.map(server => server.address().port);
  } finally {
    await Promise.all(servers.map(server => new Promise(resolve => server.close(resolve))));
  }
}

export async function rustScreenRelay(binary, run, fingerprint, wait) {
  const [publicPort, tunnelPort, healthPort] = await ports();
  const config = {
    publicHost: local, publicPort, tunnelHost: local, tunnelPort, healthPort, serverName: local,
    clientFingerprint256: fingerprint, tls: { ca: 'ca.pem', cert: 'relay.pem', key: 'relay.key' },
    screenUdp: { address: local, hosts: [fingerprint] },
  };
  await writeFile(path.join(run, 'relay.json'), JSON.stringify(config), { mode: 0o600 });
  const child = spawn(path.resolve(binary), ['--config', 'relay.json'], { cwd: run, stdio: ['ignore', 'ignore', 'inherit'] });
  await once(child, 'spawn');
  const health = async () => (await fetch('http://' + local + ':' + healthPort + '/health', { signal: AbortSignal.timeout(1000) })).json();
  const entrance = createSocket('udp4'), peers = new Map();
  let paused = false, dropped = 0;
  const close = async () => {
    for (const peer of peers.values()) peer.close();
    if (entrance.listenerCount('message')) entrance.close();
    if (child.exitCode === null && !child.signalCode) {
      const exited = once(child, 'exit');
      child.kill();
      await exited;
    }
  };
  try {
    await wait(async () => {
      if (child.exitCode !== null || child.signalCode) throw new Error('Rust relay stopped during startup');
      return health().then(s => s.screenUdp.listening, () => false);
    });
    // One stable loopback mapping per peer. Only the TURN server URL
    // changes. The ICE relay candidate, credentials and packet bytes do not.
    entrance.bind(0, local);
    await once(entrance, 'listening');
    entrance.on('message', (data, origin) => {
      if (origin.address !== local || !origin.port) return;
      if (paused) { dropped++; return; }
      let peer = peers.get(origin.port);
      if (!peer) {
        if (peers.size >= 32) throw new Error('too many fixture endpoints');
        peer = createSocket('udp4');
        peers.set(origin.port, peer);
        peer.on('message', (response, from) => {
          if (from.address !== local || from.port !== tunnelPort) return;
          if (paused) { dropped++; return; }
          entrance.send(response, origin.port, local);
        });
        peer.bind(0, local);
      }
      peer.send(data, tunnelPort, local);
    });
    return {
      status: await health(), health, close,
      proxyPort: entrance.address().port,
      screenUdp: { close() { paused = true; } },
      restore() {
        if (!paused || !dropped) throw new Error('fixture did not interrupt real UDP packets');
        paused = false;
      },
    };
  } catch (error) { await close(); throw error; }
}
