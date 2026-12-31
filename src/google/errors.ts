import { GoogleDocsError } from "../gdocs/errors.js";
import { UNSUPPORTED } from "../gdocs/keychain.js";

/** Public codes only: what Google answered, local paths and credentials stay on the Host. */
export class GoogleError extends Error {
  constructor(readonly code: string) { super(code); }
}

const CONFIGURATION: Record<string, string> = {
  google_docs_not_configured: "google_not_configured",
  google_docs_config_unreadable: "google_config_unreadable",
  google_docs_config_invalid: "google_config_invalid",
};
export function googleErrorCode(error: unknown): string {
  if (error instanceof GoogleError) return error.code;
  if (error instanceof GoogleDocsError) return CONFIGURATION[error.code] ?? "google_failed";
  const message = error instanceof Error ? error.message : "";
  if (message.startsWith("google_authorization_required")) return "google_sign_in_required";
  if (/^google_authorization_(?:denied|cancelled|timeout)$/.test(message)) return "google_sign_in_unfinished";
  if (message === "google_authorization_failed") return "google_sign_in_failed";
  if (message === "google_stored_authorization_invalid" || /^google_oauth_http_4\d\d$/.test(message)) return "google_sign_in_expired";
  if (/^system_keychain_/.test(message)) return "google_keychain_unavailable";
  if (message === UNSUPPORTED) return "google_platform_unsupported";
  if (error instanceof TypeError || error instanceof Error && ["TimeoutError", "AbortError"].includes(error.name) || /^google_oauth_http_5\d\d$/.test(message)) return "google_unreachable";
  return "google_failed";
}
