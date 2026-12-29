import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { mkdir, readFile, rename, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { z } from 'zod';
import { ISLAND_CSP, ISLAND_FROM_PAGE, ISLAND_HEIGHT, ISLAND_ORIGIN, ISLAND_TO_PAGE, ISLAND_URL, ISLAND_WIDTH } from './island-contract.mjs';
import { pickElectronCopy, resolveElectronLocale } from './locale.mjs';

export const ISLAND_COMMAND = 'desktop_island';
export const ISLAND_EVENT = 'desktop-island';
const FILES = { '/island.html': 'text/html; charset=utf-8', '/island.js': 'text/javascript; charset=utf-8', '/island.css': 'text/css; charset=utf-8' };
const MAX_AVATARS = 48, IDLE_CLOSE_MS = 60_000, MAX_CRASHES = 3;

const id = z.string().regex(/^[A-Za-z0-9_-]{1,128}$/);
const target = { hostId: z.string().regex(/^hub_[a-f0-9]{64}$/), registrationId: z.uuid(), conversationId: id };
const rowSchema = z.object({
  ...target, title: z.string().max(160), botName: z.string().max(120), hostName: z.string().max(120),
  state: z.enum(['approval', 'question', 'failed', 'done', 'working']), since: z.number().finite(), avatar: z.string().min(1).max(320),
  text: z.string().max(600), detail: z.string().max(4000).optional(), requestId: z.string().min(1).max(256).optional(),
  allow: z.boolean().optional(), deny: z.boolean().optional(), reply: z.boolean().optional(),
}).strict();
const quotaSchema = z.object({ name: z.string().max(80), left: z.number().min(0).max(100),
  resetsAt: z.number().finite(), emptyAt: z.number().finite().nullable(), note: z.string().max(160) }).strict();
const eye = z.object({ x: z.number(), y: z.number(), w: z.number(), h: z.number() }).strict();
const picture = z.string().max(600_000).regex(/^data:image\/(?:png|webp|jpeg);base64,[A-Za-z0-9+/=]+$/);
const commandSchema = z.discriminatedUnion('action', [
  z.object({ action: z.literal('get') }).strict(),
  z.object({ action: z.literal('set'), enabled: z.boolean() }).strict(),
  z.object({ action: z.literal('update'), rows: z.array(rowSchema).max(24), more: z.number().int().nonnegative(), quotas: z.array(quotaSchema).max(3),
    labels: z.record(z.string().max(40), z.string().max(200)), motion: z.boolean(), lang: z.string().max(16) }).strict(),
  z.object({ action: z.literal('avatar'), key: z.string().min(1).max(320), src: picture, foot: z.number().min(0).max(1), round: z.boolean(),
    eyes: z.tuple([eye, eye]).optional(), ink: z.string().regex(/^#[0-9a-f]{6}$/).optional() }).strict(),
  z.object({ action: z.literal('result'), id, ok: z.boolean() }).strict(),
]);
const pageSchema = z.discriminatedUnion('type', [
  z.object({ type: z.enum(['ready', 'menu']) }).strict(),
  z.object({ type: z.literal('idle'), seq: z.number().int().nonnegative() }).strict(),
  z.object({ type: z.enum(['hit', 'typing']), on: z.boolean() }).strict(),
  z.object({ type: z.literal('act'), id, act: z.enum(['open', 'allow', 'deny', 'reply', 'read']), hostId: target.hostId, conversationId: id,
    requestId: z.string().min(1).max(256).optional(), text: z.string().trim().min(1).max(8000).optional() }).strict(),
]);

/** On Windows use the primary work area in DIP, clear of the taskbar.
 * On macOS position by the shape of the panel. Electron has
 * no camera API, but a built-in screen taller than 16:10 always has a cutout,
 * and a mode that stops below the camera reports 16:10 again.
 * - Notch, 1.538 to 1.547 (every MacBook Pro 14/16 since 2021 and Air since M2
 *   except the next group): the shape joins the notch and text keeps beside it.
 * - Dynamic Island, 1.523 to 1.532 (MacBook Pro with PROLED XDR, 2026): the
 *   shape floats in the menu bar around Apple's own island at rest, which is
 *   about 1.3 by .7 menu bars, and grows from there. `top` is its distance from
 *   the screen edge. Apps are not told when Apple's island opens. */
export function islandPlace(display, platform = process.platform) {
  const { x, y, width, height } = platform === 'win32' ? display.workArea : display.bounds;
  const wide = Math.min(ISLAND_WIDTH, width);
  const bounds = { x: Math.round(x + (width - wide) / 2), y, width: wide, height: Math.min(ISLAND_HEIGHT, height) };
  if (platform === 'win32') return { bounds, notch: null };
  const ratio = width / height;
  const cutout = display.internal === true && ratio < 1.58, system = cutout && ratio < 1.5354;
  // The menu bar covers the whole cutout; one that hides itself reports no height.
  const bar = display.workArea.y > y ? display.workArea.y - y : Math.round(height * .0385), tall = system ? Math.max(24, Math.round(bar * .75)) : bar;
  return {
    bounds,
    notch: cutout ? { width: Math.round(system ? bar * 1.5 : width * .128), height: tall, top: Math.max(0, Math.round((bar - tall) / 2)) } : null,
  };
}

/** The island's own files from a main-fixed directory; nothing else exists on its origin. */
export function islandAsset(root) {
  return async request => {
    let url; try { url = new URL(request.url); } catch { return new Response(null, { status: 400 }); }
    const type = url.protocol === 'tarobot-island:' && url.host === 'island' && !url.search && !url.username && FILES[url.pathname];
    if (!type) return new Response(null, { status: 404 });
    return new Response(await readFile(path.join(root, url.pathname.slice(1))), { headers: { 'Content-Type': type, 'Content-Security-Policy': ISLAND_CSP, 'X-Content-Type-Options': 'nosniff' } });
  };
}

/** The black tab at the top edge of the desktop. It owns one
 * transparent panel that never activates the App and is click-through outside
 * its shape. The App document supplies the rows and carries out every action
 * through its own Host connections; the island page can only ask for actions
 * that the current row offers. */
export class DesktopIsland {
  #window; #session; #source; #snapshot; #avatars = new Map(); #ready = false; #hello = false; #leaving = false; #locked = false; #crashes = 0; #seq = 0;
  #idleTimer; #leaveTimer; #mutations = Promise.resolve(); #menu; #cleanups = [];
  constructor({ electron, root, preload, profile, platform = process.platform, reveal, changed = () => {}, partition = 'desktop-island-v1', log = () => {} }) {
    Object.assign(this, { electron, root, preload, platform, reveal, changed, partition, log });
    this.supported = platform === 'darwin' || platform === 'win32';
    this.file = profile ? path.join(profile, 'desktop-island.json') : undefined;
    this.enabled = false;
    if (this.supported && this.file) {
      try {
        const saved = JSON.parse(readFileSync(this.file, 'utf8'));
        this.enabled = saved?.enabled === true && saved.version === 1;
      } catch (error) {
        // Only a missing preference defaults to on. Never expose rows on a read or parse error.
        this.enabled = error.code === 'ENOENT';
      }
    }
  }
  /** Screens and the lock state exist only once Electron is ready. */
  start() {
    if (!this.supported || this.#cleanups.length) return;
    const { screen, powerMonitor } = this.electron;
    const on = (emitter, name, listener) => { emitter?.on?.(name, listener); this.#cleanups.push(() => emitter?.removeListener?.(name, listener)); };
    for (const name of ['display-metrics-changed', 'display-added', 'display-removed']) on(screen, name, () => this.#place());
    on(powerMonitor, 'lock-screen', () => this.#lock(true));
    on(powerMonitor, 'unlock-screen', () => this.#lock(false));
    on(powerMonitor, 'resume', () => this.#send({ type: 'clock' }));
  }
  state() { return { supported: this.supported, enabled: this.enabled }; }
  /** One switch, shown with the same words in the tray, Dock and island menus. */
  menuItems() {
    if (!this.supported) return [];
    return [{ type: 'checkbox', checked: this.enabled, label: pickElectronCopy(resolveElectronLocale({ app: this.electron.app }), {
      zh: '在屏幕顶端显示小岛', en: 'Show island at top of screen', ja: '画面上部にアイランドを表示',
    }), click: () => { void this.setEnabled(!this.enabled).catch(error => { this.log(error); this.changed(); }); } }];
  }
  setEnabled(enabled) {
    if (!this.supported) return Promise.reject(new Error('desktop_island_unavailable'));
    const result = this.#mutations.then(async () => {
      if (enabled !== this.enabled) { await this.#save(enabled); this.#apply(enabled); }
      return this.state();
    });
    this.#mutations = result.catch(() => {});
    return result;
  }
  async #save(enabled) {
    if (!this.file) throw new Error('desktop_island_storage_unavailable');
    await mkdir(path.dirname(this.file), { recursive: true, mode: 0o700 });
    const temp = `${this.file}.${randomUUID()}.tmp`;
    try { await writeFile(temp, JSON.stringify({ version: 1, enabled }) + '\n', { mode: 0o600, flag: 'wx' }); await rename(temp, this.file); }
    finally { await rm(temp, { force: true }).catch(() => {}); }
  }
  #apply(enabled) {
    this.enabled = enabled; this.#crashes = 0;
    // An empty screen after "on" would look broken; the island says hello once.
    this.#hello = enabled; this.#snapshot = undefined; this.#avatars.clear();
    if (enabled) this.#stay(); else this.#leave();
    this.changed(); this.#emit({ type: 'enabled', enabled });
  }
  /** App document → main. `source` is the committed document that asked. */
  async request(input, source) {
    const checked = commandSchema.safeParse(input);
    if (!checked.success) throw new Error('invalid_desktop_args');
    const args = checked.data;
    if (args.action === 'get') { if (this.supported) this.#source = source; return this.state(); }
    if (!this.supported) throw new Error('desktop_island_unavailable');
    if (args.action === 'set') { this.#source = source; return this.setEnabled(args.enabled); }
    if (args.action === 'result') { this.#send({ type: 'result', id: args.id, ok: args.ok }); return null; }
    if (!this.enabled) return null;
    this.#source = source;
    if (args.action === 'avatar') {
      const { action: _action, ...avatar } = args;
      this.#avatars.delete(avatar.key); this.#avatars.set(avatar.key, avatar);
      if (this.#avatars.size > MAX_AVATARS) this.#avatars.delete(this.#avatars.keys().next().value);
      this.#send({ type: 'avatar', ...avatar });
      return null;
    }
    const keys = new Set(args.rows.map(row => `${row.hostId}:${row.conversationId}`));
    if (keys.size !== args.rows.length || args.more && !args.rows.length) throw new Error('invalid_desktop_args');
    const { action: _action, ...snapshot } = args;
    this.#snapshot = snapshot; this.#sync();
    return null;
  }
  /** The App document or its window went away: nothing it reported is current. */
  retire(window) {
    if (!this.#source || this.#source.window !== window) return;
    this.#source = undefined; this.#avatars.clear();
    if (this.#snapshot) { this.#snapshot = { ...this.#snapshot, rows: [], more: 0, quotas: [] }; this.#sync(); }
  }
  dispose() { for (const stop of this.#cleanups.splice(0)) stop(); this.#source = undefined; this.#close(); }

  #emit(payload) { const source = this.#source; if (source?.active()) source.emit(ISLAND_EVENT, payload); }
  #send(message) { const w = this.#window; if (w && this.#ready && !w.isDestroyed()) w.webContents.send(ISLAND_TO_PAGE, message); }
  #display() { return islandPlace(this.electron.screen.getPrimaryDisplay(), this.platform); }
  #sync() {
    const wanted = this.enabled && this.#snapshot && (this.#snapshot.rows.length > 0 || this.#hello);
    if (!this.#window) { if (wanted && !this.#locked && this.#crashes < MAX_CRASHES) this.#open(); return; }
    if (!this.#ready || !this.#snapshot) return;
    if (wanted) { this.#stay(); if (!this.#locked && !this.#window.isVisible()) this.#show(); }
    this.#send({ type: 'state', seq: ++this.#seq, ...this.#snapshot, hello: this.#hello && wanted === true });
    this.#hello = false;
  }
  /** On Windows a shown-again panel draws, but no press reaches it until its
   * size changes: https://github.com/electron/electron/issues/56379. The shape
   * hangs from the top edge, so one line less at the bottom moves nothing. */
  #show() {
    const w = this.#window; w.showInactive();
    if (this.platform !== 'win32') return;
    const { bounds } = this.#display();
    w.setBounds({ ...bounds, height: bounds.height - 1 }); w.setBounds(bounds);
  }
  #place() {
    const w = this.#window; if (!w || w.isDestroyed()) return;
    const place = this.#display(); w.setBounds(place.bounds); this.#send({ type: 'place', notch: place.notch });
  }
  #lock(locked) {
    this.#locked = locked; this.#send({ type: 'pause', on: locked });
    const w = this.#window;
    if (locked) { if (w && !w.isDestroyed()) w.hide(); } else this.#sync();
  }
  /** Turned off: the tab retracts by itself, then its window goes. */
  #leave() {
    if (!this.#window) return;
    this.#leaving = true; this.#send({ type: 'state', seq: ++this.#seq, rows: [], more: 0, quotas: [], hello: false });
    clearTimeout(this.#leaveTimer); this.#leaveTimer = setTimeout(() => this.#close(), 1200); this.#leaveTimer.unref?.();
  }
  #stay() { this.#leaving = false; clearTimeout(this.#leaveTimer); clearTimeout(this.#idleTimer); this.#idleTimer = undefined; }
  #close() {
    this.#stay(); this.#menu = undefined; this.#ready = false;
    const w = this.#window; this.#window = undefined; if (w && !w.isDestroyed()) w.destroy();
  }
  #ses() {
    if (this.#session) return this.#session;
    const ses = this.electron.session.fromPartition(this.partition);
    ses.webRequest.onBeforeRequest((details, callback) => callback({ cancel: !details.url.startsWith(`${ISLAND_ORIGIN}/`) && !details.url.startsWith('data:image/') }));
    ses.protocol.handle('tarobot-island', islandAsset(this.root));
    ses.setPermissionRequestHandler((_contents, _permission, callback) => callback(false));
    ses.setPermissionCheckHandler(() => false);
    return (this.#session = ses);
  }
  #open() {
    const place = this.#display();
    // `panel` keeps the person's own App active. Without enableLargerThanScreen
    // macOS moves the window below the menu bar.
    const w = this.#window = new this.electron.BrowserWindow({ ...place.bounds, show: false, title: 'TaroBird', frame: false, transparent: true, roundedCorners: false, hasShadow: false,
      resizable: false, movable: false, minimizable: false, maximizable: false, fullscreenable: false, focusable: false, skipTaskbar: true, alwaysOnTop: true,
      ...(this.platform === 'darwin' ? { type: 'panel', enableLargerThanScreen: true, acceptFirstMouse: true } : {}),
      webPreferences: { session: this.#ses(), preload: this.preload, sandbox: true, contextIsolation: true, nodeIntegration: false, devTools: false, spellcheck: false, backgroundThrottling: false } });
    this.#ready = false;
    w.setAlwaysOnTop(true, 'status');
    if (this.platform === 'darwin') {
      // Without skipTransformProcessType this call hides the App's Dock icon.
      w.setVisibleOnAllWorkspaces(true, { visibleOnFullScreen: true, skipTransformProcessType: true });
    } else {
      // At fractional Windows scaling the initial transparent frame can be a
      // couple of DIP larger. Apply the same bounds as on a display change.
      w.setBounds(place.bounds);
    }
    w.setIgnoreMouseEvents(true, { forward: true });
    const contents = w.webContents;
    contents.setWindowOpenHandler(() => ({ action: 'deny' }));
    contents.on('will-navigate', event => event.preventDefault());
    // A dead page must never leave an invisible window over the desktop.
    contents.on('render-process-gone', () => { if (this.#window !== w) return; this.#crashes++; this.#close(); });
    contents.ipc.on(ISLAND_FROM_PAGE, (event, message) => {
      if (this.#window !== w || event.senderFrame !== contents.mainFrame) return;
      const checked = pageSchema.safeParse(message);
      if (checked.success) this.#page(w, checked.data);
    });
    void w.loadURL(ISLAND_URL).catch(error => { if (this.#window !== w) return; this.log(error); this.#crashes++; this.#close(); });
  }
  #page(w, message) {
    switch (message.type) {
      case 'ready':
        this.#ready = true;
        this.#send({ type: 'place', notch: this.#display().notch });
        for (const avatar of this.#avatars.values()) this.#send({ type: 'avatar', ...avatar });
        this.#sync(); return;
      case 'hit': w.setIgnoreMouseEvents(!message.on, { forward: true }); return;
      case 'typing':
        // Buttons work without taking the keyboard; only the reply field needs
        // it. Blur returns it to the App the person was typing in before.
        if (message.on) { w.setFocusable(true); w.focus(); } else { w.blur(); w.setFocusable(false); }
        return;
      case 'idle':
        // Only a report about the newest state counts: rows or the greeting can
        // be on their way while the page still says it is empty.
        if (message.seq !== this.#seq) return;
        w.setIgnoreMouseEvents(true, { forward: true });
        if (this.#leaving) { this.#close(); return; }
        w.hide(); clearTimeout(this.#idleTimer);
        this.#idleTimer = setTimeout(() => this.#close(), IDLE_CLOSE_MS); this.#idleTimer.unref?.();
        return;
      case 'menu': this.#popup(w); return;
      case 'act': this.#act(message); return;
    }
  }
  #popup(w) {
    const { Menu, app } = this.electron;
    this.#menu = Menu.buildFromTemplate([
      { label: pickElectronCopy(resolveElectronLocale({ app }), { zh: '打开 TaroBird', en: 'Open TaroBird', ja: 'TaroBird を開く' }), click: () => void this.reveal?.() },
      { type: 'separator' }, ...this.menuItems(),
    ]);
    this.#menu.popup({ window: w });
  }
  /** Only what the row on screen offers, for the request it showed. */
  #act({ id: actionId, act, hostId, conversationId, requestId, text }) {
    const row = this.#snapshot?.rows.find(item => item.hostId === hostId && item.conversationId === conversationId), source = this.#source;
    const offered = row && source?.active() && (act === 'open' || (act === 'allow' || act === 'deny') && row.state === 'approval' && row[act] === true && row.requestId === requestId
      || act === 'reply' && row.reply === true && !!text || act === 'read' && (row.state === 'done' || row.state === 'failed'));
    if (!offered) { this.#send({ type: 'result', id: actionId, ok: false }); return; }
    const where = { hostId, registrationId: row.registrationId, conversationId };
    if (act === 'open') {
      void Promise.resolve(this.reveal?.()).then(() => { if (source.active()) source.emit('tray-conversation', where); }).catch(this.log);
      this.#send({ type: 'result', id: actionId, ok: true });
      return;
    }
    this.#emit({ type: 'action', id: actionId, act, ...where, ...(requestId ? { requestId } : {}), ...(act === 'reply' ? { text } : {}) });
  }
}
