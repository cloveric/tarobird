import { useCallback, useLayoutEffect, useMemo, useSyncExternalStore } from "react";
import { calendarFeedEventsSchema, calendarFeedSchema, CALENDAR_FEEDS_LIMIT, type CalendarFeed, type CalendarFeedEvent } from "../../src/client-protocol/calendar-feeds.js";
import { timeoutSignal } from "./abort-signals.js";
import { CalendarSource, useCalendarRange } from "./calendar-range.js";
import type { HubConnection } from "./connection.js";
import { errorCode } from "./google-account.js";
import type { CalendarHost } from "./google-events.js";
import { t } from "./i18n.js";

const ROUTE = "/api/calendar/feeds";
const source = new CalendarSource(`${ROUTE}/events`, calendarFeedEventsSchema, "feeds");

export function useFeedScope(connection: HubConnection): void {
  useLayoutEffect(() => () => source.clear(connection), [connection]);
}

/** A calendar the owner follows by link, and the Hosts that read it: the same link on two Hosts is one calendar. */
export type FollowedCalendar = CalendarFeed & { connections: readonly HubConnection[] };
export const feedName = (feed: CalendarFeed): string => feed.name && !/^(?:calendar|日历|行事曆|予定表|カレンダー)$/i.test(feed.name) ? feed.name : feed.kind === "outlook" ? "Outlook" : feed.host;

function useReachable(hosts: readonly CalendarHost[]): readonly HubConnection[] {
  const subscribe = useCallback((notify: () => void) => {
    const off = hosts.map(host => host.connection.subscribe(notify));
    return () => { for (const stop of off) stop(); };
  }, [hosts]);
  const reachable = useSyncExternalStore(subscribe, () => hosts.map(host => host.connection.calendarAvailable ? `1${host.connection.sessionEpoch}` : "0").join());
  return useMemo(() => hosts.filter(host => host.connection.calendarAvailable).map(host => host.connection), [hosts, reachable]);
}

export type FeedEvents = { feeds: FollowedCalendar[]; events: { event: CalendarFeedEvent; feed: FollowedCalendar }[]; truncated: boolean; loading: boolean; reload: (again?: boolean) => Promise<void> };
/** What stands in the followed calendars between two moments, from every reachable Host. */
export function useFeedEvents(hosts: readonly CalendarHost[], from: number, to: number): FeedEvents {
  const { answers, loading, reload } = useCalendarRange(source, useReachable(hosts), from, to);
  return useMemo(() => {
    const feeds = new Map<string, FollowedCalendar>(), events = new Map<string, FeedEvents["events"][number]>();
    for (const { connection, answer } of answers) {
      // A Host that could read the calendar speaks for one that could not.
      for (const feed of answer.feeds) { const known = feeds.get(feed.id); feeds.set(feed.id, { ...(known && !known.error ? known : feed), connections: [...known?.connections ?? [], connection] }); }
      for (const event of answer.events) events.set(event.id, { event, feed: feeds.get(event.feed)! });
    }
    return { feeds: [...feeds.values()], events: [...events.values()].map(({ event }) => ({ event, feed: feeds.get(event.feed)! })).filter(({ feed }) => !!feed), truncated: answers.some(({ answer }) => answer.truncated), loading, reload };
  }, [answers, loading, reload]);
}

const send = (connection: HubConnection, method: string, body: object) => connection.http(ROUTE, { method, body: JSON.stringify(body), signal: timeoutSignal(60_000) });
export async function followCalendar(connection: HubConnection, url: string, name: string): Promise<CalendarFeed> {
  const current = source.guard(connection);
  const feed = calendarFeedSchema.parse(await send(connection, "POST", { url, name }));
  current();
  source.change(connection, answer => ({ ...answer, feeds: [...answer.feeds.filter(known => known.id !== feed.id), feed] }));
  return feed;
}
export async function unfollowCalendar(feed: FollowedCalendar): Promise<void> {
  await Promise.all(feed.connections.map(async connection => {
    const current = source.guard(connection);
    await send(connection, "DELETE", { id: feed.id });
    current();
    source.change(connection, answer => ({ ...answer, feeds: answer.feeds.filter(known => known.id !== feed.id), events: answer.events.filter(event => event.feed !== feed.id) }));
  }));
}

/** Where the person changes entries of such a calendar. */
export function outlookAddress(host: string): string {
  return `https://${/(?:^|\.)(?:outlook\.live\.com|partner\.outlook\.cn)$/i.test(host) ? host : "outlook.office.com"}/calendar/`;
}

export function feedErrorText(error: unknown): string {
  switch (typeof error === "string" ? error : errorCode(error)) {
    case "calendar_link_invalid": return t("请粘贴以 https:// 或 webcal:// 开头的完整链接。");
    case "calendar_link_page": return t("这个链接打开的是网页。请复制 ICS 链接，不是 HTML 链接。");
    case "calendar_link_not_calendar": return t("这个链接里没有日历。请复制 ICS 链接。");
    case "calendar_link_gone": return t("这个链接打不开了，可能已经取消发布。请重新发布，再添加新的链接。");
    case "calendar_link_too_large": return t("这个日历太大，无法读取。");
    case "calendar_link_unreachable": return t("主机暂时连不上这个日历，请稍后重试。");
    case "calendar_link_known": return t("这个日历已经添加过了。");
    case "calendar_feeds_limit": return t("最多添加 {0} 个日历链接。", CALENDAR_FEEDS_LIMIT);
    case "network": return t("主机没有回应，请检查连接后重试。");
    default: return t("没有添加成功，请稍后重试。");
  }
}
