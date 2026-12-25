// Expected results of recorded-diff.ts and credential-files.ts, for
// crates/engine-kit/tests/recorded_diff.rs. Run: npx tsx bot-worker/vectors/kit-diff.ts
import { createHash } from "node:crypto";
import { writeFileSync } from "node:fs";
import { parseRecordedPatch, recordedEdits, recordedFileIdentity, summarizeRecordedChanges, unifiedPatchFromTexts, wholeFilePatch } from "../../src/core/recorded-diff.ts";
import { isCredentialStyleFileName, isCredentialStylePath } from "../../src/runtime/credential-files.ts";

/** A text as [piece, repetitions][], so that megabytes stay small on disk. */
type Text = Array<[string, number]>;
const build = (text: Text) => text.map(([piece, count]) => piece.repeat(count)).join("");
let state = 20261225;
const random = (below: number) => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return Math.floor(state / 2 ** 32 * below); };
const pick = <T>(list: readonly T[]) => list[random(list.length)]!;
const short = (value: string | undefined) => value === undefined ? null : value.length <= 600 ? value : { length: value.length, sha: createHash("sha256").update(value).digest("hex") };

const diffs: unknown[] = [];
const patches: string[] = [];
function diff(old: Text | null, next: Text, max = 32768) {
  const patch = unifiedPatchFromTexts(old && build(old), build(next), max);
  if (patch && patch.length < 3000) patches.push(patch);
  diffs.push({ old, new: next, max, patch: short(patch), missing: patch === undefined });
}
const one = (text: string): Text => [[text, 1]];
const words = ["", "a", "b", "a b", "}", "return 1;", "汉字", "x😀y", "tab\t", " lead", "-minus", "+plus", "\\ No newline at end of file", "@@ -1 +1 @@", "cr\rmid", "end\r"];
const budgets = [32768, 32768, 32768, 600, 200, 120, 80, 45, 20, 5, 0];
for (let round = 0; round < 700; round++) {
  const vocabulary = words.slice(0, 2 + random(words.length - 1));
  const before = Array.from({ length: random(round % 7 === 0 ? 120 : 14) }, () => pick(vocabulary));
  const after = [...before];
  for (let edits = random(6); edits > 0; edits--) {
    const at = random(after.length + 1);
    const kind = random(3);
    if (kind === 0) after.splice(at, 0, pick(words));
    else if (kind === 1) after.splice(at, 1 + random(3));
    else if (at < after.length) after[at] = pick(words);
  }
  const text = (lines: string[]) => lines.map((line, index) => index === lines.length - 1 && random(3) === 0 ? line : line + (random(round % 3 === 0 ? 3 : 1000) === 0 ? "\r\n" : "\n")).join("");
  diff(random(12) === 0 ? null : one(text(before)), one(text(after)), pick(budgets));
}
for (const [old, next] of [["", ""], ["a", "a"], ["", "a"], ["", "\n"], ["", "\r\n"], ["", "a\r"], ["a\r", ""], ["\n", ""], ["a", ""], ["a\0", ""], ["", "\0"], ["a", "a\n"], ["a\r\n", "a\n"], ["a\nb", "a\nb\r\n"], ["a\r\r\n", "a\r\n"], ["\n\n", "\n"], ["x", "y"], ["a\nb\nc", "a\nb\nd"]] as const) for (const max of [32768, 30, 17]) diff(one(old), one(next), max);
for (const next of ["", "a", "a\nb\n", "a\0", "a\r\nb\r"]) diff(null, one(next));
// The Myers limit of 1024 edits, on both sides of it.
for (const count of [510, 512, 513, 600]) diff([["keep\n", 3], ...Array.from({ length: count }, (_, i): [string, number] => [`old ${i}\n`, 1]), ["keep\n", 3]], [["keep\n", 3], ...Array.from({ length: count }, (_, i): [string, number] => [`new ${i}\n`, 1]), ["keep\n", 3]]);
diff([["row\n", 90_000]], [["wor\n", 90_000]]);
diff([["top\n", 1], ["row\n", 90_000], ["end\n", 1]], [["top 2\n", 1], ["row\n", 90_000], ["end 2\n", 1]]);
diff([["top\nend\n", 1]], [["top\n", 1], ["inserted\n", 9000], ["end\n", 1]]);
// The exact budget: line, marker and nothing else.
for (const length of [32750, 32751, 32723, 32722]) { diff(null, [["x", length]]); diff(null, [["é", length]]); }
diff(null, [["😀", 16_000]]); diff(null, [["😀", 16_400]]); diff(null, [["first\n", 1], ["y", 32_738]]);
// More than 4 MiB of UTF-16 units together, and just not (three bytes each).
const line = "unchanged_payload_0123456789_abcdef_0123\n", wide = "未改动的内容行零一二三四五六七八九十甲乙丙丁\n";
for (const [head, tail, unit] of [[54_999, 0, line], [24_999, 30_000, line], [0, 55_000, line], [1, 55_000, line], [55_000, 2, line], [60_000, 60_000, wide], [40_000, 45_000, wide]] as Array<[number, number, string]>) {
  for (const [old, next] of [["before\n", "after\n"], ["", "added é\n"], ["removed ©\n", ""], ["ab©\n", "abé\n"], ["one\ntwo\nthree\n", "one\nthree\n"], ["😀 x\n", "😁 x\n"]] as const) diff([[unit, head], [old, 1], [unit, tail]], [[unit, head], [next, 1], [unit, tail]]);
  diff([[unit, head], ["last", 1]], [[unit, head], ["lost", 1]]);
  diff([[unit, head + tail]], [[unit, head + tail], [unit.slice(0, -1), 1]]);
  diff([[unit, head + tail]], [[unit, head + tail + 1]]);
}
diff([["0123456789abcdef\n", 140_000]], [["fedcba9876543210\n", 140_000]]);
diff([["x", 2_200_000]], [["x", 2_199_999], ["y", 1]]);
diff([["x", 2_200_000], ["\n", 1]], [["x", 2_200_000]]);
diff([["head\n", 1], ["x\r\n", 900_000]], [["head!\n", 1], ["x\r\n", 900_000]]);

const whole = ["", "a", "a\n", "a\r\nb", "a\r", "\r", "\n", "\n\n", "汉\n😀", "a\n\r\n"].flatMap(text => (["add", "delete"] as const).flatMap(side => [undefined, 32768, 40, 16, 3].map(max => ({ text, side, max: max ?? null, patch: wholeFilePatch(text, side, max) }))));

const headers = ["@@ -1,2 +1,3 @@", "@@ -1 +1 @@ fn main()", "@@ -5,2 +6,2 @@", "@@ -0,0 +1,2 @@", "@@ -1,2 +0,0 @@", "@@ -0,1 +1 @@", "@@ -99999999999999999999 +1 @@", "@@ -9007199254740991,1 +1 @@", "@@ -9007199254740990,1 +1 @@", "@@ -1,9007199254740992 +1 @@", "@@ -1,a +1 @@", "@@ -1", "@@"];
const rows = [" context", "+added", "-removed", "\\ No newline at end of file", "\\ other", "", "bare", "diff --git a b", "index 12", "--- a", "+++ b", "+", "-", " ", "+😀", "Binary files a and b differ", "GIT binary patch", "@ @", "\ttab"];
const inputs = [...patches.filter((_, index) => index % 4 === 0), ...headers, ...rows, "", "\n", "\r\n", "a\r\nb", "+a\r\n-b\r\n", "+a\r", "a\0b", "x Binary files ", "- \n+ new", "plain file",
  `+${"x".repeat(4096)}`, `+${"x".repeat(4097)}`, `@@ -1 +1 @@\n-${"y".repeat(4096)}\n+${"y".repeat(4097)}`, `@@ -1 +1 @@ ${"h".repeat(5000)}\n-a\n+b`, `+${"😀".repeat(2049)}`, "z".repeat(5000), `@@ -0,0 +1 @@\n+${"😀".repeat(2100)}`];
for (let round = 0; round < 500; round++) {
  const picked = Array.from({ length: 1 + random(9) }, () => random(4) === 0 ? pick(headers.slice(0, random(8) === 0 ? headers.length : 6)) : pick(random(10) === 0 ? rows : rows.slice(0, 4)));
  inputs.push(picked.join(random(6) === 0 ? "\r\n" : "\n") + (random(2) ? "\n" : ""));
}
const parsed = inputs.map((text, index) => { const limit = [1000, 1000, 0, 1, 2, 4][index % 6]!; return { text, limit, out: parseRecordedPatch(text, limit) }; });

const paths = ["/project/app.ts", "/project/.env", "app.ts", "C:\\work\\app.ts", "C:/work/app.ts", "", "bad\npath", "p".repeat(2047), "p".repeat(2048), "/home/example/.codex/auth.json", "😀.txt"];
const bundles = Array.from({ length: 250 }, () => Array.from({ length: random(6) }, (_, seq) => ({
  seq, revision: 1, kind: pick(["tool", "tool", "tool", "text"]), status: pick(["done", "done", "done", "running", "error"]), at: 10 + seq,
  ...(random(5) ? { name: pick(["Edit", "write", "apply_patch", "Bash", "multi_replace_file_content", "EDIT_FILE"]) } : {}),
  ...(random(6) === 0 ? { scope: { id: "child", kind: "subagent" } } : {}),
  ...(random(4) ? { changes: Array.from({ length: random(12) === 0 ? 21 : random(4) }, () => ({ path: pick(paths), diff: pick(inputs.slice(-560)) })) } : {}),
  ...(random(6) === 0 ? { truncated: true } : {}),
})));
const summaries = bundles.map(entries => {
  const edits = recordedEdits(entries as never);
  return { entries, summary: summarizeRecordedChanges(entries as never), edits: edits.edits.map(edit => [edit.entry.seq, edit.index, edit.partial, edit.stats.format, recordedFileIdentity(edit)]) };
});

const names = [".env", "env", ".env.local", "my.env", "environment", "id_rsa", "ID_RSA", "id_ed25519_sk", "id_ed25519.pub", "a.pem", "a.pem.txt", "KEYSTORE.JKS", "login.keychain-db", ".netrc", "netrc", ".credentials.yaml", "credentials.yaml", ".dockercfg", "auth.json", "config.toml", "config.json", "hosts.yml", "Cookies", "Login Data-wal", "Web Data", "cookies.sqlite", "key4.db", "key5.db", "logins.json", "link.json", "link.json.tmp", "inbox.json", "credentials", "token.json", "credentials.db-wal", "access_tokens.db", "cookies.binarycookies", "report.md", "汉字.png"];
const folders = ["", "/", "/home/example/.codex/", "C:\\Users\\example\\.codex\\", "/x/opencode/", "/x/notopencode/", "/x/weixin-clawbot/", "/home/example/.kimi-code/", "/home/example/.kimi-code/credentials/", "/home/example/.aws/", "/home/example/.aws/sso/cache/", "/home/example/.config/gh/", "/x/gcloud/", "/home/example/.docker/", "/x/Google/Chrome/Default/", "/x/Chrome/Default/Network/", "C:\\x\\Edge\\User Data\\Profile 1\\Network\\", "/x/.mozilla/firefox/abc.default/", "/x/Firefox/Profiles/abc/", "/x/Library/Cookies/", "opencode/"];
const credentials = folders.flatMap(folder => names.map(name => [folder + name, isCredentialStylePath(folder + name)]));
writeFileSync(new URL("./kit-diff.json", import.meta.url), JSON.stringify({ diffs, whole, parsed, summaries, credentials: { paths: credentials, names: names.map(name => [name, isCredentialStyleFileName(name)]) } }) + "\n");
console.log(diffs.length, patches.length, parsed.length, summaries.length, credentials.length);
