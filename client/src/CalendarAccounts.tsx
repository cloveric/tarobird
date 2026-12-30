import { useRef, useState, type FormEvent } from "react";
import { CalendarDays, FileUp, Server, Globe } from "lucide-react";
import { t, useLocale } from "./i18n.js";
import { type Account, type Accounts, type Provider, calendarProblem } from "./calendar-accounts.js";
import { GoogleMark } from "./GoogleConnect.js";
import type { CalendarHost } from "./google-events.js";
import { Back, OutlookMark, Page } from "./CalendarPages.js";

const label = (provider: Provider) => ({
  google: "Google", microsoft: "Microsoft", exchange: "Exchange Server", caldav: "CalDAV",
  file: t("导入 .ics 文件"), local: t("本机日历"),
})[provider];

function Mark({ provider }: { provider: Provider }) {
  switch (provider) {
    case "google": return <GoogleMark size={21}/>;
    case "microsoft": return <OutlookMark size={23}/>;
    case "local": return <CalendarDays size={21}/>;
    case "exchange": return <Server size={21}/>;
    case "caldav": return <Globe size={21}/>;
    case "file": return <FileUp size={21}/>;
  }
}
/** Keep previously added accounts usable without offering a second Google sign-in path. */
export function ReconnectCalendar({ account, state, close, done, reconnect }: {
  account: CalendarHost; state: Accounts; close: () => void; done: () => void; reconnect: Account;
}) {
  useLocale();
  const view = reconnect.provider, heading = label(view);
  const [fileError, setFileError] = useState(false);
  const form = useRef<HTMLFormElement>(null);
  const back = () => { if (state.busy) state.cancel(); close(); };
  const enterprise = view === "exchange" || view === "caldav";
  const connect = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (state.busy) return;
    const node = event.currentTarget, fields = new FormData(node);
    const args: Record<string, unknown> = { provider: view, account: reconnect.id };
    if (enterprise) {
      Object.assign(args, { username: fields.get("username"), password: fields.get("password"), server: fields.get("server") });
      (node.elements.namedItem("password") as HTMLInputElement).value = "";
    }
    if (view === "file") {
      const file = fields.get("file");
      if (!(file instanceof File) || !/\.ics$/i.test(file.name) || file.size > 1000000 || !file.size) { setFileError(true); return; }
      try { args.text = await file.text(); args.name = file.name.slice(0, 256); } catch { setFileError(true); return; }
      if (node !== form.current) return;
    }
    if (await state.run("connect", args)) done();
  };
  const configured = view === "google" || view === "microsoft" ? state.clients?.[view] : "ready";
  const info = view === "microsoft" ? t("用系统浏览器登录 Microsoft 365 工作或学校账户，或 Outlook.com 个人账户。仅查看日程基本信息。")
    : view === "google" ? t("用系统浏览器登录。仅读取日历列表和日程，不请求文档权限。")
    : view === "local" ? t("macOS 需要完全访问权限才能读取日程。TaroBird 只读取你勾选的日历，不修改或分享日程。")
    : view === "file" ? t("只导入一次，保留本机只读副本，不会自动更新。")
    : view === "exchange" ? t("仅用于已支持 HTTPS Basic 的自建 EWS。暂不支持 NTLM、Kerberos 或企业单点登录。")
    : t("使用支持 HTTPS Basic 的 CalDAV 服务。可使用应用专用密码。");
  return <Page label={heading} back={back} className="is-calendars calendar-accounts">
    <header><Back back={back}/><h2>{heading}</h2></header>
    <p className="paper-note">{t("当前主机：{0}", account.name)}</p>
    {state.local && <p>{info}</p>}
    {state.local && configured !== "ready" && !state.busy && <p className="paper-alert" role="alert">
      {configured === "config" ? t("登录配置损坏。") : t("此版本缺少登录配置。")}
      {view === "google" ? t("请安装带 Google 桌面客户端的版本，或由构建者设置 TAROBIRD_GOOGLE_CLIENT_FILE 后重新打包。") : t("请让构建者配置已注册的 TAROBIRD_MICROSOFT_CLIENT_ID 后重新打包。")}
    </p>}
    {state.local && configured === "ready" && <form ref={form} key={view} autoComplete="off" onSubmit={event => void connect(event)}>
      {enterprise && <>
        <label>{t("服务地址")}<input type="url" required name="server" readOnly defaultValue={reconnect.server} placeholder={view === "exchange" ? "https://mail.example.com" : "https://example.com/dav/"} spellCheck={false}/></label>
        <label>{t("账户名")}<input type="text" required name="username" readOnly defaultValue={reconnect.username} autoCapitalize="none" spellCheck={false}/></label>
        <label>{t("密码或应用专用密码")}<input name="password" type="password" required autoComplete="new-password"/></label>
        <label className="calendar-consent"><input required type="checkbox"/>{t("我已向 IT 或服务商核实地址，并同意将登录信息保存在本机安全存储中。")}</label>
      </>}
      {view === "file" && <input aria-label={heading} type="file" name="file" required accept=".ics,text/calendar" onChange={() => setFileError(false)}/>}
      {state.busy ? <p role="status">{t("正在连接…")}</p> :
        <button className="paper-button is-ink" type="submit">{enterprise ? t("连接") : view === "local" ? t("选择本机日历") : view === "file" ? heading : t("使用 {0} 登录", heading)}</button>}
      <button type="button" className="paper-link" onClick={back}>{t("取消")}</button>
    </form>}
    {(state.error || fileError) && <p role="alert" className="paper-alert">{fileError ? calendarProblem("file") : state.error}</p>}
  </Page>;
}

export function AccountList({ state, reconnect }: { state: Accounts; reconnect: (account: Account) => void }) {
  const [remove, setRemove] = useState<string>();
  return <>{state.accounts.map(account => {
    const { provider, label: name, id } = account, error = state.issues.find(issue => issue.account === id);
    // These read-only Google accounts ask for permissions that Google has not approved for TaroBird's client.
    const canReconnect = provider !== "google" && (provider !== "microsoft" || state.clients?.microsoft === "ready");
    return <section className="calendar-account" key={id}>
      <strong><Mark provider={provider}/>{provider === "file" ? "ICS" : label(provider)}</strong>
      {name && provider !== "file" && <small>{name}</small>}
      {error && <p className="paper-alert">{calendarProblem(error.code)}</p>}
      {account.calendars.map(calendar => <label key={calendar.id}><input type="checkbox" checked={calendar.selected} disabled={state.busy}
        onChange={event => void state.run("select", { account: id, calendar: calendar.id, selected: event.target.checked })}/>{calendar.name}</label>)}
      {remove === id ? <div className="paper-confirm"><p>{t("移除本机连接和保存的数据？原始日历不受影响。")}</p>
        <div><button type="button" onClick={() => setRemove(undefined)}>{t("取消")}</button>
          <button type="button" disabled={state.busy} className="is-danger" onClick={() => void state.run("remove", { account: id })}>{t("移除")}</button></div></div>
        : <footer>{provider !== "file" && <>
          <button type="button" className="paper-link" disabled={state.busy} onClick={() => void state.run("refresh", { account: id })}>{t("刷新")}</button>
          {canReconnect && <button type="button" className="paper-link" disabled={state.busy} onClick={() => reconnect(account)}>{t("重新连接")}</button>}</>}
          <button type="button" className="paper-link" disabled={state.busy} onClick={() => setRemove(id)}>{provider === "file" ? t("移除") : t("断开")}</button></footer>}
    </section>;
  })}{state.error && <p className="paper-alert" role="alert">{state.error}</p>}</>;
}
