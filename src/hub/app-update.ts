import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { appUpdateCommandSchema, type AppUpdateKind, type AppUpdateReport, type AppUpdateView } from "../client-protocol/app-update.js";
import { isRunActive, runSummarySchema } from "../client-protocol/run.js";
import type { HubDatabase } from "./database.js";
import { HubError } from "./store.js";

/** A request nobody acted on (the App stayed closed) does not wait for ever. */
const REQUEST_MS = 24 * 60 * 60_000;
/** How long the App may take from being started to its first report. */
const OPENING_MS = 60_000;

const phases = runSummarySchema.shape.phase.options.filter(isRunActive).map(phase => `'${phase}'`).join(",");
/** Run cards of native background work outlive their message. They are looked for
 * in the newest messages only, so that a large chat database stays cheap. */
const RECENT_MESSAGES = 2000;
/** Conversations in which a Bot is working now, also when it waits for an answer. */
export async function runningConversations(db: Pick<HubDatabase, "get">): Promise<number> {
  const row = await db.get<{ count: number }>(`SELECT COUNT(*) AS count FROM (
    SELECT d.bot_id AS bot, m.conversation_id AS conversation FROM bots b JOIN deliveries d ON d.bot_id=b.id AND d.status='pending' AND d.dispatched=1
      JOIN messages m ON m.id=d.message_id WHERE b.online=1
    UNION SELECT m.author_id, m.conversation_id FROM messages m JOIN bots b ON b.id=m.author_id AND b.online=1 WHERE m.author_type='bot' AND m.status IN ('pending','streaming')
    UNION SELECT m.author_id, m.conversation_id FROM messages m JOIN bots b ON b.id=m.author_id AND b.online=1
      WHERE m.rowid>(SELECT COALESCE(MAX(rowid),0) FROM messages)-${RECENT_MESSAGES} AND m.author_type='bot' AND m.status!='deleted' AND instr(m.blocks_json,'"phase"')>0
        AND EXISTS(SELECT 1 FROM json_each(m.blocks_json) block WHERE json_extract(block.value,'$.extra.nativeRun.phase') IN (${phases}) OR json_extract(block.value,'$.extra.scopedRun.phase') IN (${phases})))`);
  return row?.count ?? 0;
}

export type InstalledApp = { platform: "darwin" | "win32"; target: string };
/** The TaroBird App this Host was installed with, from the Host's own files. */
export function installedApp(file = fileURLToPath(import.meta.url)): InstalledApp | undefined {
  const mac = /^(\/.+\.app)\/Contents\/Resources\/host\//.exec(file)?.[1];
  if (mac) return { platform: "darwin", target: mac };
  const windows = /^([A-Za-z]:\\.+)\\resources\\host\\/i.exec(file)?.[1];
  return windows ? { platform: "win32", target: `${windows}\\tarocub-client.exe` } : undefined;
}
/** Only the App's normal folder: started without arguments, it would otherwise
 * open another Host than the one that was asked. */
function belongsToInstalledApp(stateDir: string): boolean {
  const roots = process.platform === "darwin" ? [path.join(os.homedir(), "Library", "Application Support")] : [process.env.APPDATA, process.env.LOCALAPPDATA];
  return roots.some(root => !!root && !path.relative(root, stateDir).startsWith("..") && /^com\.taro(?:bot|cub)\.client(?:[\\/]|$)/.test(path.relative(root, stateDir)));
}
/** Starts the App in the background, the way the desktop itself would. */
export function openInstalledApp(app: InstalledApp, run: typeof spawn = spawn): Promise<boolean> {
  return new Promise(resolve => {
    const child = app.platform === "darwin" ? run("/usr/bin/open", ["-g", "-j", app.target], { stdio: "ignore" })
      // Explorer gives the App the desktop's own environment, not this Host's.
      : run(path.win32.join(process.env.SystemRoot ?? "C:\\Windows", "explorer.exe"), [app.target], { stdio: "ignore", windowsHide: true });
    child.once("error", () => resolve(false));
    // Explorer reports 1 even when it worked.
    child.once("close", code => resolve(app.platform === "win32" || code === 0));
  });
}

export interface AppUpdateOptions {
  stateDir: string;
  version(): Promise<string>;
  running(): Promise<number>;
  /** Whether this device has an open connection. */
  connected(deviceId: string): boolean;
  changed(view: AppUpdateView): void;
  kind?: AppUpdateKind;
  /** Undefined when there is no App this Host could start. */
  openApp?: (() => Promise<boolean>) | undefined;
  now?: () => number;
}
/** Passes "please update" to the App on this computer and tells the owner's
 * devices how far it is. Kept in memory: the App reports again when it returns. */
export class HubAppUpdate {
  private readonly kind: AppUpdateKind;
  private readonly openApp: (() => Promise<boolean>) | undefined;
  private readonly now: () => number;
  private request?: { id: string; at: number };
  private report?: AppUpdateReport & { deviceId: string };
  private openingUntil = 0;
  private timer?: ReturnType<typeof setTimeout>;
  private closed = false;
  private published = 0;
  private sequence = 0;
  constructor(private readonly options: AppUpdateOptions) {
    const app = installedApp();
    this.kind = options.kind ?? (app ? "app" : existsSync("/.dockerenv") ? "docker" : "cli");
    this.openApp = "openApp" in options ? options.openApp : app && belongsToInstalledApp(options.stateDir) ? () => openInstalledApp(app) : undefined;
    this.now = options.now ?? Date.now;
  }
  private get appOpen(): boolean { return !!this.report && this.options.connected(this.report.deviceId); }
  async view(): Promise<AppUpdateView> {
    // Slow parts first: from here on the answer and its number belong to one moment.
    const [version, running] = await Promise.all([this.options.version(), this.options.running()]);
    if (this.request && this.request.at + REQUEST_MS <= this.now()) this.request = undefined;
    const { deviceId: _device, ...app } = this.report ?? { deviceId: "" };
    return {
      v: 1, seq: ++this.sequence, version, kind: this.report ? "app" : this.kind, appOpen: this.appOpen,
      opening: !this.appOpen && this.now() < this.openingUntil, running,
      request: this.request ? { id: this.request.id } : null, app: this.report ? app as AppUpdateReport : null,
    };
  }
  /** For a device that asks. While an update waits for tasks, the App here asks
   * every few seconds: the other devices then see the new number too. */
  async read(): Promise<AppUpdateView> {
    const view = await this.view();
    if (view.request && view.running !== this.published) this.announce(view);
    return view;
  }
  /** One command. `local`: the device is the App (or CLI) on this computer. */
  async command(raw: unknown, device: { id: string; local(): Promise<boolean> }): Promise<AppUpdateView> {
    const command = appUpdateCommandSchema.parse(raw);
    if (command.action === "start") await this.start();
    else if (command.action === "cancel") {
      if (!command.requestId || command.requestId === this.request?.id) this.request = undefined;
    } else {
      if (!await device.local()) throw new HubError("local_controller_required", 403);
      this.report = { ...command.report, deviceId: device.id }; this.openingUntil = 0;
      if (this.request && command.finished === this.request.id) this.request = undefined;
    }
    return this.publish();
  }
  private async start(): Promise<void> {
    if (this.kind !== "app" && !this.report) throw new HubError("app_update_by_hand", 409);
    this.request ??= { id: randomUUID(), at: this.now() };
    if (this.appOpen || !this.openApp || this.now() < this.openingUntil) return;
    this.openingUntil = this.now() + OPENING_MS;
    if (!await this.openApp().catch(() => false)) this.openingUntil = 0;
    else {
      clearTimeout(this.timer);
      this.timer = setTimeout(() => { if (!this.closed) void this.publish().catch(() => undefined); }, OPENING_MS + 500); this.timer.unref();
    }
  }
  private async publish(): Promise<AppUpdateView> {
    const view = await this.view(); this.announce(view); return view;
  }
  private announce(view: AppUpdateView): void {
    const { notes: _notes, ...app } = view.app ?? {}; this.published = view.running;
    if (!this.closed) this.options.changed({ ...view, app: view.app ? app as AppUpdateReport : null });
  }
  /** A device went away: when it was the App here, the others should see that. */
  disconnected(deviceId: string): void {
    if (!this.closed && this.report?.deviceId === deviceId && !this.appOpen) void this.publish().catch(() => undefined);
  }
  close(): void { this.closed = true; clearTimeout(this.timer); }
}
