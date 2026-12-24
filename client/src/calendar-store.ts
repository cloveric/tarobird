import { CALENDAR_BATCH_LIMIT, isCalendarEvent, mergeCalendar, readStoredCalendar, supersedesCalendarRecord, type CalendarEvent, type CalendarRecord } from '../../src/client-protocol/calendar.js';
import type { HubConnection } from './connection.js';
import { RecordSync } from './record-sync.js';

/** The owner's own entries on this device: a copy of what the Hosts keep, so the calendar
 * shows at once and changes made while a Host is away reach it later. */
const KEY = 'tarobird-calendar-v1';
const listeners = new Set<() => void>();
let records: readonly CalendarRecord[] | undefined;

export function readCalendar(): readonly CalendarRecord[] {
  if (records) return records;
  try {
    const raw = localStorage.getItem(KEY);
    records = raw ? readStoredCalendar(raw).state.events : [];
  } catch { records = []; }
  return records;
}
export function subscribeCalendarRecords(listener: () => void): () => void {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
export function acceptCalendar(incoming: readonly CalendarRecord[]): void {
  const merged = mergeCalendar(readCalendar(), incoming);
  if (!merged.changed) return;
  records = merged.events;
  // The Hosts keep the calendar; without local storage it is read from there each time.
  try { localStorage.setItem(KEY, JSON.stringify({ version: 1, events: records })); } catch { /* Not remembered on this device. */ }
  for (const listener of [...listeners]) listener();
}
/** A device whose clock runs behind must still be able to change what another one saved. */
const nextVersion = (id: string) => Math.max(Date.now(), (readCalendar().find(record => record.id === id)?.updatedAt ?? 0) + 1);
export function saveCalendarEvent(event: Omit<CalendarEvent, 'updatedAt'>): void { acceptCalendar([{ ...event, updatedAt: nextVersion(event.id) }]); }
export function removeCalendarEvent(id: string): void { acceptCalendar([{ id, removed: true, updatedAt: nextVersion(id) }]); }
export const liveCalendarEvents = (all: readonly CalendarRecord[]): CalendarEvent[] => all.filter(isCalendarEvent);
/** Tests start each case on an empty device. */
export function resetCalendar(): void { records = undefined; }

export type CalendarConnection = Pick<HubConnection, 'calendarAvailable' | 'calendar' | 'saveCalendar' | 'subscribe' | 'subscribeCalendar' | 'sessionEpoch'>;

/** Keeps this device and every reachable Host on the newest version of each entry. */
export class CalendarSync extends RecordSync<CalendarRecord> {
  constructor(connections: readonly CalendarConnection[]) {
    super({ records: readCalendar, accept: acceptCalendar, subscribe: subscribeCalendarRecords, supersedes: supersedesCalendarRecord, field: 'events', batch: CALENDAR_BATCH_LIMIT },
      connections.map(connection => ({
        available: () => connection.calendarAvailable,
        session: () => connection.sessionEpoch,
        read: async () => (await connection.calendar()).events,
        save: async changes => (await connection.saveCalendar(changes)).events,
        subscribe: listener => connection.subscribe(listener),
        changed: listener => connection.subscribeCalendar(part => { if (part === 'own') listener(undefined); }),
      })));
  }
}
