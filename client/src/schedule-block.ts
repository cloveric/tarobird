import { t } from "./i18n.js";

/** Only translate the worker's exact block reason. Other errors are free text. */
export function scheduleBlockReason(error: string | null): string | undefined {
  return error === "budget_exhausted" ? t("预算已用尽，任务未执行。") : undefined;
}
