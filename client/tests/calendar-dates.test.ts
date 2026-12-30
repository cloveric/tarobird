import { afterEach, describe, expect, it, vi } from "vitest";
import type { CalendarTime } from "../../src/client-protocol/calendar.js";
import { addDays, addMonths, coveredDays, dayOf, eventsOn, fillsDay, firstWeekday, hourGrid, isOver, marksOf, momentOf, monthGrid, sameDateIn, startOfDay, suggestedTime, upcoming } from "../src/calendar-dates.js";
import { HUES, titleHues } from "../src/calendar-hues.js";
import { changeDraft, draftChanges, draftProblem, draftTime, editDraft, fieldsOf, moveDraft, newDraft } from "../src/calendar-draft.js";

/** Node reads the zone again for every date, so one run covers several places. */
const inZone = (zone: string, work: () => void) => { vi.stubEnv("TZ", zone); work(); };
afterEach(() => { vi.unstubAllEnvs(); });
const days = (from: string, to = from): CalendarTime => ({ allDay: true, from, to });
const hours = (day: string, from: string, to: string, last = day): CalendarTime => ({ allDay: false, from: momentOf(day, from), to: momentOf(last, to) });
const entry = (id: string, time: CalendarTime, title = id) => ({ id, title, time, notes: "" });

describe("days and months", () => {
  it("counts days by the calendar where clocks change", () => {
    for (const [zone, short, long] of [["America/New_York", "2026-03-08", "2026-11-01"], ["Europe/Berlin", "2026-03-29", "2026-10-25"], ["America/Sao_Paulo", "2018-11-04", "2018-02-18"], ["Pacific/Apia", "2011-12-31", "2012-04-01"], ["Asia/Kolkata", "2026-01-01", "2026-07-01"]] as const) inZone(zone, () => {
      for (const day of [short, long]) {
        expect([zone, addDays(addDays(day, -1), 1), addDays(addDays(day, 1), -1)]).toEqual([zone, day, day]);
        expect([zone, dayOf(startOfDay(day))]).toEqual([zone, day]);
        const grid = monthGrid(day.slice(0, 7), 1);
        expect([zone, grid.length, new Set(grid).size, grid.includes(day)]).toEqual([zone, 42, 42, true]);
        expect(coveredDays(hours(day, "00:00", "00:00", addDays(day, 1)))).toEqual({ from: day, to: day });
      }
    });
  });

  it("keeps the date when changing the month, or takes the month's last day", () => {
    expect([sameDateIn("2026-12-31", "2027-02"), sameDateIn("2027-02-28", "2027-03"), sameDateIn("2028-01-30", "2028-02")]).toEqual(["2027-02-28", "2027-03-28", "2028-02-29"]);
    expect([addMonths("2026-12", 1), addMonths("2026-01", -1), addMonths("2026-06", 18)]).toEqual(["2027-01", "2025-12", "2027-12"]);
  });

  it("begins the week where the person's region does", () => {
    expect([firstWeekday("zh-CN", 0), firstWeekday("en-US", 1), firstWeekday("en-GB", 0), firstWeekday("not a language!", 1)]).toEqual([1, 0, 1, 1]);
    expect(monthGrid("2026-12", 1)[0]).toBe("2026-11-30");
    expect(monthGrid("2026-12", 0)[0]).toBe("2026-11-29");
    expect(monthGrid("2027-02", 1)[0]).toBe("2027-02-01");
  });
});

describe("agenda", () => {
  it("puts whole days first and then follows the clock", () => {
    const list = [entry("late", hours("2026-12-24", "18:00", "19:00")), entry("b", hours("2026-12-24", "09:00", "10:00")), entry("a", hours("2026-12-24", "09:00", "09:30")), entry("day", days("2026-12-24")), entry("trip", days("2026-12-22", "2026-12-26")), entry("night", hours("2026-12-23", "22:00", "02:00", "2026-12-24")), entry("other", days("2026-12-25"))];
    expect(eventsOn(list, "2026-12-24").map(item => item.id)).toEqual(["trip", "day", "night", "a", "b", "late"]);
  });

  it("lists an entry on every day it covers, and not on a day it only touches at midnight", () => {
    const party = entry("party", hours("2026-12-31", "20:00", "00:00", "2027-01-01")), night = entry("night", hours("2026-12-31", "20:00", "00:01", "2027-01-01")), instant = entry("instant", hours("2027-01-01", "00:00", "00:00"));
    expect(eventsOn([party, night, instant], "2026-12-31").map(item => item.id)).toEqual(["party", "night"]);
    expect(eventsOn([party, night, instant], "2027-01-01").map(item => item.id)).toEqual(["night", "instant"]);
  });

  it("shows what comes next once each, with what already runs under today", () => {
    const now = momentOf("2026-12-24", "12:00");
    const list = [entry("over", hours("2026-12-24", "09:00", "10:00")), entry("runs", hours("2026-12-24", "11:30", "12:30")), entry("trip", days("2026-12-20", "2026-12-30")), entry("tomorrow", hours("2026-12-25", "09:00", "10:00")), entry("last", days("2026-12-26")), entry("far", days("2026-12-27")), entry("yesterday", days("2026-12-23"))];
    expect(upcoming(list, now, 3).map(({ day, events }) => [day, events.map(item => item.id)])).toEqual([["2026-12-24", ["trip", "runs"]], ["2026-12-25", ["tomorrow"]], ["2026-12-26", ["last"]]]);
    expect([isOver(days("2026-12-24"), momentOf("2026-12-24", "23:59")), isOver(days("2026-12-24"), startOfDay("2026-12-25")), isOver(hours("2026-12-24", "12:00", "12:00"), now)]).toEqual([false, true, false]);
  });

  it("gives an entry the hours it takes, and those at the same time a place side by side", () => {
    const day = "2026-12-24", grid = (list: Parameters<typeof hourGrid>[0], now?: string) => hourGrid(list, day, now === undefined ? undefined : momentOf(day, now));
    const places = (list: Parameters<typeof hourGrid>[0]) => grid(list)!.blocks.map(block => [block.event.id, block.from, block.to, block.column, block.columns]);
    expect(grid([entry("trip", days(day)), entry("long", hours("2026-12-23", "09:00", "10:00", "2026-12-25"))])).toBeUndefined();
    // Half hours one after the other each have the full width; the shortest are drawn as half an hour.
    expect(places([entry("a", hours(day, "09:00", "09:30")), entry("b", hours(day, "09:30", "10:00")), entry("c", hours(day, "10:15", "10:20"))])).toEqual([["a", 9, 9.5, 0, 1], ["b", 9.5, 10, 0, 1], ["c", 10.25, 10.75, 0, 1]]);
    // The third one goes below the first, where there is room again.
    expect(places([entry("a", hours(day, "09:00", "10:00")), entry("b", hours(day, "09:30", "12:00")), entry("c", hours(day, "10:00", "11:00")), entry("d", hours(day, "12:00", "13:00"))])).toEqual([["a", 9, 10, 0, 2], ["b", 9.5, 12, 1, 2], ["c", 10, 11, 0, 2], ["d", 12, 13, 0, 1]]);
    // Across midnight it takes the part that belongs to the day, and the last minutes still have room.
    expect(places([entry("night", hours("2026-12-23", "22:00", "01:30", day)), entry("late", hours(day, "23:55", "02:00", "2026-12-25"))])).toEqual([["night", 0, 1.5, 0, 1], ["late", 23.5, 24, 0, 1]]);
    expect([fillsDay(days(day), day), fillsDay(hours("2026-12-23", "22:00", "01:30", "2026-12-25"), day), fillsDay(hours("2026-12-23", "22:00", "01:30", day), day)]).toEqual([true, true, false]);
  });

  it("shows only the hours around what is planned, with the present moment where it is near", () => {
    const day = "2026-12-24", one = [entry("one", hours(day, "09:15", "10:00"))], late = [entry("late", hours(day, "23:00", "23:30"))];
    const range = (list: Parameters<typeof hourGrid>[0], now?: number) => { const grid = hourGrid(list, day, now)!; return [grid.first, grid.last, grid.now]; };
    expect([range(one), range(late)]).toEqual([[9, 13, undefined], [20, 24, undefined]]);
    expect([range(one, momentOf(day, "07:30")), range(one, momentOf(day, "06:30")), range(one, momentOf(day, "11:45")), range(one, momentOf(day, "16:00")), range(one, momentOf("2026-12-25", "09:30"))]).toEqual([[7, 11, 7.5], [9, 13, undefined], [9, 13, 11.75], [9, 13, undefined], [9, 13, undefined]]);
  });

  it("reads the hours off the wall clock where clocks change", () => {
    inZone("Europe/Berlin", () => {
      for (const day of ["2026-03-29", "2026-10-25"]) expect(hourGrid([entry("a", hours(day, "09:00", "10:00")), entry("b", hours(day, "01:00", "04:00"))], day)!.blocks.map(block => [block.from, block.to])).toEqual([[1, 4], [9, 10]]);
      // The hour that comes twice: it ends before it begins on the clock.
      const twice = Date.UTC(2026, 9, 25, 0, 45);
      expect(hourGrid([entry("twice", { allDay: false, from: twice, to: twice + 1_800_000 })], "2026-10-25")!.blocks.map(block => [block.from, block.to])).toEqual([[2.75, 3.25]]);
    });
  });

  it("gives the same title the same colour, and the most frequent ones different colours", () => {
    const hues = titleHues(), often = ["water", "meeting", "call", "report", "gym", "stand-up"];
    hues.meet([...often.flatMap(title => [{ title }, { title }]), { title: "once" }]);
    expect(new Set(often.map(title => hues.of({ title }))).size).toBe(HUES.length);
    const before = [...often, "once"].map(title => hues.of({ title }));
    hues.meet(Array.from({ length: 40 }, (_, index) => ({ title: `new ${index}` })));
    expect([...often, "once"].map(title => hues.of({ title: ` ${title.toUpperCase()} ` }))).toEqual(before);
  });

  it("marks every day an entry covers, once for each kind", () => {
    const week = monthGrid("2026-12", 1).slice(21, 28), marks = marksOf(week, [entry("trip", days("2026-12-19", "2026-12-23")), entry("call", hours("2026-12-23", "09:00", "10:00")), entry("fair", days("2026-12-22", "2026-12-24")), entry("night", hours("2026-12-24", "22:00", "00:00", "2026-12-25")), entry("long", days("2026-12-26", "2027-01-03")), entry("later", days("2026-12-28")), entry("before", days("2026-12-20"))], ({ time }) => time.allDay ? "day" : "own");
    expect(week[0]).toBe("2026-12-21");
    expect(marks.map(({ count }) => count)).toEqual([1, 2, 3, 2, 0, 1, 1]);
    expect(marks.map(({ kinds }) => kinds.join())).toEqual(["day", "day", "day,own", "day,own", "", "day", "day"]);
  });

  it("suggests the next full hour, but never one that is already tomorrow", () => {
    const from = (day: string, clock: string) => { const time = suggestedTime(day, momentOf("2026-12-24", clock)); return time.allDay ? "" : `${dayOf(time.from)} ${new Date(time.from).getHours()}`; };
    expect([from("2026-12-24", "10:20"), from("2026-12-24", "23:10"), from("2026-12-28", "10:20")]).toEqual(["2026-12-24 11", "2026-12-24 9", "2026-12-28 9"]);
  });
});

describe("the form", () => {
  it("opens and saves an entry unchanged, midnight ends and a missing hour included", () => {
    inZone("Europe/Berlin", () => {
      for (const time of [hours("2026-12-31", "20:00", "00:00", "2027-01-01"), days("2026-02-27", "2026-03-02"), hours("2026-03-29", "01:30", "03:30"), hours("2026-12-24", "12:00", "12:00")]) {
        const draft = editDraft({ id: "a", title: "A", notes: "", time });
        expect(draftTime(draft.fields)).toEqual(time);
        expect(draftChanges(draft)).toBeUndefined();
      }
    });
  });

  it("keeps the length when the start moves, and leaves a chosen end alone", () => {
    const start = fieldsOf(entry("a", hours("2026-12-24", "22:30", "23:30")));
    expect(changeDraft(start, { fromTime: "23:45" })).toMatchObject({ toDay: "2026-12-25", toTime: "00:45" });
    expect(changeDraft(start, { fromDay: "2027-01-31" })).toMatchObject({ toDay: "2027-01-31", toTime: "23:30" });
    expect(changeDraft(start, { toTime: "22:00" })).toMatchObject({ fromTime: "22:30", toTime: "22:00" });
    expect(changeDraft(fieldsOf(entry("b", days("2026-12-24", "2026-12-27"))), { fromDay: "2027-02-27" })).toMatchObject({ toDay: "2027-03-02" });
    const cleared = changeDraft(start, { fromDay: "" });
    expect([cleared.toDay, draftProblem({ ...cleared, title: "x" })]).toEqual(["2026-12-24", "time"]);
  });

  it("switches between hours and whole days without an impossible result", () => {
    const night = fieldsOf(entry("a", hours("2026-12-24", "20:00", "00:00", "2026-12-25")));
    const whole = changeDraft(night, { allDay: true });
    expect(draftTime(whole)).toEqual(days("2026-12-24"));
    expect(draftProblem({ ...changeDraft(whole, { allDay: false }), title: "x" })).toBeUndefined();
    const trip = changeDraft(fieldsOf(entry("b", days("2026-12-24", "2026-12-26"))), { allDay: false });
    expect(draftTime(trip)).toEqual(hours("2026-12-24", "09:00", "10:00", "2026-12-26"));
  });

  it("says what is missing", () => {
    const fields = { ...newDraft("2026-12-24", momentOf("2026-12-24", "10:00"), false).fields, title: "x" };
    expect([draftProblem(fields), draftProblem({ ...fields, title: "  " }), draftProblem({ ...fields, toTime: "" }), draftProblem({ ...fields, toDay: "2026-12-23" }), draftProblem({ ...fields, fromDay: "20261-12-24", toDay: "20261-12-24" })]).toEqual([undefined, "title", "time", "order", "time"]);
  });

  it("sends only what was changed", () => {
    const draft = editDraft({ id: "a", title: "A ", notes: "n", time: days("2026-12-24") });
    expect(draftChanges({ ...draft, fields: { ...draft.fields, title: "A" } })).toBeUndefined();
    expect(draftChanges({ ...draft, fields: { ...draft.fields, notes: "" } })).toEqual({ notes: "" });
    expect(draftChanges(moveDraft(draft, "2026-12-31"))).toEqual({ time: days("2026-12-31") });
  });
});
