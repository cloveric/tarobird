// Expected results from the original protocol code, for
// crates/protocol/tests/vectors.rs. Run: npx tsx bot-worker/vectors/protocol.ts
//
// Everything the Rust crate exports is looked up here under its TypeScript
// name: constants are compared as they are, and every schema gets inputs made
// from its own definition (each limit and the value just past it, wrong types,
// missing and unknown keys) plus the hand-written ones in protocol-cases.ts.
import { createHash } from "node:crypto";
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { z } from "zod";

import { calls, extra, frames } from "./protocol-cases.js";

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type Schema = z.core.$ZodType;
type Path = (string | number)[];
/** `[base, path, value]`; without a value the entry is removed. */
type Case = [number, Path, Json?];

const root = path.join(import.meta.dirname, "../..");
const crate = path.join(root, "bot-worker/crates/protocol/src");
const elsewhere: Record<string, string> = {
  permission_options: "state", approval_mode: "state", config_file_schema: "state", deepseek_config_source: "state", slash_command_registry: "core",
};
const snake = (name: string) => name.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase();

// Leaf values. A string schema takes the ones it accepts as good examples.
const texts = [
  "a", "A1_b-", "7", "0a1b2c3d", "f1", "s1", "c_0123456789", "hub_12", "123.45", "remote:h1:b1", "a.b:c", "voice", "project/a.html", "/tmp/web",
  "0b0a7a3e-6f3b-4c55-9a53-0d6b1c1f2a3b", "https://example.com/a?b=1", "2026-12-25T01:02:03Z", "2026-12-25T01:02:03.4+08:00", "2026-12-25",
  "abcdef0123456789".repeat(2), "abcdef0123456789".repeat(4), "AAAA", "name@example.com", "/help", "zh-CN", "P12",
  `gho_${"ab".repeat(16)}`, `hub_${"ab".repeat(32)}`, "local:b1",
];
const oddTexts = ["", " ", " a ", "a b", "é", "名", "😀", "a\n", "a\u0000", "\u007f", "-a", "_", "../x", "a/../b", "A", "a:b", "1e3", "\u00a0a\ufeff", "ftp://example.com", "project/", "project/ a", "project/a/__proto__"];
const numbers = [-1, -0.5, 0, 0.5, 1, 1.5, 2, 100, 2 ** 31, 2 ** 53 - 1, 2 ** 53, -(2 ** 53), 1e21];
const anything: Json[] = [null, true, 7, "x", [], {}];

const def = (schema: Schema): any => schema._zod.def;
const ok = (schema: Schema, value: unknown) => z.safeParse(schema, value).success;
/** Not structuredClone: a value used twice must become two. */
const copy = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T;
const checks = (schema: Schema): any[] => [def(schema), ...(def(schema).checks ?? []).map((check: any) => check._zod.def)].filter(check => check.check);
const bound = (schema: Schema, kind: string) => checks(schema).filter(check => check.check === kind);
const limits = (schema: Schema): { low: number[]; high: number[] } => ({
  low: [...bound(schema, "min_length").map(check => check.minimum), ...bound(schema, "greater_than").map(check => Number(check.value)), ...bound(schema, "length_equals").map(check => check.length)],
  high: [...bound(schema, "max_length").map(check => check.maximum), ...bound(schema, "less_than").map(check => Number(check.value)), ...bound(schema, "length_equals").map(check => check.length)],
});

/** Values the schema accepts, simplest first. `depth` counts recursive schemas. */
function good(schema: Schema, depth = 0): Json[] {
  const d = def(schema);
  const child = (inner: Schema) => good(inner, depth);
  const pick = (values: Json[]) => {
    const found = values.filter(value => ok(schema, value));
    if (found.length === 0) throw new Error(`no example for ${d.type} like ${JSON.stringify(values[0])} ${JSON.stringify(checks(schema).map(check => String(check.pattern ?? check.fn ?? check.check)))}`);
    return found;
  };
  switch (d.type) {
    case "string": return pick([...texts, ...oddTexts, ...limits(schema).low.map(count => "a".repeat(count))]).slice(0, 3);
    case "number": return pick([...numbers, ...limits(schema).low, ...limits(schema).high]).filter((_, index) => index < 3);
    case "boolean": return [true, false];
    case "null": return [null];
    case "any": case "unknown": return ["any", { nested: [1, null] }];
    case "never": return [];
    case "literal": return d.values;
    case "enum": return pick(Object.values(d.entries));
    case "optional": case "nullable": case "default": case "catch": return child(d.innerType);
    case "lazy": return depth > 1 ? [] : good(d.getter(), depth + 1); // a card element inside a card element
    case "pipe": return def(d.in).type === "transform" ? child(d.out) : child(d.in).filter(value => ok(schema, value));
    case "union": return d.options.flatMap((option: Schema) => child(option).slice(0, 2));
    case "tuple": return pick([d.items.map((item: Schema) => child(item)[0]!)]);
    case "array": {
      const items = child(d.element), least = Math.max(...limits(schema).low, 0);
      const lists = [items.slice(0, Math.max(least, 1)), Array.from({ length: least }, (_, index) => `a${index}`), Array.from({ length: least }, (_, index) => items[index % items.length]!), []];
      return pick(items.length ? lists : [[]]);
    }
    case "record": {
      const keys = child(d.keyType).slice(0, 2) as string[], values = child(d.valueType);
      return pick([Object.fromEntries(keys.map((key, index) => [key, values[index % values.length]!])), { [keys[0]!]: values[0]! }, {}]);
    }
    case "object": {
      const shape: Record<string, Schema> = d.shape, least: Record<string, Json> = {}, optional: string[] = [];
      for (const [key, inner] of Object.entries(shape)) {
        if (z.safeParse(inner, undefined).success) optional.push(key);
        else least[key] = child(inner)[0]!;
      }
      const examples = (key: string) => child(shape[key]!);
      const order = (value: Record<string, Json>) => Object.fromEntries(Object.keys(shape).filter(key => key in value).map(key => [key, value[key]!]));
      // A refinement can require one optional key, or another choice.
      let base = ok(schema, least) ? least : undefined;
      for (const key of [...optional, ...Object.keys(least)]) for (const value of base ? [] : examples(key)) if (!base && ok(schema, { ...least, [key]: value })) base = { ...least, [key]: value };
      if (!base) throw new Error(`no example for an object: ${JSON.stringify(least)} ${z.safeParse(schema, least).error?.message}`);
      let most = base;
      for (const key of optional) for (const value of examples(key)) if (!(key in most) && ok(schema, { ...most, [key]: value })) { most = { ...most, [key]: value }; break; }
      return [order(most), order(base)];
    }
    default: throw new Error(`unknown schema type ${d.type}`);
  }
}

const named = new Map<Schema, string>(), seen = new Set<string>();
const at = (value: Json, where: Path): Json => where.reduce<any>((part, key) => part?.[key], value);

/** Changes to a valid value, at every place the schema looks at. */
function* changes(schema: Schema, value: Json, where: Path, top: Schema): Generator<[Path, Json?]> {
  const d = def(schema);
  const inside = (inner: Schema, key: string | number) => changes(inner, (value as any)[key], [...where, key], top);
  if (schema !== top && named.has(schema) && !["string", "enum", "literal"].includes(d.type)) {
    // Tested under its own name; here only that it is this schema.
    yield [where, 7]; yield [where, null]; yield [where, { zz: 1 }];
    return;
  }
  switch (d.type) {
    case "optional": case "nullable": case "default": case "catch":
      if (d.type !== "optional") yield [where, null];
      return yield* changes(d.innerType, value, where, top);
    case "lazy": return yield* changes(d.getter(), value, where, top);
    case "pipe": return yield* changes(def(d.in).type === "transform" ? d.out : d.in, value, where, top);
    case "union":
      for (const option of d.options) {
        for (const other of good(option, 1).slice(0, 2)) if (JSON.stringify(other) !== JSON.stringify(value)) yield [where, other];
      }
      for (const wrong of anything) yield [where, wrong];
      const fits = d.options.find((option: Schema) => ok(option, value));
      if (fits) yield* changes(fits, value, where, top);
      return;
  }
  const kind = JSON.stringify([d.type, checks(schema).map(check => [check.check, check.format, String(check.pattern ?? ""), String(check.fn ?? ""), check.minimum, check.maximum, check.length, check.value === undefined ? "" : String(check.value), check.inclusive]), d.type === "enum" || d.type === "literal" ? [d.entries, d.values] : ""]);
  const leaf = ["string", "number", "boolean", "null", "enum", "literal"].includes(d.type), known = seen.has(kind);
  if (leaf) seen.add(kind);
  for (const wrong of leaf && known ? [null, d.type === "string" ? 7 : "x"] : anything) yield [where, wrong];
  const { low, high } = limits(schema);
  switch (d.type) {
    case "string":
      for (const count of low) if (count > 0) { yield [where, "a".repeat(count - 1)]; yield [where, "a".repeat(count)]; }
      for (const count of high) { yield [where, "a".repeat(count)]; yield [where, "a".repeat(count + 1)]; if (!known) { yield [where, "😀".repeat(count / 2)]; yield [where, "😀".repeat(count / 2) + "aa"]; yield [where, ` ${"a".repeat(count)} `]; } }
      if (!known) for (const text of [...texts, ...oddTexts]) yield [where, text];
      return;
    case "number":
      for (const count of [...low, ...high]) for (const near of [count - 1, count, count + 1, count + 0.5]) yield [where, near];
      if (!known) for (const number of numbers) yield [where, number];
      return;
    case "enum": if (!known) for (const entry of Object.values(d.entries)) yield [where, entry as Json]; return;
    case "literal": if (!known) for (const entry of d.values) yield [where, entry]; return;
    case "array": {
      const items = value as Json[], item = items[0] ?? good(d.element, 1)[0];
      if (item === undefined) return;
      for (const count of new Set([1, 2, ...low.map(count => count - 1), ...low, ...high, ...high.map(count => count + 1)])) if (count >= 0) {
        yield [where, Array.from({ length: count }, () => item)];
        if (typeof item === "string") yield [where, Array.from({ length: count }, (_, index) => `a${index}`)];
      }
      if (items.length) yield* inside(d.element, 0);
      return;
    }
    case "tuple": yield [where, [...(value as Json[]), 1]]; yield [where, (value as Json[]).slice(1)]; for (const [index, item] of d.items.entries()) yield* inside(item, index); return;
    case "record": {
      const entry = Object.values(value as object)[0] ?? good(d.valueType, 1)[0]!;
      for (const key of ["", " a ", "a b", "名", "a".repeat(129), "/tmp/a"]) yield [where, { [key]: entry }];
      yield [where, { a: null, "b c": null }];
      const key = Object.keys(value as object)[0];
      if (key !== undefined) yield* inside(d.valueType, key);
      return;
    }
    case "object":
      yield [[...where, "zz"], 1];
      yield [where, { ...(value as object), zz: 1, "b c": { d: [] } }];
      yield [where, { zz: 1 }];
      for (const [key, inner] of Object.entries(d.shape as Record<string, Schema>)) {
        if (key in (value as object)) { yield [[...where, key]]; yield* inside(inner, key); }
        // Refinements often forbid a key that is fine by itself.
        else for (const more of good(inner, 1).slice(0, 2)) yield [[...where, key], more];
      }
  }
}

function change(base: Json, where: Path, value?: Json): Json | undefined {
  if (where.length === 0) return value;
  const out = copy(base), last = where.at(-1)!, parent = at(out, where.slice(0, -1)) as any;
  if (value === undefined) delete parent[last]; else parent[last] = value;
  return out;
}

/** The error with sorted keys: tb-js writes some issues in another key order. */
const sorted = (value: any): any => Array.isArray(value) ? value.map(sorted)
  : value && typeof value === "object" ? Object.fromEntries(Object.keys(value).sort().map(key => [key, sorted(value[key])])) : value;
const digest = (text: string) => createHash("sha256").update(text).digest("hex").slice(0, 10);
/** `0` for output equal to the input, `["…"]` for other output (long ones as a digest), or the issues. */
function outcome(schema: Schema, input: unknown): Json {
  const result = z.safeParse(schema, input);
  if (!result.success) {
    const issues = result.error.issues.map(issue => `${issue.path.map(String).join(".")}:${issue.code}`).join(" ");
    // tb-js has no pattern with a message of its own.
    return result.error.message.includes("custom_agent_id_invalid") ? issues : `${issues} ${digest(JSON.stringify(sorted(JSON.parse(result.error.message))))}`;
  }
  const out = JSON.stringify(result.data);
  return out === JSON.stringify(input) ? 0 : [out && out.length > 400 ? `#${digest(out)}` : out ?? null];
}

/** Long repeated texts and lists are written as `{ "×": [part, count] }`. */
function pack(value: Json): Json {
  if (typeof value === "string") {
    if (value.length < 40) return value;
    for (const [head, tail] of [["", ""], [" ", " "], ["", "aa"]] as const) {
      const text = value.slice(head.length, value.length - tail.length), unit = text.startsWith("😀") ? "😀" : text[0]!;
      if (value === head + unit.repeat(text.length / unit.length) + tail) return { "×": [unit, text.length / unit.length, head, tail] };
    }
    return value;
  }
  if (Array.isArray(value)) {
    if (value.length > 3 && value.every(item => JSON.stringify(item) === JSON.stringify(value[0]))) return { "×": [pack(value[0]!), value.length] };
    if (value.length > 3 && value.every((item, index) => item === `a${index}`)) return { "×": [value.length] };
    return value.map(pack);
  }
  return value && typeof value === "object" ? Object.fromEntries(Object.entries(value).map(([key, item]) => [key, pack(item)])) : value;
}

const constants: Record<string, Json> = {}, schemas: Record<string, Schema> = {};
for (const file of readdirSync(crate).sort()) {
  const name = file.slice(0, -3), source = readFileSync(path.join(crate, file), "utf8");
  if (name === "lib") continue;
  const module = await import(path.join(root, "src", elsewhere[name] ?? "client-protocol", `${name.replaceAll("_", "-")}.ts`)) as Record<string, any>;
  const byName = new Map(Object.keys(module).flatMap(key => [[snake(key), key], [snake(key).toUpperCase(), key]]));
  for (const [, id] of source.matchAll(/^ *pub (?:const|static|fn) (\w+)(?:: |\(\) = )/gm)) {
    // Only the Rust version names the values of `historyReasonSchema`.
    if (id === "HISTORY_REASONS") continue;
    const key = id! in module ? id! : byName.get(id!);
    if (!key) throw new Error(`${name}::${id} has no original`);
    const value = module[key];
    if (value instanceof z.core.$ZodType) { if (schemas[id!]) throw new Error(`${id} exists twice`); schemas[id!] = value; named.set(value, id!); }
    else constants[id!] = value instanceof Set ? [...value] : value;
  }
}

let count = 0;
const validation = Object.entries(schemas).map(([name, schema]) => {
  const bases = def(schema).type === "union" ? def(schema).options.flatMap((option: Schema) => good(option)) : good(schema);
  if (bases.length === 0 || !bases.some((base: Json) => ok(schema, base))) throw new Error(`${name} has no valid example`);
  const cases = new Map<string, Case>();
  const add = (base: number, where: Path, value?: Json) => {
    if (JSON.stringify(change(bases[base], where, value) ?? null).length > 300_000 && !extra[name]) return;
    cases.set(JSON.stringify([base, where, pack(value ?? null), value === undefined]), value === undefined ? [base, where] : [base, where, value]);
  };
  bases.forEach((base: Json, index: number) => {
    add(index, [], base);
    for (const [where, value] of changes(schema, base, [], schema)) add(index, where, value);
  });
  add(0, []);
  for (const value of extra[name] ?? []) { bases.push(value); add(bases.length - 1, [], value); }
  count += cases.size;
  return {
    schema: name, bases: bases.map(pack),
    cases: [...cases.values()].map(([base, where, value]) => {
      const input = change(bases[base], where, value), whole = where.length === 0 && value !== undefined && value === bases[base];
      return [outcome(schema, input), base, ...(whole ? [] : value === undefined ? [where] : [where, pack(value)])];
    }),
  };
});
for (const name of Object.keys(extra)) if (!schemas[name]) throw new Error(`extra cases for ${name}, which is not ported`);

for (const [name, value] of Object.entries(constants)) if (JSON.stringify(value) === undefined) throw new Error(`${name} is not a constant`);
writeFileSync(path.join(root, "bot-worker/vectors/protocol.json"), `${JSON.stringify({ constants, validation, calls: calls().map(([name, args, outcome]) => [name, (args as Json[]).map(pack), JSON.stringify(outcome).length > 1500 ? digest(JSON.stringify(outcome)) : pack(outcome as Json)]), frames: frames() })}\n`);
console.log(`${Object.keys(constants).length} constants, ${validation.length} schemas, ${count} inputs, ${calls().length} calls`);
