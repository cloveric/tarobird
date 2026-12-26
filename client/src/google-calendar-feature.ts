/** Only dedicated review builds expose Calendar consent until the Google review is complete.
 * Existing calendars, local events, subscriptions and Google Docs remain independent. */
export const GOOGLE_CALENDAR_LOGIN: boolean = import.meta.env.VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN === "1";
