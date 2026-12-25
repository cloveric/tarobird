import type { CalendarLinkReader } from "../../src/hub/calendar-feeds.js";
import { PublicWebError } from "../../src/hub/public-web.js";

/** Calendar files as Outlook publishes them, with invented content. */
export const CHINA = ["BEGIN:VTIMEZONE", "TZID:China Standard Time", "BEGIN:STANDARD", "DTSTART:16010101T000000", "TZOFFSETFROM:+0800", "TZOFFSETTO:+0800", "END:STANDARD", "BEGIN:DAYLIGHT", "DTSTART:16010101T000000", "TZOFFSETFROM:+0800", "TZOFFSETTO:+0800", "END:DAYLIGHT", "END:VTIMEZONE"];
export const PACIFIC = ["BEGIN:VTIMEZONE", "TZID:Pacific Standard Time", "BEGIN:STANDARD", "DTSTART:16010101T020000", "TZOFFSETFROM:-0700", "TZOFFSETTO:-0800", "RRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=1SU;BYMONTH=11", "END:STANDARD", "BEGIN:DAYLIGHT", "DTSTART:16010101T020000", "TZOFFSETFROM:-0800", "TZOFFSETTO:-0700", "RRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=2SU;BYMONTH=3", "END:DAYLIGHT", "END:VTIMEZONE"];
export const vevent = (uid: string, ...lines: string[]): string[] => ["BEGIN:VEVENT", `UID:${uid}`, ...lines, "END:VEVENT"];
export const vcalendar = (...lines: string[]): string => ["BEGIN:VCALENDAR", "METHOD:PUBLISH", "PRODID:Microsoft Exchange Server 2010", "VERSION:2.0", "X-WR-CALNAME:Calendar", ...lines, "END:VCALENDAR", ""].join("\r\n");

/** Published calendars in memory: what each link answers, and how often it was read. */
export class FakeLinks {
  readonly files = new Map<string, string | (() => never)>();
  readonly reads: string[] = [];
  delay = 0;
  read: CalendarLinkReader = async url => {
    this.reads.push(url);
    if (this.delay) await new Promise(resolve => setTimeout(resolve, this.delay));
    const file = this.files.get(url);
    if (file === undefined) throw new PublicWebError("preview_http_error", 404);
    return { url, mime: "text/calendar", body: Buffer.from(typeof file === "string" ? file : file()) };
  };
}
