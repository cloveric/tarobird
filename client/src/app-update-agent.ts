import type { AppUpdateCommand, AppUpdateReport, AppUpdateView } from "../../src/client-protocol/app-update.js";
import type { ConnectionState, HubConnection } from "./connection.js";
import type { UpdateController, UpdateState } from "./update-controller.js";

/** This computer's own Host, as far as updating needs it. */
export type AgentHost = Pick<HubConnection, "subscribe" | "refreshAppUpdate" | "appUpdateCommand"> & { state: Pick<ConnectionState, "status" | "appUpdate" | "appUpdateAvailable"> };
export type AgentState = { /** A request of the owner is being carried out. */ active: boolean; /** Tasks still running here; the update waits for them. */ waiting?: number };
type Updater = Pick<UpdateController, "check" | "download" | "install" | "cancelDownload" | "cancelInstall" | "subscribe"> & { state: UpdateState };

const POLL_MS = 5000, REPORT_MS = 1000;
/** Remembered across the restart that ends an installation: the same request
 * must never install twice, or a failing installer would restart for ever. */
const ATTEMPT_KEY = "tarobird-app-update-attempt";
const attempts = {
  get: () => { try { return localStorage.getItem(ATTEMPT_KEY); } catch { return null; } },
  set: (id: string) => { try { localStorage.setItem(ATTEMPT_KEY, id); } catch { /* private mode: the Host's restart still ends the request */ } },
};

/** Carries out "please update" on the computer it was sent to: the App's own
 * updater checks, downloads and verifies; this only waits until no task is
 * running there and says how far it is. */
export class AppUpdateAgent {
  private host?: AgentHost;
  private stops: (() => void)[] = [];
  private request?: string;
  /** The last request that ended here; the Host is told until it has let go of it. */
  private done?: string;
  private failure?: string;
  private value: AgentState = { active: false };
  private listeners = new Set<() => void>();
  private sent = ""; private sentAt = 0; private timer?: ReturnType<typeof setTimeout>;
  private wake?: () => void;
  private seen: unknown[] = [];
  constructor(private readonly updater: Updater, private readonly options: { attempts?: typeof attempts; pollMs?: number; reportMs?: number } = {}) {}
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  snapshot = () => this.value;

  attach(host: AgentHost | undefined): () => void {
    this.detach(); this.host = host; this.sent = "";
    if (host) {
      this.stops = [host.subscribe(() => {
        // Connections report every message; almost none of that concerns updates.
        const { status, appUpdate, appUpdateAvailable } = host.state, seen = [status, appUpdate, appUpdateAvailable];
        if (seen.some((value, index) => value !== this.seen[index])) { this.seen = seen; this.hostChanged(); }
      }), this.updater.subscribe(() => this.hostChanged())];
      this.hostChanged();
    }
    return () => { if (this.host === host) this.detach(); };
  }
  private detach() { this.stops.splice(0).forEach(stop => stop()); clearTimeout(this.timer); this.timer = undefined; this.host = undefined; }
  private get online() { return this.host?.state.status === "online" && this.host.state.appUpdateAvailable === true; }
  private set(value: AgentState) { this.value = value; this.listeners.forEach(listener => listener()); this.report(); }

  private hostChanged() {
    if (!this.online) { this.sent = ""; return; }
    const view = this.host!.state.appUpdate;
    if (!view) return;
    this.report();
    const wanted = view.request?.id;
    if (this.request) { if (wanted !== this.request) this.stop(); return; }
    if (wanted && wanted !== this.done && this.updater.state.phase !== "initial") void this.run(wanted);
  }
  /** Skipped here or on another device. An installation that has begun goes on. */
  private stop() {
    this.request = undefined; this.set({ active: false }); this.wake?.();
    void this.updater.cancelInstall();
  }
  async skip(): Promise<void> {
    const request = this.host?.state.appUpdate?.request;
    if (this.host && request) await this.host.appUpdateCommand({ action: "cancel", requestId: request.id });
  }

  private async run(id: string) {
    const known = this.options.attempts ?? attempts, mine = () => this.request === id;
    this.request = id; this.failure = undefined; this.set({ active: true });
    try {
      await this.updater.check();
      if (known.get() === id) {
        // Back after the installation of this very request.
        if (this.updater.state.phase !== "current") throw new Error("github_update_install");
        return;
      }
      if (mine() && this.updater.state.phase === "available") await this.updater.download();
      while (mine()) {
        const state = this.updater.state;
        if (state.phase === "current") return;
        if (state.noticeOnly) throw new Error("linux_update_notice_only");
        if (state.phase !== "ready" && !(state.phase === "available" && !state.canBackgroundDownload)) throw new Error(state.error ?? (state.phase === "login-required" ? "github_update_login_required" : "github_update_configuration"));
        // Unknown (the Host does not answer) is not "no tasks".
        const running = await this.running();
        if (!mine()) return;
        if (running !== 0) { this.set({ active: true, ...(running ? { waiting: running } : {}) }); await this.sleep(); continue; }
        this.set({ active: true }); known.set(id);
        await this.updater.install();
        const after = this.updater.state;
        if (after.phase === "installed") return; // The App restarts by itself.
        known.set("");
        // A task began in the last moment: the updater gave up and kept the download.
        if (after.phase === "ready" && after.error === "github_update_host" && await this.running() !== 0) continue;
        throw new Error(after.error ?? "github_update_failed");
      }
    } catch (error) {
      if (mine()) this.failure = error instanceof Error && /^[a-z0-9_]{1,64}$/.test(error.message) ? error.message : "github_update_failed";
    } finally {
      if (mine()) { this.request = undefined; this.done = id; this.set({ active: false }); }
    }
  }
  private async running(): Promise<number | undefined> {
    try { return this.online ? (await this.host!.refreshAppUpdate())?.running : undefined; } catch { return undefined; }
  }
  private sleep(): Promise<void> {
    return new Promise(resolve => { const timer = setTimeout(resolve, this.options.pollMs ?? POLL_MS); this.wake = () => { clearTimeout(timer); resolve(); }; });
  }

  private current(): AppUpdateReport | undefined {
    const s = this.updater.state, active = this.value.active;
    if (!s.version || s.phase === "initial") return undefined;
    const report = (phase: AppUpdateReport["phase"], more: Partial<AppUpdateReport> = {}): AppUpdateReport => ({
      version: s.version!, phase, ...(s.nextVersion ? { nextVersion: s.nextVersion } : {}), ...(s.notes && s.nextVersion ? { notes: s.notes.slice(0, 16 * 1024) } : {}), ...more,
    });
    if (this.failure && !active) return report("failed", { error: this.failure });
    const percent = s.total ? { percent: Math.min(100, Math.round((s.bytes ?? 0) / s.total * 100)) } : {};
    switch (s.phase) {
      case "checking": return active ? report("checking") : undefined;
      case "available": return report(s.noticeOnly ? "manual" : active ? "checking" : "available");
      case "downloading": return report("downloading", percent);
      case "ready": return report(active ? "waiting" : "available");
      case "installing": return s.installStage === "downloading" ? report("downloading", percent) : report(s.installStage === "waiting" ? "waiting" : "installing");
      case "installed": case "restart-required": return report("installing");
      case "recovery-required": return report("failed", { error: "github_update_recovery" });
      case "disabled": return report("manual");
      default: return report("current");
    }
  }
  /** Tells the Host, at most once a second, and only what changed. */
  private report() {
    if (!this.online) return;
    const report = this.current(), wanted = this.host!.state.appUpdate?.request?.id;
    if (!report) return;
    const finished = !this.request && wanted && wanted === this.done ? wanted : undefined, text = JSON.stringify([report, finished]);
    if (text === this.sent) return;
    // The end of a request goes out at once: the App may be about to restart.
    const wait = finished ? 0 : this.sentAt + (this.options.reportMs ?? REPORT_MS) - Date.now();
    if (wait > 0) { this.later(wait); return; }
    clearTimeout(this.timer); this.timer = undefined; this.sent = text; this.sentAt = Date.now();
    this.host!.appUpdateCommand({ action: "report", report, ...(finished ? { finished } : {}) }).catch(() => { this.sent = ""; if (this.online) this.later(POLL_MS); });
  }
  private later(ms: number) { this.timer ??= setTimeout(() => { this.timer = undefined; this.report(); }, ms); }
}

/** This computer when it runs no Host: no tasks to wait for and nobody else who
 * could ask, so the request stays inside this App. */
export class AppWithoutHost implements AgentHost {
  state: AgentHost["state"] & { appUpdate: AppUpdateView } = { status: "online", appUpdateAvailable: true,
    appUpdate: { v: 1, seq: 0, version: "", kind: "app", appOpen: true, opening: false, running: 0, request: null, app: null } };
  private listeners = new Set<() => void>();
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  refreshAppUpdate = async () => this.state.appUpdate;
  appUpdateCommand = async (command: AppUpdateCommand) => {
    const old = this.state.appUpdate;
    if (command.action === "cancel" && command.requestId && command.requestId !== old.request?.id) return old;
    const appUpdate: AppUpdateView = command.action === "start" ? { ...old, request: old.request ?? { id: crypto.randomUUID() } } : command.action === "cancel" ? { ...old, request: null }
      : { ...old, version: command.report.version, app: command.report, request: command.finished && command.finished === old.request?.id ? null : old.request };
    this.state = { ...this.state, appUpdate }; this.listeners.forEach(listener => listener());
    return appUpdate;
  };
}
