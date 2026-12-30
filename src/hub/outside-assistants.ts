import { createHash, randomBytes, randomInt, timingSafeEqual } from "node:crypto";
import { createServer, type IncomingMessage, type Server, type ServerResponse } from "node:http";
import { setTimeout as delay } from "node:timers/promises";
import { z } from "zod";
import type { DeviceActionProof } from "../client-protocol/device-actions.js";
import {
  ASSISTANT_LEVELS, ASSISTANT_NAMES, assistantBotsSchema, assistantDisplayName, assistantKindSchema, assistantLevelSchema, assistantPermissionSchema,
  outsideAssistantsCommandSchema, outsideAssistantsProofText, outsideAssistantsViewSchema, ownDomainOrigin,
  type AssistantAddress, type AssistantAddressProblem, type AssistantBots, type AssistantKind, type AssistantLevel, type AssistantPermission, type AssistantRequest, type OutsideAssistantsView,
} from "../client-protocol/outside-assistants.js";
import type { AuthSession } from "./auth.js";
import { lookUpName, nameMissing } from "./name-lookup.js";
import { HubCloudflareTunnel, type HubCloudflareOptions } from "./cloudflare-tunnel.js";
import type { HubDatabase } from "./database.js";
import { answerMcp, type McpTool, type McpToolResult } from "./outside-assistant-mcp.js";
import { assistantCodePage, assistantFailurePage, pageLanguage, type AssistantPage } from "./outside-assistant-page.js";
import { HubError, type Device, type HubStore } from "./store.js";
import { domainLeadsHere } from "./own-domain.js";
import { TailscaleFunnel } from "./tailscale-funnel.js";

const CONFIG_KEY = "outside-assistants:v1", OWN_KEY = "outside-assistants-own:v1", TUNNEL_KEY = "outside-assistants-tunnel:v1";
const ROW = "outside-assistant:", USE = "outside-assistant-use:", CLIENT = "outside-assistant-client:";
const PREFERRED_PORTS = Array.from({ length: 10 }, (_, index) => 6797 + index);
const REQUEST_MS = 10 * 60_000, CODE_MS = 10 * 60_000, WINDOW_MS = 5 * 60_000;
const REQUEST_LIMIT = 8, ASSISTANT_LIMIT = 200, CLIENT_LIMIT = 200;
/** Files travel inside a call as base64. */
const MCP_BODY_BYTES = 12 * 1024 * 1024;
const OWN_HELP = "https://github.com/cloveric/tarobird/blob/main/docs/client/outside-assistants.md#用我的域名";
const FUNNEL_HELP = "https://tailscale.com/docs/features/tailscale-funnel", CLOUDFLARED_HELP = "https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/downloads/";

const configSchema = z.object({ v: z.literal(1), enabled: z.boolean(), port: z.number().int().min(1).max(65_535).optional(), tailscale: z.boolean(), cloudflare: z.boolean() }).strict();
type Config = z.infer<typeof configSchema>;
/** Beside the configuration: an earlier version would refuse an unknown field there. */
const ownSchema = z.object({ v: z.literal(1), url: z.string().refine(url => ownDomainOrigin(url) === url) }).strict();
const rowSchema = z.object({
  v: z.literal(1), id: z.string(), userId: z.string(), name: z.string().min(1).max(64), kind: assistantKindSchema, returnsTo: z.string().max(256),
  level: assistantLevelSchema, permissions: z.array(assistantPermissionSchema).max(64), bots: assistantBotsSchema,
  tokenHash: z.string().regex(/^[a-f0-9]{64}$/), clientId: z.string(), createdAt: z.number().int(),
}).strict();
export type AssistantRow = z.infer<typeof rowSchema>;
const useSchema = z.object({ at: z.number().int(), tool: z.string().max(64) }).strict();
const clientSchema = z.object({ v: z.literal(1), id: z.string(), name: z.string().max(128), redirectUris: z.array(z.string().max(2048)).min(1).max(10), createdAt: z.number().int() }).strict();
type RegisteredClient = z.infer<typeof clientSchema>;
const registrationSchema = z.object({ redirect_uris: z.array(z.string().max(2048)).min(1).max(10), client_name: z.string().max(512).optional() }).passthrough();

type Grant = { userId: string; level: AssistantLevel; permissions: AssistantPermission[]; bots: AssistantBots };
type Pending = {
  id: string; key: string; clientId: string; name: string; kind: AssistantKind; returnsTo: string; code: string; createdAt: number; expiresAt: number;
  origin: string; redirectUri: string; state?: string; challenge: string; decision?: { location: string } & ({ allowed: true; codeHash: string; grant: Grant; codeUntil: number } | { allowed: false });
};

const sha256 = (value: string): string => createHash("sha256").update(value).digest("hex");
const same = (a: string, b: string): boolean => timingSafeEqual(createHash("sha256").update(a).digest(), createHash("sha256").update(b).digest());
const LOOPBACK = new Set(["localhost", "127.0.0.1", "[::1]"]);
/** A page must never be able to run script or open local files through a redirect. */
const BLOCKED_SCHEMES = new Set(["javascript:", "data:", "vbscript:", "file:", "blob:", "about:", "view-source:", "filesystem:", "ws:", "wss:", "ftp:", "mailto:", "tel:", "sms:", "chrome:", "tarobot:", "tarocub:", "tarobird:"]);

export function assistantRedirect(raw: string): URL | undefined {
  let url: URL;
  try { url = new URL(raw); } catch { return undefined; }
  if (url.hash || raw.includes("#") || url.username || url.password) return undefined;
  if (url.protocol === "https:") return url.hostname ? url : undefined;
  if (url.protocol === "http:") return LOOPBACK.has(url.hostname) ? url : undefined;
  return BLOCKED_SCHEMES.has(url.protocol) ? undefined : url;
}
/** Programs on a computer pick a free port each time they sign in. */
function redirectMatches(registered: string, requested: URL, raw: string): boolean {
  if (registered === raw) return true;
  const known = assistantRedirect(registered);
  return !!known && known.protocol === "http:" && requested.protocol === "http:" && known.hostname === requested.hostname && known.pathname === requested.pathname && known.search === requested.search;
}
// Grok Bot registers as "Cursor" and sends users to this exact hosted callback.
// Neither field distinguishes the two. "other" keeps the label and destination
// visible even on clients whose built-in Cursor name would hide both.
const HOSTED_AGENTS = new URL("https://www.cursor.com/agents/mcp/oauth/callback");
const HOSTED_IDENTITY = { kind: "other", name: "Grok Bot / Cursor", returnsTo: HOSTED_AGENTS.host } as const;
const HOSTS: [AssistantKind, readonly string[]][] = [
  ["grok", ["grok.com", "x.ai"]], ["chatgpt", ["chatgpt.com", "openai.com"]], ["claude", ["claude.ai", "claude.com", "anthropic.com"]],
  ["muse", ["muse.ai", "meta.ai", "meta.com", "facebook.com"]], ["poke", ["poke.com"]], ["cursor", ["cursor.com", "cursor.sh"]],
];
/** Known by where the sign-in returns to, which an impostor cannot receive.
 * Only a program on a computer is known by the name it gives itself. */
export function assistantIdentity(redirect: URL, claimed: string): { kind: AssistantKind; name: string; returnsTo: string } {
  if (redirect.href === HOSTED_AGENTS.href) return { ...HOSTED_IDENTITY };
  const local = redirect.protocol === "http:", web = redirect.protocol === "https:";
  const kind: AssistantKind = web ? HOSTS.find(([, hosts]) => hosts.some(host => redirect.hostname === host || redirect.hostname.endsWith(`.${host}`)))?.[0] ?? "other"
    : redirect.protocol === "cursor:" ? "cursor"
      : local && /\bclaude\b/i.test(claimed) ? "claude-code" : local && /\bcodex\b/i.test(claimed) ? "codex" : local && /\bcursor\b/i.test(claimed) ? "cursor" : "other";
  const returnsTo = (web ? redirect.host : local ? redirect.hostname : redirect.protocol.slice(0, -1)).slice(0, 256);
  return { kind, returnsTo, name: kind === "other" ? assistantDisplayName(claimed || returnsTo) : ASSISTANT_NAMES[kind] };
}

class Allowance {
  private readonly entries = new Map<string, { count: number; until: number }>();
  constructor(private readonly limit: number, private readonly windowMs: number) {}
  take(key: string): boolean {
    const now = Date.now();
    if (this.entries.size > 2048) for (const [id, entry] of this.entries) if (entry.until <= now) this.entries.delete(id);
    const entry = this.entries.get(key);
    if (!entry || entry.until <= now) { this.entries.set(key, { count: 1, until: now + this.windowMs }); return true; }
    return ++entry.count <= this.limit;
  }
  spent(key: string): boolean { const entry = this.entries.get(key); return !!entry && entry.until > Date.now() && entry.count >= this.limit; }
}

export type AssistantToolContext = { row: AssistantRow; session: AuthSession; signal: AbortSignal };
export interface AssistantTools {
  readonly instructions: string;
  list(row: AssistantRow): readonly McpTool[];
  call(context: AssistantToolContext, name: string, input: Record<string, unknown>): Promise<McpToolResult | undefined>;
}
export interface OutsideAssistantsOptions {
  store: HubStore;
  tools: AssistantTools;
  version: () => Promise<string>;
  capabilities: readonly string[];
  /** Public HTTPS addresses that already lead to this Host (relay, own tunnel). */
  fixedOrigins: () => Promise<{ way: "relay" | "cloudflare"; url: string }[]>;
  /** Runs inside the write that carries out the command. */
  authorize: (session: AuthSession, target: string, proof?: DeviceActionProof) => Promise<void>;
  changed: () => void;
  removed: (id: string) => void;
  onWarning?: (code: string) => void;
  /** For tests: whether the owner's domain ends at this Host. */
  leadsHere?: typeof domainLeadsHere;
  /** For tests. */
  port?: number;
  funnel?: Pick<TailscaleFunnel, "status" | "start" | "stop">;
  cloudflare?: Pick<HubCloudflareOptions, "detect" | "spawnProcess" | "startTimeoutMs">;
  addressExists?: typeof temporaryAddressExists;
  nameCheckMs?: number;
}
const DEFAULT: Config = { v: 1, enabled: false, tailscale: false, cloudflare: false };
/** Cloudflare can take minutes to publish the name of a new temporary address.
 * Until then nobody reaches it: the name does not exist, or Cloudflare itself
 * answers 530. Any other failure can be this computer's own network. */
export async function temporaryAddressExists(origin: string, signal: AbortSignal, resolve = lookUpName): Promise<boolean> {
  let named = false;
  try { named = (await resolve(new URL(origin).hostname, signal)).length > 0; }
  catch (error) { if (nameMissing(error)) return false; }
  try {
    const response = await fetch(`${origin}/.well-known/oauth-protected-resource`, { redirect: "manual", signal: AbortSignal.any([signal, AbortSignal.timeout(10_000)]) });
    await response.body?.cancel();
    return response.status !== 530;
  } catch (error) { return named || (error as { cause?: { code?: unknown } }).cause?.code !== "ENOTFOUND"; }
}
const NAME_CHECK_MS = 5_000, NAME_WAIT_MS = 30 * 60_000;
const ROUTES = new Set(["/mcp", "/mcp/oauth/register", "/mcp/oauth/authorize", "/mcp/oauth/status", "/mcp/oauth/token",
  "/.well-known/oauth-protected-resource", "/.well-known/oauth-protected-resource/mcp", "/.well-known/oauth-authorization-server", "/.well-known/oauth-authorization-server/mcp"]);

/** Lets assistants outside this App work with the owner's Bots over MCP. Off
 * until the owner turns it on; each assistant needs the owner's approval. */
export class HubOutsideAssistants {
  private config: Config = DEFAULT;
  private server?: Server;
  private url?: string;
  private listening?: Promise<void>;
  private closed = false;
  private readonly requests = new Map<string, Pending>();
  private readonly uses = new Map<string, { at: number; tool: string; savedAt: number }>();
  private readonly calls = new Set<Promise<void>>();
  private readonly starting = new Set<"tailscale" | "cloudflare">();
  private readonly problems = new Map<"tailscale" | "cloudflare", { problem: AssistantAddressProblem; helpUrl?: string }>();
  private readonly tunnel: HubCloudflareTunnel;
  private naming?: AbortController;
  private readonly funnel: Pick<TailscaleFunnel, "status" | "start" | "stop">;
  private funnelState?: { until: number; value: Awaited<ReturnType<TailscaleFunnel["status"]>> };
  private origins?: { until: number; value: Promise<{ way: "relay" | "cloudflare"; url: string }[]> };
  /** The owner's own domain, and what the last look at it found. */
  private own?: string;
  private ownFound?: { url: string; leadsHere: boolean; at: number };
  private ownLooking = false;
  private readonly ending = new AbortController();
  private usePush?: ReturnType<typeof setTimeout>;
  private usedSince = false;
  private readonly registrations = new Allowance(20, WINDOW_MS);
  private readonly starts = new Allowance(12, WINDOW_MS);
  private readonly rejections = new Allowance(3, 2 * WINDOW_MS);
  private readonly failures = new Allowance(30, WINDOW_MS);
  private readonly callsPerAssistant = new Allowance(180, 60_000);

  constructor(private readonly options: OutsideAssistantsOptions) {
    this.funnel = options.funnel ?? new TailscaleFunnel();
    this.tunnel = new HubCloudflareTunnel({ store: options.store, metaKey: TUNNEL_KEY, loopbackTarget: () => this.url ?? "http://127.0.0.1:0", ...options.cloudflare });
  }

  // ---- stored state -------------------------------------------------------
  private async meta(db: HubDatabase, key: string): Promise<unknown> {
    const row = await db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [key]);
    if (!row) return undefined;
    try { return JSON.parse(row.value); } catch { return undefined; }
  }
  private async writeMeta(key: string, value: unknown): Promise<void> {
    await this.options.store.db.run("INSERT INTO meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [key, JSON.stringify(value)]);
  }
  private async readConfig(db: HubDatabase): Promise<Config> { return configSchema.safeParse(await this.meta(db, CONFIG_KEY)).data ?? DEFAULT; }
  /** A row this version cannot read grants nothing and is left as it is. */
  private async readRow(db: HubDatabase, id: string): Promise<AssistantRow | undefined> {
    const row = rowSchema.safeParse(await this.meta(db, ROW + id)).data;
    return row?.id === id ? row : undefined;
  }
  /** Older grants stored only the return host. Show the shared name only when
   * the registration leaves no other possible path on that host. */
  private async displayRow(db: HubDatabase, row: AssistantRow): Promise<AssistantRow> {
    if (row.kind !== "cursor" || row.returnsTo !== HOSTED_AGENTS.host) return row;
    const client = clientSchema.safeParse(await this.meta(db, CLIENT + row.clientId)).data;
    if (!client || client.id !== row.clientId) return row;
    const callbacks = client.redirectUris.map(assistantRedirect).filter(url => url?.protocol === "https:" && url.host === row.returnsTo);
    return callbacks.length && callbacks.every(url => url?.href === HOSTED_AGENTS.href) ? { ...row, ...HOSTED_IDENTITY } : row;
  }
  private async all<T>(prefix: string, schema: z.ZodType<T>): Promise<T[]> {
    const rows = await this.options.store.db.all<{ value: string }>("SELECT value FROM meta WHERE key GLOB ? ORDER BY key", [`${prefix}*`]);
    return rows.flatMap(row => { try { const parsed = schema.safeParse(JSON.parse(row.value)); return parsed.success ? [parsed.data] : []; } catch { return []; } });
  }
  private async audit(actor: string, kind: string, detail: Record<string, string | number | boolean>): Promise<void> {
    await this.options.store.db.run("INSERT INTO audit_log(at,actor,kind,detail_json) VALUES(?,?,?,?)", [Date.now(), actor, kind, JSON.stringify(detail)]);
  }

  // ---- lifecycle ----------------------------------------------------------
  async start(): Promise<void> {
    const { db } = this.options.store;
    [this.config, this.own] = await db.serial(async () => [await this.readConfig(db), ownSchema.safeParse(await this.meta(db, OWN_KEY)).data?.url] as const);
    if (this.config.enabled) await this.open();
  }
  private async open(): Promise<void> {
    await this.listen();
    if (this.config.cloudflare) this.turnOn("cloudflare");
  }
  private listen(): Promise<void> {
    if (this.closed || this.server?.listening) return Promise.resolve();
    return this.listening ??= (async () => {
      // A remembered port stays: local programs were told that address.
      const ports = this.options.port !== undefined ? [this.options.port] : this.config.port ? [this.config.port] : [...PREFERRED_PORTS, 0];
      for (const port of ports) {
        const server = createServer((req, res) => {
          const work = this.handle(req, res, undefined).then(handled => { if (!handled) this.json(res, 404, { error: "not_found" }); }).catch(() => { if (res.headersSent) res.destroy(); else this.json(res, 500, { error: "server_error" }); });
          this.calls.add(work); void work.finally(() => this.calls.delete(work));
        });
        server.headersTimeout = 20_000; server.requestTimeout = 120_000;
        const bound = await new Promise<boolean>(resolve => { server.once("error", () => resolve(false)); server.listen(port, "127.0.0.1", () => resolve(true)); });
        if (!bound) continue;
        const address = server.address();
        if (this.closed || !this.config.enabled || !address || typeof address === "string") { server.close(); return; }
        server.on("error", () => this.options.onWarning?.("outside_assistants_listener_failed"));
        this.server = server; this.url = `http://127.0.0.1:${address.port}`;
        if (this.config.port !== address.port && this.options.port === undefined) {
          this.config = await this.options.store.db.transaction(async () => {
            const next = { ...await this.readConfig(this.options.store.db), port: address.port };
            await this.writeMeta(CONFIG_KEY, next); return next;
          });
        }
        return;
      }
      this.options.onWarning?.("outside_assistants_port_unavailable");
    })().finally(() => { this.listening = undefined; });
  }
  private async shut(tailscale: boolean): Promise<void> {
    await this.listening;
    const server = this.server, target = this.url;
    this.server = undefined; this.requests.clear(); this.naming?.abort();
    if (target && tailscale) await this.funnel.stop(target).catch(() => undefined);
    await this.tunnel.stopQuickTunnel().catch(() => undefined);
    this.url = undefined; this.funnelState = undefined;
    if (server) await new Promise<void>(resolve => { server.close(() => resolve()); server.closeAllConnections(); });
  }
  async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    clearTimeout(this.usePush); this.naming?.abort();
    await this.listening;
    this.ending.abort(); await this.tunnel.close();
    const server = this.server;
    if (server) await new Promise<void>(resolve => { server.close(() => resolve()); server.closeAllConnections(); });
    await Promise.allSettled([...this.calls]);
  }
  /** Turning an address on can take many seconds or need the owner's consent
   * elsewhere, so the page follows it through updates. */
  private turnOn(way: "tailscale" | "cloudflare"): void {
    if (this.starting.has(way) || this.closed) return;
    this.starting.add(way); this.problems.delete(way);
    const work = (async () => {
      await this.listen();
      const target = this.url;
      if (!target) { this.problems.set(way, { problem: "port_unavailable" }); return; }
      if (way === "tailscale") {
        const result = await this.funnel.start(target);
        this.funnelState = undefined;
        if (result.state === "failed") this.problems.set(way, { problem: result.problem, ...(result.helpUrl ? { helpUrl: result.helpUrl } : {}) });
      } else {
        try { const { activeUrl } = await this.tunnel.startQuickTunnel("http2"); if (activeUrl) await this.published(activeUrl); }
        catch (error) { this.problems.set(way, { problem: error instanceof HubError && error.code === "cloudflared_not_installed" ? "not_installed" : "failed" }); }
      }
      // Turned off again while it was starting.
      if (!this.config.enabled || !this.config[way]) await this.turnOff(way, target);
    })().catch(() => { this.problems.set(way, { problem: "failed" }); }).finally(() => { this.starting.delete(way); if (!this.closed) this.options.changed(); });
    this.calls.add(work); void work.finally(() => this.calls.delete(work));
  }
  /** Waits until a new temporary address can be reached, was turned off, or half an hour passed. */
  private async published(origin: string): Promise<void> {
    const { signal } = this.naming = new AbortController(), exists = this.options.addressExists ?? temporaryAddressExists;
    for (const deadline = Date.now() + NAME_WAIT_MS; !this.closed && !signal.aborted && Date.now() < deadline;) {
      if (await exists(origin, signal) || (await this.tunnel.view()).activeUrl !== origin) return;
      await delay(this.options.nameCheckMs ?? NAME_CHECK_MS, undefined, { signal }).catch(() => undefined);
    }
  }
  private async turnOff(way: "tailscale" | "cloudflare", target = this.url): Promise<void> {
    this.problems.delete(way);
    if (way === "cloudflare") { this.naming?.abort(); await this.tunnel.stopQuickTunnel().catch(() => undefined); }
    else if (target) { await this.funnel.stop(target).catch(() => undefined); this.funnelState = undefined; }
  }

  // ---- what the owner sees ------------------------------------------------
  private fixed(): Promise<{ way: "relay" | "cloudflare"; url: string }[]> {
    if (!this.origins || this.origins.until <= Date.now()) this.origins = { until: Date.now() + 10_000, value: this.options.fixedOrigins().catch(() => []) };
    return this.origins.value;
  }
  /** Looks again while the page is open: soon when the domain does not lead here yet. */
  private lookAtOwn(): void {
    const url = this.own, found = this.ownFound;
    if (!url || this.closed || this.ownLooking || found?.url === url && Date.now() - found.at < (found.leadsHere ? 60_000 : 10_000)) return;
    this.ownLooking = true;
    const work = (this.options.leadsHere ?? domainLeadsHere)(url, this.ending.signal).catch(() => false).then(leadsHere => {
      this.ownLooking = false;
      if (this.closed) return;
      // Another domain was entered meanwhile: that one is still open.
      if (this.own !== url) { this.lookAtOwn(); return; }
      const news = this.ownFound?.url !== url || this.ownFound.leadsHere !== leadsHere;
      this.ownFound = { url, leadsHere, at: Date.now() };
      if (news) this.options.changed();
    });
    this.calls.add(work); void work.finally(() => this.calls.delete(work));
  }
  private ownAddress(): AssistantAddress {
    this.lookAtOwn();
    const entry = { way: "own" as const, fixed: true, switchable: false, helpUrl: OWN_HELP };
    if (!this.own) return { ...entry, state: "off" };
    const url = `${this.own}/mcp`, found = this.ownFound?.url === this.own ? this.ownFound : undefined;
    if (!found) return { ...entry, url, state: "starting" };
    return found.leadsHere ? { ...entry, url, state: "ready" } : { ...entry, url, state: "unavailable", problem: "unreachable" };
  }
  private async funnelStatus(): Promise<Awaited<ReturnType<TailscaleFunnel["status"]>>> {
    if (!this.url) return { state: "off" };
    if (!this.funnelState || this.funnelState.until <= Date.now()) this.funnelState = { until: Date.now() + 15_000, value: await this.funnel.status(this.url).catch(() => ({ state: "unavailable" as const, problem: "failed" as const })) };
    return this.funnelState.value;
  }
  private async addresses(): Promise<AssistantAddress[]> {
    const mcp = (origin: string) => `${origin}/mcp`, routes = await this.fixed(), others = routes.filter(route => route.way !== "relay").slice(0, 1);
    // The view holds eight addresses. Many relays must not push out the other ways.
    const fixed = [...routes.filter(route => route.way === "relay").slice(0, 4 - others.length), ...others];
    const result: AssistantAddress[] = fixed.map(route => ({ way: route.way, state: "ready", url: mcp(route.url), fixed: true, switchable: false }));
    if (!fixed.some(route => route.way === "relay")) result.unshift({ way: "relay", state: "unavailable", fixed: true, switchable: false, problem: "no_relay" });
    result.push(this.ownAddress());
    const missing = (way: "tailscale" | "cloudflare", problem: AssistantAddressProblem, helpUrl?: string) => {
      const link = helpUrl ?? (problem === "not_installed" ? way === "tailscale" ? "https://tailscale.com/download" : CLOUDFLARED_HELP : way === "tailscale" && (problem === "unsupported" || problem === "permission_needed") ? FUNNEL_HELP : undefined);
      return { problem, ...(link ? { helpUrl: link } : {}) };
    };
    const funnel = await this.funnelStatus(), funnelProblem = this.problems.get("tailscale");
    result.push({ way: "tailscale", fixed: true, switchable: true,
      ...(funnel.state === "ready" ? { state: "ready" as const, url: mcp(funnel.url) }
        : this.starting.has("tailscale") ? { state: "starting" as const }
          : funnel.state === "unavailable" ? { state: "unavailable" as const, ...missing("tailscale", funnel.problem) }
            : { state: "off" as const, ...(funnelProblem ? missing("tailscale", funnelProblem.problem, funnelProblem.helpUrl) : {}) }) });
    const tunnel = await this.tunnel.view(), tunnelProblem = this.problems.get("cloudflare");
    result.push({ way: "cloudflare", fixed: false, switchable: true,
      ...(this.starting.has("cloudflare") ? { state: "starting" as const }
        : tunnel.running && tunnel.activeUrl ? { state: "ready" as const, url: mcp(tunnel.activeUrl) }
          : !tunnel.installed ? { state: "unavailable" as const, ...missing("cloudflare", "not_installed") }
            : { state: "off" as const, ...(tunnelProblem ? missing("cloudflare", tunnelProblem.problem) : {}) }) });
    result.push({ way: "local", fixed: true, switchable: false, ...(this.url ? { state: "ready" as const, url: mcp(this.url) } : { state: "unavailable" as const, problem: "port_unavailable" as const }) });
    return result;
  }
  /** Called inside the terminal policy transaction, without a network or listener lookup. */
  async terminalAssistantIdsInTransaction(): Promise<string[]> {
    if (!(await this.readConfig(this.options.store.db)).enabled) return [];
    return (await this.all(ROW, rowSchema)).filter(row => row.permissions.includes("terminals.use")).map(row => row.id);
  }

  async view(validate?: () => Promise<unknown>): Promise<OutsideAssistantsView> {
    if (this.config.enabled && !this.server?.listening) await this.listen();
    this.expire();
    const addresses = this.config.enabled ? await this.addresses() : [];
    const { rows, uses } = await this.options.store.db.serial(async () => {
      await validate?.();
      const rows: AssistantRow[] = [], uses = new Map<string, z.infer<typeof useSchema>>();
      for (const row of await this.all(ROW, rowSchema)) {
        rows.push(await this.displayRow(this.options.store.db, row));
        const use = useSchema.safeParse(await this.meta(this.options.store.db, USE + row.id)).data;
        if (use) uses.set(row.id, use);
      }
      return { rows, uses };
    });
    return outsideAssistantsViewSchema.parse({
      v: 1, enabled: this.config.enabled, addresses,
      assistants: rows.sort((a, b) => a.createdAt - b.createdAt).slice(0, ASSISTANT_LIMIT).map(row => {
        const use = this.uses.get(row.id) ?? uses.get(row.id);
        return { id: row.id, name: row.name, kind: row.kind, returnsTo: row.returnsTo, level: row.level, bots: row.bots, createdAt: row.createdAt, ...(use ? { lastUsedAt: use.at, lastTool: use.tool } : {}) };
      }),
      requests: this.waiting(),
    });
  }
  /** Assistants whose sign-in page is open and waits for the owner. */
  waiting(): AssistantRequest[] {
    this.expire();
    return [...this.requests.values()].filter(request => !request.decision).map(({ id, name, kind, returnsTo, code, createdAt, expiresAt }) => ({ id, name, kind, returnsTo, code, createdAt, expiresAt }));
  }
  async command(session: AuthSession, raw: unknown, proof?: DeviceActionProof): Promise<OutsideAssistantsView> {
    const command = outsideAssistantsCommandSchema.parse(raw), { store } = this.options;
    const authorize = () => this.options.authorize(session, sha256(outsideAssistantsProofText(command)), proof);
    if (command.action === "enable" || command.action === "address") {
      const before = this.config;
      const next = await store.db.transaction(async () => {
        await authorize();
        const current = await this.readConfig(store.db);
        if (command.action === "address" && command.on && !current.enabled) throw new HubError("outside_assistants_off", 409);
        const next: Config = command.action === "enable" ? { ...current, enabled: command.enabled, ...(command.enabled ? {} : { tailscale: false, cloudflare: false }) } : { ...current, [command.way]: command.on };
        await this.writeMeta(CONFIG_KEY, next);
        await this.audit(session.deviceId, command.action === "enable" ? "assistants.enabled" : "assistants.address", command.action === "enable" ? { enabled: command.enabled } : { way: command.way, on: command.on });
        return next;
      });
      if (command.action === "enable") {
        if (command.enabled) { this.config = next; await this.open(); }
        else {
          this.config = next;
          await this.shut(before.tailscale);
          for (const row of await store.db.serial(() => this.all(ROW, rowSchema))) this.options.removed(row.id);
        }
      } else {
        this.config = next;
        if (command.on) this.turnOn(command.way); else await this.turnOff(command.way);
      }
    } else if (command.action === "own-domain") {
      await store.db.transaction(async () => {
        await authorize();
        if (command.url && !(await this.readConfig(store.db)).enabled) throw new HubError("outside_assistants_off", 409);
        if (command.url) await this.writeMeta(OWN_KEY, { v: 1, url: command.url }); else await store.db.run("DELETE FROM meta WHERE key=?", [OWN_KEY]);
        await this.audit(session.deviceId, "assistants.address", { way: "own", on: command.url !== null });
      });
      this.own = command.url ?? undefined; this.ownFound = undefined;
    } else if (command.action === "approve") {
      const request = await store.db.transaction(async () => {
        await authorize();
        this.expire();
        const request = this.requests.get(command.requestId);
        if (!request || request.decision) throw new HubError("assistant_request_expired", 409);
        if (!same(request.code, command.code)) throw new HubError("assistant_code_mismatch", 409);
        await this.requireBots(session.userId, command.bots);
        await this.audit(session.deviceId, "assistants.approved", { name: request.name, kind: request.kind, returnsTo: request.returnsTo, level: command.level, bots: command.bots === "all" ? "all" : command.bots.length });
        return request;
      });
      const code = randomBytes(32).toString("base64url");
      request.decision = { allowed: true, codeHash: sha256(code), codeUntil: Date.now() + CODE_MS, location: this.location(request, { code }),
        grant: { userId: session.userId, level: command.level, permissions: [...ASSISTANT_LEVELS[command.level]], bots: command.bots } };
      // The assistant's own page may stay in the background for a while.
      request.expiresAt = request.decision.codeUntil;
    } else if (command.action === "reject") {
      const request = await store.db.transaction(async () => {
        await authorize();
        const request = this.requests.get(command.requestId);
        if (request && !request.decision) await this.audit(session.deviceId, "assistants.rejected", { name: request.name, kind: request.kind, returnsTo: request.returnsTo });
        return request;
      });
      if (request && !request.decision) { request.decision = { allowed: false, location: this.location(request, { error: "access_denied" }) }; this.rejections.take("all"); }
    } else {
      await store.db.transaction(async () => {
        await authorize();
        const row = await this.readRow(store.db, command.id);
        if (!row) throw new HubError("assistant_not_found", 404);
        if (command.action === "revoke") {
          await store.db.run("DELETE FROM meta WHERE key IN (?,?)", [ROW + row.id, USE + row.id]);
          await this.audit(session.deviceId, "assistants.revoked", { name: row.name, kind: row.kind });
        } else {
          await this.requireBots(session.userId, command.bots);
          await this.writeMeta(ROW + row.id, { ...row, level: command.level, permissions: [...ASSISTANT_LEVELS[command.level]], bots: command.bots } satisfies AssistantRow);
          await this.audit(session.deviceId, "assistants.updated", { name: row.name, level: command.level, bots: command.bots === "all" ? "all" : command.bots.length });
        }
      });
      // Terminals and waiting calls opened under the earlier grant end now.
      this.options.removed(command.id);
      if (command.action === "revoke") this.uses.delete(command.id);
    }
    this.options.changed();
    return this.view(() => this.options.store.requireOwner(session.userId));
  }
  private async requireBots(userId: string, bots: AssistantBots): Promise<void> {
    if (bots === "all") return;
    for (const id of bots) if (!await this.options.store.db.get("SELECT 1 FROM bots WHERE id=? AND deleted_at IS NULL", [id])) throw new HubError("bot_deleted", 410);
    await this.options.store.requireOwner(userId);
  }
  private expire(): void {
    const now = Date.now();
    for (const [id, request] of this.requests) if (request.expiresAt <= now) this.requests.delete(id);
  }
  private location(request: Pending, answer: Record<string, string>): string {
    const url = new URL(request.redirectUri);
    for (const [key, value] of Object.entries({ ...answer, ...(request.state === undefined ? {} : { state: request.state }), iss: request.origin })) url.searchParams.set(key, value);
    return url.toString();
  }

  // ---- signed-in assistants -----------------------------------------------
  session(row: AssistantRow): AuthSession {
    return { deviceId: row.id, userId: row.userId, expiresAt: Date.now() + 10 * 60_000, capabilities: this.options.capabilities, assistant: async db => {
      const current = (await this.readConfig(db)).enabled ? await this.readRow(db, row.id) : undefined;
      if (!current || current.tokenHash !== row.tokenHash) throw new HubError("device_revoked", 401);
      return { id: row.id, user_id: row.userId, name: row.name, platform: "assistant", public_key: "", revoked: 0, created_at: row.createdAt, last_seen: Date.now(), ...(current.permissions.includes("terminals.use") ? { assistantTerminals: true as const } : {}) } satisfies Device;
    } };
  }
  /** What an assistant may do now; undefined once revoked or turned off. */
  async granted(db: HubDatabase, id: string): Promise<AssistantRow | undefined> {
    const row = (await this.readConfig(db)).enabled ? await this.readRow(db, id) : undefined;
    return row && this.displayRow(db, row);
  }
  private async authenticate(header: string | undefined): Promise<AssistantRow | undefined> {
    const match = /^Bearer +(assistant_[a-f0-9]{20})\.([A-Za-z0-9_-]{43})$/i.exec(header ?? "");
    if (!match) return undefined;
    const row = await this.options.store.db.serial(() => this.granted(this.options.store.db, match[1]!));
    return row && same(row.tokenHash, sha256(`${match[1]}.${match[2]}`)) ? row : undefined;
  }
  private used(row: AssistantRow, tool: string): void {
    const now = Date.now(), before = this.uses.get(row.id), due = !before || now - before.savedAt > 60_000;
    this.uses.set(row.id, { at: now, tool, savedAt: due ? now : before.savedAt });
    if (due) void this.options.store.db.serial(async () => { if (await this.readRow(this.options.store.db, row.id)) await this.writeMeta(USE + row.id, { at: now, tool }); }).catch(() => undefined);
    if (this.usePush) this.usedSince = true; else this.pushUse();
  }
  /** Shown at once, then at most every five seconds while it keeps working. */
  private pushUse(): void {
    this.usedSince = false; this.options.changed();
    this.usePush = setTimeout(() => { this.usePush = undefined; if (this.usedSince && !this.closed) this.pushUse(); }, 5_000);
    this.usePush.unref();
  }

  // ---- HTTP ---------------------------------------------------------------
  private json(res: ServerResponse, status: number, value: unknown, headers: Record<string, string> = {}): void {
    res.writeHead(status, { "Content-Type": "application/json; charset=utf-8", "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer", ...headers });
    res.end(JSON.stringify(value));
  }
  private html(res: ServerResponse, status: number, page: AssistantPage): void {
    res.writeHead(status, { "Content-Type": "text/html; charset=utf-8", "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff", "Referrer-Policy": "no-referrer", "X-Frame-Options": "DENY", "Content-Security-Policy": page.policy });
    res.end(page.html);
  }
  private async body(req: IncomingMessage, limit: number): Promise<string | undefined> {
    const chunks: Buffer[] = []; let size = 0;
    for await (const chunk of req) { size += (chunk as Buffer).length; if (size > limit) return undefined; chunks.push(chunk as Buffer); }
    return Buffer.concat(chunks).toString("utf8");
  }
  /** Only addresses this Host already has are named in answers, never what a
   * caller writes into its Host header. */
  private async originFor(req: IncomingMessage, own: boolean): Promise<string | undefined> {
    const raw = req.headers.host?.toLowerCase();
    if (!raw || !/^[a-z0-9.:[\]-]{1,255}$/.test(raw)) return undefined;
    const match = (origin: string | undefined): boolean => {
      if (!origin) return false;
      try { const known = new URL(origin); return new URL(`${known.protocol}//${raw}`).origin === known.origin; } catch { return false; }
    };
    if (own && this.url) {
      const port = new URL(this.url).port;
      for (const name of LOOPBACK) if (match(`http://${name}:${port}`)) return `http://${name}:${port}`;
      const tunnel = (await this.tunnel.view()).activeUrl;
      if (match(tunnel)) return tunnel;
    }
    if (match(this.own)) return this.own;
    const fixed = (await this.fixed()).find(route => match(route.url));
    if (fixed) return fixed.url;
    if (own && this.config.tailscale) { const funnel = await this.funnelStatus(); if (funnel.state === "ready" && match(funnel.url)) return funnel.url; }
    return undefined;
  }
  /** `source` is the caller as the Host's own listeners know it; requests to
   * the assistants' own listener arrive through a tunnel or from this computer. */
  async handle(req: IncomingMessage, res: ServerResponse, source: string | undefined): Promise<boolean> {
    const url = new URL(req.url ?? "/", "http://assistant.invalid"), route = url.pathname;
    if (!ROUTES.has(route) || !this.config.enabled || this.closed) return false;
    const own = source === undefined, origin = await this.originFor(req, own);
    if (!origin) return false;
    const forwarded = own && !origin.startsWith("http:") ? [req.headers["cf-connecting-ip"], req.headers["x-forwarded-for"]].flat().find(value => typeof value === "string")?.split(",").at(-1)?.trim() : undefined;
    const caller = source ?? (forwarded ? `tunnel:${forwarded.slice(0, 64)}` : origin.startsWith("http:") ? "local" : "tunnel");
    if (route === "/mcp") { await this.mcp(req, res, origin, caller); return true; }
    const get = req.method === "GET" || req.method === "HEAD";
    if (route.startsWith("/.well-known/")) {
      if (!get) { this.json(res, 405, { error: "method_not_allowed" }, { Allow: "GET" }); return true; }
      this.json(res, 200, route.startsWith("/.well-known/oauth-protected-resource")
        ? { resource: `${origin}/mcp`, authorization_servers: [origin], bearer_methods_supported: ["header"], resource_name: "TaroBird" }
        : { issuer: origin, authorization_endpoint: `${origin}/mcp/oauth/authorize`, token_endpoint: `${origin}/mcp/oauth/token`, registration_endpoint: `${origin}/mcp/oauth/register`,
          response_types_supported: ["code"], response_modes_supported: ["query"], grant_types_supported: ["authorization_code"], token_endpoint_auth_methods_supported: ["none"],
          code_challenge_methods_supported: ["S256"], authorization_response_iss_parameter_supported: true });
      return true;
    }
    if (route === "/mcp/oauth/authorize" || route === "/mcp/oauth/status") {
      if (req.method !== "GET") { this.json(res, 405, { error: "method_not_allowed" }, { Allow: "GET" }); return true; }
      if (route === "/mcp/oauth/authorize") await this.authorizePage(req, res, url, origin, caller); else this.status(req, res, url);
      return true;
    }
    if (req.method !== "POST") { this.json(res, 405, { error: "method_not_allowed" }, { Allow: "POST" }); return true; }
    if (route === "/mcp/oauth/register") await this.register(req, res, caller); else await this.token(req, res, origin, caller);
    return true;
  }
  private async register(req: IncomingMessage, res: ServerResponse, caller: string): Promise<void> {
    if (!this.registrations.take(caller)) { this.json(res, 429, { error: "temporarily_unavailable" }, { "Retry-After": "300" }); return; }
    const raw = await this.body(req, 16 * 1024);
    let parsed;
    try { parsed = registrationSchema.safeParse(JSON.parse(raw ?? "")); } catch { parsed = undefined; }
    if (!parsed?.success) { this.json(res, 400, { error: "invalid_client_metadata" }); return; }
    const redirectUris = [...new Set(parsed.data.redirect_uris)];
    if (redirectUris.some(uri => !assistantRedirect(uri))) { this.json(res, 400, { error: "invalid_redirect_uri" }); return; }
    const client: RegisteredClient = { v: 1, id: `client_${randomBytes(16).toString("hex")}`, name: assistantDisplayName(parsed.data.client_name ?? "").slice(0, 128), redirectUris, createdAt: Date.now() };
    if (!parsed.data.client_name?.trim()) client.name = "";
    await this.options.store.db.transaction(async () => {
      const clients = await this.all(CLIENT, clientSchema);
      if (clients.length >= CLIENT_LIMIT) {
        const kept = new Set([...(await this.all(ROW, rowSchema)).map(row => row.clientId), ...[...this.requests.values()].map(request => request.clientId)]);
        for (const old of clients.filter(entry => !kept.has(entry.id)).sort((a, b) => a.createdAt - b.createdAt).slice(0, clients.length - CLIENT_LIMIT + 1)) await this.options.store.db.run("DELETE FROM meta WHERE key=?", [CLIENT + old.id]);
      }
      await this.writeMeta(CLIENT + client.id, client);
    });
    this.json(res, 201, { client_id: client.id, client_id_issued_at: Math.floor(client.createdAt / 1000), ...(client.name ? { client_name: client.name } : {}), redirect_uris: client.redirectUris,
      grant_types: ["authorization_code"], response_types: ["code"], token_endpoint_auth_method: "none" });
  }
  private async authorizePage(req: IncomingMessage, res: ServerResponse, url: URL, origin: string, caller: string): Promise<void> {
    const language = pageLanguage(req.headers["accept-language"]), get = (name: string) => { const values = url.searchParams.getAll(name); return values.length === 1 && values[0]!.length <= 2048 ? values[0] : undefined; };
    const refuse = (code: string, status = 400) => this.html(res, status, assistantFailurePage(language, code));
    const clientId = get("client_id"), redirectUri = get("redirect_uri"), redirect = redirectUri ? assistantRedirect(redirectUri) : undefined;
    const client = clientId && /^client_[a-f0-9]{32}$/.test(clientId) ? clientSchema.safeParse(await this.options.store.db.serial(() => this.meta(this.options.store.db, CLIENT + clientId))).data : undefined;
    if (!client) { refuse("invalid_client"); return; }
    if (!redirectUri || !redirect || !client.redirectUris.some(uri => redirectMatches(uri, redirect, redirectUri))) { refuse("invalid_redirect_uri"); return; }
    // From here the assistant itself is told what is wrong.
    const state = get("state"), challenge = get("code_challenge"), resource = get("resource"), identity = assistantIdentity(redirect, client.name);
    const back = (error: string) => { res.writeHead(302, { Location: this.location({ redirectUri, origin, ...(state === undefined ? {} : { state }) } as Pending, { error }), "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" }); res.end(); };
    if (get("response_type") !== "code") { back("unsupported_response_type"); return; }
    if (!challenge || !/^[A-Za-z0-9_-]{43}$/.test(challenge) || get("code_challenge_method") !== "S256") { back("invalid_request"); return; }
    if (url.searchParams.has("resource") && !this.resourceAllowed(resource, origin)) { back("invalid_target"); return; }
    this.expire();
    // Reloading the page keeps the digits already shown on both sides.
    let request = [...this.requests.values()].find(entry => !entry.decision && entry.clientId === client.id && entry.challenge === challenge && entry.redirectUri === redirectUri && entry.state === state && entry.origin === origin);
    if (!request) {
      const waiting = [...this.requests.values()].filter(entry => !entry.decision);
      if (!this.starts.take(caller) || waiting.length >= REQUEST_LIMIT || this.rejections.spent("all")) { refuse("too_many_requests", 429); return; }
      const now = Date.now();
      let code: string; do { code = String(randomInt(0, 1_000_000)).padStart(6, "0"); } while (waiting.some(entry => entry.code === code));
      request = { id: `request_${randomBytes(12).toString("hex")}`, key: randomBytes(24).toString("base64url"), clientId: client.id, ...identity, code, createdAt: now, expiresAt: now + REQUEST_MS, origin, redirectUri, challenge, ...(state === undefined ? {} : { state }) };
      this.requests.set(request.id, request);
      this.options.changed();
    }
    const host = new URL(origin).host;
    this.html(res, 200, assistantCodePage(language, { name: request.name, host, returnsTo: request.returnsTo, code: request.code, statusPath: `/mcp/oauth/status?request=${request.id}`, key: request.key }));
  }
  private resourceAllowed(resource: string | undefined, origin: string): boolean {
    if (!resource) return false;
    try { const url = new URL(resource); return url.origin === origin && !url.search && !resource.includes("#") && ["/", "/mcp", "/mcp/"].includes(url.pathname); } catch { return false; }
  }
  private status(req: IncomingMessage, res: ServerResponse, url: URL): void {
    this.expire();
    const request = this.requests.get(url.searchParams.get("request") ?? ""), key = req.headers["x-request-key"];
    if (!request || typeof key !== "string" || !same(request.key, key)) { this.json(res, 200, { state: "expired" }); return; }
    this.json(res, 200, !request.decision ? { state: "waiting" } : { state: request.decision.allowed ? "approved" : "rejected", location: request.decision.location });
  }
  private async token(req: IncomingMessage, res: ServerResponse, origin: string, caller: string): Promise<void> {
    const refuse = (error: string, status = 400) => this.json(res, status, { error }, { Pragma: "no-cache" });
    if (this.failures.spent(caller)) { this.json(res, 429, { error: "temporarily_unavailable" }, { "Retry-After": "300" }); return; }
    const raw = await this.body(req, 16 * 1024);
    let form: URLSearchParams;
    try { form = (req.headers["content-type"] ?? "").includes("application/json") ? new URLSearchParams(z.record(z.string(), z.string()).parse(JSON.parse(raw ?? ""))) : new URLSearchParams(raw ?? ""); }
    catch { refuse("invalid_request"); return; }
    if (form.get("grant_type") !== "authorization_code") { refuse("unsupported_grant_type"); return; }
    const code = form.get("code") ?? "", verifier = form.get("code_verifier") ?? "", codeHash = sha256(code);
    const basic = /^Basic ([A-Za-z0-9+/=]{1,512})$/i.exec(req.headers.authorization ?? "")?.[1];
    const clientId = form.get("client_id") ?? (basic ? decodeURIComponent(Buffer.from(basic, "base64").toString("utf8").split(":")[0]!.replace(/%(?![0-9a-f]{2})/gi, "%25")) : "");
    this.expire();
    const request = [...this.requests.values()].find(entry => entry.decision?.allowed && same(entry.decision.codeHash, codeHash));
    // One use, whatever follows.
    if (request) this.requests.delete(request.id);
    const decision = request?.decision;
    if (!request || !decision?.allowed || decision.codeUntil <= Date.now() || request.clientId !== clientId || request.origin !== origin
      || form.has("redirect_uri") && form.get("redirect_uri") !== request.redirectUri || !/^[A-Za-z0-9._~-]{43,128}$/.test(verifier)
      || !same(createHash("sha256").update(verifier).digest("base64url"), request.challenge)) { this.failures.take(caller); refuse("invalid_grant"); return; }
    if (form.has("resource") && !this.resourceAllowed(form.get("resource") ?? undefined, origin)) { refuse("invalid_target"); return; }
    const id = `assistant_${randomBytes(10).toString("hex")}`, token = `${id}.${randomBytes(32).toString("base64url")}`;
    const row: AssistantRow = { v: 1, id, ...decision.grant, name: request.name, kind: request.kind, returnsTo: request.returnsTo, tokenHash: sha256(token), clientId: request.clientId, createdAt: Date.now() };
    const outcome = await this.options.store.db.transaction(async () => {
      if (!(await this.readConfig(this.options.store.db)).enabled) return "access_denied" as const;
      await this.options.store.requireOwner(row.userId);
      const rows = await this.all(ROW, rowSchema);
      // The same registration signing in again replaces its earlier token.
      const replaced = rows.filter(entry => entry.clientId === row.clientId);
      if (rows.length - replaced.length >= ASSISTANT_LIMIT) return "access_denied" as const;
      for (const old of replaced) await this.options.store.db.run("DELETE FROM meta WHERE key IN (?,?)", [ROW + old.id, USE + old.id]);
      await this.writeMeta(ROW + id, row);
      await this.audit(id, "assistants.connected", { name: row.name, kind: row.kind, returnsTo: row.returnsTo, level: row.level });
      return replaced;
    });
    if (typeof outcome === "string") { refuse(outcome); return; }
    for (const old of outcome) { this.uses.delete(old.id); this.options.removed(old.id); }
    this.json(res, 200, { access_token: token, token_type: "Bearer" }, { Pragma: "no-cache" });
    this.options.changed();
  }
  private async mcp(req: IncomingMessage, res: ServerResponse, origin: string, caller: string): Promise<void> {
    // Assistants call from their own servers or programs, never from a web page.
    if (req.headers.origin) { this.json(res, 403, { error: "origin_forbidden" }); return; }
    if (req.method !== "POST") { this.json(res, 405, { error: "method_not_allowed" }, { Allow: "POST" }); return; }
    const row = await this.authenticate(req.headers.authorization);
    if (!row) {
      if (req.headers.authorization && !this.failures.take(caller)) { this.json(res, 429, { error: "temporarily_unavailable" }, { "Retry-After": "300" }); return; }
      this.json(res, 401, { error: "invalid_token" }, { "WWW-Authenticate": `Bearer resource_metadata="${origin}/.well-known/oauth-protected-resource/mcp"${req.headers.authorization ? ', error="invalid_token"' : ""}` });
      return;
    }
    if (!this.callsPerAssistant.take(row.id)) { this.json(res, 429, { error: "too_many_requests" }, { "Retry-After": "60" }); return; }
    const raw = await this.body(req, MCP_BODY_BYTES);
    if (raw === undefined) { this.json(res, 413, { error: "body_too_large" }, { Connection: "close" }); return; }
    let message: unknown;
    try { message = JSON.parse(raw); } catch { this.json(res, 400, { jsonrpc: "2.0", id: null, error: { code: -32700, message: "Invalid JSON." } }); return; }
    const controller = new AbortController(), gone = () => controller.abort(new HubError("request_aborted", 499));
    res.once("close", gone);
    try {
      const session = this.session(row), { tools } = this.options;
      const answer = await answerMcp(message, req.headers, { version: await this.options.version(), instructions: tools.instructions, tools: () => tools.list(row),
        call: async (name, input) => {
          const result = await tools.call({ row, session, signal: controller.signal }, name, input);
          if (result) this.used(row, name);
          return result;
        } });
      if (res.destroyed) return;
      if (!answer.body) { res.writeHead(answer.status, { "Cache-Control": "no-store" }); res.end(); return; }
      const accept = req.headers.accept ?? "";
      if (accept.includes("text/event-stream") && !accept.includes("application/json") && !accept.includes("*/*")) {
        res.writeHead(answer.status, { "Content-Type": "text/event-stream", "Cache-Control": "no-store", "X-Accel-Buffering": "no" });
        res.end(`event: message\ndata: ${JSON.stringify(answer.body)}\n\n`);
      } else this.json(res, answer.status, answer.body);
    } finally { res.off("close", gone); }
  }
}
