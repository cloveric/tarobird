/** Google approved TaroBird's own client for `calendar.events.owned` on 2026-12-30, and for no other permission. Another one
 * needs a new review first. Build with `VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN=0` for a client without this sign-in; `1` also
 * demands the client file. */
export const GOOGLE_CALENDAR_LOGIN: boolean = import.meta.env.VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN !== "0";
