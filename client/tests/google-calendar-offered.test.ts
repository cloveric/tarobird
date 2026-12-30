import { expect, it } from "vitest";
import type { HubConnection } from "../src/connection.js";
import { googleCalendarOffered } from "../src/google-account.js";

const status = (configured: boolean, error?: string) => ({ configured, connecting: false, asksDocs: false, docs: false, calendar: false, ...(error ? { error } : {}) });
const offered = (value?: ReturnType<typeof status>, available = true, state = "online") => googleCalendarOffered({ state: { status: state } } as HubConnection, { status: value, available });

it("offers a Google sign-in only on a Host that can take one", () => {
  expect(offered(status(true))).toBe(true);
  expect(offered(undefined)).toBe(true);
  // Docker, a build from source or an older version; Windows.
  expect(offered(status(false))).toBe(false);
  expect(offered(status(true, "google_platform_unsupported"))).toBe(false);
  // These say what to do.
  for (const error of ["google_keychain_unavailable", "google_sign_in_unfinished"]) expect(offered(status(true, error))).toBe(true);
  expect(offered(status(false, "google_config_invalid"))).toBe(true);
  // Offline may come back; a Host that is online and has no such sign-in will not.
  expect(offered(undefined, false, "offline")).toBe(true);
  expect(offered(undefined, false)).toBe(false);
});
