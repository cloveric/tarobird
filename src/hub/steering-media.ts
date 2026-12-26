import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import type { HubAttachments } from "./attachments.js";
import { HubError } from "./store.js";
import { canSteerFiles, steerMediaItem, type SteerMediaKind, type SteerMedia } from "../client-protocol/steering-media.js";

function matches(mime: string, data: Buffer) {
  switch (mime) {
    case "image/png": return data.subarray(0, 8).equals(Buffer.from("89504e470d0a1a0a", "hex"));
    case "image/jpeg": return data[0] === 255 && data[1] === 216 && data[2] === 255;
    case "image/gif": return /^GIF8[79]a/.test(data.toString("latin1", 0, 6));
    case "image/webp": return data.toString("latin1", 0, 4) === "RIFF" && data.toString("latin1", 8, 12) === "WEBP";
    case "application/pdf": return data.toString("latin1", 0, 5) === "%PDF-";
    default: return false;
  }
}

// The App supplies only uploaded IDs. Reject the complete batch before any
// worker RPC if any item is missing, retired, foreign, too large or corrupt.
export async function loadSteerMedia(store: HubAttachments, userId: string, conversationId: string,
  ids: string[], kind: SteerMediaKind | undefined, text: string): Promise<SteerMedia> {
  const files = [];
  for (const id of ids) {
    const { row, path } = await store.download({ userId }, id);
    if (row.owner_id !== userId || row.conversation_id !== conversationId) throw new HubError("attachment_not_found", 404);
    files.push({ type: row.mime.toLowerCase(), size: row.size, hash: row.sha256, path });
  }
  if (!canSteerFiles(kind, text, files)) throw new HubError("steer_media_unsupported", 409);
  const media: SteerMedia = [];
  for (const file of files) {
    const bytes = await readFile(file.path);
    if (bytes.length !== file.size || !matches(file.type, bytes) || createHash("sha256").update(bytes).digest("hex") !== file.hash)
      throw new HubError("steer_media_unsupported", 409);
    media.push({ mime: steerMediaItem.shape.mime.parse(file.type), data: bytes.toString("base64") });
  }
  return media;
}
