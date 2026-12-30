import { useEffect, useLayoutEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { ArrowLeft, Link2 } from "lucide-react";
import { CALENDAR_FEED_NAME_CHARS, CALENDAR_LINK_CHARS } from "../../src/client-protocol/calendar-feeds.js";
import phoenix from "./assets/calendar/phoenix.webp";
import { feedErrorText, feedName, followCalendar, unfollowCalendar, type FollowedCalendar } from "./calendar-feeds.js";
import { showCalendar, useHiddenCalendars } from "./calendar-visibility.js";
import { errorCode, googleErrorText } from "./google-account.js";
import { GOOGLE_CALENDAR_LOGIN } from "./google-calendar-feature.js";
import { GoogleButton, GoogleNotice, GoogleLeave, GoogleMark, GoogleWaiting, useGoogleSignIn } from "./GoogleConnect.js";
import type { CalendarHost } from "./google-events.js";
import { localeBcp47, t, useLocale } from "./i18n.js";

/** A plain ring on blue, so that Outlook's entries are told apart from Google's at a glance. */
export function OutlookMark({ size = 14 }: { size?: number }) {
  return <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true"><rect x="1.5" y="1.5" width="21" height="21" rx="6" fill="#0f6cbd"/><circle cx="12" cy="12" r="4.9" fill="none" stroke="#fff" strokeWidth="2.7"/></svg>;
}
export const FeedMark = ({ kind, size }: { kind: FollowedCalendar["kind"]; size?: number }) => kind === "outlook" ? <OutlookMark size={size}/> : <Link2 size={size ?? 14} aria-hidden="true"/>;

/** A page in place of the month. The keyboard starts at its top, and Escape leads back. Without a way back it is
 *  what the tab begins with: it takes no focus, and Escape is left to the panel. */
export function Page({ label, back, className, children }: { label: string; back?: () => void; className: string; children: ReactNode }) {
  const root = useRef<HTMLElement>(null), held = useRef(!!back);
  // Also when one page takes the place of another, as with waiting for Google.
  useLayoutEffect(() => { root.current?.closest(".workspace-body")?.scrollTo({ top: 0 }); }, [label]);
  // Also when the button that was used is gone afterwards.
  useEffect(() => { if (held.current && document.activeElement === document.body) root.current?.focus({ preventScroll: true }); });
  return <section ref={root} tabIndex={-1} className={`calendar-page ${className}`} aria-label={label} onFocus={() => { held.current = true; }} onBlur={event => { if (event.target.isConnected && !event.target.matches(":disabled") && !event.relatedTarget) held.current = false; }}
    onKeyDown={event => { if (back && event.key === "Escape" && !event.nativeEvent.isComposing) { event.preventDefault(); back(); } }}>{children}</section>;
}
export const Back = ({ back }: { back: () => void }) => <button type="button" className="paper-back" aria-label={t("返回")} title={t("返回")} onClick={back}><ArrowLeft size={18}/></button>;

/** New sign-ins go through the Host's calendar authorization. Existing accounts stay manageable. */
export function ConnectPage({ account, first, close, follow }: { account: CalendarHost; first: boolean; close: () => void; follow: () => void }) {
  useLocale();
  const google = useGoogleSignIn(account.connection, account.name, account.local);
  if (GOOGLE_CALENDAR_LOGIN && google.waiting) return <Page label={t("用 Google 登录")} back={google.cancel} className="is-waiting"><GoogleWaiting google={google}/></Page>;
  return <Page label={t("把你的日历接进来")} back={close} className="is-connect">
    <div className="paper-sky"><img src={phoenix} alt="" draggable={false}/></div>
    <div className="calendar-page-body">
      <h2>{t("把你的日历接进来")}</h2>
      {google.calendar ? <p>{t("已连接到「{0}」", account.name)}</p> : <>
        {!google.blocked && <p>{t("登录后，就能在工作区查看和修改你的日程。")}</p>}
        {google.error && <p className="paper-alert" role="alert">{google.error}</p>}
      </>}
      <div className="paper-buttons">
        {!google.calendar && <>
          {!google.remote && <GoogleButton google={google}/>}
          {google.blocked ? <p role="status" className="paper-note">{google.blocked}</p> : <GoogleNotice google={google}/>}
        </>}
        {account.connection.calendarAvailable && <button type="button" className="paper-link" onClick={follow}>{t("订阅日历链接")}</button>}
        <button type="button" className="paper-button is-plain" onClick={close}>{first ? t("先不接，直接记日程") : t("返回")}</button>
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
export function MyCalendarsPage({ account, ended, feeds, names, add, children, close }: { /** Google ended this sign-in: the way back in takes the place of the switch. */ ended?: string; /** Host whose Google account and links are managed here. */ account: CalendarHost; feeds: readonly FollowedCalendar[]; names: string; add: () => void; children: ReactNode; close: () => void }) {
  const locale = useLocale(), google = useGoogleSignIn(account.connection, account.name, account.local);
  const [managing, setManaging] = useState(false), [leaving, setLeaving] = useState<string>(), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const remove = async (feed: FollowedCalendar) => {
    setBusy(true); setError(undefined);
    try { await unfollowCalendar(feed); setLeaving(undefined); } catch (reason) { setError(feedErrorText(reason)); } finally { setBusy(false); }
  };
  if (GOOGLE_CALENDAR_LOGIN && google.waiting) return <Page label={t("用 Google 登录")} back={google.cancel} className="is-waiting"><GoogleWaiting google={google}/></Page>;
  const gone = feeds.find(feed => feed.id === leaving), signedIn = google.calendar || (GOOGLE_CALENDAR_LOGIN && google.docs);
  const drop = (id: string, label: string, text: string) => <button type="button" className="paper-chip" aria-label={label} disabled={busy} onClick={() => { setError(undefined); setLeaving(id); }}>{text}</button>;
  return <Page label={t("我的日历")} back={close} className="is-calendars">
    <header><Back back={close}/><h2>{t("我的日历")}</h2>{(signedIn || feeds.length > 0) && <button type="button" className="paper-link" aria-pressed={managing} onClick={() => { setManaging(!managing); setLeaving(undefined); }}>{managing ? t("完成") : t("管理")}</button>}</header>
    <ul className="paper-cards">
      {signedIn && <Card kind="google" off={!google.calendar} logo={<GoogleMark size={21}/>} name="Google" error={!!google.error || !!ended} detail={google.error ?? (ended ? google.blocked ?? googleErrorText(ended) : google.calendar ? t("可以查看和修改") : google.blocked ?? (google.docs ? t("还没有允许使用日历") : t("登录后可以查看和修改")))}>
        {managing && signedIn ? drop("google", t("断开 Google 账号"), t("断开")) : google.calendar && !google.error && !ended ? <Show id="google" name="Google"/> : GOOGLE_CALENDAR_LOGIN && !google.blocked && <button type="button" className="paper-chip" disabled={google.busy} onClick={google.connect}>{t("登录")}</button>}
      </Card>}
      {feeds.map(feed => <Card key={feed.id} kind={feed.kind} logo={<FeedMark kind={feed.kind} size={feed.kind === "outlook" ? 23 : 19}/>} name={feedName(feed)} error={!!feed.error} detail={feed.error ? feedErrorText(feed.error) : [t("只能查看"), feed.readAt === undefined ? undefined : readAgo(feed.readAt, locale)].filter(Boolean).join(" · ")}>
        {managing ? drop(feed.id, t("移除 {0}", feedName(feed)), t("移除")) : <Show id={feed.id} name={feedName(feed)}/>}
      </Card>)}
      <Card kind="own" logo={<img src={phoenix} width={30} alt="" draggable={false}/>} name="TaroBird" detail={account.local && account.name === names ? t("存在这台电脑上") : t("存在「{0}」上", names)}><Show id="own" name="TaroBird"/></Card>
    </ul>
    {children}
    {leaving === "google" && <GoogleLeave google={google} close={() => setLeaving(undefined)}/>}
    {gone && <div className="paper-confirm" role="group" aria-label={t("移除这个日历？")}>
      <p>{t("移除后，这里不再显示「{0}」。原来的日历不受影响。", feedName(gone))}</p>
      <div><button type="button" autoFocus disabled={busy} onClick={() => setLeaving(undefined)}>{t("取消")}</button><button type="button" className="is-danger" disabled={busy} onClick={() => { void remove(gone); }}>{busy ? t("正在移除…") : t("移除")}</button></div>
    </div>}
    {error && <p className="paper-alert" role="alert">{error}</p>}
    <button type="button" className="paper-button is-ink" onClick={add} disabled={!google.offered && !account.connection.calendarAvailable}>{google.offered ? t("添加日历账户") : t("订阅日历链接")}</button>
  </Page>;
}

export function FollowPage({ account, back, added }: { account: CalendarHost; back: () => void; added: () => void }) {
  useLocale();
  const field = useRef<HTMLInputElement>(null), [url, setUrl] = useState(""), [name, setName] = useState(""), [busy, setBusy] = useState(false), [error, setError] = useState<string>();
  const title = t("订阅日历链接");
  const alive = useRef(true);
  useLayoutEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const add = async (event: FormEvent) => {
    event.preventDefault();
    if (busy) return;
    if (!url.trim()) { field.current?.focus(); return; }
    setBusy(true); setError(undefined);
    try { await followCalendar(account.connection, url.trim(), name.trim()); if (alive.current) added(); }
    catch (reason) { setError(errorCode(reason)); setBusy(false); field.current?.focus(); }
  };
  return <Page label={title} back={() => { if (!busy) back(); }} className="is-follow">
    <header className="calendar-page-head is-link"><Back back={() => { if (!busy) back(); }}/><h2>{title}</h2><p>{t("例如 iCloud 的公开日历，只能查看。")}</p></header>
    <div className="calendar-page-body">
      <form onSubmit={event => { void add(event); }}>
        <label>{t("日历链接")}<input ref={field} type="text" inputMode="url" autoComplete="off" autoCapitalize="none" spellCheck={false} autoFocus maxLength={CALENDAR_LINK_CHARS} placeholder="https://…/calendar.ics" value={url} aria-invalid={!!error || undefined} disabled={busy} onChange={event => { setUrl(event.target.value); setError(undefined); }}/></label>
        <label>{t("名称（可不填）")}<input type="text" autoComplete="off" maxLength={CALENDAR_FEED_NAME_CHARS} value={name} disabled={busy} onChange={event => setName(event.target.value)}/></label>
        {error && <p className="paper-alert" role="alert">{feedErrorText(error)}</p>}
        <button type="submit" className="paper-button is-link" disabled={busy || !url.trim()}>{busy ? t("正在读取日历…") : t("添加")}</button>
      </form>
      <p className="paper-note">{t("知道链接的人都能看到这份日历，所以链接只存在「{0}」上。", account.name)}</p>
    </div>
  </Page>;
}
