// Results of src/gateway for bot-worker/crates/gateway/tests/vectors.rs.
// Run: npx tsx bot-worker/vectors/gateway.ts
import { writeFileSync } from "node:fs";
import { translateCard, type TranslationWarning } from "../../src/gateway/card-translator.js";

const deep = (levels: number): object => {
  let node: object = { tag: "markdown", content: "end" };
  for (let i = 0; i < levels; i++) node = { tag: "column", elements: [node] };
  return { elements: [node] };
};
const button = (extra: object) => ({ elements: [{ tag: "button", text: { tag: "plain_text", content: "Go" }, ...extra }] });
const cards: unknown[] = [
  {}, null, "text", [], 7, { elements: "no list" }, { body: [], header: "x" },
  { header: { title: { tag: "plain_text", content: "Title" }, template: "blue", subtitle: "kept" }, summary: "Sum", config: { summary: "config sum", streaming_mode: true },
    body: { padding: "4px", direction: "vertical", unknown: 1, elements: [{ tag: "markdown", content: "**x**", text_size: "small", element_id: "one" }] } },
  { header: { title: 12, template: "" }, config: { summary: { content: "from config" } }, elements: [], width: "fill", other: { a: [null] } },
  { elements: [null, 1, "x", [], {}, { tag: 5 }, { tag: "hr" }, { tag: "chart", content: 1.5, spec: {} }, { tag: "chart", text: { content: "t" } }] },
  { body: { elements: null }, elements: [{ tag: "div", text: { tag: "plain_text", content: "div" }, margin: "0" }] },
  { elements: [{ tag: "note", elements: [{ tag: "plain_text", content: "a" }, { tag: "plain_text", content: 3 }, "b", null] }, { tag: "note", content: "ignored" }] },
  { elements: [{ tag: "column_set", flex_mode: "none", columns: [{ tag: "column", weight: 1, elements: [{ tag: "img", img_key: "img_1", alt: { content: "alt" } }] }, { tag: "column", vertical_align: "top", corner_radius: "8px" }] }] },
  { elements: [{ tag: "collapsible_panel", expanded: true, header: { title: { content: "More" } }, elements: [{ tag: "standard_icon", token: "icon", color: "red" }] }, { tag: "collapsible_panel", header: {}, expanded: "yes" }] },
  { elements: [{ tag: "action", actions: [{ tag: "button", text: "Old", value: { a: 1 }, type: "primary" }, { tag: "button", value: null, type: "text" }] }] },
  button({ behaviors: [{ type: "callback", value: { from: "behavior" } }, { type: "open_url", default_url: "https://example.com/a", url: "https://example.com/b" }], value: 1, name: "go" }),
  button({ behaviors: [{ type: "callback", value: null }, { type: "open_url", default_url: null, url: "https://example.com/b" }], value: "fallback" }),
  button({ url: "https://example.com/c", confirm: { title: { content: "Sure" }, text: { content: "Really" } }, disabled: true, required: false }),
  button({ multi_url: { url: "https://example.com/d" }, disabled: "true", required: 1, confirm: true, type: "danger" }),
  { elements: [{ tag: "form", name: "form", elements: [
    { tag: "input", name: "field", placeholder: { content: "p" }, required: true, max_length: 3 },
    { tag: "select_static", options: [{ text: { content: "A" }, value: "a" }, { text: "B", value: 2 }, null], min_selected_count: 1 },
    { tag: "multi_select_static", options: {}, max_selected_count: 3, min_selected_count: "2", value: [] } ] }] },
  { appRun: { summary: { id: "x" } }, schema: "2.0", elements: [{ tag: "markdown", text: "from text", content: null }, { tag: "markdown", content: "" }, { tag: "img" }] },
  deep(3), deep(64), deep(65), { elements: Array.from({ length: 20_001 }, () => ({ tag: "hr" })) },
];
const run = (input: unknown) => {
  const warnings: TranslationWarning[] = [];
  try { return { input, block: translateCard(input, warning => warnings.push(warning)), warnings }; }
  catch (error) { return { input, error: error instanceof Error && error.message === "card_complexity_limit" ? error.message : "invalid" }; }
};
const translated = cards.map(run);
// The oversized card only needs its result.
translated[translated.length - 1] = { input: "20001 dividers", error: (translated.at(-1) as { error: string }).error } as never;
writeFileSync(new URL("./gateway.json", import.meta.url), `${JSON.stringify({ cards: translated }, null, 1)}\n`);
