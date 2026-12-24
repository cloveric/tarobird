import { useRef, useState, type FormEvent, type RefObject } from "react";
import { CalendarDays, ChevronRight, Link2, Trash2 } from "lucide-react";
import { CALENDAR_FEED_NAME_CHARS, CALENDAR_LINK_CHARS } from "../../src/client-protocol/calendar-feeds.js";
import googleMark from "./assets/google-g.svg";
import { feedErrorText, feedName, followCalendar, unfollowCalendar, type FollowedCalendar } from "./calendar-feeds.js";
import { showCalendar, useHiddenCalendars } from "./calendar-visibility.js";
import { Outside, Step } from "./ConnectSteps.js";
import { CreationDialog } from "./CreationDialog.js";
import { errorCode, googleErrorText, useGoogleAccount } from "./google-account.js";
import type { CalendarHost } from "./google-events.js";
import { localeBcp47, t, useLocale } from "./i18n.js";

/** A plain ring on blue, so that Outlook's entries are told apart from Google's at a glance. */
export function OutlookMark({ size = 14 }: { size?: number }) {
  return <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true"><rect x="1.5" y="1.5" width="21" height="21" rx="6" fill="#0f6cbd"/><circle cx="12" cy="12" r="4.9" fill="none" stroke="#fff" strokeWidth="2.7"/></svg>;
}
export const FeedMark = ({ kind, size }: { kind: FollowedCalendar["kind"]; size?: number }) => kind === "outlook" ? <OutlookMark size={size}/> : <Link2 size={size ?? 14} aria-hidden="true"/>;

function Show({ id, name }: { id: string; name: string }) {
  const hidden = useHiddenCalendars();
  return <label className="calendar-switch" title={t("在日历中显示")}><input type="checkbox" role="switch" aria-label={t("显示 {0}", name)} checked={!hidden.has(id)} onChange={event => showCalendar(id, event.target.checked)}/><i aria-hidden="true"/></label>;
}

function readAgo(readAt: number, locale: string): string {
  const minutes = Math.floor((Date.now() - readAt) / 60_000);
  if (minutes < 1) return t("刚刚更新");
  const format = new Intl.RelativeTimeFormat(localeBcp47(locale as Parameters<typeof localeBcp47>[0]), { numeric: "always" });
  return t("{0}更新", minutes < 60 ? format.format(-minutes, "minute") : minutes < 1440 ? format.format(-Math.floor(minutes / 60), "hour") : format.format(-Math.floor(minutes / 1440), "day"));
}

/** Every calendar that is shown together: what is connected, what can be, and which are switched on. */
export function CalendarSourcesDialog({ account, feeds, names, google, follow, returnFocus, close }: { /** Host whose Google account and links are managed here. */ account: CalendarHost; feeds: readonly FollowedCalendar[]; names: string; google: () => void; follow: (kind: "outlook" | "link") => void; returnFocus: RefObject<HTMLElement | null>; close: () => void }) {
  const locale = useLocale(), { status, available, error: googleError } = useGoogleAccount(account.connection);
  const [leaving, setLeaving] = useState<string>(), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const remove = async (feed: FollowedCalendar) => {
    setBusy(true); setError(undefined);
    try { await unfollowCalendar(feed); setLeaving(undefined); } catch (reason) { setError(feedErrorText(reason)); } finally { setBusy(false); }
  };
  const gone = feeds.find(feed => feed.id === leaving), problem = googleError ?? status?.error;
  return <CreationDialog title={t("日历来源")} subtitle={t("打开的日历会合在一起显示")} close={close} closeLabel={t("关闭")} showHost={false} returnFocus={returnFocus} className="connect-dialog calendar-sources-dialog">
    <div className="connect">
      <ul className="connect-list">
        <li><CalendarDays size={18} strokeWidth={1.7} aria-hidden="true"/><span><span>TaroBird</span><small>{t("保存在「{0}」", names)}</small></span><Show id="own" name="TaroBird"/></li>
        <li><img src={googleMark} width={18} height={18} alt="" draggable={false}/><span><span>{t("Google 日历")}</span>
          <small className={!status?.calendar && problem && problem !== "google_not_configured" ? "is-error" : undefined}>{!available ? t("主机不在线") : status?.calendar ? t("可以查看和修改") : problem && problem !== "google_not_configured" ? googleErrorText(problem) : t("登录后可以查看和修改")}</small></span>
          <button type="button" disabled={!available} onClick={google}>{status?.calendar ? t("管理") : t("连接")}</button>{status?.calendar && <Show id="google" name={t("Google 日历")}/>}</li>
        {feeds.map(feed => <li key={feed.id}><FeedMark kind={feed.kind} size={18}/><span><span title={feedName(feed)}>{feedName(feed)}</span>
          <small className={feed.error ? "is-error" : undefined}>{feed.error ? feedErrorText(feed.error) : [t("只能查看"), feed.readAt === undefined ? undefined : readAgo(feed.readAt, locale)].filter(Boolean).join(" · ")}</small></span>
          <button type="button" className="icon-button" aria-label={t("移除 {0}", feedName(feed))} title={t("移除")} disabled={busy} onClick={() => { setError(undefined); setLeaving(feed.id); }}><Trash2 size={15}/></button><Show id={feed.id} name={feedName(feed)}/></li>)}
        {!feeds.some(feed => feed.kind === "outlook") && <li><OutlookMark size={18}/><span><span>{t("Outlook 日历")}</span><small>{t("公司邮箱也可以，只能查看")}</small></span><button type="button" disabled={!available} onClick={() => follow("outlook")}>{t("连接")}</button></li>}
      </ul>
      {gone && <div className="connect-confirm" role="group" aria-label={t("移除这个日历？")}>
        <p>{t("移除后，这里不再显示「{0}」。原来的日历不受影响。", feedName(gone))}</p>
        <div className="connect-actions"><button type="button" autoFocus disabled={busy} onClick={() => setLeaving(undefined)}>{t("取消")}</button><button type="button" className="text-danger" disabled={busy} onClick={() => { void remove(gone); }}>{busy ? t("正在移除…") : t("移除")}</button></div>
      </div>}
      {error && <p className="connect-error" role="alert">{error}</p>}
      <div className="connect-actions"><button type="button" className="connect-quiet" disabled={!available} onClick={() => follow("link")}>{t("添加其他日历链接")}</button></div>
    </div>
  </CreationDialog>;
}

/** Follows a calendar by its link. For Outlook it first says where the link comes from: a company account
 * needs its administrator for a sign-in, but most people can publish their own calendar themselves. */
export function FollowDialog({ kind, account, returnFocus, close }: { kind: "outlook" | "link"; account: CalendarHost; returnFocus: RefObject<HTMLElement | null>; /** Also when the calendar was added. */ close: () => void }) {
  useLocale();
  const field = useRef<HTMLInputElement>(null), [url, setUrl] = useState(""), [name, setName] = useState(""), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const outlook = kind === "outlook";
  const add = async (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    if (!url.trim()) { field.current?.focus(); return; }
    setBusy(true); setError(undefined);
    try { await followCalendar(account.connection, url.trim(), name.trim()); close(); }
    catch (reason) { setError(errorCode(reason)); setBusy(false); field.current?.focus(); }
  };
  const form = <form className="connect-form" onSubmit={event => { void add(event); }}>
    <input ref={field} aria-label={outlook ? t("ICS 链接") : t("日历链接")} type="text" inputMode="url" autoComplete="off" autoCapitalize="none" spellCheck={false} maxLength={CALENDAR_LINK_CHARS} placeholder="https://…/calendar.ics" value={url} aria-invalid={!!error || undefined} disabled={busy} onChange={event => { setUrl(event.target.value); setError(undefined); }}/>
    <label>{t("名称（可不填）")}<input type="text" autoComplete="off" maxLength={CALENDAR_FEED_NAME_CHARS} placeholder={outlook ? "Outlook" : ""} value={name} disabled={busy} onChange={event => setName(event.target.value)}/></label>
    {error && <p className="connect-error" role="alert">{feedErrorText(error)}</p>}
    <div className="connect-actions"><button type="submit" className="primary" disabled={busy || !url.trim()}>{busy ? t("正在读取日历…") : t("添加")}</button></div>
  </form>;
  return <CreationDialog title={outlook ? t("连接 Outlook 日历") : t("添加日历链接")} subtitle={outlook ? t("公司邮箱和个人邮箱都可以，不用在这里登录") : t("例如 iCloud 的公开日历，只能查看")} close={close} closeLabel={t("关闭")} showHost={false} busy={busy} initialFocus={outlook ? undefined : field} returnFocus={returnFocus} className="connect-dialog calendar-follow-dialog">
    <div className="connect">
      {outlook ? <ol className="connect-steps">
        <Step number={1} state="current" title={t("在 Outlook 网页版发布日历")}>
          <ul className="connect-list-steps">
            <li><Outside href="https://outlook.office.com/calendar/">{t("打开 Outlook 网页版")}</Outside></li>
            <li><b className="connect-path">{t("设置")}<ChevronRight size={12} aria-hidden="true"/>{t("共享日历")}<ChevronRight size={12} aria-hidden="true"/>{t("发布日历")}</b></li>
            <li>{t("选好日历和能看到详细信息的权限，点「发布」，再复制 ICS 链接")}</li>
          </ul>
        </Step>
        <Step number={2} state="current" title={t("粘贴 ICS 链接")}>{form}</Step>
      </ol> : form}
      <p className="connect-note">{t("知道链接的人都能看到这份日历，所以链接只存在「{0}」上。", account.name)}</p>
      {outlook && <p className="connect-note">{t("Outlook 默认只发布前后三个月，改动稍后才会出现。找不到「发布日历」时，多半是公司关掉了，需要请 IT 开启。")}</p>}
    </div>
  </CreationDialog>;
}
