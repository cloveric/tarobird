import { calendarChangeSchema, CALENDAR_EVENTS_LIMIT, isCalendarEvent, mergeCalendar, readStoredCalendar, type CalendarState } from "../client-protocol/calendar.js";
import type { HubDatabase } from "./database.js";
import { HubError } from "./store.js";

/** The owner's own entries. Like projects, every Host keeps the whole list and clients
 * pass newer versions on, so the calendar is the same whichever Host is online. */
export class HubCalendar {
  constructor(private readonly db: HubDatabase) {}

  private async load(userId: string): Promise<{ state: CalendarState; damaged?: string }> {
    const row = await this.db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [`calendar:${userId}`]);
    if (!row) return { state: { version: 1, events: [] } };
    const { state, damaged } = readStoredCalendar(row.value);
    return damaged ? { state, damaged: row.value } : { state };
  }
  private async write(key: string, value: string): Promise<void> { await this.db.run("INSERT INTO meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [key, value]); }

  read(userId: string, validate: () => Promise<unknown>): Promise<CalendarState> {
    return this.db.serial(async () => { await validate(); return (await this.load(userId)).state; });
  }

  change(userId: string, value: unknown, validate: () => Promise<unknown>): Promise<{ state: CalendarState; changed: boolean }> {
    const input = calendarChangeSchema.parse(value);
    return this.db.transaction(async () => {
      await validate();
      const { state, damaged } = await this.load(userId);
      const { events, changed } = mergeCalendar(state.events, input.events);
      if (!changed) return { state, changed };
      if (events.filter(isCalendarEvent).length > CALENDAR_EVENTS_LIMIT) throw new HubError("calendar_limit", 409);
      const next: CalendarState = { version: 1, events };
      // What could not be read stays available for a repair by hand.
      if (damaged !== undefined) await this.write(`calendar-damaged:${userId}`, damaged);
      await this.write(`calendar:${userId}`, JSON.stringify(next));
      return { state: next, changed };
    });
  }
}
