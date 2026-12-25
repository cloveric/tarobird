import { useEffect, useLayoutEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { ArrowLeft, ArrowUpRight, ChevronRight, Link2 } from "lucide-react";
import { CALENDAR_FEED_NAME_CHARS, CALENDAR_LINK_CHARS } from "../../src/client-protocol/calendar-feeds.js";
import phoenix from "./assets/calendar/phoenix.webp";
import { feedErrorText, feedName, followCalendar, unfollowCalendar, type FollowedCalendar } from "./calendar-feeds.js";
import { showCalendar, useHiddenCalendars } from "./calendar-visibility.js";
import { errorCode } from "./google-account.js";
import { GoogleButton, GoogleLeave, GoogleMark, GoogleNotice, GoogleWaiting, useGoogleSignIn } from "./GoogleConnect.js";
import type { CalendarHost } from "./google-events.js";
import { localeBcp47, t, useLocale } from "./i18n.js";

/** A plain ring on blue, so that Outlook's entries are told apart from Google's at a glance. */
export function OutlookMark({ size = 14 }: { size?: number }) {
  return <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true"><rect x="1.5" y="1.5" width="21" height="21" rx="6" fill="#0f6cbd"/><circle cx="12" cy="12" r="4.9" fill="none" stroke="#fff" strokeWidth="2.7"/></svg>;
}
export const FeedMark = ({ kind, size }: { kind: FollowedCalendar["kind"]; size?: number }) => kind === "outlook" ? <OutlookMark size={size}/> : <Link2 size={size ?? 14} aria-hidden="true"/>;

/** A page in place of the month. The keyboard starts at its top, and Escape leads back. Without a way back it is
 *  what the tab begins with: it takes no focus, and Escape is left to the panel. */
function Page({ label, back, className, children }: { label: string; back?: () => void; className: string; children: ReactNode }) {
  const root = useRef<HTMLElement>(null), held = useRef(!!back);
  // Also when one page takes the place of another, as with waiting for Google.
  useLayoutEffect(() => { root.current?.closest(".workspace-body")?.scrollTo({ top: 0 }); }, [label]);
  // Also when the button that was used is gone afterwards.
  useEffect(() => { if (held.current && document.activeElement === document.body) root.current?.focus({ preventScroll: true }); });
  return <section ref={root} tabIndex={-1} className={`calendar-page ${className}`} aria-label={label} onFocus={() => { held.current = true; }} onBlur={event => { if (event.target.isConnected && !event.target.matches(":disabled") && !event.relatedTarget) held.current = false; }}
    onKeyDown={event => { if (back && event.key === "Escape" && !event.nativeEvent.isComposing) { event.preventDefault(); back(); } }}>{children}</section>;
}
const Back = ({ back }: { back: () => void }) => <button type="button" className="paper-back" aria-label={t("返回")} title={t("返回")} onClick={back}><ArrowLeft size={18}/></button>;

/** The first thing in an empty calendar: bring in what the person already has, or just begin. */
export function ConnectPage({ account, first, outlook, close }: { account: CalendarHost; /** Shown by itself, before the calendar was ever used. */ first: boolean; outlook: () => void; close: () => void }) {
  useLocale();
  const google = useGoogleSignIn(account.connection, account.name, account.local);
  if (google.waiting) return <Page label={t("用 Google 登录")} back={google.cancel} className="is-waiting"><GoogleWaiting google={google}/></Page>;
  return <Page label={t("把你的日历接进来")} back={first ? undefined : close} className="is-connect">
    <div className="paper-sky"><img src={phoenix} alt="" draggable={false}/></div>
    <div className="calendar-page-body">
      <h2>{t("把你的日历接进来")}</h2><p>{t("Google 和公司 Outlook 会合在一起显示。")}</p>
      {google.error && <p className="paper-alert" role="alert">{google.error}</p>}
      <div className="paper-buttons">
        <GoogleButton google={google}/>
        {!google.blocked ? <GoogleNotice google={google}/> : !google.reading && <p className="paper-note">{google.blocked}</p>}
        <button type="button" className="paper-button is-outlook" disabled={!google.available} onClick={outlook}><OutlookMark size={24}/>{t("添加公司 Outlook")}</button>
        <button type="button" className="paper-button is-plain" onClick={close}>{t("先不接，直接记日程")}</button>
      </div>
    </div>
  </Page>;
}

function Show({ id, name }: { id: string; name: string }) {
  const hidden = useHiddenCalendars();
  return <label className="paper-switch" title={t("在日历中显示")}><input type="checkbox" role="switch" aria-label={t("显示 {0}", name)} checked={!hidden.has(id)} onChange={event => showCalendar(id, event.target.checked)}/><i aria-hidden="true"/></label>;
}
function readAgo(readAt: number, locale: string): string {
  const minutes = Math.floor((Date.now() - readAt) / 60_000);
  if (minutes < 1) return t("刚刚更新");
  const format = new Intl.RelativeTimeFormat(localeBcp47(locale as Parameters<typeof localeBcp47>[0]), { numeric: "always" });
  return t("{0}更新", minutes < 60 ? format.format(-minutes, "minute") : minutes < 1440 ? format.format(-Math.floor(minutes / 60), "hour") : format.format(-Math.floor(minutes / 1440), "day"));
}
function Card({ kind, off, logo, name, detail, error, children }: { kind: string; off?: boolean; logo: ReactNode; name: string; detail: string; error?: boolean; children?: ReactNode }) {
  return <li className={`paper-card is-${kind}${off ? " is-off" : ""}`}><span className="paper-logo">{logo}</span><span><strong title={name}>{name}</strong><small className={error ? "is-error" : undefined}>{detail}</small></span>{children}</li>;
}

/** Every calendar that is shown together: what is connected, what can be, and which are switched on. */
export function MyCalendarsPage({ account, feeds, names, follow, close }: { /** Host whose Google account and links are managed here. */ account: CalendarHost; feeds: readonly FollowedCalendar[]; names: string; follow: (kind: "outlook" | "link") => void; close: () => void }) {
  const locale = useLocale(), google = useGoogleSignIn(account.connection, account.name, account.local);
  const [managing, setManaging] = useState(false), [leaving, setLeaving] = useState<string>(), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const remove = async (feed: FollowedCalendar) => {
    setBusy(true); setError(undefined);
    try { await unfollowCalendar(feed); setLeaving(undefined); } catch (reason) { setError(feedErrorText(reason)); } finally { setBusy(false); }
  };
  if (google.waiting) return <Page label={t("用 Google 登录")} back={google.cancel} className="is-waiting"><GoogleWaiting google={google}/></Page>;
  const gone = feeds.find(feed => feed.id === leaving), signedIn = google.calendar || google.docs;
  const drop = (id: string, label: string, text: string) => <button type="button" className="paper-chip" aria-label={label} disabled={busy} onClick={() => { setError(undefined); setLeaving(id); }}>{text}</button>;
  return <Page label={t("我的日历")} back={close} className="is-calendars">
    <header><Back back={close}/><h2>{t("我的日历")}</h2>{(signedIn || feeds.length > 0) && <button type="button" className="paper-link" aria-pressed={managing} onClick={() => { setManaging(!managing); setLeaving(undefined); }}>{managing ? t("完成") : t("管理")}</button>}</header>
    <ul className="paper-cards">
      <Card kind="google" off={!google.calendar} logo={<GoogleMark size={21}/>} name="Google" error={!!google.error} detail={google.error ?? (google.calendar ? t("可以查看和修改") : google.blocked ?? (google.docs ? t("还没有允许使用日历") : t("登录后可以查看和修改")))}>
        {managing && signedIn ? drop("google", t("断开 Google 账号"), t("断开")) : google.calendar && !google.error ? <Show id="google" name="Google"/> : !google.blocked && <button type="button" className="paper-chip" disabled={google.busy} onClick={google.connect}>{t("登录")}</button>}
      </Card>
      {feeds.map(feed => <Card key={feed.id} kind={feed.kind} logo={<FeedMark kind={feed.kind} size={feed.kind === "outlook" ? 23 : 19}/>} name={feedName(feed)} error={!!feed.error} detail={feed.error ? feedErrorText(feed.error) : [t("只能查看"), feed.readAt === undefined ? undefined : readAgo(feed.readAt, locale)].filter(Boolean).join(" · ")}>
        {managing ? drop(feed.id, t("移除 {0}", feedName(feed)), t("移除")) : <Show id={feed.id} name={feedName(feed)}/>}
      </Card>)}
      {!feeds.some(feed => feed.kind === "outlook") && <Card kind="outlook" off logo={<OutlookMark size={23}/>} name={t("公司 Outlook")} detail={t("只能查看")}><button type="button" className="paper-chip" disabled={!google.available} onClick={() => follow("outlook")}>{t("添加")}</button></Card>}
      <Card kind="own" logo={<img src={phoenix} width={30} alt="" draggable={false}/>} name="TaroBird" detail={account.local && account.name === names ? t("存在这台电脑上") : t("存在「{0}」上", names)}><Show id="own" name="TaroBird"/></Card>
    </ul>
    {!signedIn && !google.blocked && <GoogleNotice google={google}/>}
    {leaving === "google" && <GoogleLeave google={google} close={() => setLeaving(undefined)}/>}
    {gone && <div className="paper-confirm" role="group" aria-label={t("移除这个日历？")}>
      <p>{t("移除后，这里不再显示「{0}」。原来的日历不受影响。", feedName(gone))}</p>
      <div><button type="button" autoFocus disabled={busy} onClick={() => setLeaving(undefined)}>{t("取消")}</button><button type="button" className="is-danger" disabled={busy} onClick={() => { void remove(gone); }}>{busy ? t("正在移除…") : t("移除")}</button></div>
    </div>}
    {error && <p className="paper-alert" role="alert">{error}</p>}
    <button type="button" className="paper-link is-more" disabled={!google.available} onClick={() => follow("link")}>{t("添加其他日历链接")}</button>
  </Page>;
}

/** Follows a calendar by its link. For Outlook it first says where the link comes from: a company account
 * needs its administrator for a sign-in, but most people can publish their own calendar themselves. */
export function FollowPage({ kind, account, back, added }: { kind: "outlook" | "link"; account: CalendarHost; back: () => void; added: () => void }) {
  useLocale();
  const field = useRef<HTMLInputElement>(null), [url, setUrl] = useState(""), [name, setName] = useState(""), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const outlook = kind === "outlook", title = outlook ? t("添加公司 Outlook") : t("添加日历链接");
  const add = async (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    if (!url.trim()) { field.current?.focus(); return; }
    setBusy(true); setError(undefined);
    try { await followCalendar(account.connection, url.trim(), name.trim()); added(); }
    catch (reason) { setError(errorCode(reason)); setBusy(false); field.current?.focus(); }
  };
  return <Page label={title} back={() => { if (!busy) back(); }} className="is-follow">
    <header className={`calendar-page-head is-${kind}`}><Back back={back}/><h2>{title}</h2><p>{outlook ? t("个人邮箱也可以，不用在这里登录。") : t("例如 iCloud 的公开日历，只能查看。")}</p></header>
    <div className="calendar-page-body">
      {outlook && <ol className="paper-steps">
        <li><a href="https://outlook.office.com/calendar/" target="_blank" rel="noopener noreferrer">{t("打开 Outlook 网页版")}<ArrowUpRight size={14} aria-hidden="true"/></a></li>
        <li><span className="paper-path">{t("设置")}<ChevronRight size={13} aria-hidden="true"/>{t("共享日历")}<ChevronRight size={13} aria-hidden="true"/>{t("发布日历")}</span></li>
        <li>{t("选好日历和能看到详细信息的权限，点「发布」，再复制 ICS 链接")}</li>
      </ol>}
      <form onSubmit={event => { void add(event); }}>
        <label>{outlook ? t("把 ICS 链接贴在这里") : t("日历链接")}<input ref={field} type="text" inputMode="url" autoComplete="off" autoCapitalize="none" spellCheck={false} autoFocus={!outlook} maxLength={CALENDAR_LINK_CHARS} placeholder="https://…/calendar.ics" value={url} aria-invalid={!!error || undefined} disabled={busy} onChange={event => { setUrl(event.target.value); setError(undefined); }}/></label>
        <label>{t("名称（可不填）")}<input type="text" autoComplete="off" maxLength={CALENDAR_FEED_NAME_CHARS} placeholder={outlook ? "Outlook" : ""} value={name} disabled={busy} onChange={event => setName(event.target.value)}/></label>
        {error && <p className="paper-alert" role="alert">{feedErrorText(error)}</p>}
        <button type="submit" className={`paper-button is-${kind}`} disabled={busy || !url.trim()}>{busy ? t("正在读取日历…") : t("添加")}</button>
      </form>
      <p className="paper-note">{t("知道链接的人都能看到这份日历，所以链接只存在「{0}」上。", account.name)}</p>
      {outlook && <p className="paper-note">{t("Outlook 默认只发布前后三个月，改动稍后才会出现。找不到「发布日历」时，多半是公司关掉了，需要请 IT 开启。")}</p>}
    </div>
  </Page>;
}
