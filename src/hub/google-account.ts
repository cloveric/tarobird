import type { GoogleAccountStatus } from "../client-protocol/google-account.js";
import { clientScopes, GOOGLE_SCOPES } from "../gdocs/auth.js";
import type { GoogleCalendar } from "../google/calendar.js";
import { googleErrorCode } from "../google/errors.js";
import { HubError } from "./store.js";

const STATUS: Record<string, number> = { google_event_changed: 409, google_event_read_only: 409, google_event_gone: 404 };

/** The owner's Google account on this Host. What is read
 * from Google passes through; nothing of it is stored or logged. */
export class HubGoogleAccount {
  private calendar?: GoogleCalendar;
  private flow?: { cancel: () => void };
  /** Why the last sign-in did not finish, until the next attempt. */
  private failed?: string;

  constructor(private readonly opener: (() => Promise<GoogleCalendar>) | undefined, private readonly changed: () => void) {}

  /** Keeps the short-lived access token between requests, but follows a newly configured sign-in client. */
  private async open(): Promise<GoogleCalendar> {
    if (!this.opener) throw new HubError("google_not_configured", 503);
    const next = await this.opener(), known = this.calendar?.authorization.client, { client } = next.authorization;
    if (!known || known.client_id !== client.client_id || known.client_secret !== client.client_secret
      || clientScopes(known).join(" ") !== clientScopes(client).join(" ")) this.calendar = next;
    return this.calendar!;
  }

  async status(): Promise<GoogleAccountStatus> {
    const none = { asksDocs: false, docs: false, calendar: false }, connecting = !!this.flow;
    let calendar: GoogleCalendar;
    try { calendar = await this.open(); }
    catch (error) {
      const code = error instanceof HubError ? error.code : googleErrorCode(error);
      return { configured: false, connecting, ...none, ...(code === "google_not_configured" ? {} : { error: code }) };
    }
    const { authorization } = calendar, asksDocs = clientScopes(authorization.client).includes(GOOGLE_SCOPES.docs);
    try { return { configured: true, connecting, asksDocs, ...await authorization.services(), ...(this.failed ? { error: this.failed } : {}) }; }
    catch (error) { return { configured: true, connecting, ...none, asksDocs, error: googleErrorCode(error) }; }
  }

  async connect(): Promise<{ url: string }> {
    try {
      const { authorization } = await this.open();
      // Without a usable credential store the sign-in could not be kept. A damaged one is replaced.
      await authorization.services().catch(error => { if (googleErrorCode(error) !== "google_sign_in_expired") throw error; });
      const flow = await authorization.begin();
      this.flow?.cancel();
      const current = this.flow = { cancel: flow.cancel };
      this.failed = undefined;
      const finish = (error?: unknown) => {
        if (this.flow !== current) return;
        this.flow = undefined;
        this.failed = error === undefined ? undefined : googleErrorCode(error);
        this.changed();
      };
      flow.completed.then(() => finish(), (error: unknown) => finish(error ?? new Error("google_authorization_failed")));
      return { url: flow.url };
    } catch (error) { throw this.publicError(error); }
  }
  cancel(): void { this.flow?.cancel(); this.flow = undefined; this.failed = undefined; }

  async disconnect(): Promise<void> {
    this.cancel();
    try { await (await this.open()).authorization.logout(); } catch (error) { throw this.publicError(error); }
    this.calendar = undefined;
    this.changed();
  }

  async run<T>(work: (calendar: GoogleCalendar) => Promise<T>): Promise<T> {
    try { return await work(await this.open()); }
    catch (error) { throw this.publicError(error); }
  }

  dispose(): void { this.cancel(); }

  private publicError(error: unknown): HubError {
    if (error instanceof HubError) return error;
    const code = googleErrorCode(error);
    return new HubError(code, STATUS[code] ?? 503);
  }
}
