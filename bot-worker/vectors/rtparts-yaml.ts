/** Front matter of synthetic skills, and what the `yaml` package makes of it.
 * Run: npx tsx bot-worker/vectors/rtparts-yaml.ts [count] [seed] [file] */
import { writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseDocument } from "yaml";

const [count = 2500, seed = 7] = process.argv.slice(2, 4).map(Number);
const target = process.argv[4] ?? path.join(path.dirname(fileURLToPath(import.meta.url)), "rtparts-yaml.json");
let state = seed;
const random = () => {
  state = (state + 0x6d2b79f5) | 0;
  let mixed = Math.imul(state ^ (state >>> 15), 1 | state);
  mixed = (mixed + Math.imul(mixed ^ (mixed >>> 7), 61 | mixed)) ^ mixed;
  return ((mixed ^ (mixed >>> 14)) >>> 0) / 4294967296;
};
const below = (limit: number) => Math.floor(random() * limit);
const pick = <T>(values: readonly T[]): T => values[below(values.length)]!;

/** As `skillFile` reads it: null for an error or a warning. */
function read(yaml: string): [string | null, string | null] | null {
  const doc = parseDocument(yaml, { schema: "core", uniqueKeys: true });
  if (doc.errors.length || doc.warnings.length) return null;
  let value: unknown;
  try { value = doc.toJS({ maxAliasCount: 20 }); } catch { return null; }
  const fields = value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
  const text = (field: unknown) => typeof field === "string" ? Buffer.from(field, "utf8").toString("utf8") : null;
  return [text(fields.name), text(fields.description)];
}

const written = [
  "name: a\ndescription: b", "name: a", "description: only", "", "# only a comment", "just text", "- a\n- b", "name:a", "name: a\nname: b",
  "name: |\n  a\n  b\n", "name: >\n  a\n  b\n\n  c\n", "description: |-\n  x\n\n  y\nname: z", "description: >+\n  x\n\n\nname: z", "description: |2\n    x\n  y\nname: z",
  "description: a: b\nname: x", "description: \"a: b\"\nname: x", "description: 'it''s'\nname: x", "description: it's fine\nname: x", "description: a #b\nname: x", "description: a#b\nname: x",
  "description: \"a\\nb\\u00e9\\x41\\t\"\nname: x", "description: \"bad \\q\"\nname: x", "description: \"open\nname: x", "description: 'open\nname: x",
  "description: \"a\n  b\"\nname: x", "description: a\n  b\n  c\nname: x", "description: a\n\n  b\nname: x", "description: a\nb\nname: x", "description:\n  a\n  b\nname: x",
  "name: 123", "name: 1e3", "name: 0x1F", "name: 0o17", "name: 017", "name: true", "name: yes", "name: null", "name: ~", "name:", "name: .5", "name: 1.", "name: -.inf", "name: .nan", "name: +12", "name: 1_000", "name: 12:30:45",
  "name: 2026-01-01", "name: !!str 123", "name: !!int 123", "name: !!int abc", "name: !!float 1.5", "name: !!bool true", "name: !!null ''", "name: !foo bar", "name: ! 12", "name: !!binary YQ==", "name: !!js 1",
  "name: &a x\ndescription: *a", "description: *a\nname: &a x", "name: x\ndescription: *missing", "a: &a x\nb: &a y\nname: *a", "x: &x [1, 2]\ny: *x\nname: a", "a: &a\n  name: q\nname: x\nb: *a",
  "name: @a", "name: `a`", "name: %a", "name: a%", "name: ,a", "name: ]a", "name: }a", "name: [a", "name: {a", "name: [a]", "name: {a: b}", "name: [a, b\nother: c", "name: *", "name: **bold**", "name: *.md", "name: & b", "name: &", "name: !", "name: |", "name: >", "name: ?", "name: ? a", "name: -", "name: - a", "name: -a", "name: ?a", "name: :a", "name: a:", "name: a: ", "name: a:b", "name: \"a\" b", "name: 'a' 'b'", "name: \"a\"#c", "name: \"a\" #c", "name: a, b", "name: a [b]", "name: a {b}",
  "name:\ta", "name: a\t", "\tname: a", " name: a\n description: b", " name: a\ndescription: b", "name: a\n description: b", "name: a\n  description: b", "a:\n\tb: c\nname: x", "a:\n  - b\n  - c\nname: x", "a:\n- b\n- c\nname: x", "a:\n    b: c\n  d: e\nname: x", "a:\n  b: c\n d: e\nname: x", "a: b\n- c\nname: x", "- a\nname: x",
  "? name\n: a", "? a\nname: x", "? [a, b]\n: c\nname: x", "\"name\": a", "'name': a", "name : a", "\"name\":a", "{name: a, description: b}", "{name: a}\ndescription: b", "{\"name\":\"a\"}", "{name: a, name: b}", "{name}", "[name: a]", "a: {b: 1, b: 2}\nname: x", "a: {b: 1, c: {b: 2}}\nname: x", "a: {b, c}\nname: x", "a: {b: 1,, c: 2}\nname: x", "a: [1,,2]\nname: x", "a: [1,2,]\nname: x", "a: [b: c]\nname: x", "a: [\n  b,\n  c\n]\nname: x", "a: [\nb\n]\nname: x", "a: {\n  b: c\n}\nname: x",
  "a:\n  b: 1\n  b: 2\nname: x", "1: a\n\"1\": b\nname: x", "1: a\n1: b\nname: x", "1: a\n0x1: b\nname: x", "true: a\nTrue: b\nname: x", ": a\n~: b\nname: x", ": a\nname: x", ".nan: a\n.nan: b\nname: x", "0: a\n-0: b\nname: x",
  "---\nname: a", "name: a\n...", "name: a\n...\nb: c", "name: a\n---x", "%YAML 1.2\n---\nname: a", "%YAML 1.1\n---\nname: yes", "%FOO\n---\nname: a", "%TAG ! tag:x,2000:\n---\nname: !a b", "name: a\r\ndescription: b", "description: |\r\n  a\r\n  b\r\nname: x", "\ufeffname: a", "name: a\u0000b", "name: a\u0007b", "name: \"a\u0007b\"", "name: 中文\ndescription: 说明：一二三", "name: é\u2028x", "name: a\u0085b", "name: 🙂", "name: \"\\ud83d\\ude42\"", "name: \"\\ud83d\"",
  "name: a\n\n\n# c\n\ndescription: b\n", "name: a # c\n# d\ndescription: b", "description: |\n  # not a comment\nname: x", "description: >\n  a\n   b\n  c\nname: x", "description: |\n\n  a\nname: x", "description: |\n    \n  a\nname: x", "description: | # c\n  a\nname: x", "description: |a\n  b\nname: x", "description: |\nname: x", "description: >-\nname: x", "description: |\n a\n  b\nname: x", "description: |\n  a\n b\nname: x",
  "allowed-tools: Bash(git:*), Read\nname: x", "allowed-tools: [Bash, Read]\nname: x", "allowed-tools:\n  - Bash(git add:*)\n  - Read\nname: x", "metadata:\n  a: \"1\"\n  b:\n    c: [d, e]\nname: x\ndescription: Use when: something", "description: Use this when \"x: y\" happens\nname: x", "description: \"Use when\" x\nname: x", "version: 1.0.0\nname: x", "license: MIT\nname: x\ndescription: >-\n  One two\n  three. Use when: always\n", "<<: {name: b}\ndescription: x", "a: &a {name: b}\n<<: *a",
  "name: a\n" + Array.from({ length: 21 }, (_, i) => `k${i}: *q`).join("\n"), "q: &q z\nname: a\n" + Array.from({ length: 19 }, (_, i) => `k${i}: *q`).join("\n"), "q: &q z\nname: a\n" + Array.from({ length: 20 }, (_, i) => `k${i}: *q`).join("\n"),
  "a: &a [z]\nb: &b [*a, *a]\nc: &c [*b, *b, *b]\nd: &d [*c, *c]\nname: x", `${"x".repeat(1025)}: a\nname: x`, `name: x\ndescription: ${"[".repeat(40)}${"]".repeat(40)}`,
];

const words = ["a", "b", "Use", "when:", "x:", "y", "#c", "# c", "-", "- z", "it's", "\"q\"", "'s'", "\"", "'", "[l]", "[", "]", "{m: n}", "{", "}", ",", "*", "*a", "&a", "!t", "!!str", "|", ">", "%", "@", "`", "~", "null", "true", "12", "1.5", ":", "::", "http://e.x/y", "Bash(git:*)", "中文", "\\n", "\t", "  ", "?", "<<", "...", "---", "🙂", "a:b", "(e.g. x)", "–", "$HOME", "=", "a\\", "/p/q"];
const keys = ["name", "description", "allowed-tools", "license", "version", "metadata", "a", "b", "\"name\"", "name ", "Name", "1", "user-invocable", "argument-hint", "model", "- name", "*a", "&a name", "!!str name"];
const sentence = () => Array.from({ length: 1 + below(5) }, () => pick(words)).join(pick([" ", " ", " ", "  ", ""]));
const plain = () => pick(["simple", "Use this skill to do a thing", "a, b and c", "Does X (Y) & Z", "one - two", "12 things", "v1.2.3", "What? This!", "50% off", "a/b\\c", "don't", "say \"hi\"", "x; y"]);
const quoted = () => pick([`"${plain().replaceAll("\"", "\\\"")}"`, `'${plain().replaceAll("'", "''")}'`, `"${sentence()}"`, `'${sentence()}'`]);
const indented = (indent: string) => Array.from({ length: 1 + below(4) }, () => pick([indent, indent, indent, `${indent} `, "", " "]) + pick([sentence, plain, plain, plain, () => ""])()).join("\n");
const value = () => pick<() => string>([
  plain, plain, plain, plain, plain, sentence, quoted, quoted, quoted, () => "", () => `${pick(["|", ">", "|-", ">-", "|+", ">+", ">1", "|2", ">-2"])}${pick(["", "", " # c", " x"])}\n${indented(pick(["  ", "  ", "    ", " ", "\t"]))}`,
  () => `\n${indented("  ")}`, () => `${plain()}\n${indented("  ")}`, () => `[${plain()}, ${sentence()}]`, () => `\n  - ${plain()}\n  - ${sentence()}`, () => `\n  ${pick(keys)}: ${plain()}\n  ${pick(keys)}: ${sentence()}`, () => `{${pick(keys)}: ${plain()}, ${pick(keys)}: ${sentence()}}`,
  () => `"${plain().replaceAll("\"", "")}\n${indented("  ").replaceAll("\"", "")}"`, () => `&a ${plain()}`, () => "*a", () => `!!str ${plain()}`,
])();
function generate(): string {
  const lines = Array.from({ length: 1 + below(3) }, () => `${pick([...Array<string>(20).fill(""), " ", "  ", "# "])}${pick(keys)}${pick([...Array<string>(20).fill(":"), "", " :"])}${pick([...Array<string>(12).fill(" "), "", "  ", "\t"])}${value()}`);
  // Most cases have at least one ordinary field, so that the result shows.
  if (random() < 0.6) lines.splice(below(lines.length + 1), 0, `name: ${plain()}`);
  let yaml = lines.join(pick(["\n", "\n", "\n", "\n\n", "\r\n"]));
  if (random() < 0.15) { const at = below(yaml.length + 1); yaml = yaml.slice(0, at) + pick(words) + yaml.slice(at + below(3)); }
  return Buffer.from(yaml, "utf8").toString("utf8");
}

process.removeAllListeners("warning");
const cases = new Map<string, ReturnType<typeof read>>();
for (const yaml of written) cases.set(yaml, read(yaml));
while (cases.size < count) { const yaml = generate(); if (!cases.has(yaml)) cases.set(yaml, read(yaml)); }
writeFileSync(target, `[\n${[...cases].map((entry) => JSON.stringify(entry)).join(",\n")}\n]\n`);
const usable = [...cases.values()].filter(Boolean).length;
console.log(`${cases.size} cases, ${usable} without an error`);
