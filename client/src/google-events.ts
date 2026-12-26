import { useCallback, useLayoutEffect, useMemo, useRef, useSyncExternalStore } from "react";
import { googleCalendarEventSchema, googleCalendarEventsSchema, type GoogleCalendarCreate, type GoogleCalendarEvent, type GoogleCalendarRemove, type GoogleCalendarUpdate } from "../../src/client-protocol/calendar.js";
import { timeoutSignal } from "./abort-signals.js";
import { CalendarSource, useCalendarRange } from "./calendar-range.js";
import type { HubConnection } from "./connection.js";
import { googleAccount } from "./google-account.js";

/** `local`: this device is the computer the Host runs on. */
export type CalendarHost = { id: string; name: string; connection: HubConnection; local: boolean };

const ROUTE = "/api/calendar/google/events";
const google = new CalendarSource(ROUTE, googleCalendarEventsSchema, "google");

/** The same array while it names the same Hosts, so that reading does not start over with every render. */
function useSameHosts(hosts: readonly CalendarHost[]): readonly CalendarHost[] {
  const kept = useRef(hosts);
  if (hosts.length !== kept.current.length || hosts.some((host, index) => { const old = kept.current[index]!; return host.id !== old.id || host.name !== old.name || host.connection !== old.connection || host.local !== old.local; })) kept.current = hosts;
  return kept.current;
}
/** Hosts that keep this person's calendar. One that is away counts; an older one or one of somebody else does not. */
export function useCalendarHosts(hosts: readonly CalendarHost[]): readonly CalendarHost[] {
  const same = useSameHosts(hosts);
  const subscribe = useCallback((notify: () => void) => {
    const off = same.map(host => host.connection.subscribe(notify));
    return () => { for (const stop of off) stop(); };
  }, [same]);
  const offered = ({ connection }: CalendarHost) => (connection.state.user?.role ?? "owner") === "owner" && (connection.state.status !== "online" || connection.calendarAvailable);
  const ids = useSyncExternalStore(subscribe, () => JSON.stringify(same.filter(offered).map(host => host.id)));
  return useMemo(() => { const named = new Set(JSON.parse(ids) as string[]); return same.filter(host => named.has(host.id)); }, [same, ids]);
}

/** The Host that is signed in to Google Calendar; the one on this computer first. */
export function useGoogleHost(hosts: readonly CalendarHost[]): CalendarHost | undefined {
  const subscribe = useCallback((notify: () => void) => {
    const off = hosts.map(host => googleAccount(host.connection).subscribe(notify));
    return () => { for (const stop of off) stop(); };
  }, [hosts]);
  const signedIn = (host: CalendarHost) => { const account = googleAccount(host.connection); return account.available && !!account.snapshot().status?.calendar; };
  const id = useSyncExternalStore(subscribe, () => (hosts.find(host => host.local && signedIn(host)) ?? hosts.find(signedIn))?.id);
  const host = hosts.find(item => item.id === id);
  useLayoutEffect(() => {
    if (host) return () => google.clear(host.connection);
  }, [host?.connection]);
  return host;
}

export type GoogleEvents = { events: GoogleCalendarEvent[]; truncated: boolean; loading: boolean; error?: string; reload: (again?: boolean) => Promise<void> };
const NONE: GoogleCalendarEvent[] = [];
/** The owner's Google events between two moments. */
export function useGoogleEvents(host: CalendarHost | undefined, from: number, to: number): GoogleEvents {
  const connection = host?.connection, connections = useMemo(() => connection ? [connection] : [], [connection]);
  const { answers: [found], loading, error, reload } = useCalendarRange(google, connections, from, to);
  return { events: found?.answer.events ?? NONE, truncated: !!found?.answer.truncated, loading, error, reload };
}

function apply(connection: HubConnection, id: string, event?: GoogleCalendarEvent): void {
  google.change(connection, answer => ({ ...answer, events: [...answer.events.filter(known => known.id !== id), ...event ? [event] : []] }));
}
const send = (connection: HubConnection, method: string, body: object) => connection.http(ROUTE, { method, body: JSON.stringify(body), signal: timeoutSignal(60_000) });
/** As it stands in Google now, whatever month is on screen. */
export async function readGoogleEvent(connection: HubConnection, id: string): Promise<GoogleCalendarEvent> {
  const current = google.guard(connection);
  const event = googleCalendarEventSchema.parse(await connection.http(`${ROUTE}?${new URLSearchParams({ id })}`, { signal: timeoutSignal(60_000) }));
  current(); apply(connection, id, event);
  return event;
}
export async function createGoogleEvent(connection: HubConnection, input: GoogleCalendarCreate): Promise<void> {
  const current = google.guard(connection), event = googleCalendarEventSchema.parse(await send(connection, "POST", input));
  current(); apply(connection, event.id, event);
}
export async function updateGoogleEvent(connection: HubConnection, input: GoogleCalendarUpdate): Promise<void> {
  const current = google.guard(connection), event = googleCalendarEventSchema.parse(await send(connection, "PATCH", input));
  current(); apply(connection, input.id, event);
}
export async function removeGoogleEvent(connection: HubConnection, input: GoogleCalendarRemove): Promise<void> {
  const current = google.guard(connection);
  await send(connection, "DELETE", input);
  current(); apply(connection, input.id);
}
export const deviceTimeZone = (): string => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
