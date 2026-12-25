/** A `/btw` in a conversation without a session gets one of these. It is asked once and never continued. */
export const SIDE_QUESTION_SESSION_PREFIX = "tarobot-btw-";

/** Synthetic host IDs request a fresh engine session. Existing native bindings
 * are never renamed. Accept the old prefix for persisted queues and cron runs. */
export function isLogicalSessionId(sessionId: string): boolean {
  return sessionId.startsWith("tarobot-") || sessionId.startsWith("telegram-");
}
