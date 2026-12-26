import { expect, it } from "vitest";
import { applyMarkdownDelta, markdownReply } from "../src/markdown-delta.js";
import { parseMarkdownChunks } from "../src/markdown-parser.js";

const encode = (serialized: string) => ({ serialized, fingerprint: serialized });
const parse = (x: string) => ({ fingerprint: x, tree: JSON.parse(x) });
it("reconciles late references, tables, code and Chinese paragraphs with one-shot parsing", async () => {
  const doc = "[开头][ref]\n\n" + "段落 **标题**\n\n".repeat(780) + "|列|值|\n|---|---|\n|x|y|\n\n```text\n文字\n```\n";
  const prior = await parseMarkdownChunks(doc);
  const final = await parseMarkdownChunks(doc + "\n[ref]: /final\n");
  const result = markdownReply(final.map(encode), { owner: 1, version: 2, fingerprints: prior });
  if (!result.changes) throw Error("expected delta");
  expect(result.changes[0].index).toBe(0);
  const previous = prior.map(parse);
  const merged = applyMarkdownDelta(result, 1, 2, previous)!;
  expect(merged.map(c => c.fingerprint)).toEqual(final);
  expect(merged[1]).toBe(previous[1]);
  expect(applyMarkdownDelta(result, 2, 2, previous)).toBeUndefined();
  expect(applyMarkdownDelta(result, 1, 3, previous)).toBeUndefined();
});
it("falls back without a base and rejects holes or duplicate indices", () => {
  const chunks = ["a","b"].map(encode);
  expect(markdownReply(chunks)).toEqual({ chunks });
  const change = { index: 0, ...chunks[0] };
  const invalid = { owner: 1, baseVersion: 1, count: 2, changes: [change, change] };
  expect(applyMarkdownDelta(invalid, 1, 1, [])).toBeUndefined();
  expect(applyMarkdownDelta({ ...invalid, changes: [change] }, 1, 1, [])).toBeUndefined();
});
