import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type CSSProperties, type KeyboardEvent as ReactKeyboardEvent, type Ref } from "react";
import { ArrowLeft, ArrowUpRight, CalendarDays, ChevronLeft, ChevronRight, MapPin, Plus, Repeat, Trash2 } from "lucide-react";
import { CALENDAR_EVENTS_LIMIT, CALENDAR_NOTES_LIMIT, CALENDAR_TITLE_LIMIT } from "../../src/client-protocol/calendar.js";
import type { HubConnection } from "./connection.js";
import nap from "./assets/calendar/nap.webp";
import { addDays, addMonths, coveredDays, covers, dayOf, eventsOn, fillsDay, firstWeekday, hourGrid, isOver, marksOf, monthGrid, monthOf, sameDateIn, startOfDay, timeOf, upcoming, type HourBlock } from "./calendar-dates.js";
import { changeDraft, draftChanges, draftProblem, draftTime, editDraft, feedEntry, googleEntry, isReadOnly, moveDraft, newDraft, rebaseDraft, tooLong, type CalendarDraft, type CalendarEntry, type DraftFields } from "./calendar-draft.js";
import { feedErrorText, feedName, outlookAddress, useFeedEvents, useFeedScope, type FollowedCalendar } from "./calendar-feeds.js";
import { ReconnectCalendar, AccountList } from "./CalendarAccounts.js";
import { type Account, useCalendarAccounts, calendarProblem } from "./calendar-accounts.js";
import { ConnectPage, FeedMark, FollowPage, MyCalendarsPage, OutlookMark } from "./CalendarPages.js";
import { showCalendar, useCalendarWelcomed, useHiddenCalendars, welcomeCalendar } from "./calendar-visibility.js";
import { titleHues } from "./calendar-hues.js";
import { CalendarSync, liveCalendarEvents, readCalendar, removeCalendarEvent, saveCalendarEvent, subscribeCalendarRecords } from "./calendar-store.js";
import { errorCode, googleCalendarOffered, googleErrorText, googleSignInEnded, useGoogleAccount } from "./google-account.js";
import { GOOGLE_CALENDAR_LOGIN } from "./google-calendar-feature.js";
import { GoogleMark } from "./GoogleConnect.js";
import { createGoogleEvent, deviceTimeZone, readGoogleEvent, removeGoogleEvent, updateGoogleEvent, useGoogleEvents, useGoogleHost, type CalendarHost } from "./google-events.js";
import { formatList, localeIntlTag, t, useLocale } from "./i18n.js";
import "./calendar-paper.css";
import "./workspace-calendar.css";

export type { CalendarHost } from "./google-events.js";
type CalendarView = { day: string; list: "day" | "next"; draft?: CalendarDraft };
/** There is one calendar, so what is open in it is one thing too: it stays when the person looks
 * at another tab, closes the rail or goes to another conversation in between. */
const open: { view?: CalendarView; /** The day it was looked at last. */ on?: string; listeners: Set<() => void> } = { listeners: new Set() };
function readView(): CalendarView { return open.view ??= { day: dayOf(Date.now()), list: "day" }; }
function changeView(next: (view: CalendarView) => CalendarView): void {
  open.view = next(readView());
  for (const listener of [...open.listeners]) listener();
}
const subscribeView = (listener: () => void) => { open.listeners.add(listener); return () => { open.listeners.delete(listener); }; };
/** On a new day the calendar opens at that day again, unless something is being written. */
function greetView(): void {
  const today = dayOf(Date.now()), stale = open.on !== today && !readView().draft;
  open.on = today;
  if (stale && readView().day !== today) changeView(view => ({ ...view, day: today }));
}
const UPCOMING_DAYS = 90, CLOCK_MS = 20_000, FRESH_MS = 1600, NO_HOSTS: readonly CalendarHost[] = [];

function useNow(): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const tick = () => setNow(Date.now()), timer = setInterval(tick, CLOCK_MS);
    document.addEventListener("visibilitychange", tick);
    return () => { clearInterval(timer); document.removeEventListener("visibilitychange", tick); };
  }, []);
  return now;
}

const at = (day: string) => new Date(startOfDay(day));
const dateText = (day: string, locale: string, options: Intl.DateTimeFormatOptions) => new Intl.DateTimeFormat(localeIntlTag(locale), options).format(at(day));
const longDate = (day: string, locale: string) => dateText(day, locale, { month: "long", day: "numeric", weekday: "short", ...(day.slice(0, 4) === dayOf(Date.now()).slice(0, 4) ? {} : { year: "numeric" }) });
const nearDay = (day: string, today: string) => day === today ? t("今天") : day === addDays(today, 1) ? t("明天") : day === addDays(today, -1) ? t("昨天") : undefined;
const titleOf = (entry: CalendarEntry) => entry.title || t("无标题");

/** Which paper an entry is written on: whole days have their own, the rest shows where it comes from. */
type Kind = "day" | "google" | "outlook" | "link" | "own";
const sourceOf = (entry: CalendarEntry): Kind => entry.google || entry.privateSource?.provider === "google" ? "google"
  : entry.privateSource ? ["exchange","microsoft"].includes(entry.privateSource.provider) ? "outlook" : "link" : entry.feed?.kind ?? "own";
const kindOf = (entry: CalendarEntry): Kind => entry.time.allDay ? "day" : sourceOf(entry);
const hues = titleHues(), hueOf = hues.of;

/** When an entry begins, as it reads under one day, and in words how it goes on. */
function timeOn(entry: CalendarEntry, day: string, now: number, locale: string): { main: string; more?: string } {
  const { time } = entry, { from, to } = coveredDays(time), today = dayOf(now);
  if (time.allDay || fillsDay(time, day)) return { main: t("全天"), more: from === to ? undefined : t("第 {0} 天，共 {1} 天", daysFrom(from, day) + 1, daysFrom(from, to) + 1) };
  if (from !== to && day === to) return { main: timeOf(time.to), more: t("结束") };
  const until = from === to ? timeOf(time.to) : `${nearDay(to, today) ?? dateText(to, locale, { month: "short", day: "numeric" })} ${timeOf(time.to)}`, wait = Math.ceil((time.from - now) / 60_000), left = Math.ceil((time.to - now) / 60_000);
  return { main: timeOf(time.from), more: day !== today || left <= 0 || time.to <= time.from ? time.to > time.from ? t("到 {0}", until) : undefined
    : wait > 60 ? t("到 {0}", until) : wait > 0 ? t("{0} 分钟后开始，到 {1}", wait, until) : left <= 120 ? t("进行中，还剩 {0} 分钟", left) : t("进行中，到 {0}", until) };
}
const daysFrom = (from: string, to: string) => Math.round((Date.parse(to) - Date.parse(from)) / 86_400_000);

function Month({ day, today, entries, browse, choose, add }: { day: string; today: string; entries: readonly CalendarEntry[]; browse: (day: string) => void; choose: (day: string) => void; /** On the chosen day: a first click on a neighbouring month has already turned the page. */ add: () => void }) {
  const locale = useLocale(), month = monthOf(day), firstDay = firstWeekday(navigator.language, locale === "zh" ? 1 : 0);
  const days = useMemo(() => monthGrid(month, firstDay), [month, firstDay]);
  const marks = useMemo(() => marksOf(days, entries, hueOf), [days, entries]);
  const grid = useRef<HTMLDivElement>(null), follow = useRef(false), sheet = useRef<HTMLDivElement>(null), turned = useRef(month), chosen = days.indexOf(day);
  // Another month comes in from the side it lies on.
  useLayoutEffect(() => {
    const before = turned.current;
    turned.current = month;
    if (before === month || matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    sheet.current?.animate([{ transform: `translateX(${month > before ? 22 : -22}px)`, opacity: .2 }, { transform: "none", opacity: 1 }], { duration: 220, easing: "cubic-bezier(.16,1,.3,1)" });
  }, [month]);
  useLayoutEffect(() => {
    if (!follow.current) return;
    follow.current = false;
    grid.current?.querySelector<HTMLButtonElement>('button[tabindex="0"]')?.focus({ preventScroll: true });
  }, [day]);
  const onKeyDown = (event: ReactKeyboardEvent) => {
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const column = days.indexOf(day) % 7;
    const next = event.key === "ArrowLeft" ? addDays(day, -1) : event.key === "ArrowRight" ? addDays(day, 1) : event.key === "ArrowUp" ? addDays(day, -7) : event.key === "ArrowDown" ? addDays(day, 7)
      : event.key === "Home" ? addDays(day, -column) : event.key === "End" ? addDays(day, 6 - column)
        : event.key === "PageUp" ? sameDateIn(day, addMonths(month, -1)) : event.key === "PageDown" ? sameDateIn(day, addMonths(month, 1)) : undefined;
    if (!next) return;
    event.preventDefault();
    follow.current = next !== day;
    browse(next);
  };
  return <div className="calendar-month" role="grid" aria-label={dateText(day, locale, { year: "numeric", month: "long" })} ref={grid} onKeyDown={onKeyDown}>
    <div className="calendar-weekdays" role="row">{days.slice(0, 7).map(date => <span key={date} role="columnheader" aria-label={dateText(date, locale, { weekday: "long" })}>{dateText(date, locale, { weekday: locale === "zh" ? "narrow" : "short" })}</span>)}</div>
    <div className="calendar-weeks" role="rowgroup" ref={sheet}><i className="calendar-ring" aria-hidden="true" style={{ "--column": chosen % 7, "--row": Math.floor(chosen / 7) } as CSSProperties}/>
    {[0, 7, 14, 21, 28, 35].map(first => <div key={first} className="calendar-week" role="row">{days.slice(first, first + 7).map((date, column) => {
      const { count, kinds } = marks[first + column]!;
      return <div key={column} role="gridcell" aria-selected={date === day} className="calendar-cell">
        <button type="button" className={`calendar-day${monthOf(date) === month ? "" : " is-outside"}`} tabIndex={date === day ? 0 : -1}
          aria-current={date === today ? "date" : undefined} aria-label={`${dateText(date, locale, { month: "long", day: "numeric", weekday: "long" })}${count ? t("，{0} 项日程", count) : ""}`}
          onClick={event => { if (event.detail < 2) choose(date); }} onDoubleClick={add}>
          <span className={`calendar-number${count ? " is-marked" : ""}`}>{Number(date.slice(8))}</span>
          {count > 0 && <span className="calendar-dots" aria-hidden="true">{kinds.slice(0, 3).map(hue => <i key={hue} className={`is-${hue}`}/>)}</span>}
        </button>
      </div>;
    })}</div>)}</div>
  </div>;
}

/** One line under the title: where it is, or how its notes begin. Rules that only separate say nothing. */
const detailOf = ({ place, notes }: CalendarEntry) => place || notes.split("\n").find(line => /[\p{L}\p{N}]/u.test(line))?.trim();
function SourceMark({ entry, size = 15 }: { entry: CalendarEntry; size?: number }) {
  if (entry.privateSource) return <span className="paper-logo is-small" role="img" aria-label={entry.privateSource.name} title={entry.privateSource.name}>
    {sourceOf(entry) === "google" ? <GoogleMark size={size}/> : <FeedMark kind={sourceOf(entry) === "outlook" ? "outlook" : "link"} size={size}/>}</span>;
  if (entry.google) return <span className="paper-logo is-small" role="img" aria-label="Google" title={t("来自 Google 日历")}><GoogleMark size={size}/></span>;
  return entry.feed ? <span className="paper-logo is-small" role="img" aria-label={feedName(entry.feed)} title={t("来自 {0}", feedName(entry.feed))}><FeedMark kind={entry.feed.kind} size={size}/></span> : null;
}
/** What stands in place of the month, and where its way back leads. */
type PageView = "connect" | "calendars" | "link";
type OpenPage = { view: PageView; from?: PageView; reconnect?: Account };
type Rows = { now: number; open: (entry: CalendarEntry) => void; /** Was saved a moment ago. */ fresh?: string };
/** An entry as a line of its own, or as a block between the hours it takes. */
function EntryRow({ entry, day, now, open, fresh, block, first = 0 }: Rows & { entry: CalendarEntry; day: string; block?: HourBlock<CalendarEntry>; /** The hour the grid begins with. */ first?: number }) {
  const { main, more } = timeOn(entry, day, now, useLocale()), detail = detailOf(entry);
  return <li className={`calendar-row is-${hueOf(entry)}${block ? ` is-block${block.to - block.from < .95 ? " is-short" : block.to - block.from > 1.4 ? " is-tall" : ""}${block.columns > 1 ? " is-narrow" : ""}` : ""}${isOver(entry.time, now) ? " is-over" : ""}${fresh === entry.id ? " is-fresh" : ""}`}
    style={block && { "--at": block.from - first, "--long": block.to - block.from, "--column": block.column, "--columns": block.columns } as CSSProperties}>
    <button type="button" className="calendar-entry" data-entry={entry.id} title={block && block.columns > 1 ? titleOf(entry) : undefined} onClick={() => open(entry)}>
      <span className="calendar-entry-time">{main}</span>
      <span className="calendar-entry-text"><strong>{titleOf(entry)}</strong>{(more || detail) && <small>{more && <span>{more}</span>}{detail && <span className="calendar-entry-detail">{detail}</span>}</small>}</span>
      <SourceMark entry={entry} size={12}/>
    </button></li>;
}

function Day({ day, today, now, entries, open, fresh, add }: Rows & { day: string; today: string; entries: readonly CalendarEntry[]; add: () => void }) {
  const list = useMemo(() => eventsOn(entries, day), [entries, day]);
  if (!list.length) return <Empty title={day === today ? t("今天没有安排") : t("这天没有安排")} add={add}/>;
  const whole = list.filter(entry => fillsDay(entry.time, day)), grid = hourGrid(list, day, now), row = { day, now, open, fresh };
  const nowAt = grid?.now === undefined ? -1 : grid.blocks.filter(block => block.from <= grid.now!).length;
  const present = grid?.now !== undefined && <li key="now" className="calendar-now" style={{ "--at": grid.now - grid.first } as CSSProperties}><span aria-hidden="true">{timeOf(now)}</span><span className="calendar-said">{t("现在 {0}", timeOf(now))}</span></li>;
  return <div className="calendar-agenda">
    {whole.length > 0 && <ul className="calendar-rows">{whole.map(entry => <EntryRow key={entry.id} entry={entry} {...row}/>)}</ul>}
    {grid && <div className="calendar-hours" style={{ "--hours": grid.last - grid.first } as CSSProperties}>
      {Array.from({ length: grid.last - grid.first + 1 }, (_, index) => { const hour = grid.first + index; return <i key={hour} aria-hidden="true" style={{ "--at": index } as CSSProperties}>
        {/* The present moment takes the place of the hour beside it. */}
        {(grid.now === undefined || Math.abs(grid.now - hour) > .36) && <b>{`${String(hour).padStart(2, "0")}:00`}</b>}</i>; })}
      <ul>{grid.blocks.map((block, index) => <Fragment key={block.event.id}>{index === nowAt && present}<EntryRow entry={block.event} block={block} first={grid.first} {...row}/></Fragment>)}{nowAt === grid.blocks.length && present}</ul>
    </div>}
  </div>;
}
function Empty({ title, add }: { title: string; add?: () => void }) {
  return <div className="calendar-empty paper-sheet is-paper"><img src={nap} alt="" draggable={false}/><h3>{title}</h3>{add && <><p>{t("想到什么，点一下就能记下来。")}</p>
    <button type="button" className="paper-button is-own" onClick={add}><Plus size={18} strokeWidth={2.6} aria-hidden="true"/>{t("新建日程")}</button></>}</div>;
}

function Upcoming({ today, now, entries, open, fresh }: Rows & { today: string; entries: readonly CalendarEntry[] }) {
  const locale = useLocale(), days = useMemo(() => upcoming(entries, now, UPCOMING_DAYS), [entries, now]);
  if (!days.length) return <Empty title={t("接下来 {0} 天没有安排", UPCOMING_DAYS)}/>;
  return <ol className="calendar-days">{days.map(({ day, events }) => { const near = nearDay(day, today); return <li key={day}>
    <h4><strong>{near ?? dateText(day, locale, { month: "short", day: "numeric" })}</strong><span>{near ? dateText(day, locale, { month: "short", day: "numeric", weekday: "short" }) : dateText(day, locale, { weekday: "short", ...(day.slice(0, 4) === today.slice(0, 4) ? {} : { year: "numeric" }) })}</span></h4>
    <ul className="calendar-rows">{events.map(entry => <EntryRow key={entry.id} entry={entry} day={day} now={now} open={open} fresh={fresh}/>)}</ul>
  </li>; })}</ol>;
}

function Reading({ entry }: { entry: CalendarEntry }) {
  return <div className="calendar-reading">
    {entry.privateSource && <p>{entry.privateSource.name}</p>}
    {entry.place && <p><MapPin size={16} aria-hidden="true"/><span>{entry.place}</span></p>}
    {entry.repeats && <p><Repeat size={16} aria-hidden="true"/><span>{t("重复日程")}</span></p>}
    {entry.notes.trim() && <p className="is-notes">{entry.notes.trim()}</p>}
    {entry.google && <a className="paper-button is-google" href={entry.google.link} target="_blank" rel="noopener noreferrer">{t("在 Google 日历中打开")}<ArrowUpRight size={16} aria-hidden="true"/></a>}
    {entry.feed?.kind === "outlook" && <a className="paper-button is-outlook" href={outlookAddress(entry.feed.host)} target="_blank" rel="noopener noreferrer">{t("打开 Outlook")}<ArrowUpRight size={16} aria-hidden="true"/></a>}
    <small>{entry.privateSource?.provider === "file" ? t("只导入一次，保留本机只读副本，不会自动更新。") : entry.google ? t("有其他参与者或由 Google 生成的日程，请在 Google 日历里修改。") : entry.feed?.kind === "outlook" ? t("请在 Outlook 里修改，稍后这里会更新。") : t("请在原来的日历里修改，稍后这里会更新。")}</small>
  </div>;
}
/** The time of an entry in one line. */
function When({ entry }: { entry: CalendarEntry }) {
  const locale = useLocale(), { from, to } = coveredDays(entry.time), one = from === to;
  const clock = (moment: number | string) => typeof moment === "number" ? ` ${timeOf(moment)}` : "";
  return <p>{one && entry.time.allDay ? `${longDate(from, locale)} · ${t("全天")}` : one ? `${longDate(from, locale)} ${timeOf(entry.time.from as number)} – ${timeOf(entry.time.to as number)}` : `${longDate(from, locale)}${clock(entry.time.from)} – ${longDate(to, locale)}${clock(entry.time.to)}`}</p>;
}

function Editor({ draft, google, names, change, close, saved }: {
  draft: CalendarDraft; google?: CalendarHost; names: string; change: (draft: CalendarDraft) => void; close: () => void;
  /** Goes to the day of what was saved. */
  saved: (day: string) => void;
}) {
  useLocale();
  const title = useRef<HTMLInputElement>(null), form = useRef<HTMLFormElement>(null), bin = useRef<HTMLButtonElement>(null), asked = useRef(false);
  const [busy, setBusy] = useState(false), [error, setError] = useState<string>(), [removing, setRemoving] = useState(false), [checked, setChecked] = useState(false);
  const alive = useRef(true);
  const { fields, entry } = draft, repeats = !!entry?.repeats, problem = draftProblem(fields);
  useEffect(() => { alive.current = true; (entry ? form : title).current?.focus({ preventScroll: true }); return () => { alive.current = false; }; }, []);
  // Under a month in a low window the form, or the question at its end, would open out of sight.
  useEffect(() => { form.current?.scrollIntoView({ block: "nearest" }); }, []);
  useLayoutEffect(() => {
    if (removing) form.current?.querySelector(".paper-confirm")?.scrollIntoView({ block: "nearest" });
    else if (asked.current && !form.current?.contains(document.activeElement)) bin.current?.focus({ preventScroll: true });
    asked.current = removing;
  }, [removing]);
  const set = (values: Partial<DraftFields>) => { setError(undefined); change({ ...draft, fields: changeDraft(fields, values) }); };
  const run = async (work: () => Promise<void>, done: () => void) => {
    if (busy) return;
    setBusy(true); setError(undefined);
    // It also ends when the person looks at another tab meanwhile.
    try { await work(); done(); }
    catch (reason) {
      let code = errorCode(reason);
      if (code === "google_event_changed" && entry?.google && google) {
        // The form takes over what is in Google now, so that saving again changes only what the person changed.
        try { const event = await readGoogleEvent(google.connection, entry.google.id); change(rebaseDraft(draft, googleEntry(event))); }
        catch (again) { code = errorCode(again); }
      }
      if (alive.current) { setError(code); setRemoving(false); }
    } finally { if (alive.current) setBusy(false); }
  };
  const save = () => {
    if (entry && isReadOnly(entry)) return;
    setChecked(true);
    const time = draftTime(fields);
    if (problem || !time || tooLong(fields, draft.opened)) return;
    const day = coveredDays(time).from, plain = { title: fields.title.trim(), notes: fields.notes, time };
    if (!draft.google) {
      if (!entry && liveCalendarEvents(readCalendar()).length >= CALENDAR_EVENTS_LIMIT) { setError("calendar_limit"); return; }
      const now = entry && liveCalendarEvents(readCalendar()).find(event => event.id === entry.id), changes = draftChanges(draft);
      // Only the person's own changes, on top of what another device may have saved. Deleted there meanwhile, it becomes a new entry.
      if (now) { if (changes) saveCalendarEvent({ ...now, ...changes }); }
      else saveCalendarEvent({ id: entry ? newDraft(day, 0, false).id : draft.id, ...plain });
      saved(day);
      return;
    }
    if (!google) { setError("google_sign_in_required"); return; }
    const { connection } = google, timeZone = deviceTimeZone();
    if (!entry) { void run(() => createGoogleEvent(connection, { id: draft.id, ...plain, timeZone }), () => saved(day)); return; }
    const changes = draftChanges(draft);
    if (!changes) { close(); return; }
    void run(() => updateGoogleEvent(connection, { id: entry.google!.id, etag: entry.google!.etag, timeZone, ...changes }), () => saved(day));
  };
  const remove = () => {
    if (!entry || isReadOnly(entry)) return;
    if (!entry.google) { removeCalendarEvent(entry.id); close(); return; }
    if (!google) { setError("google_sign_in_required"); return; }
    void run(() => removeGoogleEvent(google.connection, { id: entry.google!.id, etag: entry.google!.etag }), close);
  };
  const shown = problem === "order" || checked && problem ? problem === "title" ? t("请填写标题") : problem === "time" ? t("请填写日期和时间") : t("结束早于开始") : undefined;
  const readOnly = !!entry && isReadOnly(entry);
  return <form ref={form} tabIndex={-1} className="calendar-editor" aria-label={entry ? t("日程详情") : t("新建日程")} aria-busy={busy} noValidate onSubmit={event => { event.preventDefault(); save(); }}
    onKeyDown={event => {
      if (event.nativeEvent.isComposing) return;
      if (event.key === "Escape") { event.preventDefault(); if (removing) setRemoving(false); else if (!busy) close(); }
      else if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && !readOnly) { event.preventDefault(); save(); }
    }}>
    <div className={`paper-sheet calendar-editor-head is-${readOnly ? kindOf(entry!) : draft.google ? "google" : "own"}`}>
      <header><button type="button" className="paper-back" aria-label={t("返回日历")} title={t("返回日历")} disabled={busy} onClick={close}><ArrowLeft size={18}/></button><span>{entry ? readOnly ? t("日程详情") : t("编辑日程") : t("新建日程")}</span>{entry && <SourceMark entry={entry}/>}</header>
      {readOnly ? <><h3>{titleOf(entry!)}</h3><When entry={entry!}/></>
        : <input ref={title} className="calendar-title" aria-label={t("标题")} placeholder={t("要做什么？")} disabled={busy} value={fields.title} maxLength={Math.max(CALENDAR_TITLE_LIMIT, draft.opened.title.length)} aria-invalid={checked && problem === "title" || undefined} onChange={event => set({ title: event.target.value })}/>}
    </div>
    <div className="paper-sheet is-paper calendar-editor-body">
      {readOnly ? <Reading entry={entry!}/> : <fieldset disabled={busy}>
        <label className="calendar-all-day"><span>{t("全天")}</span><span className="paper-switch"><input type="checkbox" role="switch" checked={fields.allDay} onChange={event => set({ allDay: event.target.checked })}/><i aria-hidden="true"/></span></label>
        <div className="calendar-time-row"><span>{t("开始")}</span><input type="date" max="9999-12-31" aria-label={t("开始日期")} value={fields.fromDay} onChange={event => set({ fromDay: event.target.value })}/>{!fields.allDay && <input type="time" aria-label={t("开始时间")} value={fields.fromTime} onChange={event => set({ fromTime: event.target.value })}/>}</div>
        <div className="calendar-time-row"><span>{t("结束")}</span><input type="date" max="9999-12-31" aria-label={t("结束日期")} value={fields.toDay} aria-invalid={problem === "order" || undefined} onChange={event => set({ toDay: event.target.value })}/>{!fields.allDay && <input type="time" aria-label={t("结束时间")} value={fields.toTime} aria-invalid={problem === "order" || undefined} onChange={event => set({ toTime: event.target.value })}/>}</div>
        {repeats && <p className="calendar-fact"><Repeat size={16} aria-hidden="true"/>{t("重复日程，修改只影响这一次")}</p>}
        {entry?.place && <p className="calendar-fact"><MapPin size={16} aria-hidden="true"/>{entry.place}</p>}
        <textarea rows={3} aria-label={t("备注")} placeholder={t("备注")} value={fields.notes} maxLength={Math.max(CALENDAR_NOTES_LIMIT, draft.opened.notes.length)} onChange={event => set({ notes: event.target.value })}/>
        {!entry && google && <div className="calendar-target" role="group" aria-label={t("保存到")}>
          <button type="button" className="is-google" aria-pressed={draft.google} onClick={() => change({ ...draft, google: true })}><span className="paper-logo is-small"><GoogleMark size={15}/></span>Google</button>
          <button type="button" className="is-own" aria-pressed={!draft.google} onClick={() => change({ ...draft, google: false })}>TaroBird</button>
        </div>}
        {!draft.google && <p className="paper-note">{t("存在「{0}」上", names)}</p>}
      </fieldset>}
      {(shown || error) && <p className="paper-alert" role="alert">{error === "calendar_limit" ? t("日程已达 {0} 条上限，请先删除一些。", CALENDAR_EVENTS_LIMIT) : error ? googleErrorText(error) : shown}</p>}
      {!readOnly && (removing ? <div className="paper-confirm" role="group" aria-label={t("删除这条日程？")}><p>{repeats ? t("只删除这一次？其余重复日程会保留。") : t("删除这条日程？")}</p>
        <div><button type="button" autoFocus disabled={busy} onClick={() => setRemoving(false)}>{t("取消")}</button><button type="button" className="is-danger" disabled={busy} onClick={remove}>{busy ? t("正在删除…") : t("删除")}</button></div></div>
        : <footer>{entry && <button ref={bin} type="button" className="paper-button is-plain is-bin" aria-label={t("删除日程")} title={t("删除日程")} disabled={busy} onClick={() => setRemoving(true)}><Trash2 size={18}/></button>}
          <button type="button" className="paper-button is-plain" disabled={busy} onClick={close}>{t("取消")}</button><button type="submit" className="paper-button is-ink" disabled={busy}>{busy ? t("正在保存…") : t("保存")}</button></footer>)}
    </div>
  </form>;
}

/** Says what is wrong with Google and offers the one step that helps. */
function Failure({ code, manage, again }: { code: string; manage: () => void; again: () => void }) {
  useLocale();
  const signIn = googleSignInEnded(code);
  return <p className="paper-sheet is-alert" role="alert">{signIn && !GOOGLE_CALENDAR_LOGIN ? t("Google 登录已失效，暂时无法重新连接日历。") : googleErrorText(code)} <button type="button" onClick={signIn ? manage : again}>{signIn ? t("查看连接") : t("重试")}</button></p>;
}

/** The two things to do from anywhere in the agenda: see which calendars are shown together, and write something down.
 * Until a calendar is connected the first one says so in words. */
function Dock({ google, feeds, manage, button, connected, offered, reachable, add }: { connected: boolean; offered: boolean; reachable: boolean; google?: CalendarHost; feeds: readonly FollowedCalendar[]; manage: () => void; button: Ref<HTMLButtonElement>; /** Not where the empty day already offers it. */ add?: () => void }) {
  useLocale();
  const showGoogle = google || (offered && !connected);
  const showLink = feeds.some(feed => feed.kind === "link") || (!offered && !connected);
  const marks = [...showGoogle ? [<GoogleMark key="google" size={17}/>] : [], ...feeds.some(feed => feed.kind === "outlook") ? [<OutlookMark key="outlook" size={18}/>] : [], ...showLink ? [<FeedMark key="link" kind="link" size={16}/>] : []];
  const label = connected ? t("我的日历") : offered ? t("添加日历账户") : t("订阅日历链接");
  return <footer className="calendar-dock">
    <button ref={button} type="button" className="calendar-sources" aria-label={label} title={connected ? label : undefined} onClick={manage} disabled={!connected && !offered && !reachable}><span className="calendar-source-marks" aria-hidden="true">{marks.length ? marks : <CalendarDays size={18}/>}</span>{!connected && <span>{label}</span>}</button>
    {add && <button type="button" className="calendar-add" aria-label={t("新建日程")} title={t("新建日程")} onClick={add}><Plus size={21} strokeWidth={2.6}/></button>}
  </footer>;
}

/** The owner's calendar in the workspace rail: a month, what is on one day or coming up, and a form in place. */
type CalendarProps = { hosts: readonly CalendarHost[]; current: HubConnection; refresh: number };
export function WorkspaceCalendar(props: CalendarProps) {
  const { current, hosts } = props;
  const scope = useSyncExternalStore(current.subscribe.bind(current), () => JSON.stringify([
    current.identity.hubPublicKey, current.identity.deviceId, current.state.user?.id, current.sessionEpoch, current.calendarAvailable,
    hosts.find(host => host.connection === current)?.local,
  ]));
  return <ScopedCalendar {...props} key={scope}/>;
}
function ScopedCalendar({ hosts, current, refresh }: CalendarProps) {
  const selected = useMemo(() => hosts.filter(host => host.connection === current), [hosts, current]);
  const account = selected[0] ?? { id: "", name: t("当前主机"), connection: current, local: false };
  const [external, setExternal] = useState<CalendarDraft>();
  const locale = useLocale(), now = useNow(), today = dayOf(now);
  const { day, list, draft: ownDraft } = useSyncExternalStore(subscribeView, readView), month = monthOf(day);
  useEffect(() => {
    greetView();
    const back = () => { if (!document.hidden) greetView(); };
    document.addEventListener("visibilitychange", back);
    return () => document.removeEventListener("visibilitychange", back);
  }, []);
  const records = useSyncExternalStore(subscribeCalendarRecords, readCalendar, readCalendar);
  const sync = useRef<CalendarSync>(undefined);
  useEffect(() => { const running = sync.current = new CalendarSync(hosts.map(host => host.connection)); return () => running.close(); }, [hosts]);
  const google = useGoogleHost(selected);
  // A day more on each side, because Google counts whole days in the calendar's own time zone.
  const range = useMemo(() => { const days = monthGrid(month, 0); return { from: startOfDay(addDays(days[0]!, -2)), to: startOfDay(addDays(days.at(-1)!, 3)) }; }, [month]);
  const monthEvents = useGoogleEvents(google, range.from, range.to);
  const nextEvents = useGoogleEvents(list === "next" ? google : undefined, startOfDay(addDays(today, -1)), startOfDay(addDays(today, UPCOMING_DAYS + 1)));
  useFeedScope(current);
  const monthFeeds = useFeedEvents(selected, range.from, range.to);
  const nextFeeds = useFeedEvents(list === "next" ? selected : NO_HOSTS, startOfDay(addDays(today, -1)), startOfDay(addDays(today, UPCOMING_DAYS + 1)));
  const accounts = useCalendarAccounts(selected[0], list === "next" ? startOfDay(addDays(today, -1)) : range.from,
    list === "next" ? startOfDay(addDays(today, UPCOMING_DAYS + 1)) : range.to, refresh);
  const externalEntry = external?.entry;
  const expired = externalEntry?.privateSource ? !accounts.events.some(item => item.id === externalEntry.id)
    : external?.google ? !google : externalEntry?.feed ? !monthFeeds.feeds.some(item => item.id === externalEntry.feed?.id) : false;
  const draft = expired ? ownDraft : external ?? ownDraft;
  useLayoutEffect(() => { if (expired) setExternal(undefined); }, [expired]);
  const { feeds } = monthFeeds, hidden = useHiddenCalendars(), googleShown = google && !hidden.has("google");
  const own = useMemo((): CalendarEntry[] => hidden.has("own") ? [] : liveCalendarEvents(records), [records, hidden]);
  const merge = (events: typeof monthEvents.events, followed: typeof monthFeeds.events): CalendarEntry[] => [...own, ...accounts.events, ...googleShown ? events.map(googleEntry) : [], ...followed.filter(({ feed }) => !hidden.has(feed.id)).map(feedEntry)];
  const monthEntries = useMemo(() => { const all = merge(monthEvents.events, monthFeeds.events); hues.meet(all); return all; }, [own, accounts.events, googleShown, hidden, monthEvents.events, monthFeeds.events]);
  const nextEntries = useMemo(() => merge(nextEvents.events, nextFeeds.events), [own, accounts.events, googleShown, hidden, nextEvents.events, nextFeeds.events]);
  const late = feeds.find(feed => feed.error && !hidden.has(feed.id));
  const shown = list === "next" ? nextEvents : monthEvents;
  const refreshed = useRef(refresh);
  useEffect(() => {
    if (refreshed.current === refresh) return;
    refreshed.current = refresh;
    sync.current?.refresh(); for (const read of [monthEvents, nextEvents, monthFeeds, nextFeeds]) void read.reload(true);
  }, [refresh, monthEvents, nextEvents, monthFeeds, nextFeeds]);

  const root = useRef<HTMLDivElement>(null), /** How far the agenda was scrolled before the form took its place. */ place = useRef(0), sources = useRef<HTMLButtonElement>(null), back = useRef<string>(undefined), written = useRef(!!draft);
  const [page, setPage] = useState<OpenPage>(), [fresh, setFresh] = useState<string>();
  useEffect(() => { if (!fresh) return; const timer = setTimeout(() => setFresh(undefined), FRESH_MS); return () => clearTimeout(timer); }, [fresh]);
  // Until something is connected or written, the calendar opens with the ways to bring one in.
  const { status, available, error: unread } = useGoogleAccount(account.connection), welcomed = useCalendarWelcomed();
  const connected = !!google || feeds.length > 0 || accounts.accounts.length > 0, begun = connected || !!draft || liveCalendarEvents(records).length > 0;
  useEffect(() => { if (begun) welcomeCalendar(); }, [begun]);
  const offered = googleCalendarOffered(account.connection, { status, available });
  // The calendar only opens with that page where signing in can work.
  const ready = offered && (!status || status.configured && status.error !== "google_keychain_unavailable");
  const asking = ready && !welcomed && !begun, view = page?.view ?? (asking ? "connect" : undefined), settled = !available || !!status || !!unread;
  // Signed in on Google's page: the calendar itself is the answer.
  const hadGoogle = useRef(!!google);
  useEffect(() => {
    if (google && !hadGoogle.current && page?.view === "connect") setPage(undefined);
    hadGoogle.current = !!google;
  }, [google, page]);
  const leavePage = () => { accounts.clear(); welcomeCalendar(); setPage(undefined); };
  const browse = (next: string) => changeView(old => ({ ...old, day: next, list: "day" }));
  /** With a form open, a day in the month is the day of that entry. One that was only looked at makes way. */
  const choose = (next: string) => {
    setExternal(form => form && (!form.entry || !isReadOnly(form.entry) && draftChanges(form)) ? moveDraft(form, next) : undefined);
    changeView(old => {
      const { draft: form } = old, kept = form && (!form.entry || !isReadOnly(form.entry) && draftChanges(form)) ? moveDraft(form, next) : undefined;
      return { day: next, list: "day", draft: kept };
    });
  };
  const scroller = () => root.current?.closest(".workspace-body");
  const setDraft = (next?: CalendarDraft, date?: string) => {
    const scoped = next?.google || next?.entry?.privateSource || next?.entry?.feed;
    setExternal(scoped ? next : undefined);
    changeView(old => ({ ...old, day: date ?? old.day, draft: scoped ? undefined : next }));
  };
  const add = (date = day) => {
    if (draft) return;
    back.current = undefined; place.current = scroller()?.scrollTop ?? 0;
    setDraft(newDraft(date, Date.now(), !!google), date);
  };
  const openEntry = (entry: CalendarEntry) => {
    back.current = entry.id; place.current = scroller()?.scrollTop ?? 0;
    setDraft(editDraft(entry));
  };
  const liveDraft = useRef<string>(undefined);
  useLayoutEffect(() => { liveDraft.current = draft?.id; return () => { liveDraft.current = undefined; }; }, [draft]);
  const leave = (id: string, date?: string) => { if (liveDraft.current === id) setDraft(undefined, date); };
  // The keyboard goes on where the form or the page was opened from.
  const paged = useRef(false);
  useLayoutEffect(() => {
    const left = paged.current && !view;
    paged.current = !!view;
    if (left) scroller()?.scrollTo({ top: 0 });
    if (left && document.activeElement === document.body) sources.current?.focus({ preventScroll: true });
  }, [view]);
  useLayoutEffect(() => {
    const closed = written.current && !draft, node = root.current, id = back.current;
    written.current = !!draft;
    if (!closed || !node) return;
    // Back to where the person was, or to what was just written if that is further down.
    scroller()?.scrollTo({ top: place.current });
    if (id !== undefined) node.querySelector(`[data-entry="${CSS.escape(id)}"]`)?.scrollIntoView({ block: "nearest" });
    if ( document.activeElement !== document.body && !node.contains(document.activeElement)) return;
    back.current = undefined;
    const from = id === undefined ? null : node.querySelector<HTMLButtonElement>(`[data-entry="${CSS.escape(id)}"]`);
    if (!node.contains(document.activeElement)) (from ?? node.querySelector<HTMLButtonElement>(".calendar-add, .calendar-empty button"))?.focus({ preventScroll: true });
  }, [draft]);
  const names = formatList(hosts.map(host => host.name)), reachable = hosts.some(host => host.connection.calendarAvailable);

  const manage = () => { accounts.clear(); setPage({ view: "calendars" }); };
  if (view) return <div className="workspace-calendar paper" ref={root}>
    {view === "calendars" ? <MyCalendarsPage account={account} ended={GOOGLE_CALENDAR_LOGIN ? [monthEvents.error, nextEvents.error].find(googleSignInEnded) : undefined} feeds={feeds} names={names}
      add={() => { accounts.clear(); setPage({ view: offered ? "connect" : "link", from: "calendars" }); }} close={leavePage}>
        <AccountList state={accounts} reconnect={item => { accounts.clear(); setPage({ view: "connect", from: "calendars", reconnect: item }); }}/>
      </MyCalendarsPage>
      : view === "link" ? <FollowPage account={account} back={offered ? () => setPage(page?.from ? { view: "connect", from: page.from } : asking ? undefined : { view: "connect" }) : page?.from ? manage : leavePage} added={manage}/>
      : page?.reconnect ? <ReconnectCalendar account={account} state={accounts} reconnect={page.reconnect} done={manage} close={manage}/>
      : asking && !settled ? <div className="calendar-page is-waiting" aria-busy="true"/> :
        <ConnectPage account={account} first={!page} follow={() => setPage({ view: "link", from: page?.from })} close={page?.from ? manage : leavePage}/>}
  </div>;
  return <div className="workspace-calendar paper" ref={root}>
    <section className="calendar-side" aria-label={t("月历")}>
      <header className="calendar-hero"><strong aria-hidden="true">{Number(day.slice(8))}</strong><span>{[dateText(day, locale, { month: "short" }), dateText(day, locale, { weekday: "long" })].join(" · ")}</span>
        {!draft && <div className="calendar-choice" role="group" aria-label={t("日程范围")}>
          <button type="button" aria-pressed={list === "day"} onClick={() => changeView(old => ({ ...old, list: "day" }))}>{t("当天")}</button>
          <button type="button" aria-pressed={list === "next"} onClick={() => changeView(old => ({ ...old, list: "next" }))}>{t("接下来")}</button>
        </div>}
      </header>
      <div className="calendar-sheet paper-sheet is-paper">
        <header className="calendar-bar">
          <h3>{new Intl.DateTimeFormat(localeIntlTag(locale), { year: "numeric", month: "long" }).format(at(day))}</h3>
          <button type="button" aria-label={t("上个月")} title={t("上个月")} onClick={() => browse(sameDateIn(day, addMonths(month, -1)))}><ChevronLeft size={18} strokeWidth={2.4}/></button>
          <button type="button" className="calendar-today" disabled={day === today && list === "day"} onClick={() => browse(today)}>{t("今天")}</button>
          <button type="button" aria-label={t("下个月")} title={t("下个月")} onClick={() => browse(sameDateIn(day, addMonths(month, 1)))}><ChevronRight size={18} strokeWidth={2.4}/></button>
        </header>
        <Month day={day} today={today} entries={monthEntries} browse={browse} choose={choose} add={() => add()}/>
      </div>
    </section>
    <section className="calendar-main" aria-label={t("日程")}>
      {draft ? <Editor key={draft.id} draft={draft} google={google} names={names} change={next => { if (liveDraft.current === next.id) setDraft(next); }} close={() => leave(draft.id)} saved={date => {
        back.current = draft.google && !draft.entry ? `google:${draft.id}` : draft.id;
        // What was just written must not stay out of sight.
        showCalendar(draft.google ? "google" : "own", true); setFresh(back.current); leave(draft.id, date);
      }}/> : <>
        {(accounts.warning || accounts.issues.length > 0 || accounts.error) && <p className="paper-sheet is-alert" role="alert">
          {accounts.error || calendarProblem(accounts.warning ?? accounts.issues[0]?.code)} <button type="button" onClick={manage}>{t("查看连接")}</button></p>}
        {googleShown && shown.error && <Failure code={shown.error} manage={() => setPage({ view: "calendars" })} again={() => { void shown.reload(); }}/>}
        {late && <p className="paper-sheet is-alert" role="alert"><strong>{feedName(late)}</strong> {feedErrorText(late.error)} <button type="button" onClick={() => setPage({ view: "calendars" })}>{t("查看")}</button></p>}
        {googleShown && shown.truncated && <p className="paper-sheet is-hint">{t("Google 日程太多，这里只显示较早的一部分。")}</p>}
        {(list === "next" ? nextFeeds : monthFeeds).truncated && <p className="paper-sheet is-hint">{t("添加的日历日程太多，这里只显示一部分。")}</p>}
        <div className="calendar-list" key={list === "day" ? day : list} aria-busy={shown.loading || (list === "next" ? nextFeeds : monthFeeds).loading}>
          {list === "day" ? <Day day={day} today={today} now={now} entries={monthEntries} open={openEntry} fresh={fresh} add={() => add()}/> : <Upcoming today={today} now={now} entries={nextEntries} open={openEntry} fresh={fresh}/>}
        </div>
        {!reachable && <p className="calendar-note" role="status">{t("已保存在这台设备，连上主机后同步。")}</p>}
        <Dock connected={connected} offered={offered} reachable={reachable} google={google} feeds={feeds} manage={() => setPage({ view: connected ? "calendars" : offered ? "connect" : "link" })} button={sources}
          add={list === "next" || monthEntries.some(entry => covers(entry.time, day)) ? () => add() : undefined}/>
      </>}
    </section>
  </div>;
}
