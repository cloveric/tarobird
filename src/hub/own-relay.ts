import { X509Certificate, createPrivateKey } from "node:crypto";
import { rm } from "node:fs/promises";
import { get } from "node:http";
import { connect, isIP } from "node:net";
import path from "node:path";
import { connect as tlsConnect, rootCertificates, type SecureContextOptions } from "node:tls";
import { z } from "zod";
import { ownRelayViewSchema, type OwnRelayCommand, type OwnRelayProblem, type OwnRelayStep, type OwnRelayView } from "../client-protocol/own-relay.js";
import type { Route } from "../client-protocol/routes.js";
import { probeManagedRelay } from "../host-cli/managed-relay-probe.js";
import { createOwnRelayKeys, ownRelayId, ownRelayKeysSchema, ownRelayLine, OWN_RELAY_TUNNEL_NAME } from "../relay/own-relay-setup.js";
import type { RelaySources } from "../relay/sources.js";
import { RelayTunnel } from "../relay/tunnel.js";
import { JsonStore } from "../state/json-store.js";

/** Keys and certificate of the relay on the owner's server, in owner-only files. */
export const OWN_RELAY_STATE_DIR = "own-relay";
/** Name of these connections in rate limits and logs. */
const SOURCE_ID = "own-relay";
/** While somebody looks at the page, while nobody does, and once it works. */
const WATCHED_MS = 2_500, WAITING_MS = 60_000, READY_MS = 10 * 60_000;
const WATCH_LASTS_MS = 20_000, WATCHED_READY_MS = 30_000;
const DEFAULT_PORTS = { public: 8443, tunnel: 7443 };
const MAX_STATUS_BYTES = 64 * 1024;

const portsSchema = z.object({ public: z.number().int().min(1).max(65535), tunnel: z.number().int().min(1).max(65535) });
const stateSchema = z.object({ address: z.string().min(1).max(253), keys: ownRelayKeysSchema, ports: portsSchema.optional(), chain: z.string().optional(),
  /** The address this Host put on the list of its devices. */
  listed: z.string().optional() });
type State = z.infer<typeof stateSchema>;
type Ports = z.infer<typeof portsSchema>;

/** What port 80 of the server says about this Host. All of it is public. A
 * server that already serves other computers names the ports it would use. */
const statusSchema = z.object({
  v: z.literal(1), publicPort: portsSchema.shape.public, tunnelPort: portsSchema.shape.tunnel,
  chain: z.string().max(MAX_STATUS_BYTES).nullable(), problem: z.string().nullable(), installed: z.boolean().default(true),
});
export type OwnRelayStatus = z.input<typeof statusSchema>;

/** The Host's own side of the relay: a TLS listener on loopback that only the
 * tunnel reaches. */
export type OwnRelayListener = { port: number; update(tls: SecureContextOptions): void; close(): void };
export interface HubOwnRelayOptions {
  stateDir: string;
  publicKey: string;
  sources: RelaySources;
  listen(tls: SecureContextOptions): Promise<OwnRelayListener>;
  /** The addresses the owner's devices get. `replace` refuses when somebody
   * changed them since `read`. */
  routes: { read(): Promise<Route[]>; replace(expected: readonly Route[], next: readonly Route[]): Promise<boolean> };
  onWarning?(code: string): void;
  /** Isolated tests replace the network and the public authorities. */
  readStatus?(address: string, id: string, signal: AbortSignal): Promise<OwnRelayStatus | undefined>;
  portState?(host: string, port: number, signal: AbortSignal): Promise<OwnRelayPortState>;
  authorities?: readonly string[];
  probe?(origin: URL, signal: AbortSignal): Promise<unknown>;
  watchedMs?: number;
}

function readStatus(address: string, id: string, signal: AbortSignal): Promise<OwnRelayStatus | undefined> {
  return new Promise(resolve => {
    const none = () => resolve(undefined);
    const request = get({ host: address, port: 80, path: `/.well-known/tarobird/${id}.json`, agent: false, signal: AbortSignal.any([signal, AbortSignal.timeout(6_000)]) }, response => {
      if (response.statusCode !== 200) { response.destroy(); none(); return; }
      const chunks: Buffer[] = []; let size = 0;
      response.on("error", none);
      response.on("data", (chunk: Buffer) => { size += chunk.length; if (size > MAX_STATUS_BYTES) response.destroy(new Error("too_large")); else chunks.push(chunk); });
      response.once("end", () => { try { resolve(statusSchema.parse(JSON.parse(Buffer.concat(chunks).toString("utf8")))); } catch { none(); } });
    });
    request.once("error", none);
  });
}

/** open: something answers. closed: refused or hung up, so the way there is free
 * but nothing listens yet. blocked: no answer at all. */
export type OwnRelayPortState = "open" | "closed" | "blocked" | "unknown";
/** A connection alone proves nothing: the proxy many owners run on their
 * computer accepts every one. So this waits for the first answer. */
export function ownRelayPortState(host: string, port: number, signal: AbortSignal, timeout = 6_000): Promise<OwnRelayPortState> {
  return new Promise(resolve => {
    const socket = port === 80 ? connect({ host, port }, () => socket.write(`GET / HTTP/1.0\r\nHost: ${host}\r\n\r\n`)) : tlsConnect({ host, port, rejectUnauthorized: false });
    const done = (state: OwnRelayPortState) => { clearTimeout(timer); signal.removeEventListener("abort", stop); resolve(state); socket.destroy(); };
    const stop = () => done("unknown"), timer = setTimeout(() => done("blocked"), timeout);
    signal.addEventListener("abort", stop, { once: true });
    if (signal.aborted) { stop(); return; }
    socket.once(port === 80 ? "data" : "secureConnect", () => done("open"));
    socket.on("error", (error: NodeJS.ErrnoException) => done(error.code === "ECONNREFUSED" || error.code === "ECONNRESET" ? "closed"
      : error.code === "ETIMEDOUT" || error.code === "EHOSTUNREACH" ? "blocked" : error.code?.startsWith("ERR_SSL") ? "open" : "unknown"));
    socket.once("close", () => done("closed"));
  });
}

/** The chain came over plain HTTP. Take it only when it is for our own key and
 * this address, is valid now, and leads to an authority every device trusts. */
export function acceptedOwnRelayChain(chain: string, address: string, key: string, authorities: readonly string[], now = Date.now()): X509Certificate | undefined {
  try {
    const certificates = (chain.match(/-----BEGIN CERTIFICATE-----[^-]+-----END CERTIFICATE-----/g) ?? []).slice(0, 8).map(value => new X509Certificate(value));
    const leaf = certificates[0];
    const valid = (value: X509Certificate) => Date.parse(value.validFrom) <= now && Date.parse(value.validTo) > now;
    if (!leaf || leaf.ca || !leaf.checkPrivateKey(createPrivateKey(key)) || !(isIP(address) ? leaf.checkIP(address) : leaf.checkHost(address)) || !certificates.every(valid)) return undefined;
    for (let index = 1; index < certificates.length; index++) {
      const issuer = certificates[index]!, issued = certificates[index - 1]!;
      if (!issuer.ca || !issued.checkIssued(issuer) || !issued.verify(issuer.publicKey)) return undefined;
    }
    const last = certificates.at(-1)!;
    return authorities.some(value => {
      const authority = new X509Certificate(value);
      return authority.fingerprint256 === last.fingerprint256 || last.checkIssued(authority) && last.verify(authority.publicKey);
    }) ? leaf : undefined;
  } catch { return undefined; }
}

/** The relay on the owner's own server. The owner enters the address and runs
 * one line there. This Host then collects the certificate, opens the tunnel,
 * checks the way in from outside, tells the devices the address and keeps the
 * certificate current. Nobody has to keep the page open for that. */
export class HubOwnRelay {
  private readonly store: JsonStore<State | undefined>;
  private readonly directory: string;
  private readonly id: string;
  private closed = false;
  /** Ends the network work of the current setup when it is replaced or removed. */
  private abort = new AbortController();
  private state?: State;
  private line?: string;
  private listener?: OwnRelayListener;
  private tunnel?: RelayTunnel;
  /** Certificate the listener presents. */
  private presented?: string;
  private validUntil = 0;
  private seen = false;
  private verified = false;
  private listed = false;
  private problem?: OwnRelayProblem;
  private blocked: number[] = [];
  private watchedAt = 0;
  private timer?: ReturnType<typeof setTimeout>;
  private dueAt = Infinity;
  private running?: Promise<void>;
  private queue: Promise<unknown> = Promise.resolve();

  constructor(private readonly options: HubOwnRelayOptions) {
    this.directory = path.join(options.stateDir, OWN_RELAY_STATE_DIR);
    this.store = new JsonStore(path.join(this.directory, "relay.json"), value => stateSchema.parse(value));
    this.id = ownRelayId(options.publicKey);
  }

  async start(): Promise<void> {
    try { this.state = await this.store.read(undefined); }
    catch { this.options.onWarning?.("own_relay_state_unreadable"); return; }
    if (this.state) { this.accepted(this.state); this.schedule(0); }
  }
  /** The certificate this Host holds, when it can still be used. */
  private accepted(state: State, chain = state.chain): X509Certificate | undefined {
    const leaf = chain ? acceptedOwnRelayChain(chain, state.address, state.keys.hubKey, this.options.authorities ?? rootCertificates) : undefined;
    if (chain === state.chain) this.validUntil = leaf ? Date.parse(leaf.validTo) : 0;
    return leaf;
  }

  /** Exact browser origin of the way in, once there is a certificate for it. */
  get origin(): string | undefined {
    const { address, ports, chain } = this.state ?? {};
    return address && ports && chain ? new URL(`https://${address}:${ports.public}`).origin : undefined;
  }

  view(): OwnRelayView {
    const state = this.state;
    if (!state) return { v: 1 };
    this.watchedAt = Date.now();
    this.line ??= ownRelayLine(this.id, state.address, state.keys);
    const step = this.step;
    // Somebody is looking: do not sit out the long pause of an unwatched relay.
    this.schedule(step === "ready" ? WATCHED_READY_MS : this.options.watchedMs ?? WATCHED_MS);
    return ownRelayViewSchema.parse({ v: 1, relay: {
      address: state.address, step, line: this.line, ports: state.ports ?? DEFAULT_PORTS,
      ...(this.origin ? { url: this.origin } : {}), ...(step !== "ready" && this.problem ? { problem: this.problem } : {}),
      ...(step !== "ready" && this.blocked.length ? { blocked: this.blocked } : {}),
    } });
  }
  private get step(): OwnRelayStep {
    if (this.validUntil <= Date.now()) return this.seen ? "certificate" : "server";
    return this.verified && this.listed && this.tunnel?.online ? "ready" : "connecting";
  }

  /** `authorize` consumes the signed command right before anything changes. */
  execute(command: OwnRelayCommand, authorize: () => Promise<void>): Promise<void> {
    const work = this.queue.then(async () => {
      const keep = command.action === "prepare" && this.state?.address === command.address;
      const keys = command.action === "prepare" && !keep ? await createOwnRelayKeys(command.address) : undefined;
      if (this.closed) throw new Error("own_relay_closed");
      await authorize();
      if (keep) return;
      const old = this.state;
      await this.reset();
      // Without it a dead address stays on the list, where the owner can delete it.
      if (old?.listed) await this.list(old).catch(() => this.options.onWarning?.("own_relay_address_left"));
      if (command.action === "prepare") {
        const state = { address: command.address, keys: keys! };
        await this.store.write(state);
        this.state = state;
        this.schedule(0);
      } else await rm(this.directory, { recursive: true, force: true });
    });
    this.queue = work.catch(() => undefined);
    return work;
  }
  private async reset(): Promise<void> {
    this.state = undefined;
    clearTimeout(this.timer); this.dueAt = Infinity;
    this.abort.abort();
    await this.running;
    this.abort = new AbortController();
    this.tunnel?.stop(); this.listener?.close();
    this.tunnel = this.listener = this.presented = this.line = this.problem = undefined;
    this.seen = this.verified = this.listed = false; this.validUntil = 0; this.blocked = [];
  }
  /** Puts `address` on the list in place of the one from before; without an
   * address it only takes that one off. Return only the URL we own. */
  private async list(state: State, address?: string): Promise<string | undefined> {
    for (let attempt = 0; attempt < 3; attempt++) {
      const routes = await this.options.routes.read();
      const next = routes.filter(route => route.name !== "VPS" || route.url !== state.listed || route.url === address);
      const existing = next.find(route => route.url === address);
      if (address && !existing) next.push({ name: "VPS", url: address });
      const unchanged = next.length === routes.length && next.every((route, index) => route === routes[index]);
      if (unchanged || await this.options.routes.replace(routes, next)) {
        // An identical address added by hand works too, but removing this setup must leave it alone.
        return !existing || (existing.name === "VPS" && state.listed === address) ? address : undefined;
      }
    }
    throw new Error("own_relay_address_not_saved");
  }

  async close(): Promise<void> {
    this.closed = true;
    await this.queue;
    await this.reset();
  }

  private schedule(delay: number): void {
    // Whoever asks again keeps an earlier round.
    if (this.closed || !this.state || this.running || Date.now() + delay >= this.dueAt) return;
    clearTimeout(this.timer);
    this.dueAt = Date.now() + delay;
    this.timer = setTimeout(() => {
      this.dueAt = Infinity;
      this.running = this.advance().catch(() => this.options.onWarning?.("own_relay_check_failed")).finally(() => {
        this.running = undefined;
        this.schedule(this.step === "ready" ? READY_MS : Date.now() - this.watchedAt < WATCH_LASTS_MS ? this.options.watchedMs ?? WATCHED_MS : WAITING_MS);
      });
    }, delay);
    this.timer.unref();
  }

  /** One round. Everything that is already in place stays as it is. */
  private async advance(): Promise<void> {
    const state = this.state;
    if (!state) return;
    const current = () => this.state === state && !this.abort.signal.aborted;
    // After a start the devices wait for this. Port 80 may be slow or closed.
    if (this.accepted(state) && !this.presented) await this.open(state, current);
    const [status] = await Promise.all([
      (this.options.readStatus ?? readStatus)(state.address, this.id, this.abort.signal),
      ...(this.step === "ready" ? [] : [this.look(state)]),
    ]);
    if (!current()) return;
    const held = this.accepted(state), offered = status?.chain ? this.accepted(state, status.chain) : undefined;
    // A chain for another key is what an earlier line left on the server.
    this.seen = !!status && status.installed !== false && (!status.chain || !!offered);
    if (status && offered && (!held || Date.parse(offered.validTo) >= Date.parse(held.validTo))) {
      const ports: Ports = { public: status.publicPort, tunnel: status.tunnelPort };
      if (status.chain !== state.chain || ports.public !== state.ports?.public || ports.tunnel !== state.ports?.tunnel) {
        // A renewed certificate alone does not interrupt anything.
        if (ports.public !== state.ports?.public || ports.tunnel !== state.ports?.tunnel) this.verified = this.listed = false;
        Object.assign(state, { chain: status.chain!, ports });
        await this.store.write(state);
        if (!current()) return;
        this.accepted(state);
      }
    } else if (!held) {
      if (status) state.ports = { public: status.publicPort, tunnel: status.tunnelPort };
      this.verified = false;
      this.problem = !this.seen ? undefined : status?.problem === "limited" ? "certificate_limited" : status?.problem ? "certificate_failed" : undefined;
      return;
    }
    await this.open(state, current);
    if (current()) await this.check(state, current);
  }

  /** Which ports the firewall still holds back. A refusal is fine: before the
   * line ran, nothing listens. */
  private async look(state: State): Promise<void> {
    const signal = this.abort.signal, ports = [80, ...Object.values(state.ports ?? DEFAULT_PORTS)];
    const states = await Promise.all(ports.map(port => (this.options.portState ?? ownRelayPortState)(state.address, port, signal)));
    if (!signal.aborted) this.blocked = ports.filter((_, index) => states[index] === "blocked");
  }

  private async open(state: State, current: () => boolean): Promise<void> {
    const ports = state.ports!, tls: SecureContextOptions = { cert: state.chain!, key: state.keys.hubKey, minVersion: "TLSv1.2" };
    if (!this.listener) {
      const listener = await this.options.listen(tls);
      if (!current()) { listener.close(); return; }
      this.listener = listener;
    } else if (this.presented !== state.chain) this.listener.update(tls);
    this.presented = state.chain;
    if (this.tunnel?.options.port === ports.tunnel) return;
    this.tunnel?.stop();
    this.tunnel = new RelayTunnel({
      host: state.address, port: ports.tunnel, servername: OWN_RELAY_TUNNEL_NAME, targetHost: "127.0.0.1", targetPort: this.listener.port,
      tls: { ca: state.keys.tunnelCa, cert: state.keys.clientCertificate, key: state.keys.clientKey },
      onSource: (socket, source) => this.options.sources.register(socket, SOURCE_ID, source),
      onWarning: code => this.options.onWarning?.(`own_relay: ${code}`),
    });
    this.tunnel.start();
  }

  private async check(state: State, current: () => boolean): Promise<void> {
    const tunnel = this.tunnel!, ports = state.ports!, origin = this.origin!;
    const portState = this.options.portState ?? ownRelayPortState, signal = this.abort.signal;
    if (!tunnel.online && !await this.online(tunnel)) {
      const answer = await portState(state.address, ports.tunnel, signal);
      if (current()) this.problem = answer === "closed" ? "tunnel_closed" : undefined;
      return;
    }
    if (!current()) return;
    try {
      await (this.options.probe ?? ((url, signal) => probeManagedRelay(url, this.options.publicKey, undefined, undefined, signal)))(new URL(origin), signal);
      if (!current()) return;
      this.verified = true; this.problem = undefined; this.blocked = [];
    } catch (error) {
      // One failed check does not take a working relay away, a port that no
      // longer answers does.
      const answer = await portState(state.address, ports.public, signal);
      if (!current() || this.verified && answer !== "blocked" && answer !== "closed") return;
      this.verified = false;
      if (answer === "blocked" && !this.blocked.includes(ports.public)) this.blocked = [...this.blocked, ports.public];
      this.problem = answer === "blocked" ? undefined : error instanceof Error && error.message === "managed_relay_probe_identity_mismatch" ? "wrong_server" : "public_closed";
      return;
    }
    try {
      const owned = await this.list(state, origin);
      if (state.listed !== owned) { state.listed = owned; if (current()) await this.store.write(state); }
      if (current()) this.listed = true;
    } catch (error) {
      if (current()) { this.listed = false; this.problem = "not_saved"; }
      throw error;
    }
  }
  private async online(tunnel: RelayTunnel): Promise<boolean> {
    for (let waited = 0; waited < 5_000 && !this.abort.signal.aborted && this.tunnel === tunnel && this.state; waited += 100) {
      if (tunnel.online) return true;
      await new Promise(resolve => setTimeout(resolve, 100));
    }
    return tunnel.online;
  }
}
