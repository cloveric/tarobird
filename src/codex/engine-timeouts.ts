export const ENGINE_DEFAULT_TURN_TIMEOUT_MS = 60 * 60_000;
export const ENGINE_DEFAULT_INACTIVITY_TIMEOUT_MS = 30 * 60_000;

export function formatTimeoutMinutes(timeoutMs: number): string {
  const minutes = Math.max(1, Math.round(timeoutMs / 60_000));
  return `${minutes} ${minutes === 1 ? "minute" : "minutes"}`;
}
