import { first, type Component, type Property } from "./parse.js";
import { occurrences, readRule, type Rule } from "./recurrence.js";
import { DAY, readWall, type Wall } from "./wall.js";

export type Zone = { toMoment(wall: Wall): number; toWall(moment: number): Wall };

const utc: Zone = { toMoment: wall => wall, toWall: moment => moment };

/** Where clocks skip an hour the time counts from before; where they repeat one it is the first of the two. */
function zoneOf(offsetAt: (moment: number) => number): Zone {
  return {
    toMoment(wall) {
      const before = offsetAt(wall - DAY), after = offsetAt(wall + DAY);
      if (before !== after) for (const offset of [before, after]) if (offsetAt(wall - offset) === offset) return wall - offset;
      return wall - before;
    },
    toWall: moment => moment + offsetAt(moment),
  };
}

const QUARTER = 15 * 60_000;
/** A zone this computer knows by name, such as `Europe/Berlin`. */
function namedZone(name: string): Zone | undefined {
  let format: Intl.DateTimeFormat;
  try { format = new Intl.DateTimeFormat("en-US", { timeZone: name, hourCycle: "h23", era: "short", year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" }); }
  catch { return undefined; }
  const known = new Map<number, number>();
  return zoneOf(moment => {
    // Clocks change at full quarters of an hour, so one answer holds for all of it.
    const key = Math.floor(moment / QUARTER), kept = known.get(key);
    if (kept !== undefined) return kept;
    const at = key * QUARTER, parts = Object.fromEntries(format.formatToParts(at).map(part => [part.type, part.value]));
    const wall = Date.UTC(2000, Number(parts.month) - 1, Number(parts.day), Number(parts.hour), Number(parts.minute), Number(parts.second));
    const offset = new Date(wall).setUTCFullYear(parts.era === "BC" ? 1 - Number(parts.year) : Number(parts.year), Number(parts.month) - 1, Number(parts.day)) - at;
    known.set(key, offset);
    return offset;
  });
}

const offsetOf = (property: Property | undefined): number | undefined => {
  const found = /^([+-])(\d{2})(\d{2})(\d{2})?$/.exec(property?.value.trim() ?? "");
  return found ? (found[1] === "-" ? -1 : 1) * (Number(found[2]) * 3600 + Number(found[3]) * 60 + Number(found[4] ?? 0)) * 1000 : undefined;
};
/** A zone the file describes itself. Outlook uses names of its own, such as `China Standard Time`. */
function describedZone(component: Component): Zone | undefined {
  const changes = component.children.flatMap(child => {
    const start = readWall(first(child, "DTSTART")?.value ?? "")?.wall, from = offsetOf(first(child, "TZOFFSETFROM")), to = offsetOf(first(child, "TZOFFSETTO"));
    if (start === undefined || from === undefined || to === undefined) return [];
    const raw = first(child, "RRULE")?.value, rule: Rule | undefined = raw === undefined ? undefined : readRule(raw);
    const until = rule?.until && (rule.until.utc ? rule.until.wall + from : rule.until.wall);
    const dates = (child.properties.get("RDATE") ?? []).flatMap(date => date.value.split(",").flatMap(value => readWall(value)?.wall ?? []));
    return [{ start, from, to, rule, until, dates }];
  });
  if (!changes.length) return undefined;
  const earliest = changes.reduce((a, b) => b.start < a.start ? b : a), years = new Map<number, { at: number; to: number }[]>();
  /** Every change of the clocks in one year, and in the one before it. */
  const around = (year: number) => {
    let list = years.get(year);
    if (!list) {
      const begin = Date.UTC(year - 1, 0, 1), end = Date.UTC(year + 1, 0, 2);
      list = changes.flatMap(change => {
        // A rule that has ended still says how the clocks were left.
        const last = change.until !== undefined && change.until < end ? change.until + 1 : end;
        const ruled = change.rule ? occurrences(change.rule, change.start, Math.min(begin, last - 366 * DAY), last, { left: 1000 }) : [];
        return [...new Set([change.start, ...change.dates, ...ruled])].map(wall => ({ at: wall - change.from, to: change.to }));
      }).sort((a, b) => a.at - b.at);
      years.set(year, list);
    }
    return list;
  };
  return zoneOf(moment => around(new Date(moment).getUTCFullYear()).filter(change => change.at <= moment).at(-1)?.to ?? earliest.from);
}

export class Zones {
  private readonly described = new Map<string, Component>();
  private readonly known = new Map<string, Zone>();
  private readonly own: Zone;

  /** `local` is where times without a zone of their own take place. */
  constructor(calendar: Component, local: string) {
    for (const child of calendar.children) if (child.name === "VTIMEZONE") { const name = first(child, "TZID")?.value.trim(); if (name) this.described.set(name, child); }
    this.own = namedZone(first(calendar, "X-WR-TIMEZONE")?.value.trim() ?? "") ?? namedZone(local) ?? utc;
  }
  zone(name: string | undefined): Zone {
    if (!name) return this.own;
    let zone = this.known.get(name);
    if (!zone) {
      const described = this.described.get(name);
      this.known.set(name, zone = namedZone(name) ?? (described && describedZone(described)) ?? this.own);
    }
    return zone;
  }
  /** The wall clock, whether it is a whole day, and where the clock hangs. */
  read(property: Property, raw = property.value): { wall: Wall; date: boolean; zone: Zone } | undefined {
    const time = readWall(raw);
    return time && { wall: time.wall, date: time.date, zone: time.utc ? utc : this.zone(property.params.get("TZID")) };
  }
}
