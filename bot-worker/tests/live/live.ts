/** One Bot in a real background worker, started exactly as the Hub starts it,
 * against a real Hub in this process. Stand-in engine programs and a folder of
 * its own keep it away from everything on this computer. */
import { spawn, type ChildProcess } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import { createWriteStream, existsSync, mkdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { WebSocket, WebSocketServer } from "ws";
import { isRunActive, nativeRun } from "../../../src/client-protocol/run.js";
import type { Block, CardElement, Message } from "../../../src/client-protocol/index.js";
import { buildCoreConversationKey, stableCoreNumericId } from "../../../src/core/message-normalizer.js";
import { hashSecret } from "../../../src/hub/auth.js";
import { HubServer, type HubServerOptions } from "../../../src/hub/server.js";
import { attachControlChannel, type WorkerKind } from "../../../src/hub/worker-process.js";
import { engineConfig, engineEnvironment, installEngines, programOf, registerCustomAgent, prepareHome } from "./engines.js";

const here = path.dirname(fileURLToPath(import.meta.url));
export const repository = path.resolve(here, "../../..");
export const sleep = (ms: number) => new Promise<void>(resolve => setTimeout(resolve, ms));
export interface Frame { at: number; from: "hub" | "worker"; body: Record<string, any> }
export interface Request { at: number; method: string; url: string; status: number; bytes: number }

export interface ScriptStep { say?: string; run?: string; output?: string; exitCode?: number; tool?: string; arguments?: Record<string, unknown>; task?: Record<string, unknown>; act?: string; take?: boolean; sleep?: number; write?: string; content?: string; hold?: string; cli?: string[] }
export interface ScriptRule { when?: string | string[]; not?: string | string[]; once?: boolean; steps: ScriptStep[] }
export interface LiveOptions { engine?: string; locale?: string; name?: string; config?: Record<string, unknown>; env?: NodeJS.ProcessEnv; /** What the Hub knows, when it is not the Bot's own secret. */ secret?: string; spawn?: boolean }

export async function until<T>(what: string, read: () => Promise<T | undefined | false> | T | undefined | false, timeout = 15_000): Promise<T> {
  const end = Date.now() + timeout;
  for (;;) {
    const value = await read();
    if (value) return value as T;
    if (Date.now() > end) throw new Error(`timed out: ${what}`);
    await sleep(15);
  }
}

/** What a program needs on Windows, without the folders of the person. */
function windowsEnvironment(home: string): NodeJS.ProcessEnv {
  const kept = ["SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT", "TEMP", "TMP", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "ProgramFiles", "ProgramData"];
  const system = process.env.SystemRoot ?? "C:\\Windows";
  return {
    ...Object.fromEntries(kept.map(name => [name, process.env[name]])), Path: [path.dirname(process.execPath), path.join(system, "System32"), system, path.join(system, "System32", "WindowsPowerShell", "v1.0")].join(";"),
    USERPROFILE: home, APPDATA: path.join(home, "AppData", "Roaming"), LOCALAPPDATA: path.join(home, "AppData", "Local"),
  };
}
/** A path of Windows as it would be written elsewhere: `<root>/bot/config.json`. */
function rooted(value: string, root: string, name: string): string {
  if (process.platform !== "win32") return value.replaceAll(root, name);
  for (const written of [root, root.replaceAll("\\", "\\\\"), root.replaceAll("\\", "\\\\\\\\"), root.replaceAll("\\", "/")]) value = value.replaceAll(written, "<root>");
  return value.replace(/<root>[^\s"'`)\]<>]*/gu, part => part.replace(/\\+/gu, "/")).replaceAll("<root>", name);
}

export class LiveBot {
  readonly frames: Frame[] = [];
  readonly requests: Request[] = [];
  readonly controls: unknown[] = [];
  readonly exits: Array<{ code: number | null; signal: string | null }> = [];
  child!: ChildProcess;
  engine = "codex";
  /** More Bots of the same kind on this Bot's Hub. */
  readonly others: LiveBot[] = [];
  /** What a scenario started and has to end before the Hub stops. */
  readonly closers: Array<() => Promise<unknown>> = [];
  /** The folder of the Host program this worker belongs to. */
  program = repository;
  /** Lets a scenario drop or change what passes between this worker and the Hub. */
  filter?: (from: Frame["from"], body: Record<string, any>) => Record<string, any> | undefined;
  private sockets = new Set<WebSocket>();
  private constructor(readonly kind: WorkerKind, readonly id: string, readonly root: string, public hub: HubServer, private readonly proxy: http.Server, readonly port: number, private readonly binary: string, private readonly extraEnv: NodeJS.ProcessEnv) {}

  private own(name: string) { return path.join(this.root, this.id === "alpha" ? name : `${this.id}-${name}`); }
  get stateDir() { return this.own("bot"); }
  get home() { return this.own("home"); }
  get bin() { return this.own("bin"); }
  get output() { return this.own("worker.log"); }

  static async start(kind: WorkerKind, options: LiveOptions & { binary: string; hub?: Partial<HubServerOptions> }): Promise<LiveBot> {
    const root = path.join(realpathSync.native(process.platform === "win32" ? os.tmpdir() : "/tmp"), `tb-live-${kind === "node" ? "a" : "b"}-${randomBytes(4).toString("hex")}`);
    mkdirSync(path.join(root, "hub"), { recursive: true });
    const hub = await HubServer.start({ ...options.hub, stateDir: path.join(root, "hub") });
    return LiveBot.attach(kind, "alpha", root, hub, options.binary, options);
  }
  /** Starts another Bot of the same kind, on the same Hub or on the one of another Host. */
  async join(id: string, { hub, ...options }: LiveOptions & { hub?: HubServer } = {}): Promise<LiveBot> {
    const bot = await LiveBot.attach(this.kind, id, this.root, hub ?? this.hub, this.binary, { engine: this.engine, ...options });
    this.others.push(bot);
    return bot;
  }
  private static async attach(kind: WorkerKind, id: string, root: string, hub: HubServer, binary: string, options: LiveOptions): Promise<LiveBot> {
    const own = (name: string) => path.join(root, id === "alpha" ? name : `${id}-${name}`);
    for (const folder of ["bot", "home", "bin"]) mkdirSync(own(folder), { recursive: true });
    // Where the Hub and its command line look for a Bot's folder.
    mkdirSync(path.join(root, "hub", "bots"), { recursive: true });
    symlinkSync(own("bot"), path.join(root, "hub", "bots", id), "junction");
    installEngines(own("bin"));
    if (options.engine === "custom-acp") registerCustomAgent(path.join(root, "hub"), own("bin"));
    prepareHome(own("home"), options.engine ?? "codex");
    const secret = randomBytes(32).toString("base64url");
    writeFileSync(path.join(own("bot"), "gateway.key"), secret, { mode: 0o600 });
    writeFileSync(path.join(own("bot"), "config.json"), JSON.stringify({ ...engineConfig(options.engine ?? "codex"), locale: options.locale ?? "en", ...options.config }));
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES(?,?,?)", [id, options.name ?? id[0]!.toUpperCase() + id.slice(1), hashSecret(options.secret ?? secret)]);

    let bot: LiveBot;
    // A Hub that is away has no address; nobody answers at this one.
    const instanceUrl = () => { try { return bot.hub.instanceUrl; } catch { return "http://127.0.0.1:9"; } };
    const proxy = http.createServer((request, response) => {
      let bytes = 0; const target = new URL(instanceUrl());
      const upstream = http.request({ host: target.hostname, port: target.port, method: request.method, path: request.url, headers: { ...request.headers, host: target.host } }, reply => {
        bot.requests.push({ at: Date.now(), method: request.method!, url: request.url!, status: reply.statusCode!, bytes });
        response.writeHead(reply.statusCode!, reply.headers); reply.pipe(response);
      });
      upstream.on("error", () => response.destroy());
      request.on("data", chunk => { bytes += chunk.length; }).pipe(upstream);
    });
    const front = new WebSocketServer({ server: proxy, maxPayload: 64 * 1024 * 1024, verifyClient: ({ req }, answer) => { if (instanceUrl().endsWith(":9")) req.socket.destroy(); else answer(true); } });
    front.on("connection", (socket, request) => {
      const upstream = new WebSocket(`ws://${new URL(instanceUrl()).host}${request.url}`, { maxPayload: 64 * 1024 * 1024 });
      bot.sockets.add(socket);
      const early: Array<[any, boolean]> = [];
      /** Records a frame and returns what goes on to the other side. */
      const note = (from: Frame["from"], data: any, binary: boolean): any => {
        if (binary) return data;
        const body = JSON.parse(String(data));
        bot.frames.push({ at: Date.now(), from, body });
        if (!bot.filter) return data;
        const passed = bot.filter(from, body);
        return passed === body ? data : passed && JSON.stringify(passed);
      };
      socket.on("message", (raw, binary) => { const data = note("worker", raw, binary); if (data === undefined) return; if (upstream.readyState === WebSocket.OPEN) upstream.send(data, { binary }); else early.push([data, binary]); });
      upstream.on("open", () => { for (const [data, binary] of early.splice(0)) upstream.send(data, { binary }); });
      upstream.on("message", (raw, binary) => { const data = note("hub", raw, binary); if (data !== undefined && socket.readyState === WebSocket.OPEN) socket.send(data, { binary }); });
      const code = (value: number) => value === 1005 || value === 1006 ? undefined : value;
      socket.on("close", (value, reason) => { bot.sockets.delete(socket); upstream.close(code(value), String(reason)); });
      upstream.on("close", (value, reason) => socket.close(code(value), String(reason)));
      socket.on("error", () => upstream.terminate()); upstream.on("error", () => socket.terminate());
    });
    await new Promise<void>(resolve => proxy.listen(0, "127.0.0.1", resolve));
    bot = new LiveBot(kind, id, root, hub, proxy, (proxy.address() as { port: number }).port, binary, options.env ?? {});
    bot.engine = options.engine ?? "codex";
    if (options.spawn !== false) bot.spawn();
    return bot;
  }

  spawn(): void {
    const entry = path.join(this.program, "src/index.ts");
    const args = ["gateway", "run", "--state-dir", this.stateDir, "--bot-id", this.id, "--hub-url", `ws://127.0.0.1:${this.port}/instance`];
    const env: NodeJS.ProcessEnv = {
      ...process.platform === "win32" ? windowsEnvironment(this.home) : { PATH: `${path.dirname(process.execPath)}:/usr/bin:/bin:/usr/sbin:/sbin` }, HOME: this.home, USER: "fixture", TMPDIR: process.env.TMPDIR, LANG: "en_US.UTF-8", TZ: "UTC",
      ...engineEnvironment(this.bin),
      TAROBOT_CLI_ENTRYPOINT: entry, TAROBOT_NODE_EXECUTABLE: process.execPath, TAROBOT_HOST_DIR: path.join(this.root, "hub"), TAROBOT_INSTANCE: this.id, TAROBOT_STATE_DIR: this.stateDir,
      // Without this the program looks for a speech service on fixed ports of this machine, and must not find a real one.
      ASR_HTTP_URL: "http://127.0.0.1:9/transcribe",
      ...this.extraEnv,
    };
    const log = createWriteStream(this.output, { flags: "a" });
    if (this.kind === "native") {
      this.child = spawn(this.binary, args, { env: { ...env, TAROBOT_CONTROL_STDIO: "1" }, cwd: repository, stdio: ["pipe", "pipe", "pipe"] });
      attachControlChannel(this.child);
    } else {
      // `PACKAGED_HOST` (its `node` and `dist/src/index.js`) makes measurements comparable with what people run.
      const host = process.env.PACKAGED_HOST;
      const [node, ...start] = host ? [path.join(host, "node"), path.join(host, "dist/src/index.js")] : [process.execPath, "--import", pathToFileURL(path.join(repository, "node_modules/tsx/dist/loader.mjs")).href, entry];
      this.child = spawn(node!, [...start, ...args], { env, cwd: repository, stdio: ["ignore", "pipe", "pipe", "ipc"] });
      this.child.stdout!.pipe(log, { end: false });
    }
    this.child.stderr!.pipe(log, { end: false });
    this.child.on("message", message => this.controls.push(message));
    this.child.once("exit", (code, signal) => this.exits.push({ code, signal }));
  }

  ready = () => until(`${this.kind} worker online`, async () => {
    if (this.exits.length) throw new Error(`${this.kind} worker exited ${JSON.stringify(this.exits)}\n${readFileSync(this.output, "utf8").slice(-4000)}`);
    return (this.hub as any).bots.get(this.id)?.ready === true;
  }, 40_000);
  call = (method: string, params: unknown = {}, timeout = 15_000): Promise<any> => (this.hub as any).callBot(this.id, method, params, timeout);
  /** What this Bot's engine does with a text; see fake-script.mjs. */
  script(rules: ScriptRule[]): void { writeFileSync(path.join(this.bin, "script.json"), JSON.stringify(rules)); }
  /** Lets an engine go on that waits at `{ hold: name }`. */
  release(name: string): void { writeFileSync(path.join(this.bin, name), ""); }
  /** Cuts the connection the way a sleeping computer or a lost network does. */
  cut(): void { for (const socket of this.sockets) socket.terminate(); }
  chat = async (title: string, ...others: LiveBot[]): Promise<string> => {
    // The number of a talk is part of names and texts that are counted and cut
    // to a length, so only one with ten digits is kept.
    for (;;) {
      const { id } = await this.hub.store.createConversation("owner", [this.id, ...others.map(bot => bot.id)], title, `create_${title.replace(/\W/gu, "_")}`);
      if (stableCoreNumericId(buildCoreConversationKey(id)) >= 1_000_000_000) return id;
      for (const [table, column] of [["conversation_members", "conversation_id"], ["conversations", "id"]]) await this.hub.store.db.run(`DELETE FROM ${table} WHERE ${column}=?`, [id]);
    }
  };
  private readonly prefix = () => this.id === "alpha" ? "" : `${this.id}_`;
  private sent = 0;
  send = async (conversationId: string, text: string, extra: Record<string, unknown> = {}) =>
    (await this.hub.store.sendMessage("owner", { conversationId, clientMsgId: `client_${this.prefix()}${++this.sent}`, text, attachments: [], ...extra } as never)).message;
  messages = async (conversationId: string): Promise<Message[]> => (await this.hub.store.snapshot("owner", conversationId)).messages;
  async upload(conversationId: string, name: string, mime: string, data: Buffer, more: object = {}): Promise<string> {
    const created = await this.hub.attachments.create("owner", { conversationId, name, mime, size: data.length, sha256: createHash("sha256").update(data).digest("hex"), ...more } as never);
    for (let at = 0; at < data.length; at += created.chunkBytes) await this.hub.attachments.putChunk("owner", created.id, at / created.chunkBytes, data.subarray(at, at + created.chunkBytes));
    await this.hub.attachments.complete("owner", created.id);
    return created.id;
  }
  /** Presses a button or submits a form the way a client does. */
  async press(conversationId: string, find: (element: CardElement) => boolean, values: Record<string, unknown> = {}): Promise<void> {
    const { message, element } = await until("a matching button", async () => {
      for (const message of (await this.messages(conversationId)).toReversed()) {
        if (message.authorType !== "bot" || message.authorId !== this.id) continue;
        for (const block of message.blocks) if (block.type === "card") {
          const element = flat(block.elements).find(entry => entry.actionId && !entry.disabled && find(entry));
          if (element) return { message, element };
        }
      }
      return undefined;
    });
    const id = `press_${this.prefix()}${++this.sent}`, frame = { v: 1, type: "interaction.submit", clientActionId: id, conversationId, messageId: message.id, actionId: element.actionId!, values };
    await this.hub.store.enqueueAction("owner", id, frame, this.id, conversationId, { conversationId, messageId: message.id, userId: "owner", actionId: element.actionId, tag: element.type === "select" ? element.multiple ? "multi_select_static" : "select_static" : element.type, name: element.name ?? element.actionId ?? "", value: element.value ?? {}, values });
    void (this.hub as any).dispatchActions(this.id);
  }
  /** The reply to a message is complete once nothing is running or queued any more. */
  settled = async (conversationId: string, replies = 1, timeout = 20_000): Promise<Message[]> => {
    const read = async () => {
      const messages = await this.messages(conversationId);
      const bots = messages.filter(message => message.authorType === "bot" && message.status !== "deleted");
      const active = bots.some(message => message.status === "streaming" || message.blocks.some(block => block.type === "card" && !!nativeRun(block) && isRunActive(nativeRun(block)!.phase)));
      return bots.length >= replies && !active ? messages : undefined;
    };
    await until(`${replies} settled replies`, read, timeout);
    // The worker reports a message as handled after its last card is sent.
    const pending = () => this.hub.store.db.get<{ count: number }>("SELECT count(*) AS count FROM deliveries WHERE status='pending'");
    await until("handled deliveries", async () => (await pending())?.count === 0, timeout).catch(() => undefined);
    await sleep(250);
    return until("still settled", read, timeout);
  };
  engineLines = (engine: string): any[] => { const file = path.join(this.bin, `${programOf(engine)}.log`); return existsSync(file) ? readFileSync(file, "utf8").trim().split("\n").filter(Boolean).map(line => JSON.parse(line)) : []; };
  /** What the engine was told, in order; which of its processes was told is left out. */
  engineLog = (engine: string): any[] => this.engineLines(engine).map(({ process: _process, ...entry }) => entry);
  /** What the App keeps of the steps of every run: how each ended, and the
   * output that was last shown of it while it was at work. */
  runs(): Record<string, unknown[]> {
    const runs = new Map<string, Map<number, Record<string, any>>>();
    for (const { from, body } of this.frames) if (from === "worker" && body.type === "instance.request" && /^run\.(?:scope\.)?write$/u.test(body.method)) {
      const steps = runs.get(body.params.messageId) ?? new Map<number, Record<string, any>>(); runs.set(body.params.messageId, steps);
      for (const { revision, ...entry } of body.params.entries) {
        const before = steps.get(entry.seq); if (before && before.revision > revision) continue;
        steps.set(entry.seq, { shown: entry.status === "running" && entry.output || before?.shown, ...entry, revision });
      }
    }
    return Object.fromEntries([...runs].map(([message, steps]) => [message, [...steps.values()].toSorted((a, b) => a.seq - b.seq).map(({ revision: _revision, shown, ...entry }) => shown ? { ...entry, shown } : entry)]));
  }

  async stop(keep = false): Promise<void> {
    for (const other of this.others) await other.stop(true);
    if (this.child && !this.exits.length && this.child.exitCode === null && this.child.signalCode === null) {
      this.child.send?.({ type: "shutdown.now" } as never);
      await until("worker exit", () => this.exits.length > 0, 12_000).catch(() => { this.child.kill("SIGKILL"); });
    }
    this.proxy.closeAllConnections(); this.proxy.close();
    if (this.id !== "alpha") return;
    for (const close of this.closers.splice(0)) await close();
    await this.hub.close();
    if (!keep) rmSync(this.root, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
}

export function flat(elements: CardElement[]): CardElement[] { return elements.flatMap(element => [element, ...flat(element.children ?? [])]); }

/** Replaces what differs between any two runs, whichever worker made it, by its
 * order of appearance: identifiers, times, durations, ports and folders. */
export class Canon {
  private readonly names = new Map<string, string>();
  private readonly counts = new Map<string, number>();
  constructor(private readonly bot: LiveBot) {}
  private name(kind: string, raw: string): string {
    const key = `${kind}:${raw}`;
    if (!this.names.has(key)) { const next = (this.counts.get(kind) ?? 0) + 1; this.counts.set(kind, next); this.names.set(key, `<${kind} ${next}>`); }
    return this.names.get(key)!;
  }
  /** The text without anything that is different in every run. */
  private mask(value: string): string { return rooted(value, this.bot.root, "").replace(/\b[0-9a-f]{8}\b/gu, raw => this.jobs.has(raw) ? "*" : raw).replace(/\b[a-z][a-z-]*_(?:z\d+_\d+_)?[0-9a-f-]{12,64}\b/gu, "*").replace(/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}/gu, "*").replace(/[\\/]+(cctb-(?:claude-instructions|agy-worker|agy-log)|tarobird-answer)-\w{6,}/gu, "/$1").replace(/\d+/gu, "#"); }
  /** What each process of an engine was told. Several run side by side, so
   * they are put in order by what it was. */
  processes(lines: any[]): unknown {
    const told = new Map<number, unknown[]>();
    for (const { process, ...entry } of lines) { if (!told.has(process)) told.set(process, []); told.get(process)!.push(entry); }
    const all = [...told.values()];
    return this.value(all.length > 1 ? all.map(entries => ({ entries, key: this.mask(JSON.stringify(entries, (name, value) => name === "env" ? undefined : value)) })).toSorted((a, b) => a.key < b.key ? -1 : a.key > b.key ? 1 : 0)
      // A list of models is kept for a second, so how often the same one is asked for depends on the pace.
      .filter(({ key }, index, sorted) => key !== sorted[index - 1]?.key || !/"tarobird-catalog"|"--no-session"/u.test(key)).map(({ entries }) => entries) : all[0] ?? []);
  }
  /** Names what the Hub stores and the engines' sessions by their content, so
   * that a name does not tell who of several Bots or tasks was first. */
  async learn(): Promise<void> {
    // Scheduled jobs have short names that look like any other word.
    for (const bot of [this.bot, ...this.bot.others]) for (const list of [JSON.stringify(bot.frames), ...["cron-jobs.json"].map(name => path.join(bot.stateDir, name)).filter(existsSync).map(file => readFileSync(file, "utf8"))])
      for (const [, id] of list.matchAll(/"id":\s?"([0-9a-f]{8})"/gu)) this.jobs.add(id!);
    const mask = (value: string) => this.mask(value);
    for (const { id } of await this.bot.hub.store.db.all<{ id: string }>("SELECT id FROM conversations")) { const key = buildCoreConversationKey(id); this.numbers.set(String(stableCoreNumericId(key)), `<number of ${key}>`); }
    const known: Array<{ key: string; id: string }> = [];
    for (const table of ["conversations", "messages", "attachments", "group_handoffs", "group_discussions", "group_discussion_turns", "agent_buses", "agent_bus_runs", "dispatch_tickets", "dispatch_assists", "teamwork_workflows", "teamwork_runs", "history_operations", "history_anchors"]) {
      const rows = await this.bot.hub.store.db.all<Record<string, unknown>>(`SELECT * FROM ${table} ORDER BY rowid`).catch(() => []);
      const place = new Map<unknown, number>();
      known.push(...rows.map((row, index) => ({ id: String(row.id), key: [table,
        // What people write comes one after another; the rest is told apart by its text.
        table === "messages" && row.author_type === "user" ? String(index).padStart(6, "0") : "~",
        mask(JSON.stringify(row)), String(place.set(row.id, index).get(row.id)).padStart(6, "0")].join(" ") })).toSorted((a, b) => a.key < b.key ? -1 : 1));
    }
    for (const { id } of known) this.text(id);
    // An engine's session is told apart by the conversation it belongs to.
    for (const bot of [this.bot, ...this.bot.others]) {
      let chats: Array<{ conversationKey?: string; codexSessionId?: string }> = [];
      try { chats = JSON.parse(readFileSync(path.join(bot.stateDir, "session.json"), "utf8")).chats ?? []; } catch { /* none, or a damaged one on purpose */ }
      for (const { id } of chats.map(chat => ({ key: this.text(chat.conversationKey ?? ""), id: chat.codexSessionId })).toSorted((a, b) => a.key < b.key ? -1 : 1)) if (id) this.text(id);
    }
    for (const bot of [this.bot, ...this.bot.others]) {
      const first = new Map<string, string>();
      for (const entry of bot.engineLog(bot.engine)) if (entry.method === "turn/start" && !first.has(entry.params?.threadId)) first.set(entry.params.threadId, mask(JSON.stringify(entry.params.input)));
      for (const [id] of [...first].toSorted(([, a], [, b]) => a < b ? -1 : a > b ? 1 : 0)) this.text(id);
    }
  }
  /** Numbers derived from a conversation's random identifier. */
  chatNumbers(): void {
    for (const file of [this.bot, ...this.bot.others].map(bot => path.join(bot.stateDir, "chat-id-map.json"))) if (existsSync(file)) for (const [number, key] of Object.entries(JSON.parse(readFileSync(file, "utf8")))) if (/^\d+$/u.test(number)) this.numbers.set(number, `<number of ${String(key)}>`);
  }
  private readonly numbers = new Map<string, string>();
  private readonly jobs = new Set<string>();
  text(value: string): string {
    for (const other of this.bot.others) value = value.replaceAll(`127.0.0.1:${other.port}`, "<hub>");
    return rooted(value, this.bot.root, "<root>")
      .replace(/\b[0-9a-f]{8}\b/gu, raw => this.jobs.has(raw) ? this.name("job", raw) : raw)
      .replace(/\b\d{6,10}\b/gu, raw => this.numbers.get(raw) ?? raw)
      // Claude Code names a project's folder after its path.
      .replaceAll(this.bot.root.replace(/[^a-zA-Z0-9]/gu, "-"), "<root>")
      .replaceAll(`127.0.0.1:${this.bot.port}`, "<hub>")
      .replace(/\b127\.0\.0\.1:\d{4,5}\b/gu, "127.0.0.1:<port>")
      .replace(/(?<![\da-f])(?:00000000|11111111)-0000-4000-8000-\d{12}\b/gu, raw => this.name("session", raw))
      .replace(/\b([a-z][a-z-]*_)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gu, (raw, kind) => this.name(kind, raw))
      .replace(/\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/giu, raw => this.name("uuid", raw))
      .replace(/[^\s"']*[\\/](cctb-(?:claude-instructions|agy-worker|agy-log))-\w{6,}/gu, "<tmp>/$1")
      .replace(/(?<=\/(?:pi|omp)\/bridge\/)[0-9a-f]{8}\b/gu, "<bridge>")
      .replace(/\b(pi-session-tarobot)-[0-9a-f]{4}\b/gu, "$1-<id>")
      .replace(/\btarocub-[\w-]+-(?=[0-9a-f]{8}-)/gu, "tarocub-")
      .replace(/\b(msg_)z\d+_\d+_[0-9a-f]{32}\b/gu, (raw, kind) => this.name(kind, raw))
      .replace(/\b((?:[a-z][a-z-]*_)+)[0-9a-f]{12,64}\b/gu, (raw, kind) => this.name(kind, raw))
      .replace(/\bheld by pid \d+\b/gu, "held by pid <pid>")
      .replace(/\battachment-(\d+)-[0-9a-f]{12}\b/gu, "attachment-$1-<mark>")
      .replace(/[^\s"']*[\\/]tarobird-answer-\w{6,}\b/gu, "<tmp>/tarobird-answer")
      .replace(/\b(?=[0-9a-f]*[a-f])(?=[0-9a-f]*\d)[0-9a-f]{20,64}\b/gu, raw => this.name("hash", raw))
      .replace(/\b\d{4}-\d\d-\d\d[T ]\d\d:\d\d(?::\d\d(?:\.\d+)?)?(?:Z|[+-]\d\d:?\d\d)?/gu, "<date>")
      .replace(/\b1[78]\d{11}\b/gu, "<ms>")
      .replace(/(?<=\bID\s{1,2}|^)(?=[0-9a-f]*[a-f]|\d{8}$)[0-9a-f]{8}\b/gu, raw => this.name("job", raw))
      .replace(/\b(?:\d+h)?\d+m(?= ago\b)|\b\d+(?:\.\d+)?\s?(?:ms|s|seconds?|秒)\b/gu, "<duration>");
  }
  value(value: unknown, key = ""): unknown {
    if (typeof value === "string") return this.text(value);
    if (typeof value === "number") {
      if (/(?:ms|at|time|elapsed|pid|uptime|uptimeSeconds|memoryBytes|duration)$/iu.test(key) && (value > 0 || key === "uptimeSeconds")) return "<n>";
      const number = this.numbers.get(String(value)); if (number) return this.text(number);
      return value > 1_600_000_000_000 && value < 1_900_000_000_000 ? "<ms>" : value;
    }
    if (Array.isArray(value)) return value.map(entry => this.value(entry, key));
    // A list of sessions tells how long ago each was used.
    if (value && typeof value === "object" && "responseChars" in value && (value as { command?: unknown }).command === "resume") value = { ...value, responseChars: "<n>" };
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([name, entry]) => [this.text(name), this.value(entry, name)]));
    return value;
  }
}
export type { Block, Message };
