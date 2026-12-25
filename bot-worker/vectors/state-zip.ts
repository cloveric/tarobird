// Records what src/runtime/zip-archive.ts does with well-formed, odd and
// damaged archives. Run with `npx tsx bot-worker/vectors/state-zip.ts`.
import { createHash } from "node:crypto";
import { mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { crc32, deflateRawSync } from "node:zlib";

import { extractZipArchive } from "../../src/runtime/zip-archive.js";

type Entry = {
  raw: Buffer; data?: Buffer; stored?: boolean; flags?: number; localFlags?: number; extra?: Buffer; attr?: number; comment?: Buffer;
  size?: number; packed?: Buffer; crc?: number; localCrc?: number; method?: number; offset?: number; compressed?: number;
};
type Options = { zip64?: boolean; comment?: Buffer; prefix?: Buffer; suffix?: Buffer; count?: number };

function build(entries: Entry[], options: Options = {}): Buffer {
  const parts: Buffer[] = [options.prefix ?? Buffer.alloc(0)], central: Buffer[] = [];
  let at = parts[0]!.length;
  for (const e of entries) {
    const data = e.data ?? Buffer.alloc(0), packed = e.packed ?? (e.stored ? data : data.length ? deflateRawSync(data) : data);
    const method = e.method ?? (e.stored || !packed.length ? 0 : 8), crc = e.crc ?? crc32(data), size = e.size ?? data.length, extra = e.extra ?? Buffer.alloc(0);
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50, 0); local.writeUInt16LE(20, 4); local.writeUInt16LE(e.localFlags ?? e.flags ?? 0, 6); local.writeUInt16LE(method, 8);
    local.writeUInt32LE(e.localCrc ?? crc, 14); local.writeUInt32LE(packed.length, 18); local.writeUInt32LE(Math.min(size, 0xffffffff), 22); local.writeUInt16LE(e.raw.length, 26);
    const head = Buffer.alloc(46);
    head.writeUInt32LE(0x02014b50, 0); head.writeUInt16LE(0x0314, 4); head.writeUInt16LE(20, 6); head.writeUInt16LE(e.flags ?? 0, 8); head.writeUInt16LE(method, 10);
    head.writeUInt32LE(crc, 16); head.writeUInt32LE(e.compressed ?? packed.length, 20); head.writeUInt32LE(size, 24); head.writeUInt16LE(e.raw.length, 28);
    head.writeUInt16LE(extra.length, 30); head.writeUInt16LE(e.comment?.length ?? 0, 32); head.writeUInt32LE((e.attr ?? 0) >>> 0, 38); head.writeUInt32LE(e.offset ?? at, 42);
    parts.push(local, e.raw, packed); central.push(head, e.raw, extra, e.comment ?? Buffer.alloc(0));
    at += 30 + e.raw.length + packed.length;
  }
  const directory = Buffer.concat(central), count = options.count ?? entries.length;
  parts.push(directory);
  if (options.zip64) {
    const record = Buffer.alloc(56), locator = Buffer.alloc(20);
    record.writeUInt32LE(0x06064b50, 0); record.writeBigUInt64LE(44n, 4); record.writeBigUInt64LE(BigInt(count), 24); record.writeBigUInt64LE(BigInt(count), 32);
    record.writeBigUInt64LE(BigInt(directory.length), 40); record.writeBigUInt64LE(BigInt(at), 48);
    locator.writeUInt32LE(0x07064b50, 0); locator.writeBigUInt64LE(BigInt(at + directory.length), 8); locator.writeUInt32LE(1, 16);
    parts.push(record, locator);
  }
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50, 0);
  end.writeUInt16LE(options.zip64 ? 0xffff : count, 8); end.writeUInt16LE(options.zip64 ? 0xffff : count, 10);
  end.writeUInt32LE(options.zip64 ? 0xffffffff : directory.length, 12); end.writeUInt32LE(options.zip64 ? 0xffffffff : at, 16);
  end.writeUInt16LE(options.comment?.length ?? 0, 20);
  parts.push(end, options.comment ?? Buffer.alloc(0), options.suffix ?? Buffer.alloc(0));
  return Buffer.concat(parts);
}

const text = (value: string) => Buffer.from(value), hex = (value: string) => Buffer.from(value, "hex");
function unicodePath(raw: Buffer, name: Buffer | string, change: { crc?: number; version?: number } = {}): Buffer {
  const bytes = Buffer.from(name as string), extra = Buffer.alloc(9 + bytes.length);
  extra.writeUInt16LE(0x7075, 0); extra.writeUInt16LE(5 + bytes.length, 2); extra[4] = change.version ?? 1; extra.writeUInt32LE(change.crc ?? crc32(raw), 5); bytes.copy(extra, 9);
  return extra;
}
function zip64Extra(...values: bigint[]): Buffer {
  const extra = Buffer.alloc(4 + 8 * values.length);
  extra.writeUInt16LE(1, 0); extra.writeUInt16LE(8 * values.length, 2); values.forEach((value, at) => extra.writeBigUInt64LE(value, 4 + 8 * at));
  return extra;
}
const file = (name: string, data = "content of a file", more: Partial<Entry> = {}): Entry => ({ raw: text(name), data: text(data), ...more });
const named = (raw: string, name: string, data = "x", change = {}): Entry => ({ raw: text(raw), data: text(data), extra: unicodePath(text(raw), name, change) });
const long = "the same line again and again\n".repeat(400);

const archives: Array<[string, Buffer]> = [
  ["plain", build([file("a.txt"), file("dir/"), file("dir/b.txt", long), file("c.bin", "stored", { stored: true })])],
  ["empty archive", build([])],
  ["empty file", build([file("empty", "")])],
  ["deflated empty file", build([{ raw: text("empty"), packed: deflateRawSync(Buffer.alloc(0)), method: 8 }])],
  ["directory with data", build([file("dir/", "ignored")])],
  ["backslash directory", build([file("dir\\"), file("dir\\x.txt")])],
  ["root marker", build([file("./", ""), file("readme.txt")])],
  ["root marker without slash", build([file(".", "")])],
  ["dots inside", build([file("a/./b//c.txt"), file("a/x..y/..z.txt")])],
  ["parent", build([file("../escape.txt")])],
  ["inner parent", build([file("safe/../../escape.txt")])],
  ["harmless parent", build([file("safe/../inside.txt")])],
  ["absolute", build([file("/absolute.txt")])],
  ["unc", build([file("\\\\host\\share\\x")])],
  ["drive", build([file("C:\\outside.txt")])],
  ["drive relative", build([file("c:outside.txt")])],
  ["control character", build([file("a\nb.txt")])],
  ["nul character", build([file("a\0b.txt")])],
  ["no name", build([file("")])],
  ["unix names", build([file("src/aux.c"), file("notes 10:30.txt"), file("trailing dot."), file("trailing space ")])],
  ["same name", build([file("a.txt"), file("a.txt")])],
  ["same directory", build([file("d/"), file("d\\")])],
  ["same directory twice raw", build([file("d/"), file("d/")])],
  ["case collision", build([file("Same.txt"), file("sAME.txt")])],
  ["sigma collision", build([file("ΑΣ"), file("ας")])],
  ["normal form collision", build([file("caf\u00e9"), file("cafe\u0301")])],
  ["dot collision", build([file("a.txt"), file("./a.txt")])],
  ["file and directory", build([file("a"), file("a/")])],
  ["directory and file", build([file("a/"), file("a")])],
  ["file under file", build([file("a"), file("a/b")])],
  ["symbolic link", build([file("link", "target", { attr: (0o120777 << 16) >>> 0 })])],
  ["executable", build([file("run", "x", { attr: (0o100755 << 16) >>> 0 })])],
  ["encrypted", build([file("a.txt", "x", { flags: 1 })])],
  ["encrypted after unsafe", build([file("../a.txt"), file("b", "x", { flags: 1 })])],
  ["encrypted directory", build([file("d/", "", { flags: 1 })])],
  ["flagged utf-8", build([{ raw: text("中文-🙂.txt"), data: text("1"), flags: 0x800 }])],
  ["flagged but not utf-8", build([{ raw: hex("d7cac1cf"), data: text("1"), flags: 0x800 }])],
  ["unflagged utf-8", build([{ raw: text("资料-🙂.txt"), data: text("1") }])],
  ["byte order mark", build([{ raw: text("\ufeffname.txt"), data: text("1"), flags: 0x800 }])],
  ["gbk", build([{ raw: hex("d7cac1cf2e747874"), data: text("1") }])],
  ["gb18030 four bytes", build([{ raw: hex("d7ca8232a6332e747874"), data: text("1") }])],
  ["cp437", build([{ raw: hex("636166822e747874"), data: text("1") }])],
  ["cp437 all high", build([{ raw: Buffer.from(Array.from({ length: 128 }, (_, at) => at + 128)), data: text("1") }])],
  ["gbk without Chinese", build([{ raw: hex("a3c1a3c2"), data: text("1") }])],
  ["unicode path", build([{ raw: hex("c4bfc2bc2fbcd72e646f6378"), extra: unicodePath(hex("c4bfc2bc2fbcd72e646f6378"), "目录/甲.docx"), data: text("1") }])],
  ["unicode path unsafe", build([named("safe.txt", "../escape.txt")])],
  ["unicode path stale", build([named("plain.txt", "../outside.txt", "1", { crc: 0 })])],
  ["unicode path version 2", build([named("plain.txt", "other.txt", "1", { version: 2 })])],
  ["unicode path not utf-8", build([{ raw: text("plain.txt"), extra: unicodePath(text("plain.txt"), hex("ff")), data: text("1") }])],
  ["unicode path empty", build([named("plain.txt", "")])],
  ["unicode path makes a directory name", build([named("plain.txt", "folder/")])],
  ["unicode collision", build([named("a.txt", "same.txt"), named("b.txt", "same.txt")])],
  ["other extra first", build([{ ...file("a.txt"), extra: Buffer.concat([hex("0a000400aabbccdd"), unicodePath(text("a.txt"), "b.txt")]) }])],
  ["extra too long", build([{ ...file("a.txt"), extra: hex("0a00ff00aabbccdd") }])],
  ["extra short tail", build([{ ...file("a.txt"), extra: hex("0a000000aabb") }])],
  ["bad extra hidden by flag", build([{ ...file("a.txt"), flags: 0x800, extra: hex("0a00ff00aabbccdd") }])],
  ["unicode path too short", build([{ ...file("a.txt"), extra: hex("7570040001aabbcc") }])],
  ["checksum in both", build([file("a.txt", "x", { crc: 1 })])],
  ["checksum only local", build([file("a.txt", "x", { localCrc: 1 })])],
  ["checksum in descriptor", build([file("a.txt", "x", { localCrc: 0, localFlags: 8, flags: 8 })])],
  ["checksum in descriptor by local flag", build([file("a.txt", "x", { localCrc: 0, localFlags: 8 })])],
  ["too large", build([file("a.txt", "x", { size: 501 * 1024 * 1024 })])],
  ["sum too large", build([file("a.txt", "x", { size: 300 * 1024 * 1024 }), file("b.txt", "x", { size: 201 * 1024 * 1024 })])],
  ["larger than declared", build([file("a.txt", long, { size: 100 })])],
  ["smaller than declared", build([file("a.txt", long, { size: 100_000 })])],
  ["content declared empty", build([file("a.txt", long, { size: 0 })])],
  ["stored size mismatch", build([file("a.txt", "abc", { stored: true, size: 2 })])],
  ["empty declared larger", build([{ raw: text("a"), size: 5 }])],
  ["unknown method", build([file("a.txt", "x", { method: 12 })])],
  ["truncated stream", build([file("a.txt", long, { packed: deflateRawSync(text(long)).subarray(0, 20) })])],
  ["trailing garbage", build([file("a.txt", long, { packed: Buffer.concat([deflateRawSync(text(long)), text("garbage")]) })])],
  ["second fails after first", build([file("a.txt"), file("b.txt", "x", { crc: 5, localCrc: 5 })])],
  ["bad local offset", build([file("a.txt", "x", { offset: 0xfffffff0 })])],
  ["wrong local offset", build([file("a.txt", "x", { offset: 3 })])],
  ["compressed size outside", build([file("a.txt", "x", { compressed: 100_000 })])],
  ["zip64 directory", build([file("a.txt")], { zip64: true })],
  ["zip64 sizes", build([{ ...file("a.txt", "abc", { stored: true }), size: 0xffffffff, extra: zip64Extra(3n) }])],
  ["zip64 size too large", build([{ ...file("a.txt", "abc", { stored: true }), size: 0xffffffff, extra: zip64Extra(1n << 40n) }])],
  ["zip64 unsafe integer", build([{ ...file("a.txt", "abc", { stored: true }), extra: zip64Extra(1n << 60n) }])],
  ["zip64 compressed size", build([{ ...file("a.txt", "abc", { stored: true }), compressed: 0xffffffff, extra: zip64Extra(9n, 3n) }])],
  ["zip64 offset", build([{ ...file("a.txt", "abc", { stored: true }), offset: 0xffffffff, extra: zip64Extra(9n, 9n, 0n) }])],
  ["zip64 offset alone", build([{ ...file("a.txt", "abc", { stored: true }), offset: 0xffffffff, extra: zip64Extra(0n) }])],
  ["zip64 unsafe count", build([file("a.txt")], { zip64: true, count: Number.MAX_SAFE_INTEGER + 1 })],
  ["comment", build([file("a.txt", "x", { comment: text("entry comment") })], { comment: text("archive comment") })],
  ["comment with an end mark", build([file("a.txt")], { comment: Buffer.concat([hex("504b0506"), Buffer.alloc(30)]) })],
  ["junk after", build([file("a.txt")], { suffix: Buffer.alloc(100, 1) })],
  ["junk before", build([file("a.txt")], { prefix: text("#!/bin/sh\n") })],
  ["count too high", build([file("a.txt")], { count: 2 })],
  ["count far too high", build([file("a.txt")], { count: 60_000 })],
  ["count too low", build([file("a.txt"), file("b.txt")], { count: 1 })],
  ["not an archive", text("hello, this is only text and nothing else")],
  ["tiny", text("PK")],
  ["nothing", Buffer.alloc(0)],
  ["zeros", Buffer.alloc(300)],
];

/** Everything below the target, directories with a trailing slash. */
function listing(root: string, prefix = ""): string[] {
  return readdirSync(path.join(root, prefix), { withFileTypes: true }).flatMap(entry => {
    const name = `${prefix}${entry.name}`;
    return entry.isDirectory() ? [`${name}/`, ...listing(root, `${name}/`)]
      : [`${name} ${createHash("sha256").update(readFileSync(path.join(root, name))).digest("hex").slice(0, 16)}`];
  });
}

async function run(bytes: Buffer): Promise<{ code: string | null; files: string[] | null }> {
  const root = mkdtempSync(path.join(os.tmpdir(), "vectors-zip-"));
  try {
    const archive = path.join(root, "a.zip"), target = path.join(root, "out/deep");
    writeFileSync(archive, bytes);
    const code = await extractZipArchive(archive, target).then(() => null, error => String(error.code));
    let files: string[] | null = null;
    try { files = listing(target).sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b))); } catch { /* not created */ }
    return { code, files };
  } finally { rmSync(root, { recursive: true, force: true }); }
}

// Random damage to an archive that uses most features.
const base = build([
  { raw: hex("c4bfc2bc2fbcd72e646f6378"), extra: unicodePath(hex("c4bfc2bc2fbcd72e646f6378"), "目录/甲.docx"), data: text(long) },
  file("dir/"), file("dir/readme.md", "short", { stored: true }), { raw: text("资料.txt"), flags: 0x808, localFlags: 0x808, localCrc: 0, data: text("abc") },
  { ...file("big", "abc", { stored: true }), size: 0xffffffff, extra: zip64Extra(3n) },
], { comment: text("note") });
let seed = 20_261_225;
const random = (below: number) => { seed = (Math.imul(seed, 1_103_515_245) + 12_345) & 0x7fffffff; return (seed >>> 8) % below; };

const cases = [];
for (const [name, bytes] of archives) cases.push({ name, zip: bytes.toString("base64"), ...await run(bytes) });
const damaged = [];
for (let round = 0; round < 1500; round++) {
  const bytes = Buffer.from(base), changes: Array<[number, number]> = [];
  for (let n = 1 + random(3); n > 0; n--) changes.push([random(bytes.length), random(4) ? random(256) : [0, 1, 0x2f, 0x5c, 0xff][random(5)]!]);
  for (const [at, value] of changes) bytes[at] = value;
  damaged.push({ changes, ...await run(bytes) });
}
// The Chinese names of every two-byte sequence and a sample of the longer ones.
const gb18030 = new TextDecoder("gb18030", { fatal: true, ignoreBOM: true });
const chinese = (bytes: number[]) => { try { const name = gb18030.decode(Uint8Array.from(bytes)); return /\p{Script=Han}/u.test(name) ? name : null; } catch { return null; } };
const names: Array<string | null> = [];
for (let lead = 0x80; lead < 0x100; lead++) for (let next = 0; next < 0x100; next++) names.push(chinese([lead, next]));
for (let at = 0; at < 1_587_600; at += 97) names.push(chinese([0x81 + Math.floor(at / 12_600), 0x30 + Math.floor(at / 1260) % 10, 0x81 + Math.floor(at / 10) % 126, 0x30 + at % 10]));
const decoded = createHash("sha256").update(JSON.stringify(names)).digest("hex");
writeFileSync(new URL("./state-zip.json", import.meta.url), `${JSON.stringify({ cases, base: base.toString("base64"), damaged, chinese: decoded })}\n`);
const count = (list: Array<{ code: string | null }>) => list.reduce<Record<string, number>>((all, { code }) => ({ ...all, [code ?? "ok"]: (all[code ?? "ok"] ?? 0) + 1 }), {});
console.log(cases.length, count(cases), damaged.length, count(damaged));
