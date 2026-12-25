import { z } from "zod";

/** A Bot worker that knows whether its engine can write a title says so at
 * hello with exactly one of these. A worker that sends neither predates the
 * report: its Bot's ability stays unknown rather than "no". */
export const TITLE_SUMMARY_CAPABILITY = "conversations.title-summary.v1";
export const TITLE_SUMMARY_UNSUPPORTED_CAPABILITY = "conversations.title-summary.none.v1";

/** Why a title request ended without a title. Fixed codes only: never model
 * text, a path or an engine message.
 * - engine_unsupported: this Bot's engine has no tool-free way to write one.
 * - budget: a USD budget is set and the title turn could go unmetered.
 * - turn_limit: the host limits concurrent engine turns; optional turns do not queue.
 * - no_session: the Bot has no settled native session for this chat yet.
 * - no_content: no finished question and answer to summarize.
 * - bot_offline: the Bot's worker is not connected.
 * - no_title: the model answered without a usable title.
 * - failed: the engine did not finish the request. */
export const titleUnavailableReasonSchema = z.enum(["engine_unsupported", "budget", "turn_limit", "no_session", "no_content", "bot_offline", "no_title", "failed"]);
export type TitleUnavailableReason = z.infer<typeof titleUnavailableReasonSchema>;
