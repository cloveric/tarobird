import { createHash } from "node:crypto";
import { calendarTimeSchema, type CalendarTime } from "../client-protocol/calendar.js";
import { plainNotes } from "./notes.js";
import { first, parseCalendar, textOf, type Component } from "./parse.js";
import { occurrences, readRule, type Budget, type Rule } from "./recurrence.js";
import { Zones, type Zone } from "./time.js";
import { DAY, type Wall } from "./wall.js";

export type IcsEvent = { key: string; title: string; time: CalendarTime; notes: string; place: string; repeats: boolean };
type Entry = Omit<IcsEvent, "key" | "time"> & {
  uid: string; start: Wall; zone: Zone; allDay: boolean;
  /** Whole days, or milliseconds. */
  length: number;
  rule?: Rule; extra: Wall[];
  /** Occurrences that do not take place or are described on their own. */
  withoutDays: Set<Wall>; withoutMoments: Set<number>;
};

const TITLE_CHARS = 1000, NOTES_CHARS = 8000, PLACE_CHARS = 500, LONGEST = 400 * DAY, STEPS = 200_000;
const dayText = (wall: Wall) => new Date(wall).toISOString().slice(0, 10);
const midnight = (wall: Wall) => Math.floor(wall / DAY) * DAY;

/** `P1DT2H`, in milliseconds. */
function readDuration(raw: string): number | undefined {
  const found = /^\+?P(?:(\d+)W)?(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+)S)?)?$/i.exec(raw.trim());
  if (!found) return undefined;
  const [weeks, days, hours, minutes, seconds] = found.slice(1).map(part => Number(part ?? 0)) as [number, number, number, number, number];
  return (weeks * 7 + days) * DAY + ((hours * 60 + minutes) * 60 + seconds) * 1000;
}

function readEntry(event: Component, zones: Zones): Entry | undefined {
  const property = first(event, "DTSTART"), start = property && zones.read(property);
  if (!start || textOf(first(event, "STATUS")).toUpperCase() === "CANCELLED") return undefined;
  const { zone } = start, endProperty = first(event, "DTEND"), end = endProperty && zones.read(endProperty), lasts = readDuration(first(event, "DURATION")?.value ?? "");
  // Older Outlook versions write a whole day as two midnights with a remark.
  const flagged = textOf(first(event, "X-MICROSOFT-CDO-ALLDAYEVENT")).toUpperCase() === "TRUE" && midnight(start.wall) === start.wall && (!end || midnight(end.wall) === end.wall);
  const allDay = start.date || flagged;
  const length = allDay ? Math.max(1, Math.round(((end?.wall ?? start.wall + (lasts ?? DAY)) - start.wall) / DAY))
    : Math.max(0, end ? end.zone.toMoment(end.wall) - zone.toMoment(start.wall) : lasts ?? 0);
  const rule = first(event, "RRULE")?.value, extra = (event.properties.get("RDATE") ?? []).flatMap(list => list.value.split(",").flatMap(value => {
    const time = zones.read(list, value.split("/", 1)[0]);
    return time ? [allDay || time.zone === zone ? time.wall : zone.toWall(time.zone.toMoment(time.wall))] : [];
  }));
  return {
    uid: first(event, "UID")?.value.trim() ?? "", start: start.wall, zone, allDay, length, rule: rule === undefined ? undefined : readRule(rule), extra,
    title: textOf(first(event, "SUMMARY")).slice(0, TITLE_CHARS), notes: plainNotes(textOf(first(event, "DESCRIPTION"))).slice(0, NOTES_CHARS), place: textOf(first(event, "LOCATION")).replace(/\s*\n\s*/g, ", ").slice(0, PLACE_CHARS),
    repeats: rule !== undefined || extra.length > 0, withoutDays: new Set(), withoutMoments: new Set(),
  };
}
function leaveOut(entry: Entry, component: Component, name: string, zones: Zones): void {
  for (const list of component.properties.get(name) ?? []) for (const value of list.value.split(",")) {
    const time = zones.read(list, value);
    if (!time) continue;
    if (time.date || entry.allDay) entry.withoutDays.add(midnight(time.wall)); else entry.withoutMoments.add(time.zone.toMoment(time.wall));
  }
}

/** A calendar that somebody else keeps, read from its iCalendar file. */
export class IcsCalendar {
  private constructor(readonly name: string, /** Written by Outlook or Exchange. */ readonly outlook: boolean, private readonly entries: readonly Entry[]) {}

  /** `timeZone` is where entries without a zone of their own take place. Undefined when the text is no calendar. */
  static read(text: string, timeZone: string): IcsCalendar | undefined {
    const calendar = parseCalendar(text);
    if (!calendar) return undefined;
    const zones = new Zones(calendar, timeZone), entries: Entry[] = [], series = new Map<string, Entry[]>(), changed: Component[] = [];
    for (const event of calendar.children) {
      if (event.name !== "VEVENT") continue;
      const single = event.properties.has("RECURRENCE-ID"), entry = readEntry(event, zones);
      if (single) changed.push(event);
      if (!entry) continue;
      entries.push(entry);
      if (single) { entry.repeats = true; continue; }
      leaveOut(entry, event, "EXDATE", zones);
      if (entry.uid) series.set(entry.uid, [...series.get(entry.uid) ?? [], entry]);
    }
    // One meeting of a series that was moved, changed or cancelled takes the place of the usual one.
    for (const event of changed) for (const entry of series.get(first(event, "UID")?.value.trim() ?? "") ?? []) leaveOut(entry, event, "RECURRENCE-ID", zones);
    return new IcsCalendar(textOf(first(calendar, "X-WR-CALNAME")).slice(0, 100), /microsoft|outlook|exchange/i.test(first(calendar, "PRODID")?.value ?? ""), entries);
  }

  get hasEvents(): boolean { return this.entries.length > 0; }

  /** Everything that touches the time between two moments, repeating entries as single occurrences. */
  list(from: number, to: number, limit: number): { events: IcsEvent[]; truncated: boolean } {
    const events = new Map<string, IcsEvent>(), budget: Budget = { left: STEPS };
    for (const entry of this.entries) for (const wall of this.starts(entry, from, to, budget)) {
      const time = this.timeOf(entry, wall, from, to);
      if (!time) continue;
      const key = createHash("sha256").update(JSON.stringify([entry.uid, time.from, time.to, entry.title])).digest("hex").slice(0, 24);
      if (events.size >= limit && !events.has(key)) return { events: [...events.values()], truncated: true };
      const { title, notes, place, repeats } = entry;
      events.set(key, { key, title, notes, place, repeats, time });
    }
    return { events: [...events.values()], truncated: budget.left <= 0 };
  }

  private *starts(entry: Entry, from: number, to: number, budget: Budget): Generator<Wall> {
    const { rule, zone, start } = entry;
    if (!rule) { yield start; yield* entry.extra; return; }
    // A day more on each side covers every time zone; what does not belong is sorted out afterwards.
    const reach = Math.min(LONGEST, entry.allDay ? entry.length * DAY : entry.length) + 2 * DAY, { until } = rule;
    // UNTIL bounds this rule only. Explicit RDATEs can occur later.
    for (const wall of occurrences(rule, start, from - reach, to + 2 * DAY, budget)) {
      if (until && (until.date || entry.allDay ? midnight(wall) > midnight(until.wall) : (until.utc ? zone.toMoment(wall) : wall) > until.wall)) break;
      yield wall;
    }
    yield* entry.extra;
  }

  private timeOf(entry: Entry, wall: Wall, from: number, to: number): CalendarTime | undefined {
    let time: CalendarTime;
    if (entry.withoutDays.has(midnight(wall))) return undefined;
    if (entry.allDay) {
      const last = midnight(wall) + (entry.length - 1) * DAY;
      // Whole days have no time zone: which moments they cover depends on where the person is.
      if (midnight(wall) - DAY >= to || last + 2 * DAY <= from) return undefined;
      time = { allDay: true, from: dayText(wall), to: dayText(last) };
    } else {
      const start = entry.zone.toMoment(wall), end = start + entry.length;
      if (entry.withoutMoments.has(start) || start >= to || (entry.length ? end <= from : end < from)) return undefined;
      time = { allDay: false, from: start, to: end };
    }
    return calendarTimeSchema.safeParse(time).data;
  }
}
