import { createHash, randomBytes, timingSafeEqual } from "node:crypto";
import { readFile } from "node:fs/promises";
import { createServer } from "node:http";
import { z } from "zod";
import type { SecretVault } from "./keychain.js";

export const oauthClientSchema = z.object({ client_id: z.string().min(1), client_secret: z.string().optional() });
export type OAuthClient = z.infer<typeof oauthClientSchema> & { /** What to ask for, when not everything. */ scopes?: readonly string[] };
/** One sign-in covers all that its client asks for; on Google's page a person can still leave one out. */
export const GOOGLE_SCOPES = {
  docs: "https://www.googleapis.com/auth/documents",
  /** Events on calendars the person owns; not their contacts, other people's calendars or settings. */
  calendar: "https://www.googleapis.com/auth/calendar.events.owned",
};
export type GoogleService = keyof typeof GOOGLE_SCOPES;
const ALL_SCOPES = Object.values(GOOGLE_SCOPES);
const tokenSchema = z.object({ access_token: z.string().min(1), refresh_token: z.string().optional(), expires_in: z.number().positive(), scope: z.string().optional() });
// Sign-ins from before the calendar were for documents only and did not say so.
const storedSchema = z.object({ refreshToken: z.string().min(1), scopes: z.array(z.string()).default([GOOGLE_SCOPES.docs]) });
function savedToken(raw: string): z.infer<typeof storedSchema> { try { return storedSchema.parse(JSON.parse(raw)); } catch { throw new Error("google_stored_authorization_invalid"); } }
/** Only the "Desktop app" kind can return to this computer after signing in. */
export function parseOAuthClient(value: unknown): OAuthClient { return z.object({ installed: oauthClientSchema }).parse(value).installed; }
export async function readOAuthClient(file: string): Promise<OAuthClient> { return parseOAuthClient(JSON.parse(await readFile(file, "utf8"))); }
/** What this client asks for on Google's page. */
export const clientScopes = (client: OAuthClient): readonly string[] => client.scopes ?? ALL_SCOPES;
/** Older owner clients stored both grants in one item. A Docs-only login
 * must never replace an existing Calendar-only grant, even on an unbundled Host.
 * Keep reading old Docs items in place. CLI requests for both scopes still use
 * the original shared item. No refresh tokens are copied between items. */
export function documentsVault(legacy: SecretVault, documents: SecretVault): SecretVault {
  const calendarOnly = (raw: string | null) => {
    if (!raw) return false;
    try {
      const { scopes } = savedToken(raw);
      return scopes.includes(GOOGLE_SCOPES.calendar) && !scopes.includes(GOOGLE_SCOPES.docs);
    } catch { return false; } // Let the regular sign-in error and repair path handle malformed items.
  };
  return {
    async read() {
      const saved = await legacy.read();
      return saved && !calendarOnly(saved) ? saved : documents.read();
    },
    async write(value) {
      const previous = await legacy.read();
      const isolated = calendarOnly(previous) || (!previous && await documents.read() !== null);
      const destination = isolated && !savedToken(value).scopes.includes(GOOGLE_SCOPES.calendar) ? documents : legacy;
      await destination.write(value);
    },
    async remove() {
      const saved = await legacy.read();
      await (saved && !calendarOnly(saved) ? legacy : documents).remove();
    },
  };
}

export class GoogleAuthorization {
  private access?: { token: string; until: number; scopes: string[] }; private refreshing?: Promise<string>;
  constructor(readonly client: OAuthClient, readonly vault: SecretVault, readonly fetcher: typeof fetch = fetch) {}
  private async exchange(values: Record<string, string>, signal?: AbortSignal): Promise<z.infer<typeof tokenSchema>> {
    const deadline = AbortSignal.timeout(20_000);
    const response = await this.fetcher("https://oauth2.googleapis.com/token", { method: "POST", headers: { "Content-Type": "application/x-www-form-urlencoded" }, body: new URLSearchParams({ client_id: this.client.client_id, ...(this.client.client_secret ? { client_secret: this.client.client_secret } : {}), ...values }), signal: signal ? AbortSignal.any([signal, deadline]) : deadline, redirect: "error" });
    if (!response.ok) throw new Error(`google_oauth_http_${response.status}`);
    return tokenSchema.parse(await response.json());
  }
  async token(service: GoogleService = "docs"): Promise<string> {
    if (this.access && this.access.until > Date.now() + 30_000 && this.access.scopes.includes(GOOGLE_SCOPES[service])) return this.access.token;
    const saved = await this.saved();
    if (!saved?.scopes.includes(GOOGLE_SCOPES[service])) throw new Error("google_authorization_required: run tarobot google auth");
    if (this.refreshing) return this.refreshing;
    const work = (async () => {
      const token = await this.exchange({ grant_type: "refresh_token", refresh_token: saved.refreshToken });
      if (token.refresh_token && token.refresh_token !== saved.refreshToken) await this.vault.write(JSON.stringify({ ...saved, refreshToken: token.refresh_token }));
      this.access = { token: token.access_token, until: Date.now() + token.expires_in * 1000, scopes: saved.scopes }; return token.access_token;
    })(); this.refreshing = work;
    try { return await work; } finally { this.refreshing = undefined; }
  }
  private async saved(): Promise<z.infer<typeof storedSchema> | undefined> { const raw = await this.vault.read(); return raw ? savedToken(raw) : undefined; }
  /** What the stored sign-in may use. Does not ask Google. */
  async services(): Promise<Record<GoogleService, boolean>> {
    const scopes = (await this.saved())?.scopes ?? [];
    return { docs: scopes.includes(GOOGLE_SCOPES.docs), calendar: scopes.includes(GOOGLE_SCOPES.calendar) };
  }
  async authorized(service: GoogleService = "docs"): Promise<boolean> { return (await this.services())[service]; }
  /** Google refused the access token before its time, for example because the person ended the access in their account. */
  forgetAccess(): void { this.access = undefined; }
  async logout(): Promise<void> {
    const raw = await this.vault.read();
    if (raw) { const saved = savedToken(raw); const response = await this.fetcher("https://oauth2.googleapis.com/revoke", { method: "POST", headers: { "Content-Type": "application/x-www-form-urlencoded" }, body: new URLSearchParams({ token: saved.refreshToken }), redirect: "error", signal: AbortSignal.timeout(20_000) }); if (!response.ok && response.status !== 400) throw new Error("google_token_revocation_failed"); }
    await this.vault.remove(); this.access = undefined;
  }
  async begin(timeoutMs = 5 * 60_000): Promise<{ url: string; completed: Promise<void>; cancel: () => void }> {
    const state = randomBytes(32).toString("base64url"); const verifier = randomBytes(48).toString("base64url"); const challenge = createHash("sha256").update(verifier).digest("base64url");
    let finish: (() => void) | undefined; let fail: ((e: Error) => void) | undefined; let consumed = false;
    let phase: "waiting" | "exchanging" | "committing" | "finished" = "waiting";
    let timer: ReturnType<typeof setTimeout> | undefined;
    const exchangeAbort = new AbortController();
    const cancel = (reason: string) => {
      // A vault write cannot be atomically undone. Once it starts, report its
      // actual result rather than claiming cancellation and then saving a token.
      if (phase === "committing" || phase === "finished") return;
      phase = "finished"; consumed = true; exchangeAbort.abort(); fail?.(new Error(reason));
    };
    const completed = new Promise<void>((resolve, reject) => { finish = resolve; fail = reject; }); void completed.catch(() => undefined);
    let redirect = "";
    const server = createServer((req, res) => {
      const callback = new URL(req.url ?? "/", "http://127.0.0.1"); const returnedState = callback.searchParams.get("state") ?? "";
      res.setHeader("Content-Type", "text/plain; charset=utf-8"); res.setHeader("Cache-Control", "no-store"); res.setHeader("Referrer-Policy", "no-referrer"); res.setHeader("Content-Security-Policy", "default-src 'none'; frame-ancestors 'none'");
      const respond = (status: number, text: string, settle: () => void) => {
        let settled = false;
        const done = () => { if (!settled) { settled = true; res.off("close", done); settle(); } };
        // Closing the browser must not strand a completed vault commit. Prefer
        // flushing the response, but the OAuth outcome does not depend on it.
        if (res.destroyed) { done(); return; }
        res.once("close", done); res.writeHead(status); res.end(text, done);
      };
      if (consumed || req.method !== "GET" || callback.pathname !== "/oauth/callback" || Buffer.byteLength(returnedState) !== Buffer.byteLength(state) || !timingSafeEqual(Buffer.from(returnedState), Buffer.from(state))) { res.writeHead(400); res.end("Invalid authorization callback."); return; }
      const code = callback.searchParams.get("code");
      if (!code || code.length > 4096) { phase = "finished"; respond(400, "Google authorization was not granted.", () => fail?.(new Error("google_authorization_denied"))); consumed = true; return; }
      consumed = true; phase = "exchanging";
      void this.exchange({ grant_type: "authorization_code", code, code_verifier: verifier, redirect_uri: redirect }, exchangeAbort.signal).then(async (token) => {
        // The fetcher may complete despite abort; cancellation must still fence
        // both credential persistence and the in-memory access token.
        if (phase !== "exchanging") return;
        if (!token.refresh_token) throw new Error("google_refresh_token_missing");
        // Without a list Google granted exactly what was asked for.
        const granted = token.scope?.split(" "), scopes = clientScopes(this.client).filter(scope => granted?.includes(scope) ?? true);
        if (!scopes.length) throw new Error("google_scope_missing");
        phase = "committing"; clearTimeout(timer);
        await this.vault.write(JSON.stringify({ refreshToken: token.refresh_token, scopes })); this.access = { token: token.access_token, until: Date.now() + token.expires_in * 1000, scopes };
        phase = "finished";
        respond(200, "TaroBird 已连接你的 Google 账号，可以关闭此窗口。\nTaroBird is connected to your Google account. You can close this window.", () => finish?.());
      }).catch((error: unknown) => {
        if (phase === "finished") return;
        // Google agreed, this computer could not keep it: asking for more permissions would not help.
        const reason = error instanceof Error && error.message.startsWith("system_keychain_") ? error.message : "google_authorization_failed";
        phase = "finished"; respond(500, "Authorization failed. Return to TaroBird and retry.", () => fail?.(new Error(reason)));
      });
    });
    await new Promise<void>((resolve, reject) => { server.once("error", reject); server.listen(0, "127.0.0.1", () => { server.off("error", reject); resolve(); }); });
    const address = server.address(); if (!address || typeof address === "string") throw new Error("oauth_listener_failed");
    redirect = `http://127.0.0.1:${address.port}/oauth/callback`;
    const url = new URL("https://accounts.google.com/o/oauth2/v2/auth"); url.search = new URLSearchParams({ client_id: this.client.client_id, redirect_uri: redirect, response_type: "code", scope: clientScopes(this.client).join(" "), code_challenge: challenge, code_challenge_method: "S256", state, access_type: "offline", prompt: "consent" }).toString();
    timer = setTimeout(() => cancel("google_authorization_timeout"), timeoutMs);
    const cleanup = () => { clearTimeout(timer); server.close(); server.closeAllConnections(); };
    void completed.finally(cleanup).catch(() => undefined);
    return { url: url.toString(), completed, cancel: () => cancel("google_authorization_cancelled") };
  }
}
