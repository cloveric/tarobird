import { expect, it } from "vitest";
import type { Element, Nodes } from "hast";
import { parseMarkdownChunks } from "../src/markdown-parser.js";
import { markdownPlainText } from "../src/markdown-plain-text.js";
import { cachedMarkdown, rememberMarkdown } from "../src/markdown-parse-cache.js";

const parse = async (text: string, lineBreaks: boolean) =>
  (await parseMarkdownChunks(text, { lineBreaks })).flatMap(chunk => (JSON.parse(chunk) as { children: Nodes[] }).children);
const elements = (nodes: Nodes[], tagName: string): Element[] => nodes.flatMap(node =>
  [...(node.type === "element" && node.tagName === tagName ? [node] : []), ...("children" in node ? elements(node.children, tagName) : [])]);
const text = (node: Nodes): string => node.type === "text" ? node.value : "children" in node ? node.children.map(text).join("") : "";
/** What a reader sees: one entry per visual line of an element. */
const lines = (node: Nodes): string[] => {
  const out = [""];
  const walk = (child: Nodes) => {
    if (child.type === "element" && child.tagName === "br") out.push("");
    // Outside <pre>, a line ending in the tree is collapsible white space.
    else if (child.type === "text") out[out.length - 1] += child.value.replace(/\s*\n\s*/g, " ");
    else if ("children" in child) child.children.forEach(walk);
  };
  walk(node);
  return out.map(line => line.trim());
};
const typed = (source: string) => parse(source, true), written = (source: string) => parse(source, false);

it("shows a typed line ending as a new line, and leaves a Bot reply's paragraph flow alone", async () => {
  const sent = elements(await typed("第一行\n第二行"), "p");
  expect(sent.map(lines)).toEqual([["第一行", "第二行"]]);
  const reply = await written("第一行\n第二行");
  expect(elements(reply, "br")).toEqual([]);
  expect(elements(reply, "p").map(text)).toEqual(["第一行\n第二行"]);
});

it("keeps an empty line as a paragraph boundary without adding a break", async () => {
  const tree = await typed("第三行\n\n第四行");
  expect(elements(tree, "p").map(lines)).toEqual([["第三行"], ["第四行"]]);
  expect(elements(tree, "br")).toEqual([]);
});

it.each([
  ["three typed lines", "a\nb\nc", ["a", "b", "c"]],
  ["Windows line endings", "a\r\nb\r\nc", ["a", "b", "c"]],
  ["a line ending after inline code", "`npm test`\n通过了", ["npm test", "通过了"]],
  ["a line ending before a link", "见这里\n[文档](https://example.test/doc)", ["见这里", "文档"]],
])("%s", async (_name, source, expected) => {
  const tree = await typed(source);
  expect(elements(tree, "p").map(lines)).toEqual([expected]);
  expect(tree.map(text).join("")).not.toContain("\r");
});

it("does not double a Markdown hard break", async () => {
  for (const source of ["a  \nb", "a\\\nb"]) {
    const tree = await typed(source);
    expect(elements(tree, "br"), source).toHaveLength(1);
    expect(elements(tree, "p").map(lines), source).toEqual([["a", "b"]]);
  }
});

it("breaks lines inside emphasis, links, quotes and list items", async () => {
  const strong = elements(await typed("**重点一\n重点二**"), "strong");
  expect(strong.map(lines)).toEqual([["重点一", "重点二"]]);
  const link = elements(await typed("[上\n下](https://example.test/)"), "a");
  expect(link.map(lines)).toEqual([["上", "下"]]);
  expect(link[0]!.properties.href).toBe("https://example.test/");
  const quote = elements(await typed("> 引用一\n> 引用二"), "blockquote");
  expect(elements(quote, "p").map(lines)).toEqual([["引用一", "引用二"]]);
  const items = elements(await typed("- 买菜\n补充说明\n- 做饭"), "li");
  expect(items.map(lines)).toEqual([["买菜", "补充说明"], ["做饭"]]);
});

it("keeps code exactly as typed", async () => {
  const source = "运行：\n```sh\nnpm ci\nnpm test\n```\n以及 `a\nb`\n\n    indented\n    code";
  const tree = await typed(source);
  const blocks = elements(tree, "pre");
  expect(blocks.map(text)).toEqual(["npm ci\nnpm test\n", "indented\ncode\n"]);
  expect(elements(blocks, "br")).toEqual([]);
  // An inline code span spanning two lines is one span; Markdown reads its line ending as a space.
  const inline = elements(tree, "code").filter(code => !blocks.some(block => block.children.includes(code)));
  expect(inline.map(text)).toEqual(["a b"]);
  expect(elements(inline, "br")).toEqual([]);
});

it("changes nothing in a message without line endings inside prose", async () => {
  const source = [
    "# 标题", "", "一段**强调**和[链接](https://example.test/)。", "",
    "- 列表一", "- 列表二", "  - 子项", "", "1. 第一步", "2. 第二步", "",
    "| 列 | 值 |", "| --- | --- |", "| a | 1 |", "",
    "```ts", "const x = 1;", "", "const y = 2;", "```", "", "> 引用", "", "- [x] 完成", "- [ ] 待办", "", "---", "", "结尾 ~~删除~~",
  ].join("\n");
  expect(await typed(source)).toEqual(await written(source));
});

it("keeps list, quote and table structure next to typed lines", async () => {
  const tree = await typed("清单：\n- 一\n- 二\n\n步骤\n1. 甲\n2. 乙\n\n| 列 | 值 |\n| --- | --- |\n| a | 1 |");
  expect(elements(tree, "ul")).toHaveLength(1);
  expect(elements(tree, "ol")).toHaveLength(1);
  expect(elements(tree, "li").map(text)).toEqual(["一", "二", "甲", "乙"]);
  expect(elements(tree, "table")).toHaveLength(1);
  expect(elements(tree, "td").map(text)).toEqual(["a", "1"]);
  expect(elements(tree, "p").map(lines)).toEqual([["清单："], ["步骤"]]);
});

it("leaves the stored text and its readable copy untouched", () => {
  const source = "第一行\n第二行\n\n- 买菜\n补充说明";
  expect(markdownPlainText(source)).toBe("第一行\n第二行\n\n• 买菜\n  补充说明");
});

it("caches the two readings of one text apart", () => {
  const tree = { type: "root" as const, children: [] };
  const flow = [{ fingerprint: "flow", tree }], broken = [{ fingerprint: "lines", tree }];
  rememberMarkdown("同一段\n文字", flow);
  expect(cachedMarkdown("同一段\n文字", true)).toBeUndefined();
  rememberMarkdown("同一段\n文字", broken, true);
  expect(cachedMarkdown("同一段\n文字")).toBe(flow);
  expect(cachedMarkdown("同一段\n文字", true)).toBe(broken);
});
