import { Parser } from "htmlparser2";
import type { OmpExtensionUiRequest } from "./omp-rpc-protocol.js";
import type { PiQuestionSelection } from "./pi-question-identity.js";

export interface OmpParsedFormOption {
  value: string;
  label: string;
  description?: string;
  /** Picked before the user answers. */
  checked?: true;
}

export interface OmpParsedFormField {
  name: string;
  /** `card` is one yes/no question of a `<booldeck>`, answered with true or false. */
  kind: "radio" | "checkbox" | "select" | "text" | "textarea" | "number" | "card";
  /** The question. */
  label: string;
  /** The text of the form around the field, as Markdown. */
  context?: string;
  placeholder?: string;
  prefill?: string;
  options: OmpParsedFormOption[];
  required: boolean;
  /** omp takes a list of values; without it exactly one value or none. */
  list?: true;
  /** omp takes an answer that is none of the options. */
  other?: true;
}

interface Tag { name: string; attrs: Record<string, string>; children: Node[] }
type Node = Tag | string;

/** Content that is no text of the form. */
const SKIPPED = new Set(["button", "head", "iframe", "link", "meta", "noscript", "script", "style", "svg", "template", "title"]);
/** Tags that end the line of text before and after them. */
const BLOCKS = new Set([
  "address", "article", "aside", "blockquote", "card", "dd", "details", "div", "dl", "dt", "figcaption", "figure", "footer", "form",
  "h1", "h2", "h3", "h4", "h5", "h6", "header", "hr", "legend", "li", "main", "nav", "p", "section", "summary",
]);
const CONTROLS = new Set(["input", "select", "textarea"]);
/** Inputs that ask nothing. */
const SILENT = new Set(["button", "file", "hidden", "image", "reset", "submit"]);

function oneLine(raw: string): string {
  return raw.replace(/\s+/g, " ").trim();
}

function readTags(html: string): Tag {
  const root: Tag = { name: "", attrs: {}, children: [] };
  const open = [root];
  const parser = new Parser({
    onopentag(name, attrs) {
      const tag: Tag = { name: name.toLowerCase(), attrs, children: [] };
      open.at(-1)!.children.push(tag);
      open.push(tag);
    },
    ontext(text) { open.at(-1)!.children.push(text); },
    onclosetag() { open.pop(); },
  });
  parser.write(html);
  parser.end();
  return root;
}

/** Every tag below `tag` that is one of `names`, in the order of the page. */
function tagsIn(tag: Tag, names: Set<string>): Tag[] {
  return tag.children.flatMap(child => typeof child === "string" ? [] : [...(names.has(child.name) ? [child] : []), ...tagsIn(child, names)]);
}

/** All text in `tag`; with `labels` only what names a control: no scripts, no controls, pictures by their text. */
function textIn(tag: Tag, labels = true): string {
  return tag.children.map(child => {
    if (typeof child === "string") return child;
    if (labels && (SKIPPED.has(child.name) || CONTROLS.has(child.name))) return "";
    if (labels && child.name === "img") return child.attrs.alt ?? "";
    return child.name === "br" ? "\n" : BLOCKS.has(child.name) ? ` ${textIn(child, labels)} ` : textIn(child, labels);
  }).join("");
}

function fenced(tag: Tag): string {
  const text = textIn(tag, false).replace(/^\n/, "").trimEnd();
  const classes = [tag, ...tagsIn(tag, new Set(["code"]))].map(each => each.attrs.class ?? "").join(" ");
  const fence = "`".repeat(Math.max(3, ...[...text.matchAll(/`+/g)].map(run => run[0].length + 1)));
  return `${fence}${/(?:^|\s)(?:language-)?mermaid(?:\s|$)/i.test(classes) ? "mermaid" : ""}\n${text}\n${fence}`;
}

type Block =
  | { kind: "section" | "text" | "other"; text: string }
  /** `end`: the text blocks before this index stand between the field's own options. */
  | { kind: "field"; field: OmpParsedFormField; end: number };
interface Group { block: Extract<Block, { kind: "field" }>; options: number; ownOther: boolean }

/** Reads a form the way omp itself does (its `tools/html-form`): the same fields, the same questions. */
class FormReader {
  private blocks: Block[] = [];
  private line = "";
  private inFieldset = false;
  private inCard = false;
  private readonly labels = new Map<string, Tag>();
  private readonly groups = new Map<string, Group>();

  constructor(private readonly root: Tag) {
    const ids = new Set(tagsIn(root, CONTROLS).map(control => control.attrs.id));
    for (const label of tagsIn(root, new Set(["label"]))) {
      const id = label.attrs.for;
      if (id && ids.has(id) && !this.labels.has(id)) this.labels.set(id, label);
    }
  }

  read(): OmpParsedFormField[] {
    this.walkAll(this.root);
    this.flush();
    for (const { block: { field }, options, ownOther } of this.groups.values()) {
      if (options < 2) continue;
      if (field.kind === "checkbox") field.list = true;
      if (!ownOther) field.other = true;
    }
    return this.ask().filter(field => field.kind === "text" || field.kind === "textarea" || field.kind === "number" || field.options.length > 0);
  }

  /** Gives every field its question and the text that belongs to it. */
  private ask(): OmpParsedFormField[] {
    const fields: OmpParsedFormField[] = [];
    // `title` is the legend that no field above it has taken for its question.
    let section = "", title = "", before = "", end = 0;
    let pending: string[] = [], own: string[] = [];
    const contexts: string[][] = [];
    for (const [index, block] of this.blocks.entries()) {
      if (block.kind === "field") {
        const { field } = block;
        // A lone checkbox asks for itself: several of them below one title would all read alike.
        const lone = field.options.length === 1 ? field.options[0]!.label : "";
        field.label ||= (lone ? "" : title) || oneLine(before) || lone || section || oneLine(field.name.replace(/[_-]+/g, " ")) || field.name;
        own = pending.filter(text => oneLine(text) !== field.label);
        contexts.push(own);
        fields.push(field);
        pending = [];
        title = before = "";
        end = block.end;
        continue;
      }
      if (block.kind === "section") section = title = block.text;
      before = block.kind === "text" ? block.text : "";
      if (block.text) (index < end ? own : pending).push(block.kind === "text" ? block.text.replace(/\n/g, "  \n") : block.text);
    }
    own.push(...pending);
    contexts.forEach((texts, index) => { if (texts.length > 0) fields[index]!.context = texts.join("\n\n"); });
    return fields;
  }

  private add(kind: "section" | "text" | "other", text: string): void {
    this.flush();
    if (text || kind === "section") this.blocks.push({ kind, text });
  }

  private flush(): void {
    const text = this.line.replace(/ *\n */g, "\n").replace(/ +/g, " ").trim();
    this.line = "";
    if (text) this.blocks.push({ kind: "text", text });
  }

  private walkAll(tag: Tag): void {
    for (const child of tag.children) this.walk(child);
  }

  private walk(node: Node): void {
    if (typeof node === "string") {
      this.line += node.replace(/\s+/g, " ");
      return;
    }
    if (SKIPPED.has(node.name)) return;
    switch (node.name) {
      case "br": this.line += "\n"; return;
      case "img": this.add("text", oneLine(node.attrs.alt ?? "")); return;
      case "pre": this.add("other", fenced(node)); return;
      case "input": case "select": case "textarea": this.control(node, ""); return;
      case "label": this.label(node); return;
      case "fieldset": this.fieldset(node); return;
      case "ul": case "ol": this.list(node); return;
      case "table": this.table(node); return;
      case "booldeck": if (!this.inCard) this.deck(node); return;
      case "card": if (this.inCard) return;
    }
    const block = BLOCKS.has(node.name);
    if (block) this.flush();
    this.walkAll(node);
    if (block) this.flush();
  }

  private label(label: Tag): void {
    const controls = tagsIn(label, CONTROLS);
    if (controls.length > 0) {
      const text = oneLine(textIn(label));
      for (const control of controls) this.control(control, text);
    } else if (this.labels.get(label.attrs.for ?? "") !== label) this.walkAll(label);
  }

  private fieldset(fieldset: Tag): void {
    const legend = fieldset.children.find((child): child is Tag => typeof child !== "string" && child.name === "legend");
    const outer = !this.inFieldset && !this.inCard;
    const title = legend ? oneLine(textIn(legend)) : "";
    this.add(outer ? "section" : "text", title);
    if (outer) this.inFieldset = true;
    for (const child of fieldset.children) if (child !== legend) this.walk(child);
    this.flush();
    if (!outer) return;
    this.inFieldset = false;
    this.add("section", "");
  }

  private list(list: Tag): void {
    this.flush();
    if (tagsIn(list, CONTROLS).length > 0) return this.walkAll(list);
    const items = list.children.flatMap(child => typeof child !== "string" && child.name === "li" ? [oneLine(textIn(child))] : []).filter(Boolean);
    this.add("other", items.map((item, index) => `${list.name === "ol" ? `${index + 1}.` : "-"} ${item}`).join("\n"));
  }

  private table(table: Tag): void {
    this.flush();
    const rows = tagsIn(table, new Set(["tr"])).map(row => row.children.filter((cell): cell is Tag => typeof cell !== "string" && (cell.name === "td" || cell.name === "th")));
    const texts = rows.map(cells => cells.map(cell => oneLine(textIn(cell))));
    const isHeader = (cells: Tag[]) => cells.length > 0 && cells.every(cell => cell.name === "th" && tagsIn(cell, CONTROLS).length === 0);
    if (tagsIn(table, CONTROLS).length === 0) {
      const lines = texts.filter(cells => cells.length > 0).map(cells => `| ${cells.map(cell => cell.replace(/\|/g, "\\|")).join(" | ")} |`);
      if (lines.length === 0) return;
      const header = rows.find(cells => cells.length > 0)!;
      if (!isHeader(header)) lines.unshift(`|${"  |".repeat(header.length)}`);
      lines.splice(1, 0, `|${" --- |".repeat(header.length)}`);
      this.add("other", lines.join("\n"));
      return;
    }
    // The text of a row names its only control; several controls in a row are named by their columns.
    let header: string[] = [];
    rows.forEach((cells, at) => {
      if (isHeader(cells)) { header = texts[at]!; return; }
      const row = texts[at]!.filter((_, column) => tagsIn(cells[column]!, CONTROLS).length === 0).filter(Boolean).join(" · ");
      const controls = cells.flatMap((cell, column) => tagsIn(cell, CONTROLS).map(control => ({ control, column })));
      if (controls.length !== 1) this.add("text", row);
      for (const { control, column } of controls) {
        const named = texts[at]![column] || this.detachedLabel(control);
        const text = controls.length === 1 ? [...new Set([named, row])].filter(Boolean).join(" · ") : named;
        this.control(control, text || header[column] || "");
      }
    });
  }

  private deck(deck: Tag): void {
    this.flush();
    const side = (tag: Tag, name: "yes" | "no") => oneLine(tag.attrs[name] ?? "");
    const outer = this.blocks;
    this.inCard = true;
    for (const card of tagsIn(deck, new Set(["card"]))) {
      const name = card.attrs.name ?? "";
      if (!name) continue;
      this.blocks = [];
      this.walkAll(card);
      this.flush();
      const title = this.blocks.findIndex(block => block.kind === "text");
      const question = title < 0 ? "" : oneLine((this.blocks.splice(title, 1)[0] as { text: string }).text);
      outer.push(...this.blocks, {
        kind: "field", end: 0, field: {
          name, kind: "card", label: question || name, required: false,
          options: [{ value: "true", label: side(card, "yes") || side(deck, "yes") || "Yes" }, { value: "false", label: side(card, "no") || side(deck, "no") || "No" }],
        },
      });
    }
    this.inCard = false;
    this.blocks = outer;
  }

  private detachedLabel(control: Tag): string {
    const label = this.labels.get(control.attrs.id ?? "");
    return oneLine(label ? textIn(label) : control.attrs["aria-label"] ?? control.attrs.title ?? "");
  }

  private control(control: Tag, wrapping: string): void {
    this.flush();
    const { attrs } = control;
    const name = attrs.name ?? "";
    const type = control.name === "input" ? (attrs.type || "text").toLowerCase() : control.name;
    if (this.inCard || !name || SILENT.has(type)) return;
    const label = wrapping || this.detachedLabel(control);
    const required = Object.hasOwn(attrs, "required");
    if (type === "radio" || type === "checkbox") {
      const text = label || attrs.value || name;
      let group = this.groups.get(`${type} ${name}`);
      if (group) {
        // Text between two options belongs to their field, unless another field stands there too.
        const between = this.blocks.slice(this.blocks.indexOf(group.block) + 1);
        if (between.every(block => block.kind === "text" || block.kind === "other")) group.block.end = this.blocks.length;
      } else {
        group = { block: { kind: "field", end: 0, field: { name, kind: type, label: "", options: [], required } }, options: 0, ownOther: false };
        this.groups.set(`${type} ${name}`, group);
        this.blocks.push(group.block);
      }
      const { field } = group.block;
      group.options++;
      group.ownOther ||= /^\s*other\b/i.test(text);
      field.required ||= required;
      if (!Object.hasOwn(attrs, "disabled")) field.options.push({ value: attrs.value ?? "on", label: text, ...(Object.hasOwn(attrs, "checked") ? { checked: true } : {}) });
      return;
    }
    const field: OmpParsedFormField = { name, kind: "text", label, options: [], required };
    if (type === "select") {
      const options = tagsIn(control, new Set(["option"]));
      const enabled = options.filter(option => !Object.hasOwn(option.attrs, "disabled"));
      const multiple = Object.hasOwn(attrs, "multiple");
      field.kind = multiple ? "checkbox" : "select";
      field.options = enabled.map(option => {
        const text = oneLine(textIn(option, false));
        return { value: option.attrs.value ?? text, label: text || option.attrs.value || "—", ...(Object.hasOwn(option.attrs, "selected") ? { checked: true } : {}) };
      });
      // A list for one choice always shows one: its first, unless another is marked.
      if (!multiple && field.options[0] && !options.some(option => Object.hasOwn(option.attrs, "selected"))) field.options[0].checked = true;
      if (multiple && options.length > 1) field.list = true;
    } else {
      field.kind = type === "textarea" ? "textarea" : type === "number" || type === "range" ? "number" : "text";
      const prefill = type === "textarea" ? textIn(control, false).replace(/^\r?\n/, "") : attrs.value;
      if (attrs.placeholder) field.placeholder = attrs.placeholder;
      if (prefill) field.prefill = prefill;
    }
    this.blocks.push({ kind: "field", field, end: 0 });
  }
}

/**
 * Parse an omp `extension_ui_request` with `method: "form"` (sent by omp's built-in
 * `ask` tool or `ui.formDialog`) into structured form fields that TaroBird can
 * render with `AskUserQuestion` and map back to `{ data: Record<string, string | number | boolean | string[]> }`.
 */
export function parseOmpFormRequest(req: OmpExtensionUiRequest): OmpParsedFormField[] {
  if (Array.isArray(req.fields) && req.fields.length > 0) {
    const fields: OmpParsedFormField[] = [];
    for (const raw of req.fields) {
      if (!raw || typeof raw.name !== "string" || !raw.name.trim()) continue;
      const type = (raw.type || "text").toLowerCase();
      const options: OmpParsedFormOption[] = Array.isArray(raw.options)
        ? raw.options.map(opt => typeof opt === "string"
          ? { value: opt, label: opt }
          : { value: opt.value ?? opt.label, label: opt.label, ...(opt.description ? { description: opt.description } : {}) })
        : [];
      const kind: OmpParsedFormField["kind"] =
        type === "checkbox" || type === "multi" || type === "multiselect" ? "checkbox"
          : type === "radio" ? "radio"
            : type === "select" ? "select"
              : type === "textarea" || type === "multiline" ? "textarea"
                : type === "number" ? "number"
                  : options.length > 0 ? "radio" : "text";
      fields.push({
        name: raw.name.trim(),
        kind,
        label: raw.label?.trim() || raw.name.trim(),
        ...(raw.placeholder ? { placeholder: raw.placeholder } : {}),
        ...(raw.value ? { prefill: raw.value } : {}),
        options,
        required: raw.required !== false,
        ...(kind === "checkbox" ? { list: true } : {}),
        ...(kind === "checkbox" || kind === "radio" || kind === "select" ? { other: true } : {}),
      });
    }
    if (fields.length > 0) return fields;
  }

  if (typeof req.html !== "string" || !req.html.trim()) return [];
  const page = readTags(req.html);
  return new FormReader(tagsIn(page, new Set(["form"]))[0] ?? page).read();
}

/**
 * The answer of one field as omp takes it; undefined leaves the field out. One value omp does not
 * expect makes it drop the whole form. `raw` is the answer in words, from a surface without selections.
 */
export function ompFieldAnswer(field: OmpParsedFormField, selection: PiQuestionSelection | undefined, raw: string): string | number | boolean | string[] | undefined {
  const text = raw.trim();
  const valueOf = (words: string) => field.options.find(option => option.label === words || option.value === words)?.value ?? (field.other ? words : undefined);
  const own = (field.other && selection?.text?.trim()) || undefined;
  if (field.kind === "checkbox") {
    const picked = selection
      ? [...selection.options.map(index => field.options[index]?.value), own]
      : text.split(",").map(part => part.trim()).filter(Boolean).map(valueOf);
    const values = [...new Set(picked.filter(value => value !== undefined))];
    return field.list ? values : values[0];
  }
  if (field.kind === "radio" || field.kind === "select" || field.kind === "card") {
    const value = field.options[selection?.options[0] ?? -1]?.value ?? own ?? (text ? valueOf(text) : undefined);
    return field.kind === "card" && value !== undefined ? value === "true" : value;
  }
  if (field.kind !== "number") return selection?.text ?? raw;
  const typed = (selection?.text ?? raw).trim();
  const number = Number(typed);
  return typed ? Number.isFinite(number) ? number : typed : undefined;
}
