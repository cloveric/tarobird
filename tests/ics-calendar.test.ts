import { expect, it } from "vitest";
import { IcsCalendar } from "../src/ics/calendar.js";
import { CHINA, PACIFIC, vcalendar, vevent } from "./fixtures/ics.js";

const LIMIT = 2000;
const at = (text: string) => Date.parse(text);
const read = (...lines: string[]) => IcsCalendar.read(vcalendar(...lines), "Asia/Shanghai")!;
const show = (calendar: IcsCalendar, from: string, to: string) => calendar.list(at(from), at(to), LIMIT).events
  .map(({ title, time }) => `${title} ${time.allDay ? time.from === time.to ? time.from : `${time.from}..${time.to}` : `${new Date(time.from).toISOString().slice(0, 16)}+${(time.to - time.from) / 60_000}`}`).sort();
const series = (rule: string, start = "DTSTART;VALUE=DATE:20260105", ...more: string[]) => read(...vevent("s", start, `RRULE:${rule}`, "SUMMARY:x", ...more));
const days = (calendar: IcsCalendar, from: string, to: string) => show(calendar, from, to).map(line => line.slice(2));

it("reads an Outlook calendar: its own zone names, whole days, folded lines and escaped text", () => {
  const calendar = read(...CHINA, ...PACIFIC,
    ...vevent("a", "DTSTART;TZID=China Standard Time:20261224T090000", "DTEND;TZID=China Standard Time:20261224T093000", "SUMMARY:周会\\, 项目 \\; 预算", "LOCATION:3 楼\\n会议室", "DESCRIPTION:第一行\\n第二", " 行"),
    ...vevent("b", "DTSTART;VALUE=DATE:20261224", "DTEND;VALUE=DATE:20261226", "SUMMARY:出差"),
    ...vevent("c", "DTSTART:20261224T010000Z", "DURATION:PT1H30M", "SUMMARY:utc"),
    ...vevent("d", "DTSTART;TZID=\"Pacific Standard Time\":20261224T170000", "DTEND;TZID=\"Pacific Standard Time\":20261224T180000", "SUMMARY:us", "BEGIN:VALARM", "TRIGGER:-PT15M", "DESCRIPTION:REMINDER", "END:VALARM"),
    ...vevent("e", "DTSTART:20261224T120000", "SUMMARY:floating"),
    ...vevent("f", "DTSTART;TZID=China Standard Time:20261225T000000", "DTEND;TZID=China Standard Time:20261226T000000", "X-MICROSOFT-CDO-ALLDAYEVENT:TRUE", "SUMMARY:old outlook"),
    ...vevent("g", "DTSTART;VALUE=DATE:20261224", "STATUS:CANCELLED", "SUMMARY:off"));
  expect(show(calendar, "2026-12-23T00:00Z", "2026-12-27T00:00Z")).toEqual(["floating 2026-12-24T04:00+0", "old outlook 2026-12-25", "us 2026-12-25T01:00+60", "utc 2026-12-24T01:00+90", "出差 2026-12-24..2026-12-25", "周会, 项目 ; 预算 2026-12-24T01:00+30"]);
  expect(calendar.list(at("2026-12-24"), at("2026-12-25"), LIMIT).events.find(event => event.title.startsWith("周会"))).toMatchObject({ place: "3 楼, 会议室", notes: "第一行\n第二行", repeats: false });
  expect(calendar.outlook).toBe(true);
});

it("keeps meetings at their hour when the clocks change, for zones the file describes and for known ones", () => {
  for (const zone of ["Pacific Standard Time", "America/Los_Angeles"]) {
    const weekly = read(...PACIFIC, ...vevent("w", `DTSTART;TZID=${zone}:20260106T090000`, `DTEND;TZID=${zone}:20260106T100000`, "RRULE:FREQ=WEEKLY;BYDAY=TU", "SUMMARY:w"));
    expect(show(weekly, "2026-03-01T00:00Z", "2026-03-18T00:00Z")).toEqual(["w 2026-03-03T17:00+60", "w 2026-03-10T16:00+60", "w 2026-03-17T16:00+60"]);
    expect(show(weekly, "2026-10-27T00:00Z", "2026-11-04T00:00Z")).toEqual(["w 2026-10-27T16:00+60", "w 2026-11-03T17:00+60"]);
    // 02:30 does not exist on 8 March, 01:30 exists twice on 1 November.
    const night = read(...PACIFIC, ...vevent("a", `DTSTART;TZID=${zone}:20260308T023000`, "SUMMARY:gap"), ...vevent("b", `DTSTART;TZID=${zone}:20261101T013000`, "SUMMARY:twice"));
    expect(show(night, "2026-01-01T00:00Z", "2026-12-31T00:00Z")).toEqual(["gap 2026-03-08T10:30+0", "twice 2026-11-01T08:30+0"]);
  }
});

it("repeats the way Outlook's rules say", () => {
  expect(days(series("FREQ=DAILY;INTERVAL=3;COUNT=3"), "2026-01-01", "2026-12-31")).toEqual(["2026-01-05", "2026-01-08", "2026-01-11"]);
  expect(days(series("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE,FR;WKST=SU;UNTIL=20260123"), "2026-01-01", "2026-12-31")).toEqual(["2026-01-05", "2026-01-07", "2026-01-09", "2026-01-19", "2026-01-21", "2026-01-23"]);
  expect(days(series("FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1"), "2026-01-01", "2026-04-02")).toEqual(["2026-01-30", "2026-02-27", "2026-03-31"]);
  expect(days(series("FREQ=MONTHLY;BYDAY=2TU"), "2026-01-01", "2026-04-01")).toEqual(["2026-01-13", "2026-02-10", "2026-03-10"]);
  expect(days(series("FREQ=MONTHLY;BYMONTHDAY=-1"), "2026-01-01", "2026-04-01")).toEqual(["2026-01-31", "2026-02-28", "2026-03-31"]);
  // The 31st and 29 February only exist now and then.
  expect(days(series("FREQ=MONTHLY", "DTSTART;VALUE=DATE:20260131"), "2026-01-01", "2026-06-15")).toEqual(["2026-01-31", "2026-03-31", "2026-05-31"]);
  expect(days(series("FREQ=YEARLY", "DTSTART;VALUE=DATE:20240229"), "2024-01-01", "2033-01-01")).toEqual(["2024-02-29", "2028-02-29", "2032-02-29"]);
  expect(days(series("FREQ=YEARLY;BYDAY=4TH;BYMONTH=11", "DTSTART;VALUE=DATE:19901122"), "2026-01-01", "2028-01-01")).toEqual(["2026-11-26", "2027-11-25"]);
  // A series that began long ago, a year or a century.
  expect(days(series("FREQ=DAILY", "DTSTART;VALUE=DATE:19260101"), "2026-12-24T12:00Z", "2026-12-25T00:00Z")).toContain("2026-12-24");
  expect(days(series("FREQ=WEEKLY;COUNT=60"), "2027-02-15", "2027-12-31")).toEqual(["2027-02-15", "2027-02-22"]);
  // Nothing of a rule that cannot be read is invented: the first one stays.
  for (const rule of ["FREQ=HOURLY", "FREQ=WEEKLY;BYDAY=XX", "FREQ=DAILY;INTERVAL=0", "FREQ=YEARLY;BYWEEKNO=20", "nonsense"]) expect(days(series(rule), "2026-01-01", "2026-12-31")).toEqual(["2026-01-05"]);
});

it("leaves out what was cancelled in a series and shows moved meetings once", () => {
  const start = "DTSTART;TZID=China Standard Time:20261207T090000", end = "DTEND;TZID=China Standard Time:20261207T100000", zone = ";TZID=China Standard Time";
  const calendar = read(...CHINA,
    ...vevent("m", `RECURRENCE-ID${zone}:20261216T090000`, `DTSTART${zone}:20261217T140000`, `DTEND${zone}:20261217T150000`, "SUMMARY:moved"),
    ...vevent("m", start, end, "RRULE:FREQ=DAILY;UNTIL=20261218T010000Z", `EXDATE${zone}:20261208T090000,20261209T090000`, "EXDATE:20261210T010000Z", "EXDATE;VALUE=DATE:20261211", "SUMMARY:daily"),
    ...vevent("m", `RECURRENCE-ID${zone}:20261215T090000`, `DTSTART${zone}:20261215T090000`, "STATUS:CANCELLED", "SUMMARY:gone"));
  expect(show(calendar, "2026-12-01", "2026-12-31")).toEqual(["2026-12-07", "2026-12-12", "2026-12-13", "2026-12-14", "2026-12-17", "2026-12-18"].map(day => `daily ${day}T01:00+60`).concat("moved 2026-12-17T06:00+60"));
  // Several days long: also there when only its end is on screen.
  const trip = read(...vevent("t", "DTSTART;VALUE=DATE:20261101", "DTEND;VALUE=DATE:20261108", "RRULE:FREQ=MONTHLY", "SUMMARY:trip"));
  expect(show(trip, "2026-12-06T00:00Z", "2026-12-09T00:00Z")).toEqual(["trip 2026-12-01..2026-12-07"]);
});

it.each(["UNTIL=20260102", "COUNT=2"])("merges explicit days independently of %s and applies exclusions last", cutoff => {
  const calendar = (...more: string[]) => series("FREQ=DAILY;" + cutoff, "DTSTART;VALUE=DATE:20260101",
    "RDATE;VALUE=DATE:20260102,20260105,20260105,20260106", "EXDATE;VALUE=DATE:20260106", ...more);
  const dates = ["2026-01-01", "2026-01-02", "2026-01-05"];
  for (const end of ["2026-01-08", "2026-01-30"]) {
    expect(days(calendar(), "2026-01-01", end)).toEqual(dates);
    expect(days(calendar("EXDATE;VALUE=DATE:20260105"), "2026-01-01", end)).toEqual(dates.slice(0, 2));
    expect(calendar().list(at("2026-01-01"), at(end), 2).truncated).toBe(true);
    expect(calendar().list(at("2026-01-01"), at(end), 3).truncated).toBe(false);
  }
  expect(days(calendar(), "2026-01-05", "2026-01-06")).toEqual(["2026-01-05"]);
});

it.each(["20260307T170000Z", "20260307T090000"])("keeps the inclusive cutoff %s and explicit meetings across DST and query boundaries", until => {
  const calendar = read(...vevent("w", "DTSTART;TZID=America/Los_Angeles:20260306T090000", "DURATION:PT1H",
    "RRULE:FREQ=DAILY;UNTIL=" + until, "RDATE;TZID=America/Los_Angeles:20260309T090000,20260310T090000",
    "RDATE:20260309T160000Z,20260311T160000Z", "EXDATE:20260310T160000Z", "SUMMARY:w"));
  expect(show(calendar, "2026-03-06", "2026-03-09T16:00Z")).toEqual(["w 2026-03-06T17:00+60", "w 2026-03-07T17:00+60"]);
  expect(show(calendar, "2026-03-09T16:00Z", "2026-03-11T16:00Z")).toEqual(["w 2026-03-09T16:00+60"]);
  expect(show(calendar, "2026-03-09T17:00Z", "2026-03-11T16:00Z")).toEqual([]);
  expect(show(calendar, "2026-03-11T16:30Z", "2026-03-12")).toEqual(["w 2026-03-11T16:00+60"]);
});

it("gets through damaged and hostile files quickly", () => {
  for (const text of ["", "hello", "<html></html>", "BEGIN:VCALENDAR", "END:VCALENDAR", "BEGIN:VEVENT\nDTSTART:20260101\nEND:VEVENT", `${"BEGIN:VCALENDAR\n".repeat(50)}`]) expect(IcsCalendar.read(text, "UTC")).toBeUndefined();
  const broken = read("X", ":::", "DTSTART", ...vevent("1", "SUMMARY:no start"), ...vevent("2", "DTSTART:20260231T990000", "SUMMARY:no such day"), ...vevent("3", "DTSTART;TZID=Nowhere/City:20260105T090000", "DTEND:19990101T000000Z", "SUMMARY:backwards"), "END:VTODO", "BEGIN:VEVENT", "DTSTART;VALUE=DATE:20260106", "SUMMARY:\\");
  expect(show(broken, "2026-01-01", "2026-12-31")).toEqual(["backwards 2026-01-05T01:00+0"]);
  const many = Array.from({ length: 3000 }, (_, index) => vevent(`e${index}`, "DTSTART:19000101T000000Z", "RRULE:FREQ=DAILY;COUNT=999999999", `SUMMARY:${index}`)).flat(), started = performance.now();
  const { events, truncated } = read(...many).list(at("2026-12-01"), at("2027-01-12"), LIMIT);
  expect([events.length <= LIMIT, truncated]).toEqual([true, true]);
  const never = read(...Array.from({ length: 3000 }, (_, index) => vevent(`n${index}`, "DTSTART:20260101T000000Z", "RRULE:FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30", `SUMMARY:${index}`)).flat());
  expect(never.list(at("2026-12-01"), at("2027-01-12"), LIMIT).events).toEqual([]);
  expect(performance.now() - started).toBeLessThan(3000);
});
