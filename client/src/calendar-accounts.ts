import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { CalendarHost } from "./google-events.js";
import type { CalendarEntry } from "./calendar-draft.js";
import { invoke, isElectron } from "./desktop-bridge.js";
import { t } from "./i18n.js";

export type Provider = "local" | "google" | "microsoft" | "caldav" | "exchange" | "file";
export type Account = { id: string; provider: Provider; label: string; server?: string; username?: string;
  calendars: { id: string; name: string; selected: boolean }[] };
type Result = { error?: string; clients?: { google: string; microsoft: string }; accounts?: Account[];
  events?: CalendarEntry[]; errors?: { account: string; code: string }[] };
const NO_ACCOUNTS: Account[] = [], NO_EVENTS: CalendarEntry[] = [];
export function calendarProblem(code?: string) {
  switch (code) {
    case "permission": return t("请在系统设置的「隐私与安全性」中允许 TaroBird 完全访问日历，再重新连接。");
    case "vault": return t("无法打开系统安全存储，请解锁后重试。");
    case "expired": return t("授权已失效或账户信息有误，请重新连接。");
    case "denied": return t("没有获得日历权限，请检查账户或联系管理员。");
    case "mismatch": return t("登录的账户与原账户不同，请单独添加。");
    case "method": return t("服务器未提供 HTTPS Basic 认证。请向 IT 确认服务地址和认证方式。");
    case "address": return t("请使用 IT 确认的 HTTPS 服务地址，不含账号、参数或重定向。");
    case "empty": return t("没有找到可读取的日历。");
    case "duplicate": return t("这个文件已导入。");
    case "file": return t("请选择含有效日程的 .ics 文件，最大 1 MB。");
    case "limit": return t("已超过读取上限，请减少日历或日程数量。");
    case "busy": return t("请求过于频繁，请稍后重试。");
    case "changed": return t("日历已变化，请刷新列表。");
    case "timeout": return t("请求超时，请重试。");
    case "cancelled": return "";
    default: return t("无法读取日历，请检查网络、证书和服务配置后重试。");
  }
}

export function useCalendarAccounts(host: CalendarHost | undefined, from: number, to: number, refresh: number) {
  const connection = host?.connection, user = connection?.state.user?.id;
  const key = host?.local && connection?.calendarAvailable && isElectron() ? connection.identity.hubPublicKey : undefined;
  const local = !!key && user === "owner", mac = local && window.tarobotDesktop?.platform === "darwin";
  const [data, setData] = useState<Result>({}), [busy, setBusy] = useState(false), [error, setError] = useState("");
  const [read, setRead] = useState<Result & { range?: string }>({}), [tick, setTick] = useState(0);
  const current = useRef<string | undefined>(undefined), readingId = useRef<string | undefined>(undefined);
  const cancel = useCallback(() => {
    const request = current.current;
    current.current = undefined;
    if (request) void invoke("desktop_calendar", { host: key, user, action: "cancel", request }).catch(() => {});
    setBusy(false);
  }, [key, user]);
  const run = useCallback(async (action: string, args: Record<string, unknown> = {}) => {
    if (!local || !connection?.calendarAvailable || connection.state.user?.id !== user || connection.identity.hubPublicKey !== key) return false;
    cancel();
    const request = current.current = crypto.randomUUID();
    const reading = action === "events";
    readingId.current = reading ? request : undefined;
    if (!reading) { setBusy(true); setError(""); }
    if (!reading) setRead({});
    const result = await invoke<Result>("desktop_calendar", { host: key, user, request, action, ...args }).catch((): Result => ({ error: "network" }));
    if (request !== current.current) return false;
    current.current = undefined;
    setBusy(false);
    if (reading) setRead({ ...result, range: JSON.stringify(args.range) });
    else if (result.error) setError(calendarProblem(result.error));
    else setData(old => ({ ...old, ...result }));
    return !result.error;
  }, [key, user, local, connection, cancel]);
  useLayoutEffect(() => {
    if (local) void run("list");
    return cancel;
  }, [local, run, cancel]);
  useEffect(() => {
    const visible = () => { if (!document.hidden) setTick(value => value + 1); };
    if (!local) return;
    const timer = setInterval(visible, 300000);
    document.addEventListener("visibilitychange", visible);
    return () => { clearInterval(timer); document.removeEventListener("visibilitychange", visible); };
  }, [local]);
  useEffect(() => {
    if (busy || !data.accounts?.some(account => account.calendars.some(cal => cal.selected))) return;
    const timer = setTimeout(() => { void run("events", { range: { from, to } }); }, 240);
    return () => {
      clearTimeout(timer);
      // Only abort the range read. A connect/update may already own the next request.
      if (readingId.current && readingId.current === current.current) cancel();
    };
  }, [from, to, run, data, busy, refresh, tick, cancel]);
  return { local, mac, accounts: data.accounts ?? NO_ACCOUNTS, clients: data.clients, events: read.range === JSON.stringify({ from, to }) ? read.events ?? NO_EVENTS : NO_EVENTS,
    issues: read.errors ?? [], error, warning: read.error, run, busy, cancel, clear: () => setError("") };
}
export type Accounts = ReturnType<typeof useCalendarAccounts>;
