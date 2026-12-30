import type { AppUpdateKind, AppUpdateView } from "../../src/client-protocol/app-update.js";
import type { ConnectionState, HubConnection } from "./connection.js";

export type FleetConnection = Pick<HubConnection, "subscribe" | "refreshAppUpdate" | "appUpdateCommand"> & { state: Pick<ConnectionState, "status" | "appUpdate" | "appUpdateAvailable" | "hostPlatform"> };
/** The computer this App runs on, when it has no Host of its own. */
export const APP_ONLY_ID = "this-app";
export interface FleetHost { id: string; name: string; /** The computer this App runs on; a phone has none. */ local: boolean; connection?: FleetConnection }

/** `old`: its Host does not know this feature yet. `manual`: CLI, Docker or a Linux App.
 * `closed`: asked to update, but no App is open there to do it. */
export type ComputerState = "latest" | "updated" | "available" | "queued" | "opening" | "starting" | "downloading" | "waiting" | "installing" | "failed" | "closed" | "manual" | "old" | "offline" | "unknown";
export interface ComputerRow {
  id: string; name: string; local: boolean; state: ComputerState; version?: string; running: number;
  percent?: number; error?: string; kind?: AppUpdateKind; platform?: string;
  /** Part of the update that is going on now. */
  busy: boolean;
}
export interface FleetState {
  rows: ComputerRow[];
  /** The newest version any of the updaters found on GitHub. */
  target?: string; notes?: string;
  updatable: number; running: boolean; done: number; total: number;
}

/** Numbers first; a pre-release is older than its release. */
export function newerVersion(left: string, right: string): boolean {
  const parse = (value: string) => { const [core = "", pre] = value.split("+")[0]!.split(/-(.*)/s); return { core: core.split(".").map(part => Number.parseInt(part, 10) || 0), pre }; };
  const a = parse(left), b = parse(right);
  for (let index = 0; index < 3; index++) if ((a.core[index] ?? 0) !== (b.core[index] ?? 0)) return (a.core[index] ?? 0) > (b.core[index] ?? 0);
  return !a.pre && !!b.pre;
}

/** An installation closes the App and usually the Host with it. */
const RESTART_MS = 5 * 60_000;
/** One computer that hangs does not keep this one from its update for ever. */
const HOLD_MS = 15 * 60_000;
const TICK_MS = 5000;
const BUSY_STATES = new Set<ComputerState>(["queued", "opening", "starting", "waiting", "installing", "closed"]);
const HOLDS = new Set<ComputerState>(["opening", "starting", "downloading", "installing"]);
const COUNTED = new Set<ComputerState>(["latest", "updated", "available", "failed", "downloading", ...BUSY_STATES]);

const inProgress = (view: AppUpdateView | undefined) => !!view && (!!view.request && view.appOpen || view.app?.phase === "installing");
export function computerRow(host: FleetHost, context: { target?: string; queued: boolean; started: boolean; offlineFor: number }): ComputerRow {
  const s = host.connection?.state, view = s?.appUpdate, app = view?.app ?? undefined, version = app?.version ?? view?.version;
  const row = (state: ComputerState, more: Partial<ComputerRow> = {}): ComputerRow => ({
    id: host.id, name: host.name, local: host.local, state, running: view?.running ?? 0, busy: BUSY_STATES.has(state) || state === "downloading" && !!view?.request,
    ...(version ? { version } : {}), ...(view ? { kind: view.kind } : {}), ...(s?.hostPlatform ? { platform: s.hostPlatform } : {}), ...more,
  });
  if (s?.status !== "online") return row(inProgress(view) && context.offlineFor < RESTART_MS ? "installing" : "offline");
  if (!s.appUpdateAvailable) return row("old", { version: undefined });
  if (!view) return row("unknown");
  if (context.queued && !view.request) return row("queued");
  const percent = app?.percent === undefined ? {} : { percent: app.percent };
  if (view.request) {
    if (!view.appOpen) return row(view.opening ? "opening" : "closed");
    return app?.phase === "downloading" ? row("downloading", percent) : app?.phase === "waiting" ? row("waiting") : app?.phase === "installing" ? row("installing") : row("starting");
  }
  if (view.appOpen && app?.phase === "installing") return row("installing");
  if (view.appOpen && app?.phase === "downloading") return row("downloading", percent);
  if (!context.target || !version || !newerVersion(context.target, version)) return row(context.started ? "updated" : "latest");
  if (view.kind !== "app" || app?.phase === "manual") return row("manual");
  return app?.phase === "failed" ? row("failed", { error: app.error ?? "github_update_failed" }) : row("available");
}

/** All computers of the owner and the update that was started from this device.
 * Each computer carries its own part out by itself; closing this App only stops
 * the wish that this computer goes last. */
export class UpdateFleet {
  private hosts: FleetHost[] = [];
  private stops: (() => void)[] = [];
  private queue = false;
  /** Commands on their way to the other computers. */
  private sending = 0;
  /** Stop may be pressed before the first reply. Keep the intent until a frame or the POST gives us the request id. */
  private starting = new Map<string, { connection: FleetConnection; stopped: boolean }>();
  private started = new Map<string, number>();
  private refused = new Map<string, string>();
  private offline = new Map<string, number>();
  private listeners = new Set<() => void>();
  private timer?: ReturnType<typeof setInterval>;
  private seen: unknown[] = [];
  private found?: { version: string; notes?: string };
  private state: FleetState = { rows: [], updatable: 0, running: false, done: 0, total: 0 };
  constructor(private readonly now: () => number = Date.now) {}
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  snapshot = () => this.state;

  /** What the updater of this App found, also while its own Host does not run. */
  setFound(version?: string, notes?: string): void {
    if (this.found?.version === version && this.found?.notes === notes) return;
    this.found = version ? { version, ...(notes ? { notes } : {}) } : undefined; this.changed();
  }
  setHosts(hosts: FleetHost[]): void {
    this.stops.splice(0).forEach(stop => stop());
    this.hosts = hosts;
    this.stops = hosts.flatMap(host => host.connection ? [host.connection.subscribe(() => this.connectionChanged())] : []);
    this.changed();
  }
  /** Connections report every message; almost none of that concerns updates. */
  private connectionChanged(): void {
    const seen = this.hosts.flatMap(({ connection }) => connection ? [connection.state.status, connection.state.appUpdate, connection.state.appUpdateAvailable, connection.state.hostPlatform] : []);
    if (seen.length === this.seen.length && seen.every((value, index) => value === this.seen[index])) return;
    this.seen = seen; this.changed();
  }
  async refresh(): Promise<void> {
    await Promise.all(this.hosts.map(host => host.connection?.state.status === "online" ? host.connection.refreshAppUpdate().catch(() => undefined) : undefined));
  }
  private compute(): FleetState {
    const now = this.now(), found = this.hosts.flatMap(host => { const app = host.connection?.state.appUpdate?.app; return app?.nextVersion ? [{ version: app.nextVersion, notes: app.notes }] : []; });
    if (this.found) found.push({ version: this.found.version, notes: this.found.notes });
    const best = found.sort((a, b) => newerVersion(a.version, b.version) ? -1 : newerVersion(b.version, a.version) ? 1 : Number(!!b.notes) - Number(!!a.notes))[0];
    const target = best?.version;
    const rows = this.hosts.map(host => {
      if (host.connection?.state.status === "online") this.offline.delete(host.id); else if (!this.offline.has(host.id)) this.offline.set(host.id, now);
      const row = computerRow(host, { target, queued: this.queue && host.local, started: this.started.has(host.id), offlineFor: now - (this.offline.get(host.id) ?? now) });
      if (this.starting.has(host.id) && (row.state === "available" || row.state === "failed")) return { ...row, state: "starting" as const, busy: true };
      const refused = this.refused.get(host.id);
      return refused && row.state === "available" ? { ...row, state: "failed" as const, error: refused } : row;
    });
    return {
      rows, ...(target ? { target } : {}), ...(best?.notes ? { notes: best.notes } : {}),
      updatable: rows.filter(row => row.state === "available" || row.state === "failed").length, running: rows.some(row => row.busy),
      done: rows.filter(row => row.state === "latest" || row.state === "updated").length, total: rows.filter(row => COUNTED.has(row.state)).length,
    };
  }
  private changed(): void {
    for (const [id, pending] of this.starting) {
      const request = pending.connection.state.appUpdate?.request;
      if (!request) continue;
      this.starting.delete(id);
      if (pending.stopped) void this.cancel(pending.connection, request.id);
    }
    const next = this.compute();
    if (JSON.stringify(next) !== JSON.stringify(this.state)) { this.state = next; this.listeners.forEach(listener => listener()); }
    // Only while something is going on: offline time and the hold run out without any message.
    if (this.state.running && !this.timer) this.timer = setInterval(() => this.changed(), TICK_MS);
    else if (!this.state.running && this.timer) { clearInterval(this.timer); this.timer = undefined; }
    if (this.queue) this.advance();
  }
  /** This computer goes last: its restart closes the page that shows the others. */
  private advance(): void {
    if (this.sending) return;
    const local = this.hosts.find(host => host.local), now = this.now();
    if (!local) { this.queue = false; return; }
    if (this.state.rows.some(row => !row.local && this.started.has(row.id) && HOLDS.has(row.state) && now - this.started.get(row.id)! < HOLD_MS)) return;
    this.queue = false; void this.start(local.id);
  }
  async start(id: string): Promise<void> {
    const host = this.hosts.find(item => item.id === id);
    if (!host?.connection || this.starting.has(id) || host.connection.state.appUpdate?.request) return;
    const pending = { connection: host.connection, stopped: false };
    this.starting.set(id, pending);
    this.started.set(id, this.now()); this.refused.delete(id); this.changed();
    try {
      const view = await host.connection.appUpdateCommand({ action: "start" });
      if (this.starting.get(id) === pending && pending.stopped && view.request) {
        this.starting.delete(id);
        await this.cancel(pending.connection, view.request.id);
      }
    } catch { if (!pending.stopped && this.starting.get(id) === pending) this.refused.set(id, "github_update_failed"); }
    finally {
      if (this.starting.get(id) === pending) this.starting.delete(id);
      this.changed();
    }
  }
  async startAll(): Promise<void> {
    const rows = this.state.rows.filter(row => row.state === "available" || row.state === "failed"), others = rows.filter(row => !row.local), local = rows.find(row => row.local);
    if (!others.length) { if (local) await this.start(local.id); return; }
    this.queue = !!local; this.sending++; this.changed();
    try { await Promise.all(others.map(row => this.start(row.id))); } finally { this.sending--; }
    this.changed();
  }
  private async cancel(connection: FleetConnection, requestId: string): Promise<void> {
    await connection.appUpdateCommand({ action: "cancel", requestId }).catch(() => undefined);
  }
  async skip(id: string): Promise<void> {
    const host = this.hosts.find(item => item.id === id); this.started.delete(id);
    if (host?.local) this.queue = false;
    const pending = this.starting.get(id);
    if (pending) pending.stopped = true;
    else if (host?.connection?.state.appUpdate?.request) await this.cancel(host.connection, host.connection.state.appUpdate.request.id);
    this.changed();
  }
  async stop(): Promise<void> {
    this.queue = false;
    const ids = new Set([...this.starting.keys(), ...this.state.rows.filter(row => row.busy).map(row => row.id)]);
    await Promise.all([...ids].map(id => this.skip(id)));
    this.changed();
  }
}
