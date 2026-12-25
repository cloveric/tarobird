import { RECORDED_DIFF_MAX_CHARS, unifiedPatchFromTexts } from "../core/recorded-diff.js";

const isRecord = (value: unknown): value is Record<string, unknown> => Boolean(value && typeof value === "object" && !Array.isArray(value));

export type CapturedAcpDiff = {
  path: string;
  oldText?: string | null;
  newText: string;
};

/** What is known of a tool call when it ends; its parts come with different updates. */
export type AcpToolReceipt = {
  name?: string;
  rawInput?: unknown;
  status?: string;
  output?: string;
  locationPath?: string;
  diffs?: CapturedAcpDiff[];
};

export function extractTextFromContent(content: unknown): string {
  if (!Array.isArray(content)) return "";
  const parts: string[] = [];
  for (const rec of content) {
    if (!isRecord(rec)) continue;
    if (rec.type === "content") {
      const inner = isRecord(rec.content) ? rec.content : undefined;
      if (inner?.type === "text" && typeof inner.text === "string") parts.push(inner.text);
    } else if (rec.type === "text" && typeof rec.text === "string") {
      parts.push(rec.text);
    }
  }
  return parts.join("\n").trim();
}

export function extractDiffsFromContent(content: unknown, fallbackPath?: string): CapturedAcpDiff[] {
  if (!Array.isArray(content)) return [];
  const diffs: CapturedAcpDiff[] = [];
  for (const rec of content) {
    if (!isRecord(rec) || rec.type !== "diff") continue;
    const diffPath = typeof rec.path === "string" && rec.path.trim() ? rec.path.trim() : fallbackPath;
    if (!diffPath || typeof rec.newText !== "string") continue;
    diffs.push({
      path: diffPath,
      oldText: typeof rec.oldText === "string" ? rec.oldText : rec.oldText === null ? null : undefined,
      newText: rec.newText,
    });
  }
  return diffs;
}

export function extractLocationPath(locations: unknown): string | undefined {
  if (!Array.isArray(locations)) return undefined;
  for (const rec of locations) {
    if (isRecord(rec) && typeof rec.path === "string" && rec.path.trim()) return rec.path.trim();
  }
  return undefined;
}

/** The files a finished tool call has changed, for the run's recorded changes. */
export function acpToolChanges(tool: AcpToolReceipt): Array<{ path: string; diff: string }> {
  const changes = (tool.diffs ?? []).map((d) => ({
    path: d.path,
    diff: unifiedPatchFromTexts(d.oldText, d.newText, RECORDED_DIFF_MAX_CHARS) ?? "",
  })).filter((c) => c.diff.length > 0);
  if (changes.length > 0 || tool.status !== "completed" || tool.name !== "write") return changes;
  // OpenCode sends no diff for its `write`, it only says whether the file was there before.
  const written = /^(Created|Wrote) file successfully: /.exec(tool.output ?? "")?.[1];
  const input = isRecord(tool.rawInput) ? tool.rawInput : {};
  const path = tool.locationPath ?? (typeof input.path === "string" ? input.path.trim() : "");
  if (!written || !path) return changes;
  // What an overwritten file contained is not known: it is listed without its lines.
  const diff = written === "Created" && typeof input.content === "string"
    ? unifiedPatchFromTexts(null, input.content, RECORDED_DIFF_MAX_CHARS)
    : undefined;
  return [{ path, diff: diff ?? "" }];
}
