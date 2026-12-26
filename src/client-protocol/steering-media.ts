import { z } from "zod";

// Bound the whole inline frame before encoding. Ordinary uploads retain their
// own policy and the user can always queue a larger or mixed-format draft.
export const STEER_MEDIA_BYTES = 4 * 1024 * 1024;
export const steerMediaKind = z.enum(["images", "images_pdf", "images_with_text"]);
export type SteerMediaKind = z.infer<typeof steerMediaKind>;
export const steerMediaItem = z.object({
  mime: z.enum(["image/png", "image/jpeg", "image/webp", "image/gif", "application/pdf"]),
  data: z.string().min(4).max(4 * Math.ceil(STEER_MEDIA_BYTES / 3)),
}).strict();
export type SteerMedia = z.infer<typeof steerMediaItem>[];
export function mediaKind(engine?: string): SteerMediaKind | undefined {
  if (engine === "claude") return "images_pdf";
  if (engine === "codex") return "images";
  if (engine === "pi" || engine === "omp") return "images_with_text";
}
export function canSteerFiles(kind: SteerMediaKind | undefined, text: string, files: readonly { type: string; size: number }[]) {
  if (!kind || !files.length || text.trimStart().startsWith("/") || kind === "images_with_text" && (!text.trim() || text.trimStart().startsWith("!"))) return false;
  let total = 0;
  return files.every(file => {
    const mime = file.type.split(";")[0]?.trim().toLowerCase();
    return Number.isSafeInteger(file.size) && file.size > 0 && (total += file.size) <= STEER_MEDIA_BYTES
      && steerMediaItem.shape.mime.safeParse(mime).success && (mime !== "application/pdf" || kind === "images_pdf");
  });
}
