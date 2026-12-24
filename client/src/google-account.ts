import { useSyncExternalStore } from "react";
import { googleAccountConnectSchema, googleAccountStatusSchema, GOOGLE_ACCOUNT_CAPABILITY, GOOGLE_CLIENT_FILE_BYTES, type GoogleAccountStatus } from "../../src/client-protocol/google-account.js";
import { isLoopbackOrUnspecified } from "../../src/client-protocol/loopback-address.js";
import { timeoutSignal } from "./abort-signals.js";
import type { HubConnection } from "./connection.js";
import { t } from "./i18n.js";
import { isWebBrowser } from "./web-browser.js";

const ROUTE = "/api/google";
/** A browser that reaches the Host over loopback runs on the Host's own computer, where Google's page can report back. */
export const browserOnHost = (connection: Pick<HubConnection, "state">): boolean => {
  try { return isWebBrowser() && isLoopbackOrUnspecified(new URL(connection.state.route?.url ?? "").hostname); } catch { return false; }
};
export const errorCode = (error: unknown): string => error instanceof TypeError || error instanceof DOMException ? "network" : error instanceof Error ? error.message : "unknown";

export type GoogleAccountView = {
  status?: GoogleAccountStatus;
  /** Google's page of the sign-in that is waiting. */
  url?: string;
  busy?: "read" | "import" | "connect" | "disconnect";
  error?: string;
};

/** The Google account of one Host, shared by the settings page and the calendar. */
export class GoogleAccount {
  private view: GoogleAccountView = {};
  private readonly listeners = new Set<() => void>();
  private off: (() => void)[] = [];
  private session?: number;

  constructor(private readonly connection: Pick<HubConnection, "http" | "subscribe" | "subscribeCalendar" | "sessionEpoch" | "state" | "isClosed" | "isReadOnly">) {}

  get available(): boolean {
    const { state, isClosed, isReadOnly } = this.connection;
    return state.status === "online" && !isClosed && !isReadOnly && state.user?.role === "owner" && !!state.hostCapabilities?.includes(GOOGLE_ACCOUNT_CAPABILITY);
  }
  snapshot = (): GoogleAccountView => this.view;
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    if (this.listeners.size === 1) {
      let was = this.available;
      const read = () => {
        if (this.available && this.session !== this.connection.sessionEpoch) { this.session = this.connection.sessionEpoch; void this.refresh(); }
        else if (this.available !== was) this.set({});
        was = this.available;
      };
      this.off = [this.connection.subscribe(read), this.connection.subscribeCalendar(part => { if (part === "google") void this.refresh(); })];
      queueMicrotask(read);
    }
    return () => {
      this.listeners.delete(listener);
      if (!this.listeners.size) { for (const off of this.off) off(); this.off = []; this.session = undefined; }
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
  private async act(busy: NonNullable<GoogleAccountView["busy"]>, work: () => Promise<void>): Promise<boolean> {
    if (!this.available || this.view.busy && this.view.busy !== "read") return false;
    this.set({ busy, error: undefined });
    try { await work(); return true; }
    catch (error) { this.set({ error: errorCode(error) }); return false; }
    finally { this.set({ busy: undefined }); }
  }

  async refresh(): Promise<void> {
    if (!this.available) return;
    // A person's own action stays in front; reading along with it is silent.
    if (!this.view.busy) this.set({ busy: "read" });
    try { this.accept(await this.connection.http(ROUTE, { signal: timeoutSignal(30_000) })); }
    catch (error) { if (!this.view.status) this.set({ error: errorCode(error) }); }
    finally { if (this.view.busy === "read") this.set({ busy: undefined }); }
  }
  /** The file goes to the Host and is not kept in the App. */
  importClient(file: Blob): Promise<boolean> {
    return this.act("import", async () => {
      if (file.size > GOOGLE_CLIENT_FILE_BYTES) throw new Error("google_config_invalid");
      let value: unknown;
      try { value = JSON.parse(await file.text()); } catch { throw new Error("google_config_invalid"); }
      this.accept(await this.connection.http(`${ROUTE}/client`, { method: "PUT", body: JSON.stringify(value), signal: timeoutSignal(30_000) }));
    });
  }
  /** Google's page must open on the Host's computer, where the Host waits for the answer. */
  connect(open: (url: string) => Promise<void>): Promise<boolean> {
    return this.act("connect", async () => {
      const { url } = googleAccountConnectSchema.parse(await this.connection.http(`${ROUTE}/connect`, { method: "POST", signal: timeoutSignal(30_000) }));
      this.set({ url, status: { ...this.view.status ?? { configured: true, docs: false, calendar: false }, connecting: true, error: undefined } });
      // The link stays on screen when no browser opened.
      await open(url).catch(() => undefined);
    });
  }
  cancel(): Promise<boolean> { return this.act("connect", async () => { this.accept(await this.connection.http(`${ROUTE}/connect`, { method: "DELETE", signal: timeoutSignal(30_000) })); }); }
  disconnect(): Promise<boolean> { return this.act("disconnect", async () => { this.accept(await this.connection.http(ROUTE, { method: "DELETE", signal: timeoutSignal(40_000) })); }); }
}

const accounts = new WeakMap<object, GoogleAccount>();
export function googleAccount(connection: HubConnection): GoogleAccount {
  let account = accounts.get(connection);
  if (!account) accounts.set(connection, account = new GoogleAccount(connection));
  return account;
}
export function useGoogleAccount(connection: HubConnection): GoogleAccountView & { account: GoogleAccount; available: boolean } {
  const account = googleAccount(connection);
  return { ...useSyncExternalStore(account.subscribe, account.snapshot), account, available: account.available };
}

export function googleErrorText(code: string): string {
  switch (code) {
    case "google_not_configured": return t("还没有导入 Google 登录配置。");
    case "google_config_invalid": return t("这个文件不对。请在 Google Cloud 创建「桌面应用」类型的客户端，再下载它的 JSON 文件。");
    case "google_config_unreadable": return t("主机读不到 Google 登录配置，请重新选择文件。");
    case "google_sign_in_required": return t("还没有登录 Google。");
    case "google_sign_in_unfinished": return t("上次登录没有完成，可以重新连接。");
    case "google_sign_in_failed": return t("Google 没有完成授权。请重新连接，并在 Google 页面上勾选要用的权限。");
    case "google_sign_in_expired": return t("Google 登录已失效，请重新连接。");
    case "google_keychain_unavailable": return t("主机打不开系统钥匙串，请在主机上解锁后重试。");
    case "google_platform_unsupported": return t("这台主机不能安全保存 Google 登录。目前支持 Mac，以及带 Secret Service 的 Linux。");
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
