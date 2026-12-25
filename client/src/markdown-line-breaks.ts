import type { Nodes, Root } from "mdast";
import type { Plugin } from "unified";

const lineEnding = /\r\n|\r|\n/;
const lineEndings = /\r\n|\r|\n/g;

function keepLines(node: Nodes): void {
  if (!("children" in node)) return;
  // Only prose text carries a soft line ending. Code, formulas and raw HTML
  // are other node types and keep their own line handling.
  const children: Nodes[] = [];
  for (const child of node.children) {
    if (child.type !== "text" || !lineEnding.test(child.value)) { keepLines(child); children.push(child); continue; }
    child.value.split(lineEndings).forEach((value, index) => {
      if (index) children.push({ type: "break" });
      if (value) children.push({ type: "text", value });
    });
  }
  node.children = children as typeof node.children;
}

/** A person who ends a line while typing a chat message expects the next line
 * to start below it. Markdown joins such lines into one. For text typed by a
 * person, show every line ending inside prose as a line break. The stored
 * text, block structure (lists, quotes, tables, code) and inline formatting
 * are unchanged; Bot replies do not use this. */
export const remarkLineBreaks: Plugin<[], Root> = () => tree => { keepLines(tree); };
