// Next times of cron expressions, for crates/media/tests/cron_vectors.rs.
// Run: npx tsx bot-worker/vectors/media-cron.ts
import { writeFileSync } from "node:fs";
import { Cron } from "croner";

let state = 11062026;
const random = (limit: number) => {
  state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
  return ((state ^ (state >>> 13)) >>> 0) % limit;
};
const pick = <T>(list: readonly T[]): T => list[random(list.length)]!;

const zones = [undefined, "UTC", "Asia/Shanghai", "America/New_York", "Europe/London", "Australia/Lord_Howe", "America/Sao_Paulo", "Pacific/Apia", "Asia/Kolkata", "+08:00", "-03:30", "europe/london", "JST", "Nowhere/None"] as const;
// Around the changes of daylight saving, the ends of months and years, a skipped day.
const references = [
  "2026-12-25T03:04:05.678Z", "2026-03-08T06:59:59.000Z", "2026-03-08T06:30:00.000Z", "2026-11-01T05:30:00.000Z", "2026-11-01T06:30:00.500Z", "2026-03-29T00:59:59.999Z",
  "2026-10-25T00:30:00.000Z", "2026-10-25T01:00:00.000Z", "2026-04-04T14:45:00.000Z", "2026-10-03T15:29:00.000Z", "2018-11-04T02:59:00.000Z", "2018-02-18T01:30:00.000Z",
  "2011-12-30T09:59:00.000Z", "2024-02-28T23:59:59.000Z", "2023-12-31T23:59:59.999Z", "2080-12-31T12:00:00.000Z",
];
const expressions = [
  "* * * * *", "*/5 * * * *", "0 * * * *", "30 2 * * *", "0 2 * * *", "30 1 * * *", "15 1,2 * * *", "*/30 1-3 * * *", "0 0 * * *", "0 9 * * 1-5", "0 9 * * MON-FRI", "0 0 1 * *", "0 0 L * *", "59 23 31 12 *",
  "0 0 29 2 *", "0 0 30 2 *", "0 0 31 4 *", "0 12 13 * 5", "0 12 13 * FRI", "0 12 * * 5L", "0 12 * * 5#2", "0 12 * * MON#1", "0 12 * * 1#6", "0 12 * * L", "0 12 * * 7", "0 12 * * 0", "0 12 * * SUN", "0 12 * * sat,sun",
  "0 0 1 JAN *", "0 0 1 jan,jul *", "0 0 1 1-3/2 *", "*/15 9-17 * * 1-5", "5/10 * * * *", "0 22-2 * * *", "0/7 * * * *", "0-59/20 * * * *", "*/90 * * * *", "0 */25 * * *", "0 0 */2 * *", "0 0 1W * *", "0 0 15W * *", "0 0 LW * *", "0 0 31W * *",
  "0 0 1,15,L * *", "0 0 * * 1,3#2", "? ? * * *", "0 0 ? * *", "0 0 * * ?", "@daily", "@hourly", "@weekly", "@monthly", "@yearly", "@annually", "@midnight", "@reboot", "@every 5m", "@DAILY",
  "0 0 0 * * *", "*/10 * * * * *", "30 30 2 * * *", "59 59 23 31 12 *", "0 0 0 1 1 * 2030", "0 0 0 1 1 * 2020", "0 0 0 1 1 * 2027-2031/2", "0 0 0 29 2 * 2027", "0 0 0 * * * *", "0 0 12 * * MON 2027",
  "+0 0 13 * 5", "0 0 +13 * 5", "0 0 13 * +5", "0 12 13 * +FRI",
  "", " ", "*", "* *", "* * * *", "* * * * * * * *", "60 * * * *", "-1 * * * *", "* 24 * * *", "* * 0 * *", "* * 32 * *", "* * * 0 *", "* * * 13 *", "* * * * 8", "a b c d e", "1.5 * * * *", "1-0 * * * *", "10-5 * * * *", "*/0 * * * *", "*/-1 * * * *",
  "*/x * * * *", "1,,2 * * * *", ",1 * * * *", "1, * * * *", "1-2-3 * * * *", "1/2/3 * * * *", "1- * * * *", "-5 * * * *", "* * * * 5#", "* * * * #2", "* * * * 5#0", "* * * * 5#L", "* * * * 5#x", "* * * * 1-3#2", "* * W * *", "* * 0W * *", "* * 32W * *", "* * 1-5W * *",
  "L * * * *", "* L * * *", "* * * L *", "1# * * * *", "* * * * 1#", "*  *  *  *  *", " 0 9 * * * ", "\t0\t9 * * *", "0\u30009 * * *", "0 9 * * *\n", "0 9 * * 1–5", "0 ９ * * *", "MON * * * *", "* * MON * *", "* * * MON *", "* * * * JAN",
  "00 09 * * *", "007 * * * *", "1e1 * * * *", "0x1 * * * *", "*,5 * * * *", "*5 * * * *", "5* * * * *", "** * * * *", "*/5,7 * * * *", "7,*/20 * * * *", "0 0 L-2 * *", "0 0 L,1 * *", "0 0 2L * *", "0 0 * * 1L,3", "0 0 * * L5", "0 0 * * 0L", "0 0 * * 7L", "0 0 * * 7#1", "0 0 * * 6-7", "0 0 * * 5-1", "0 0 * * 0-7", "0 0 * * SUN-TUE",
  "0 0 0 1 1 * 1", "0 0 0 1 1 * 10000", "0 0 0 1 1 * 9999", "0 0 0 1 1 * 2030,2040", "~ * * * *", "H * * * *", "0 0 * JANUARY *", "0 0 * * MONDAY", "0 0 * * mon,wed,fri", "2026", "tomorrow",
];
const minute = ["*", "0", "30", "*/7", "5,35", "10-20", "0-30/10", "59"];
const hour = ["*", "0", "1", "2", "3", "*/6", "1-3", "9-17/4", "23"];
const day = ["*", "1", "31", "L", "10-20", "*/9", "15W", "1,29", "LW", "?"];
const month = ["*", "2", "3", "10,11", "*/5", "FEB", "4-6"];
const week = ["*", "1", "0", "7", "1-5", "SAT", "5L", "2#1", "MON#5", "L", "0,3", "+6"];
while (expressions.length < 330) expressions.push([...(random(5) === 0 ? [pick(["0", "*/20", "59", "15"])] : []), pick(minute), pick(hour), pick(day), pick(month), pick(week)].join(" "));

const next = (expression: string, timezone: string | undefined, after: string) => {
  try {
    const found = new Cron(expression, { paused: true, timezone }).nextRun(new Date(after));
    return found === null ? null : found.getTime();
  } catch (error) { return `${(error as Error).name}: ${(error as Error).message}`; }
};
const cases = expressions.map(expression => ({
  expression,
  runs: zones.map(zone => {
    const results = references.map(reference => next(expression, zone, reference));
    // One text for all when the expression or the zone is refused.
    return typeof results[0] === "string" && results.every(result => result === results[0]) ? results[0] : results;
  }),
}));
process.env.TZ === "UTC" || console.warn("run with TZ=UTC: expressions without a zone use the local one");
writeFileSync(new URL("./media-cron.json", import.meta.url), JSON.stringify({ zones: zones.map(zone => zone ?? null), references, cases }));
console.log(cases.length);
