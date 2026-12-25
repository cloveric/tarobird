// Expected results from the real JavaScript runtime and the installed Zod, for
// crates/js/tests/vectors.rs. Run: node bot-worker/vectors/js.mjs
import { writeFileSync } from "node:fs";
import path from "node:path";
import { z } from "zod";

const texts = ["", "abc", "  hi\u00a0\ufeff", "你好，世界", "a😀b👨‍👩‍👧c", "é e\u0301", "line1\nline2\r\n", "%20 a+b/c?d=e&f", "Ünï", "x".repeat(30)];
const strings = texts.flatMap(text => [0, 1, 2, 3, 5, -1, -2, -4].flatMap(start => [undefined, 0, 2, 3, 4, -1, -2].map(end => {
  const cut = text.slice(start, end);
  return { text, start, end: end ?? null, out: cut.isWellFormed() ? cut : null };
}))).filter(entry => entry.out !== null);
const plain = texts.map(text => ({ text, length: text.length, trim: text.trim(), uriPart: encodeURIComponent(text), uri: encodeURI(text), nfc: text.normalize("NFC"), nfkc: text.normalize("NFKC"), graphemes: [...new Intl.Segmenter().segment(text)].map(part => part.segment), pretty: JSON.stringify({ text, list: [], none: {} }, null, 2) }));
const numbers = [0, -0, 1, -1.5, 0.1, 1e21, 1e-7, 123456789.125, 2 ** 53, 1.005, 2.5, 0.5, 1.45, 0.125, 1234567, 999.9996, -4321.5].map(value => ({ value, text: String(value), json: JSON.stringify({ value }), fixed: [0, 1, 2, 3].map(digits => value.toFixed(digits)), grouped: value.toLocaleString("en-US") }));
const paths = ["/a/b/../c", "a//b/./c/", "", "/", "../x/..", "/..", "a/b.tar.gz", ".bashrc", "/x/.git", "dir/", "...", "a.", "/a/b/"].map(text => ({ text, normalize: path.posix.normalize(text), dirname: path.posix.dirname(text), basename: path.posix.basename(text), extname: path.posix.extname(text), absolute: path.posix.isAbsolute(text), joined: path.posix.join("/root", text, "end"), relative: path.posix.relative("/a/q", path.posix.resolve("/z", text)) }));
const regex = [
  ["(\\d+)-(\\d+)", "g", "1-2 and 33-44", "$2:$1$$$&"], ["\\s+", "g", " a  b\u00a0c ", "_"], ["(?<!a)b", "g", "ab bb cb", "X"], ["\\p{L}+", "gu", "né 中文 42 ok", "<$&>"],
  ["^x", "gm", "x\nx\nyx", "z"], ["(a)|(b)", "g", "abc", "[$1|$2]"], ["", "g", "ab", "-"], ["b", "", "abcb", "$&$&"], ["[，。]", "g", "你，好。", ""], ["(?=c)", "g", "abcabc", "|"],
].map(([source, flags, text, template]) => ({ source, flags, text, template, out: text.replace(new RegExp(source, flags), template), split: text.split(new RegExp(source, flags.replace("g", ""))).map(part => part ?? "") }));
const compare = ["b", "a", "B", "A", "ä", "z", "Z", "10", "9", "_x", "a b", "ab", "Codex", "claude", "kimi", "é", "e", "f"];
// `Date.parse` takes nearly everything: forms that are in use, random ones and
// damaged ones, in time zones with every kind of clock change.
const zones = ["UTC", "Asia/Shanghai", "America/New_York", "Europe/London", "Europe/Dublin", "Australia/Lord_Howe", "America/Sao_Paulo", "Pacific/Apia", "Asia/Kolkata", "America/St_Johns", "Antarctica/Troll", "Asia/Tehran"];
const clockChanges = ["2026-03-08T02", "2026-11-01T01", "2026-03-29T01", "2026-10-25T01", "2026-04-05T01", "2026-10-04T02", "2018-11-04T00", "2018-02-17T23", "2011-12-30T00", "2011-12-29T23", "2022-03-22T00", "2022-09-21T23", "2006-10-29T00", "1941-03-15T00", "1986-05-04T02", "1970-01-01T00"];
function dateTexts(count, seed) {
  const random = below => { // mulberry32
    seed = (seed + 0x6d2b79f5) | 0;
    let mixed = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
    return ((mixed ^ (mixed >>> 14)) >>> 0) % below;
  };
  const pick = list => list[random(list.length)], maybe = (odds, text) => random(odds) ? "" : typeof text === "function" ? text() : text;
  const pad = (value, length) => String(value).padStart(length, "0"), upTo = (last, length = 2) => pad(random(last + 1), length);
  const months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec", "January", "June", "SEPT", "december", "Marchtember", "ju"];
  const names = ["Z", "z", "UTC", "GMT", "UT", "CST", "cdt", "EST", "EDT", "MST", "MDT", "PST", "PDT", "CEST", "BST", "T", "AM", "pm", "A.M.", "a.m", "Sat", "Saturday,", "at", "@", "[", "é", "中午", "年", "Zz", "UTCx"];
  const spaces = [" ", " ", " ", "  ", "", "\t", "\u00a0", "\u2028", "\u3000", ", ", ",", "/", ".", "-", "_", ";", "\n"];
  const year = () => pick([() => upTo(9999, 4), () => String(1900 + random(200)), () => String(2020 + random(12)), () => String(random(120)), () => upTo(99), () => `${pick(["+", "-"])}${upTo(300000, 6)}`, () => `+00${1900 + random(200)}`, () => String(random(300000)), () => "-000000"])();
  const zone = () => pick([() => "Z", () => "z", () => `${pick(["+", "-"])}${upTo(25)}:${upTo(62)}`, () => `${pick(["+", "-"])}${upTo(2400, 4)}`, () => `${pick(["+", "-"])}${random(20)}`, () => ` ${pick(["GMT", "UTC", ""])}${pick(["+", "-", " +"])}${pick([upTo(14), upTo(1400, 4), "800", "12345", "8:30", "5::30", ""])}`, () => ` ${pick(names)}`, () => `${maybe(2, " ")}(${pick(["CST", "China Standard Time", "a (b) c", "(", ""])}${maybe(9, "x") || ")"}`])();
  const time = () => `${upTo(25)}:${upTo(61)}${maybe(3, "") || `:${upTo(61)}${maybe(2, () => `${pick([".", ".", ".", ",", ":"])}${pick([upTo(9, 1), upTo(99), upTo(999, 3), upTo(999999, 6), "0001234567890", "9999999999999"])}`)}`}`;
  const forms = [
    () => `${year()}-${upTo(13)}-${upTo(32)}T${time()}${maybe(3, "") || zone()}`,
    () => `${1970 + random(80)}-${pad(1 + random(12), 2)}-${pad(1 + random(31), 2)}${pick(["T", "T", " ", "t", ""])}${maybe(6, "") || `${upTo(23)}:${upTo(59)}${maybe(2, () => `:${upTo(59)}`)}${maybe(2, () => `.${upTo(999, 3)}`)}`}${maybe(2, zone)}`,
    () => { const at = pick(clockChanges); return `${at.slice(0, 11).replace("T", pick(["T", " "]))}${pad((Number(at.slice(11)) + random(4)) % 24, 2)}:${upTo(59)}${maybe(2, () => `:${upTo(59)}`)}`; },
    () => `${year()}${pick(["-", "/", ".", "", " "])}${maybe(6, "") || upTo(13)}${maybe(4, "") || `${pick(["-", "/", ".", " "])}${upTo(32)}`}${maybe(2, () => ` ${time()}`)}${maybe(3, zone)}`,
    () => `${random(14)}${pick(["/", "-", "."])}${random(33)}${maybe(3, "") || `${pick(["/", "-", "."])}${year()}`}${maybe(2, () => `${pick([" ", ", ", "T"])}${time()}`)}${maybe(3, () => `${maybe(2, " ")}${pick(["AM", "PM", "am", "p.m."])}`)}${maybe(3, zone)}`,
    () => `${maybe(2, () => pick(["Sat, ", "Sun ", "Freitag "]))}${random(33)}${pick([" ", "-", ". ", "th "])}${pick(months)}${pick([" ", "-", ", ", " '"])}${year()}${maybe(2, () => ` ${time()}`)}${maybe(2, zone)}`,
    () => `${maybe(2, () => pick(["Sat ", "Saturday, "]))}${pick(months)} ${upTo(32)}${pick([" ", ", "])}${maybe(5, "") || year()}${maybe(2, () => ` ${time()}`)}${maybe(3, () => ` ${pick(["AM", "PM"])}`)}${maybe(2, zone)}${maybe(4, zone)}`,
    () => Array.from({ length: 1 + random(7) }, () => pick([time, year, zone, () => upTo(59), () => String(random(70)), () => pick(months), () => pick(names), () => `${random(24)}:`, () => pick(["+", "-", ":", "::", ".", "(", ")", "0", "\0", "😀"])])() + pick(spaces)).join(""),
  ];
  return Array.from({ length: count }, () => {
    let text = pick(forms)();
    for (let changes = random(3) ? 0 : 1 + random(2); changes > 0; changes--) {
      const at = random(text.length + 1);
      text = text.slice(0, at) + pick(["", "", " ", "0", "1", "9", ":", "-", "+", ".", "T", "Z", "a", "(", ")", "/", "\u2029"]) + text.slice(at + random(2));
    }
    return text.isWellFormed() ? text : text.toWellFormed();
  });
}
const parsed = text => Number.isNaN(Date.parse(text)) ? null : Date.parse(text);
const localDates = (count, seed) => zones.flatMap((zone, index) => {
  process.env.TZ = zone;
  // `parse_in` knows the clock changes until 2099.
  const isKnown = out => out === null || out < Date.UTC(2099, 0) || new Set([0, 6].map(month => new Date(new Date(out).getFullYear(), month).getTimezoneOffset())).size === 1;
  return dateTexts(count, seed + index).map(text => ({ zone, text, out: parsed(text) })).filter(({ out }) => isKnown(out));
});
if (process.argv[2] === "dates") { // node js.mjs dates <count per zone> <seed> <file>: for a larger comparison
  writeFileSync(process.argv[5], localDates(Number(process.argv[3]), Number(process.argv[4])).map(entry => `${JSON.stringify(entry)}\n`).join(""));
  process.exit();
}
const dates = localDates(250, 1);
process.env.TZ = "UTC";
dates.push(...["2026-12-25", "2026-12-25T01:02:03Z", "2026-12-25T01:02:03.456+08:00", "2026-12-25T01:02:03.4567891Z", "nope", "", "2026-13-01", "2026/06/13 09:00", "2026-06-13 09:00", " 2026-06-13", "13 Jun 2026", "Jun 13, 2026 9:00 PM", "Sat Jun 13 2026 09:00:00 GMT+0800 (CST)", "Sat, 13 Jun 2026 09:00:00 +0800", "6/13/26", "6/13/68", "Jun 13", "2026-02-30", "2026-02-30T00:00:00Z", "2026-04-31T24:00:00", "2026-04-30T24:00:01", "2026-06-13T09:00+0800", "2026-06-13T9:00", "2026", "2026-06", "12:30", "1/2/3 4:5:6.7", "+275760-09-13T00:00:00Z", "+275760-09-13T00:00:00.001Z", "-271821-04-20", "-271821-04-19", "275760/9/13 00:00", "275761/1/1"].map(text => ({ zone: "UTC", text, out: parsed(text) })));
const isos = [0, 1, 1766624523456, -1].map(ms => ({ ms, out: new Date(ms).toISOString() }));

const id = z.string().min(1).max(8).regex(/^[A-Za-z0-9_-]+$/);
const schemas = {
  absent: z.object({ a: z.unknown() }), absentOptional: z.object({ a: z.unknown().optional(), b: z.unknown().nullable() }), absentUnion: z.object({ a: z.union([z.string(), z.unknown()]) }).strict(), absentCaught: z.object({ a: z.unknown().catch(1), b: z.unknown().transform(() => 1) }),
  id, trimmed: z.string().trim().min(1).max(5), int: z.number().int().positive().safe(), range: z.number().min(0).max(10), literal: z.literal("x"), literals: z.literal([1, "a"]), choice: z.enum(["a", "b"]), one: z.enum(["only"]),
  object: z.object({ b: id, a: z.number().optional(), c: z.boolean().default(true) }), strict: z.object({ a: z.string() }).strict(), loose: z.object({ z: z.string().optional() }).passthrough(),
  array: z.array(id).min(1).max(2), record: z.record(z.string().min(2), z.number()), union: z.union([z.string(), z.number().int()]), unionObjects: z.union([z.object({ a: z.string() }).strict(), z.object({ b: z.number() }).strict()]),
  tagged: z.discriminatedUnion("type", [z.object({ type: z.literal("a"), n: z.number() }), z.object({ type: z.enum(["b", "c"]), s: z.string() }).strict()]),
  nullable: z.string().nullable(), nullish: z.string().nullish(), caught: z.number().catch(7), json: z.json(), uuid: z.string().uuid(), url: z.string().url(), datetime: z.iso.datetime(), datetimeOffset: z.iso.datetime({ offset: true }), length: z.string().length(3), coerce: z.coerce.number().int(),
  refined: z.object({ a: z.number(), b: z.number() }).refine(value => value.a < value.b, { path: ["b"], message: "order" }), checked: z.array(z.string()).superRefine((list, ctx) => { if (new Set(list).size !== list.length) ctx.addIssue({ code: "custom", path: [1], message: "duplicate" }); }),
  transform: z.string().transform(text => text.length).pipe(z.number().min(2)), minThenRefine: z.string().min(3).refine(text => text.startsWith("a"), "must be a"), extended: z.object({ a: z.string(), b: z.string() }).extend({ a: z.number(), c: z.string() }), partial: z.object({ a: z.string(), b: z.number() }).partial(),
};
const inputs = [undefined, null, true, "", "x", "a", "abc", "abcdefghijk", "  hi  ", "a b", 0, 1, 1.5, -1, 11, 2 ** 53, "5", [], ["a"], ["a", "a"], ["a", "b", "c"], ["", 1], {}, { a: 1 }, { a: "s" }, { b: 1 }, { b: "ok", a: 2, extra: 1 }, { b: "ok", c: false }, { a: 2, b: 1 }, { a: 1, b: 2 }, { type: "a", n: 1, more: 2 }, { type: "b", s: "x", more: 1 }, { type: "q" }, { zz: 1, z: "y", y: null }, { k: 1, key: "no" }, { a: "s", x: 1, y: 2 }, "0b0a7a3e-6f3b-4c55-9a53-0d6b1c1f2a3b", "https://example.com/a?b", "not a url", "2026-12-25T01:02:03Z", "2026-12-25T01:02:03+08:00", "2026-02-30T01:02:03Z", { a: 1, c: "c", b: "b" }];
const validation = Object.entries(schemas).flatMap(([name, schema]) => inputs.map(input => {
  const result = schema.safeParse(input);
  return { schema: name, missing: input === undefined, input: input ?? null, ok: result.success, out: result.success ? JSON.stringify(result.data) ?? null : null, error: result.success ? null : result.error.message };
}));
writeFileSync(new URL("./js.json", import.meta.url), JSON.stringify({ strings, plain, numbers, paths, regex, compare: { input: compare, out: [...compare].sort((a, b) => a.localeCompare(b, "en")) }, dates, isos, validation }) + "\n");
