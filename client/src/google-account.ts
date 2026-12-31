import { useSyncExternalStore } from "react";
import { googleAccountConnectSchema, googleAccountStatusSchema, GOOGLE_ACCOUNT_CAPABILITY, GOOGLE_DOCS_LOGIN_CAPABILITY, type GoogleAccountStatus } from "../../src/client-protocol/google-account.js";
import { isLoopbackOrUnspecified } from "../../src/client-protocol/loopback-address.js";
import { timeoutSignal } from "./abort-signals.js";
import type { HubConnection } from "./connection.js";
import { GOOGLE_CALENDAR_LOGIN } from "./google-calendar-feature.js";
import { t } from "./i18n.js";
import { isWebBrowser } from "./web-browser.js";

export type GooglePurpose = "calendar" | "docs";
const routes = { calendar: "/api/google", docs: "/api/gdocs/account" } as const;
/** A browser that reaches the Host over loopback runs on the Host's own computer, where Google's page can report back. */
export const browserOnHost = (connection: Pick<HubConnection, "state">): boolean => {
  try { return isWebBrowser() && isLoopbackOrUnspecified(new URL(connection.state.route?.url ?? "").hostname); } catch { return false; }
};
export const errorCode = (error: unknown): string => error instanceof TypeError || error instanceof DOMException ? "network" : error instanceof Error ? error.message : "unknown";

export type GoogleAccountView = {
  status?: GoogleAccountStatus;
  /** Google's page of the sign-in that is waiting. */
  url?: string;
  busy?: "read" | "connect" | "disconnect";
  error?: string;
};

/** Each Host has separate sign-in state for Calendar and Docs, including any pending browser URL. */
export class GoogleAccount {
  private view: GoogleAccountView = {};
  private readonly listeners = new Set<() => void>();
  private off: (() => void)[] = [];
  private session?: number;
  private generation = 0;
  private reads = 0;
  private reset(): void {
    this.generation++;
    this.session = undefined;
    this.view = {};
    for (const listener of [...this.listeners]) listener();
  }

  constructor(private readonly connection: Pick<HubConnection, "http" | "subscribe" | "subscribeCalendar" | "sessionEpoch" | "state" | "isClosed" | "isReadOnly">, readonly purpose: GooglePurpose = "calendar") {}

  get available(): boolean {
    const { state, isClosed, isReadOnly } = this.connection;
    return state.status === "online" && !isClosed && !isReadOnly && state.user?.role === "owner" && !!state.hostCapabilities?.includes(this.purpose === "docs" ? GOOGLE_DOCS_LOGIN_CAPABILITY : GOOGLE_ACCOUNT_CAPABILITY);
  }
  snapshot = (): GoogleAccountView => this.view;
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    if (this.listeners.size === 1) {
      let was = this.available;
      const read = () => {
        if (!this.listeners.size) return;
        if (this.available && this.session !== this.connection.sessionEpoch) {
          this.reset();
          this.session = this.connection.sessionEpoch;
          void this.refresh();
        } else if (this.available !== was) this.reset();
        was = this.available;
      };
      this.off = [this.connection.subscribe(read), this.connection.subscribeCalendar(part => { if (part === "google") void this.refresh(); })];
      queueMicrotask(read);
    }
    return () => {
      this.listeners.delete(listener);
      if (!this.listeners.size) { for (const off of this.off) off(); this.off = []; this.reset(); }
    };
  };
  private set(change: Partial<GoogleAccountView>): void {
    this.view = { ...this.view, ...change };
    for (const listener of [...this.listeners]) listener();
  }
  private accept(value: unknown): void {
    const status = googleAccountStatusSchema.parse(value);
    this.set({ status, ...(status.connecting ? {} : { url: undefined }) });
  }
  private async act(busy: NonNullable<GoogleAccountView["busy"]>, work: (current: () => boolean) => Promise<void>): Promise<boolean> {
    if (!this.available || this.view.busy && this.view.busy !== "read") return false;
    const generation = this.generation, epoch = this.connection.sessionEpoch;
    const current = () => this.available && generation === this.generation && epoch === this.connection.sessionEpoch;
    this.reads++;
    this.set({ busy, error: undefined });
    try { await work(current); return current(); }
    catch (error) { if (current()) this.set({ error: errorCode(error) }); return false; }
    finally { if (current()) this.set({ busy: undefined }); }
  }

  async refresh(): Promise<void> {
    if (!this.available) return;
    // A person's own action stays in front; reading along with it is silent.
    const generation = this.generation, epoch = this.connection.sessionEpoch, read = ++this.reads;
    const current = () => this.available && generation === this.generation && epoch === this.connection.sessionEpoch && read === this.reads;
    if (!this.view.busy) this.set({ busy: "read" });
    try {
      const status = await this.connection.http(routes[this.purpose], { signal: timeoutSignal(30_000) });
      if (current()) this.accept(status);
    }
    catch (error) { if (current() && !this.view.status) this.set({ error: errorCode(error) }); }
    finally { if (current() && this.view.busy === "read") this.set({ busy: undefined }); }
  }
  /** Google's page must open on the Host's computer, where the Host waits for the answer. */
  connect(open: (url: string) => Promise<void>): Promise<boolean> {
    return this.act("connect", async current => {
      const { url } = googleAccountConnectSchema.parse(await this.connection.http(`${routes[this.purpose]}/connect`, { method: "POST", signal: timeoutSignal(30_000) }));
      if (!current()) return;
      this.set({ url, status: { ...this.view.status ?? { configured: true, asksDocs: false, docs: false, calendar: false }, connecting: true, error: undefined } });
      // The link stays on screen when no browser opened.
      await open(url).catch(() => undefined);
    });
  }
  cancel(): Promise<boolean> { return this.act("connect", async current => { const status = await this.connection.http(`${routes[this.purpose]}/connect`, { method: "DELETE", signal: timeoutSignal(30_000) }); if (current()) { this.reads++; this.accept(status); } }); }
  disconnect(): Promise<boolean> { return this.act("disconnect", async current => { const status = await this.connection.http(routes[this.purpose], { method: "DELETE", signal: timeoutSignal(40_000) }); if (current()) { this.reads++; this.accept(status); } }); }
}

const accounts = { calendar: new WeakMap<object, GoogleAccount>(), docs: new WeakMap<object, GoogleAccount>() };
export function googleAccount(connection: HubConnection, purpose: GooglePurpose = "calendar"): GoogleAccount {
  let account = accounts[purpose].get(connection);
  if (!account) accounts[purpose].set(connection, account = new GoogleAccount(connection, purpose));
  return account;
}
export function useGoogleAccount(connection: HubConnection, purpose: GooglePurpose = "calendar"): GoogleAccountView & { account: GoogleAccount; available: boolean } {
  const account = googleAccount(connection, purpose);
  return { ...useSyncExternalStore(account.subscribe, account.snapshot), account, available: account.available };
}

/** Google itself ended the sign-in. The Host still holds it, so only a reading of the calendar tells. */
export const googleSignInEnded = (code?: string): boolean => code === "google_sign_in_expired" || code === "google_sign_in_required";
/** Whether a new Google Calendar sign-in is shown for this Host. A Host that has no sign-in client (an older one, Docker or a
 * build from source) or cannot keep a sign-in (an older one on Windows) has nothing to offer; one that is offline or cannot read its setup says so. */
export function googleCalendarOffered(connection: Pick<HubConnection, "state">, { status, available }: { status?: GoogleAccountStatus; available: boolean }): boolean {
  if (!GOOGLE_CALENDAR_LOGIN) return false;
  if (!available) return connection.state.status !== "online";
  return !status || status.error !== "google_platform_unsupported" && (status.configured || !!status.error);
}

export function googleErrorText(code: string): string {
  switch (code) {
    case "google_not_configured": return t("这个版本没有带 Google 登录。请安装含登录配置的版本，或在主机上运行 tarobot google configure --client-file <JSON> 配置自己的桌面客户端。");
    case "google_config_invalid":
    case "google_config_unreadable": return t("主机读不到自己的 Google 登录配置，请在主机上重新运行 tarobot google configure。");
    case "google_sign_in_required": return t("还没有登录 Google。");
    case "google_sign_in_unfinished": return t("上次登录没有完成，可以重新连接。");
    case "google_sign_in_failed": return t("Google 没有完成授权。请重新连接，并在 Google 页面上勾选要用的权限。");
    case "google_sign_in_expired": return t("Google 登录已失效，请重新连接。");
    case "google_keychain_unavailable": return t("主机无法读取或保存 Google 登录信息，请检查主机的安全存储权限后重试。");
    case "google_platform_unsupported": return t("这台主机的版本还不能保存 Google 登录，请更新主机后重试。");
    case "google_unreachable": return t("主机连不上 Google，请检查主机的网络后重试。");
    case "google_calendar_api_disabled": return t("这个 Google Cloud 项目还没有启用 Google Calendar API。启用后等一两分钟再重试。");
    case "google_busy": return t("Google 暂时限制了请求次数，请稍后重试。");
    case "google_event_changed": return t("这条日程刚在 Google 日历里被改过，表单已更新，你的改动还在。请再保存一次。");
    case "google_event_gone": return t("这条日程已经不在 Google 日历里了。");
    case "google_event_read_only": return t("这条日程只能在 Google 日历里修改。");
    case "network": return t("主机没有回应，请检查连接后重试。");
    default: return t("Google 没有完成这次操作，请稍后重试。");
  }
}
