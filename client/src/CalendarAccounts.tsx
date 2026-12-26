import { useRef, useState, type FormEvent } from "react";
import { CalendarDays, ChevronRight, FileUp, Link2, Server, Globe, Layers } from "lucide-react";
import { t, useLocale } from "./i18n.js";
import { type Account, type Accounts, type Provider, calendarProblem } from "./calendar-accounts.js";
import { GoogleButton, GoogleMark, GoogleNotice, GoogleWaiting, useGoogleSignIn } from "./GoogleConnect.js";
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
type Choice = Provider | "other";
type Props = { account: CalendarHost; state: Accounts; close: () => void; done: () => void;
  follow: () => void; reconnect?: Account; other: boolean; first: boolean };
export function AddCalendar({ account, state, close, done, follow, reconnect, other, first }: Props) {
  useLocale();
  const [view, setView] = useState<Choice | undefined>(reconnect?.provider ?? (other ? "other" : undefined));
  const google = useGoogleSignIn(account.connection, account.name, account.local);
  const [fileError, setFileError] = useState(false);
  const form = useRef<HTMLFormElement>(null);
  const go = (next?: Choice) => { state.clear(); setFileError(false); setView(next); };
  const back = () => {
    if (state.busy) state.cancel();
    if (reconnect || !view) close();
    else go(["caldav","exchange","file"].includes(view) ? "other" : undefined);
  };
  if (google.waiting) return <Page label={t("用 Google 登录")} back={google.cancel} className="is-waiting"><GoogleWaiting google={google}/></Page>;
  const heading = view === "other" ? t("其他日历账户") : view ? label(view) : t("添加日历账户");
  const choice = (kind: Choice | "link", detail: string, blocked = false) =>
    <button type="button" className="calendar-option" disabled={blocked} onClick={() => kind === "link" ? follow() : go(kind)}>
      <span className="paper-logo">{kind === "link" ? <Link2 size={20}/> : kind === "other" ? <Layers size={20}/> : <Mark provider={kind}/>}</span>
      <span><strong>{kind === "link" ? t("订阅日历链接") : kind === "other" ? t("其他日历账户") : label(kind)}</strong><small>{detail}</small></span>
      {!blocked && <ChevronRight size={16} aria-hidden="true"/>}
    </button>;
  const unsupported = t("请在这台 Mac 的桌面端选择本地主机。");
  const enterprise = view === "exchange" || view === "caldav";
  const connect = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (state.busy) return;
    const node = event.currentTarget, fields = new FormData(node);
    const args: Record<string, unknown> = { provider: view, account: reconnect?.id };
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
  return <Page label={heading} back={first && !view ? undefined : back} className="is-calendars calendar-accounts">
    <header>{(!first || view) && <Back back={back}/>}<h2>{heading}</h2></header>
    <p className="paper-note">{t("当前主机：{0}", account.name)}</p>
    {!view ? <>
      {choice("google", google.calendar && !state.local ? t("已连接到「{0}」", account.name) : t("Google 日历"), google.calendar && !state.local)}
      {choice("microsoft", state.local ? "Microsoft 365 · Outlook.com" : t("请在本地主机的桌面端登录。"), !state.local)}
      {choice("local", state.mac ? "macOS · iCloud · Exchange" : unsupported, !state.mac)}
      {choice("other", state.mac ? "Exchange · CalDAV · ICS" : "ICS · webcal")}
      <button type="button" className="paper-link" onClick={close}>{first ? t("先不接，直接记日程") : t("取消")}</button>
    </> : view === "other" ? <>
      {choice("exchange", state.mac ? t("自建服务器 · EWS") : unsupported, !state.mac)}
      {choice("caldav", state.mac ? t("通过服务地址连接") : unsupported, !state.mac)}
      {choice("link", "ICS · webcal", !account.connection.calendarAvailable)}
      {choice("file", state.local ? t("一次性导入") : t("请在本地主机的桌面端导入。"), !state.local)}
    </> : <>
      {state.local && <p>{info}</p>}
      {state.local && configured !== "ready" && !state.busy && <p className="paper-alert" role="alert">
        {configured === "config" ? t("登录配置损坏。") : t("此版本缺少登录配置。")}
        {view === "google" ? t("请安装带 Google 桌面客户端的版本，或由构建者设置 TAROBIRD_GOOGLE_CLIENT_FILE 后重新打包。") : t("请让构建者配置已注册的 TAROBIRD_MICROSOFT_CLIENT_ID 后重新打包。")}
      </p>}
      {state.local && configured === "ready" && <form ref={form} key={view} autoComplete="off" onSubmit={event => void connect(event)}>
        {enterprise && <>
          <label>{t("服务地址")}<input type="url" required name="server" readOnly={!!reconnect} defaultValue={reconnect?.server} placeholder={view === "exchange" ? "https://mail.example.com" : "https://example.com/dav/"} spellCheck={false}/></label>
          <label>{t("账户名")}<input type="text" required name="username" readOnly={!!reconnect} defaultValue={reconnect?.username} autoCapitalize="none" spellCheck={false}/></label>
          <label>{t("密码或应用专用密码")}<input name="password" type="password" required autoComplete="new-password"/></label>
          <label className="calendar-consent"><input required type="checkbox"/>{t("我已向 IT 或服务商核实地址，并同意将登录信息保存在本机安全存储中。")}</label>
        </>}
        {view === "file" && <input aria-label={heading} type="file" name="file" required accept=".ics,text/calendar" onChange={() => setFileError(false)}/>}
        {state.busy ? <p role="status">{t("正在连接…")}</p> :
          <button className="paper-button is-ink" type="submit">{enterprise ? t("连接") : view === "local" ? t("选择本机日历") : view === "file" ? heading : t("使用 {0} 登录", heading)}</button>}
        <button type="button" className="paper-link" onClick={back}>{t("取消")}</button>
      </form>}
      {view === "google" && !reconnect && !google.calendar && (!state.local || configured !== "ready" && !google.blocked) && <>
        {state.local && <strong>{t("主机 Google 账户（可编辑）")}</strong>}
        <GoogleButton google={google}/>
        {google.blocked ? <p className="paper-note">{google.blocked}</p> : <GoogleNotice google={google}/>}
        {google.error && <p className="paper-alert" role="alert">{google.error}</p>}
      </>}
    </>}
    {(state.error || fileError) && <p role="alert" className="paper-alert">{fileError ? calendarProblem("file") : state.error}</p>}
  </Page>;
}

export function AccountList({ state, reconnect }: { state: Accounts; reconnect: (account: Account) => void }) {
  const [remove, setRemove] = useState<string>();
  return <>{state.accounts.map(account => {
    const { provider, label: name, id } = account, error = state.issues.find(issue => issue.account === id);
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
          <button type="button" className="paper-link" disabled={state.busy} onClick={() => reconnect(account)}>{t("重新连接")}</button></>}
          <button type="button" className="paper-link" disabled={state.busy} onClick={() => setRemove(id)}>{provider === "file" ? t("移除") : t("断开")}</button></footer>}
    </section>;
  })}{state.error && <p className="paper-alert" role="alert">{state.error}</p>}</>;
}
