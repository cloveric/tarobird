import type { GoogleAccountStatus } from "../client-protocol/google-account.js";
import { clientScopes, GoogleAuthorization, GOOGLE_SCOPES } from "../gdocs/auth.js";
import type { GoogleCalendar } from "../google/calendar.js";
import { googleErrorCode } from "../google/errors.js";
import { HubError } from "./store.js";

const STATUS: Record<string, number> = { google_event_changed: 409, google_event_read_only: 409, google_event_gone: 404 };

/** The owner's Google account on this Host. What is read
 * from Google passes through; nothing of it is stored or logged. */
export class HubGoogleAccount<T extends { authorization: GoogleAuthorization } = GoogleCalendar> {
  private service?: T;

  /** Reuse only the owner's export client and vault. Never request Calendar through the Docs entry. */
  static documents(open: (() => Promise<{ authorization: GoogleAuthorization }>) | undefined, changed: () => void) {
    return new HubGoogleAccount<{ authorization: GoogleAuthorization }>(open && (async () => {
      const { client, vault, fetcher } = (await open()).authorization;
      return { authorization: new GoogleAuthorization({ ...client, scopes: [GOOGLE_SCOPES.docs] }, vault, fetcher) };
    }), changed);
  }
  private flow?: { cancel: () => void; completed: Promise<void> };
  private mutations: Promise<void> = Promise.resolve();

  // A callback already writing to the keychain cannot be cancelled. Let that write
  // settle before replacing the flow or revoking the credential.
  private ordered<R>(action: () => Promise<R>): Promise<R> {
    const result = this.mutations.then(action);
    this.mutations = result.then(() => undefined, () => undefined);
    return result;
  }
  private async stopFlow(): Promise<void> {
    const flow = this.flow;
    this.flow = undefined;
    this.failed = undefined;
    flow?.cancel();
    await flow?.completed.catch(() => undefined);
  }
  /** Why the last sign-in did not finish, until the next attempt. */
  private failed?: string;

  constructor(private readonly opener: (() => Promise<T>) | undefined, private readonly changed: () => void) {}

  /** Keeps the short-lived access token between requests, but follows a newly configured sign-in client. */
  private async open(): Promise<T> {
    if (!this.opener) throw new HubError("google_not_configured", 503);
    const next = await this.opener(), known = this.service?.authorization.client, { client } = next.authorization;
    if (!known || known.client_id !== client.client_id || known.client_secret !== client.client_secret
      || clientScopes(known).join(" ") !== clientScopes(client).join(" ")) this.service = next;
    return this.service!;
  }

  async status(): Promise<GoogleAccountStatus> {
    const none = { asksDocs: false, docs: false, calendar: false }, connecting = !!this.flow;
    let service: T;
    try { service = await this.open(); }
    catch (error) {
      const code = error instanceof HubError ? error.code : googleErrorCode(error);
      return { configured: false, connecting, ...none, ...(code === "google_not_configured" ? {} : { error: code }) };
    }
    const { authorization } = service, asksDocs = clientScopes(authorization.client).includes(GOOGLE_SCOPES.docs);
    try { return { configured: true, connecting, asksDocs, ...await authorization.services(), ...(this.failed ? { error: this.failed } : {}) }; }
    catch (error) { return { configured: true, connecting, ...none, asksDocs, error: googleErrorCode(error) }; }
  }

  connect(): Promise<{ url: string }> {
    return this.ordered(async () => {
      await this.stopFlow();
      try {
        const { authorization } = await this.open();
        // Without a usable credential store the sign-in could not be kept. A damaged one is replaced.
        await authorization.services().catch(error => { if (googleErrorCode(error) !== "google_sign_in_expired") throw error; });
        const flow = await authorization.begin();
        this.flow = flow;
        const finish = (error?: unknown) => {
          if (this.flow !== flow) return;
          this.flow = undefined;
          this.failed = error === undefined ? undefined : googleErrorCode(error);
          this.changed();
        };
        flow.completed.then(() => finish(), (error: unknown) => finish(error ?? new Error("google_authorization_failed")));
        return { url: flow.url };
      } catch (error) { throw this.publicError(error); }
    });
  }
  cancel(): Promise<void> { return this.ordered(() => this.stopFlow()); }

  disconnect(): Promise<void> {
    return this.ordered(async () => {
      await this.stopFlow();
      try { await (await this.open()).authorization.logout(); } catch (error) { throw this.publicError(error); }
      this.service = undefined;
      this.changed();
    });
  }

  async run<R>(work: (service: T) => Promise<R>): Promise<R> {
    try { return await work(await this.open()); }
    catch (error) { throw this.publicError(error); }
  }

  dispose(): void { void this.cancel(); }

  private publicError(error: unknown): HubError {
    if (error instanceof HubError) return error;
    const code = googleErrorCode(error);
    return new HubError(code, STATUS[code] ?? 503);
  }
}
