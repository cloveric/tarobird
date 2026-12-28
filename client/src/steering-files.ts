import { z } from "zod";
import { blocksText, messageSchema, type Message } from "../../src/client-protocol/index.js";
import type { HubConnection } from "./connection.js";
import { HubHttpError } from "./http-error.js";
import { randomNonce, base64 } from "./identity.js";
import { t } from "./i18n.js";
import { queueRequest } from "./prompt-queue-request.js";

export function steeringContent(message: Message) {
  const attachments = message.blocks.flatMap(block => "attachmentId" in block ? [block.attachmentId] : []);
  if (!attachments.length) return { text: blocksText(message.blocks) };
  return { text: blocksText(message.blocks.filter(b => b.type === "text")), attachments, receiptOnly: true as const };
}

const identity = z.object({ requestId: z.string(), targetId: z.string(), native: z.boolean() });

// Upload IDs are stable across retries and scoped to this owner and chat.
// Pin the actual batch, not just the caption (which may be empty).
export async function steerUploadedFiles(connection: HubConnection, conversationId: string, botId: string, text: string,
  attachments: string[], targetId: string | undefined, native: boolean, current: () => boolean, queueChosen = false) {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(JSON.stringify([text, attachments])));
  const key = `steer-files:${conversationId}:${botId}:${base64(digest)}`;
  const cache = connection.cache;
  const prior = await cache.operationRecord(key);
  if (!current()) throw new Error(t("发送时内容已修改，未发送。请确认后再次发送。"));
  if (!prior && !targetId) return; // Explicit queue, or an unsupported batch.
  const record = prior ? identity.parse(JSON.parse(prior)) : { requestId: randomNonce(), targetId, native };
  const raw = prior || JSON.stringify(record);
  const uncertain = () => new Error(t("无法确认补充是否送达，未自动重发。请先核对原对话。"));
  if (!prior && !await cache.updateOperationIfMatches(key, "", raw)) throw uncertain();
  const clear = () => cache.clearOperationIfMatches(key, raw);
  if (!current()) {
    if (!prior) await clear();
    throw new Error(t("切换对话时，原对话中的消息未发送。请核对草稿后再发送。"));
  }
  const request = queueRequest([], 30_000);
  const rejected = () => new Error(t("未能补充到原任务，附件已保留。可选择排队发送。"));
  const convert = !!prior && !targetId && queueChosen;
  let receipt: Message;
  try {
    const body = { botId, text, attachments, targetId: record.targetId, requestId: record.requestId,
      ...(record.native ? { mode: "message" } : {}), ...(prior && targetId !== record.targetId ? { receiptOnly: true } : {}) };
    receipt = messageSchema.parse(await request.wait(connection.http(`/api/conversations/${conversationId}/steer${convert ? "?queueIfMissing=1" : ""}`,
      { method: "POST", body: JSON.stringify(body), signal: request.signal })));
  } catch (error) {
    // Only an explicit refusal before the first write permits a different delivery.
    if (!prior && error instanceof HubHttpError && ["steer_media_unsupported", "attachment_not_found", "attachment_deleted", "conversation_archived"].includes(error.code)) {
      await clear();
      throw rejected();
    }
    throw uncertain();
  } finally { request.dispose(); }
  const control = receipt.blocks.find(b => b.type === "steering");
  const content = steeringContent(receipt);
  if (receipt.clientMsgId !== record.requestId || receipt.conversationId !== conversationId || receipt.authorType !== "user" ||
      content.text !== text || JSON.stringify(content.attachments) !== JSON.stringify(attachments)) throw uncertain();
  if (!control) {
    if (!prior || targetId === record.targetId || receipt.authorId !== connection.state.user?.id || receipt.status !== "complete" || receipt.botSource || receipt.historyContext)
      throw uncertain();
    return { receipt, clear, queued: true };
  }
  if (control.targetId !== record.targetId || control.botId !== botId || (control.mode === "message") !== record.native) throw uncertain();
  if (control.outcome === "rejected") {
    await clear();
    throw rejected();
  }
  if (control.outcome !== "accepted") throw uncertain();
  return { receipt, clear, queued: false };
}

export async function restoredSteerFiles(connection: HubConnection, messages: Message[]) {
  const batches: { text: string; files: File[] }[] = [];
  for (const message of messages) {
    const files: File[] = [];
    for (const block of message.blocks) {
      if (block.type !== "image" && block.type !== "file") continue;
      const blob = await connection.blob(block.attachmentId);
      files.push(new File([blob], block.type === "image" ? block.title || "image" : block.name,
        { type: block.type === "image" ? blob.type : block.mime }));
    }
    batches.push({ text: steeringContent(message).text, files });
  }
  return batches;
}
