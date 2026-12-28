import type { RefObject } from "react";
import { t } from "./i18n.js";
import { measuredStyles } from "./useComposerSize.js";

export type ImageDropTarget = {
  field: RefObject<HTMLTextAreaElement | null>;
  files: readonly File[];
  text: string;
  change: (next: string, inserted?: string) => void;
};
export type ImageDropPoint = { index: number; x: number; y: number; height: number };
const isImage = (file: File) => file.type.startsWith("image/");
export const imageCount = (files: readonly File[]) => files.filter(isImage).length;

// These literal, editable references travel with the ordinary draft text. The
// ordinal is among images, in upload order, never among all mixed attachments.
// Include the display name as well as the ordinal. A changed draft, an
// unrelated pasted example or a stale marker must not be rewritten by index.
const reference = /【(图片|Image|画像) #([1-9]\d*) ([^【】\n\r]+)】/g;
const labelFor = (file: File) => file.name.replace(/[【】@\/\\\p{Cc}\p{Cf}]/gu, "_") || "_";
export function referencedImages(text: string, files: readonly File[]) {
  const references = new Map<number, number>();
  if (!files.length || !text.includes("【")) return references;
  const indices = files.flatMap((file, index) => isImage(file) ? [index] : []);
  for (const match of text.matchAll(reference)) {
    const ordinal = Number(match[2]), index = indices[ordinal - 1];
    if (index !== undefined && labelFor(files[index]!) === match[3]) references.set(index, ordinal);
  }
  return references;
}

// A recalled message and an existing draft each start numbering at one.
// Apply the offset to each incoming batch separately, before joining text.
export function offsetImageReferences(text: string, files: readonly File[], offset: number) {
  if (!offset || !files.length || !text.includes("【")) return text;
  const images = files.filter(isImage);
  return text.replace(reference, (original, label, ordinal, name) => {
    const n = Number(ordinal), file = images[n - 1];
    return file && name === labelFor(file) ? `【${label} #${n + offset} ${name}】` : original;
  });
}

export function restoreImageDraft(current: readonly File[], incoming: { text: string; files: File[] }[]) {
  let offset = imageCount(current);
  const paragraphs = incoming.map(({text, files}) => {
    const value = offsetImageReferences(text, files, offset);
    offset += imageCount(files);
    return value;
  });
  return { paragraphs, files: incoming.flatMap(item => item.files) };
}

export function withoutImageReference(text: string, files: readonly File[], index: number) {
  if (!files[index] || !isImage(files[index])) return text;
  const removed = imageCount(files.slice(0, index)) + 1, images = files.filter(isImage);
  return text.replace(reference, (original, label, ordinal, name) => {
    const n = Number(ordinal), file = images[n - 1];
    if (!file || name !== labelFor(file)) return original;
    if (n === removed) return "";
    return n > removed ? `【${label} #${n - 1} ${name}】` : original;
  });
}

export function insertImageReferences(target: ImageDropTarget, point: ImageDropPoint, files: File[]) {
  const field = target.field.current;
  if (!field || field.value !== target.text) return;
  let n = imageCount(target.files);
  const marks = files.filter(isImage).map(file => t("【图片 #{0} {1}】", ++n, labelFor(file))).join("");
  if (!marks) return;
  const next = target.text.slice(0, point.index) + marks + target.text.slice(point.index);
  // Keep the browser's undo history when supported. Do not replace a previous
  // selection or send a second edit if the native input event already ran.
  field.focus({ preventScroll: true });
  field.setSelectionRange(point.index, point.index);
  if (document.activeElement === field) {
    // A controlled field can transform the edit (for example, retire already
    // sent text). Never write the old draft back after that input event.
    let applied = false;
    const onInput = () => { applied = true; };
    field.addEventListener("input", onInput, { once: true });
    try { document.execCommand("insertText", false, marks); }
    catch { /* Some WebViews only support controlled edits. */ }
    finally { field.removeEventListener("input", onInput); }
    if (applied || field.value !== target.text) return;
  }
  target.change(next, marks);
  requestAnimationFrame(() => {
    if (field.isConnected && target.field.current === field && field.value === next && document.activeElement === field) {
      const end = point.index + marks.length;
      field.setSelectionRange(end, end);
    }
  });
}

function outsideReference(text: string, index: number) {
  for (const match of text.matchAll(reference)) {
    const start = match.index, end = start + match[0].length;
    if (start < index && index < end) return index - start < end - index ? start : end;
  }
  return index;
}

// A textarea's text is in a browser-private subtree. Hit-test a temporary
// text node laid out like its scrollport, never move focus or the selection
// during dragover. Use a trailing sentinel to retain the last blank line.
export function imageDropPoint(event: DragEvent, target: ImageDropTarget): ImageDropPoint | undefined {
  const field = target.field.current;
  if (!field || !target.text.trim() || event.target !== field || field.disabled || field.readOnly || field.value !== target.text) return;
  const items = Array.from(event.dataTransfer?.items ?? []).filter(item => item.kind === "file");
  if (items.length && !items.some(item => !item.type || item.type.startsWith("image/"))) return;
  const rect = field.getBoundingClientRect(), style = getComputedStyle(field);
  const native = document.caretPositionFromPoint?.(event.clientX, event.clientY);
  const indexAtHit = native?.offsetNode === field ? outsideReference(field.value, native.offset) : undefined;
  const nativeBox = native?.getClientRect?.();
  if (native && indexAtHit === native.offset && nativeBox?.height && nativeBox.top >= rect.top && nativeBox.bottom <= rect.bottom) {
    return { index: native.offset, x: nativeBox.left, y: nativeBox.top, height: nativeBox.height };
  }
  const mirror = document.createElement("div");
  mirror.setAttribute("aria-hidden", "true");
  Object.assign(mirror.style, {
    position: "fixed", left: `${rect.left + field.clientLeft}px`, top: `${rect.top + field.clientTop}px`,
    width: `${field.clientWidth}px`, height: `${field.clientHeight}px`, boxSizing: "border-box", overflow: "hidden",
    margin: "0", border: "0", opacity: "0", zIndex: "2147483647", direction: style.direction, textAlign: style.textAlign,
    contain: "strict", userSelect: "text", pointerEvents: "auto"
  });
  for (const key of measuredStyles) mirror.style[key] = style[key];
  const node = document.createTextNode(field.value + "\u200b");
  mirror.append(node);
  document.body.append(mirror);
  try {
    mirror.scrollTop = field.scrollTop; mirror.scrollLeft = field.scrollLeft;
    const x = event.clientX, y = event.clientY;
    const caret = document.caretPositionFromPoint?.(x, y);
    const hit = caret?.offsetNode === node ? caret.offset : undefined;
    const fallback = hit === undefined ? document.caretRangeFromPoint?.(x, y) : null;
    const offset = indexAtHit ?? hit ?? (fallback?.startContainer === node ? fallback.startOffset : undefined);
    if (offset === undefined) return;
    const index = outsideReference(field.value, Math.min(field.value.length, offset));
    const range = document.createRange();
    range.setStart(node, index); range.collapse(true);
    // Chromium gives a collapsed range on a blank line a zero-height
    // rectangle. Include that line's newline (or the trailing sentinel).
    let boxes = [...range.getClientRects()].filter(rect => rect.height > 0);
    if (!boxes.length && (index === field.value.length || field.value[index] === "\n")) {
      range.setEnd(node, index + 1);
      boxes = [...range.getClientRects()].filter(rect => rect.height > 0);
    }
    const box = boxes.find(box => y >= box.top && y < box.bottom) ?? boxes[0];
    if (!box || !box.height) return;
    const top = Math.max(rect.top, box.top), bottom = Math.min(rect.bottom, box.bottom);
    if (bottom <= top) return;
    return { index, x: box.left, y: top, height: bottom - top };
  } finally { mirror.remove(); }
}
