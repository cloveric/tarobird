import { titleUnavailableReasonSchema } from "../../src/client-protocol/conversation-title.js";
import type { Bot } from "./connection.js";
import { HubHttpError } from "./http-error.js";
import { t } from "./i18n.js";

/** True only when the connected Bot says its engine cannot write a title.
 * Renaming by hand never depends on it. An offline Bot, or a Host or worker
 * that does not report the ability, stays askable: the request then answers. */
export function titleGenerationUnsupported(bot: Pick<Bot, "titleGeneration"> | undefined): boolean {
  return bot?.titleGeneration === false;
}
/** The short line under the menu item, readable on a phone without hover. */
export const titleGenerationUnsupportedNote = () => t("此 Bot 的引擎暂不支持，可手动重命名");

/** One sentence for a failed request: what stopped it and what the owner can do. */
export function titleGenerationError(error: unknown): string {
  const code = error instanceof HubHttpError ? error.code : undefined;
  if (code === "conversation_title_busy") return t("Bot 或标题生成操作正在忙，请稍后重试。");
  if (code === "conversation_title_stale") return t("对话已更新，请核对当前标题后重试。");
  if (code !== "conversation_title_unavailable") return t("未能生成标题，请稍后重试。");
  const detail = error instanceof HubHttpError && error.detail && typeof error.detail === "object" ? error.detail as { reason?: unknown } : undefined;
  const reason = titleUnavailableReasonSchema.safeParse(detail?.reason);
  switch (reason.success ? reason.data : undefined) {
    case "engine_unsupported": return t("此 Bot 的引擎暂不支持自动生成标题，可用「重命名」手动修改。");
    case "bot_offline": return t("Bot 未连接，暂时无法生成标题，可用「重命名」手动修改。");
    case "budget": return t("此 Bot 设置了费用预算，不会用它自动生成标题，可用「重命名」手动修改。");
    case "turn_limit": return t("此主机限制了同时运行的任务数，不会自动生成标题，可用「重命名」手动修改。");
    case "no_session": return t("这个对话还没有可用的 Bot 会话，请等 Bot 完成一次回复后重试。");
    case "no_content": return t("这个对话还没有可总结的问答，请等 Bot 完成一次回复后重试。");
    case "no_title": return t("Bot 没有给出可用的标题，可稍后重试或用「重命名」手动修改。");
    case "failed": return t("Bot 未能完成标题生成，请稍后重试。");
    // A Host that gives no reason, or one this App does not know yet.
    default: return t("当前主机或 Bot 暂时无法生成标题。");
  }
}
