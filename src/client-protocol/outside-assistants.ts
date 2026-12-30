import { z } from "zod";

// Imported by index.ts (conversation origin); keep it free of imports from there.
const idSchema = z.string().min(1).max(128).regex(/^[A-Za-z0-9_-]+$/);

/** Assistants outside this App (Grok Bot, ChatGPT, Claude, Muse, a local CLI)
 * that the owner connected through the Host's MCP address. */
export const OUTSIDE_ASSISTANTS_CAPABILITY = "outside-assistants.v1";
export const OUTSIDE_ASSISTANTS_PATH = "/api/outside-assistants";
/** Sent to owner devices when the view below changed, with the number of
 * waiting `requests`; only a page that shows the rest reads it again. */
export const OUTSIDE_ASSISTANTS_FRAME = "outside-assistants.updated";

export const assistantKindSchema = z.enum(["grok", "chatgpt", "claude", "muse", "poke", "claude-code", "codex", "cursor", "other"]);
export type AssistantKind = z.infer<typeof assistantKindSchema>;
export const ASSISTANT_NAMES: Record<Exclude<AssistantKind, "other">, string> = {
  grok: "Grok Bot", chatgpt: "ChatGPT", claude: "Claude", muse: "Muse", poke: "Poke", "claude-code": "Claude Code", codex: "Codex", cursor: "Cursor",
};

export const assistantPermissionSchema = z.enum([
  "bots.read", "conversations.read", "changes.read", "quota.read",
  "conversations.write", "questions.answer",
  "bots.manage", "groups.manage", "teamwork.manage", "schedules.manage", "terminals.use",
]);
export type AssistantPermission = z.infer<typeof assistantPermissionSchema>;
export const assistantLevelSchema = z.enum(["read", "work", "full"]);
export type AssistantLevel = z.infer<typeof assistantLevelSchema>;
const READ: AssistantPermission[] = ["bots.read", "conversations.read", "changes.read", "quota.read"];
const WORK: AssistantPermission[] = [...READ, "conversations.write", "questions.answer"];
/** What a level grants today. The Host stores the permissions themselves, so a
 * later change of this table never widens an assistant approved earlier. */
export const ASSISTANT_LEVELS: Record<AssistantLevel, readonly AssistantPermission[]> = {
  read: READ, work: WORK,
  full: [...WORK, "bots.manage", "groups.manage", "teamwork.manage", "schedules.manage", "terminals.use"],
};

export const assistantBotsSchema = z.union([z.literal("all"), z.array(idSchema).min(1).max(256).refine(ids => new Set(ids).size === ids.length, "duplicate_bot")]);
export type AssistantBots = z.infer<typeof assistantBotsSchema>;

/** The address behind what an owner typed as their domain: HTTPS with a real name
 * on port 443, the only kind every assistant accepts. The path is ours. */
export function ownDomainOrigin(raw: string): string | undefined {
  const text = raw.trim();
  if (!text || text.length > 300 || /\s/.test(text)) return undefined;
  let url: URL;
  try { url = new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(text) ? text : `https://${text}`); } catch { return undefined; }
  if (url.protocol !== "https:" || url.port || url.username || url.password || url.search || url.hash || !/^\/(?:mcp\/?)?$/.test(url.pathname)) return undefined;
  const labels = url.hostname.split(".");
  if (url.hostname.length > 253 || labels.length < 2 || !labels.every(label => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label)) || !/[a-z]/.test(labels.at(-1)!)) return undefined;
  return url.origin;
}
/** How an assistant reaches this Host. `own` is a domain name of the owner that
 * leads here; `local` serves programs on the same computer. */
export const assistantWaySchema = z.enum(["relay", "own", "tailscale", "cloudflare", "local"]);
export type AssistantWay = z.infer<typeof assistantWaySchema>;
export const assistantAddressProblemSchema = z.enum([
  "no_relay", "not_installed", "not_running", "permission_needed", "ports_in_use", "unsupported", "failed", "port_unavailable", "unreachable",
]);
export type AssistantAddressProblem = z.infer<typeof assistantAddressProblemSchema>;
export const assistantAddressSchema = z.object({
  way: assistantWaySchema,
  state: z.enum(["ready", "off", "starting", "unavailable"]),
  url: z.string().max(2048).optional(),
  /** False when the address changes after a restart. */
  fixed: z.boolean(),
  /** True when this page can turn the address on and off. */
  switchable: z.boolean(),
  problem: assistantAddressProblemSchema.optional(),
  /** A page of the address provider where the owner grants what is missing. */
  helpUrl: z.string().max(2048).optional(),
}).strict();
export type AssistantAddress = z.infer<typeof assistantAddressSchema>;

export const connectedAssistantSchema = z.object({
  id: idSchema, name: z.string().min(1).max(64), kind: assistantKindSchema, returnsTo: z.string().max(256),
  level: assistantLevelSchema, bots: assistantBotsSchema, createdAt: z.number().int(),
  lastUsedAt: z.number().int().optional(),
  /** The last tool it used, by its name only: never what was asked or answered. */
  lastTool: z.string().max(64).optional(),
}).strict();
export type ConnectedAssistant = z.infer<typeof connectedAssistantSchema>;
export const assistantRequestSchema = z.object({
  id: idSchema, name: z.string().min(1).max(64), kind: assistantKindSchema, returnsTo: z.string().max(256),
  code: z.string().regex(/^\d{6}$/), createdAt: z.number().int(), expiresAt: z.number().int(),
}).strict();
export type AssistantRequest = z.infer<typeof assistantRequestSchema>;
export const outsideAssistantsViewSchema = z.object({
  v: z.literal(1), enabled: z.boolean(), addresses: z.array(assistantAddressSchema).max(8),
  assistants: z.array(connectedAssistantSchema).max(200), requests: z.array(assistantRequestSchema).max(16),
}).strict();
export type OutsideAssistantsView = z.infer<typeof outsideAssistantsViewSchema>;
/** A device reads what it understands: an entry of a newer Host that this
 * version cannot read is left out instead of hiding the whole page. */
export function parseOutsideAssistantsView(raw: unknown): OutsideAssistantsView {
  const view = z.object({ v: z.literal(1), enabled: z.boolean(), addresses: z.array(z.unknown()), assistants: z.array(z.unknown()), requests: z.array(z.unknown()) }).parse(raw);
  return { v: 1, enabled: view.enabled, addresses: readable(assistantAddressSchema, view.addresses), assistants: readable(connectedAssistantSchema, view.assistants), requests: readable(assistantRequestSchema, view.requests) };
}
/** Only the requests that wait for the owner (`?requests=1`). */
export function parseAssistantRequests(raw: unknown): AssistantRequest[] {
  return readable(assistantRequestSchema, z.object({ requests: z.array(z.unknown()) }).parse(raw).requests);
}
function readable<T extends z.ZodObject>(schema: T, entries: unknown[]): z.infer<T>[] {
  const lenient = schema.strip();
  return entries.flatMap(entry => { const read = lenient.safeParse(entry); return read.success ? [read.data as z.infer<T>] : []; });
}

export const outsideAssistantsCommandSchema = z.discriminatedUnion("action", [
  z.object({ action: z.literal("enable"), enabled: z.boolean() }).strict(),
  z.object({ action: z.literal("address"), way: z.enum(["tailscale", "cloudflare"]), on: z.boolean() }).strict(),
  z.object({ action: z.literal("own-domain"), url: z.string().max(300).refine(url => ownDomainOrigin(url) === url, "own_domain_invalid").nullable() }).strict(),
  z.object({ action: z.literal("approve"), requestId: idSchema, code: z.string().regex(/^\d{6}$/), level: assistantLevelSchema, bots: assistantBotsSchema }).strict(),
  z.object({ action: z.literal("reject"), requestId: idSchema }).strict(),
  z.object({ action: z.literal("update"), id: idSchema, level: assistantLevelSchema, bots: assistantBotsSchema }).strict(),
  z.object({ action: z.literal("revoke"), id: idSchema }).strict(),
]);
export type OutsideAssistantsCommand = z.infer<typeof outsideAssistantsCommandSchema>;
/** Stable, domain-separated text an owner device signs for one change. */
export function outsideAssistantsProofText(command: OutsideAssistantsCommand): string {
  const c = outsideAssistantsCommandSchema.parse(command);
  const bots = "bots" in c ? c.bots === "all" ? "all" : [...c.bots].sort() : null;
  return JSON.stringify(["tarobot/outside-assistants/v1", c.action,
    c.action === "enable" ? c.enabled : c.action === "address" ? [c.way, c.on] : c.action === "own-domain" ? c.url : c.action === "approve" || c.action === "reject" ? c.requestId : c.id,
    "code" in c ? c.code : null, "level" in c ? c.level : null, bots]);
}

/** Who started a conversation or wrote a message, when that was an assistant. */
export const assistantOriginSchema = z.object({ kind: assistantKindSchema, name: z.string().min(1).max(64) }).strict();
/** The same inside a conversation: a mark, never a reason to refuse it. */
export const conversationAssistantSchema = z.object({ kind: assistantKindSchema.catch("other"), name: z.string().min(1).max(64) }).optional().catch(undefined);
export type AssistantOrigin = z.infer<typeof assistantOriginSchema>;
const ORIGIN = /^asst_([a-z-]{3,16})_([a-f0-9]{20})_([A-Za-z0-9_-]{2,64})$/;
/** Shortest text that still fits the id next to it, cut at whole characters. */
export function assistantDisplayName(raw: string): string {
  const clean = raw.replace(/[\p{C}\p{Zl}\p{Zp}]+/gu, " ").replace(/\s+/g, " ").trim();
  let name = "";
  for (const character of clean) {
    if (new TextEncoder().encode(name + character).length > 46) break;
    name += character;
  }
  return name.trim() || "MCP";
}
/** Client IDs of an assistant's inputs carry their origin. The ID is already
 * stored, replayed, backed up and synced, so no other record can disagree. */
export function assistantClientId(origin: AssistantOrigin, unique: string): string {
  const bytes = new TextEncoder().encode(assistantDisplayName(origin.name));
  const name = btoa(String.fromCharCode(...bytes)).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "");
  return `asst_${origin.kind}_${unique}_${name}`;
}
export function assistantOrigin(clientId: string | null | undefined): AssistantOrigin | undefined {
  const match = clientId ? ORIGIN.exec(clientId) : null;
  if (!match) return undefined;
  try {
    const bytes = Uint8Array.from(atob(match[3]!.replaceAll("-", "+").replaceAll("_", "/")), character => character.charCodeAt(0));
    const parsed = assistantOriginSchema.safeParse({ kind: match[1], name: new TextDecoder("utf-8", { fatal: true }).decode(bytes) });
    return parsed.success ? parsed.data : undefined;
  } catch { return undefined; }
}
