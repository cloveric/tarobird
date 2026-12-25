/**
 * Every entry of the three copy tables in `src/codex/pi-native-commands.ts`.
 * The tables are not exported, so their text is taken out of the file and run.
 *
 *     npx tsx bot-worker/vectors/pi-native-copy.ts
 */
import { transformSync } from "esbuild";
import { readFileSync, writeFileSync } from "node:fs";

const source = readFileSync(new URL("../../src/codex/pi-native-commands.ts", import.meta.url), "utf8");
const start = source.indexOf("const number ="), end = source.indexOf("const COPY:");
if (start < 0 || end < start) throw new Error("the copy tables moved");
const { code } = transformSync(source.slice(start, end), { loader: "ts" });
const tables = new Function(`${code}\nreturn { en: EN, zh: ZH, ja: JA };`)() as Record<string, Record<string, unknown>>;

const texts = ["value", "", "two  words\nand `ticks` 日本", "x".repeat(200), "😀".repeat(50)];
const numbers = [0, 1, 1234567.5, 999.4];
/** Entries whose arguments are not all plain texts. */
const SPECIAL: Record<string, unknown[][]> = {
  narrowHint: [[30, 1234], [1, 2]],
  modelSet: [["Name", "p/m", "high", "low"], ["Name", "p/m", "high", "high"], ["Name", "p/m", "high"], ["Name", "p/m", "high", ""]],
  sessionTitle: [["id", "name"], ["id"], ["id", ""]],
  sessionMessages: [[10, 1, 2, 3], [12345, 1000, 2000, 9345]],
  sessionTokens: [[1, 2, 3, 4, 5], [1e6, 2e6, 3.4, 4.5, 1e9]],
  sessionContext: [["12.5%", 200000]],
  compactDone: [[], [1234, 99.5], [undefined, 5], [7]],
  exportJsonlDone: [["a.jsonl", 1234]],
  trustSetYes: [[true], [false], []],
  scopeProviderCount: [[1234, 0], [3, 2]],
  scopeCleared: [[true], [false]],
  treeKind: ["assistant", "toolResult", "bashExecution", "compaction", "branch_summary", "custom_message", "other", ""].map(kind => [kind]),
  bashExit: [[0], [127], [-1]],
  list: [[["a", "b"]], [["a"]], [[]]],
  sentences: [[["a", "", "b"]], [[""]], [[]]],
};
const NUMERIC = new Set(["more", "modelProviderCount", "modelListHeader", "sessionContextPending", "scopeSave"]);

const recorded = Object.fromEntries(Object.entries(tables).map(([locale, table]) => [locale, Object.entries(table).flatMap(([name, entry]) => {
  if (typeof entry === "string") return [{ name, text: entry }];
  const call = entry as (...args: unknown[]) => string;
  // The English table names every parameter.
  const arity = (tables.en[name] as Function).length;
  const lists = SPECIAL[name] ?? (NUMERIC.has(name) ? numbers.map(value => [value]) : texts.map((value, index) => Array.from({ length: arity }, (_, at) => at ? texts[(index + at) % texts.length] : value)));
  return lists.map(args => ({ name, args: Array.from(args, value => value ?? null).concat(Array(Math.max(0, 5 - args.length)).fill(null)), text: call(...args) }));
})]));
writeFileSync(new URL("./pi-native-copy.json", import.meta.url), `${JSON.stringify(recorded, null, 1)}\n`);
