import { useMemo, useSyncExternalStore } from "react";

/** Sources that are switched off in the calendar on this device: `own`, `google` or the ID of a followed calendar. */
const KEY = "tarobird-calendar-hidden-v1";
/** Set once the person has a calendar here or wants none connected, so that the welcome is shown only before that. */
const WELCOMED = "tarobird-calendar-welcomed-v1";
let welcomed: boolean | undefined;
export const calendarWelcomed = (): boolean => { if (welcomed === undefined) { try { welcomed = localStorage.getItem(WELCOMED) === "1"; } catch { welcomed = false; } } return welcomed; };
export function welcomeCalendar(): void {
  if (calendarWelcomed()) return;
  welcomed = true;
  try { localStorage.setItem(WELCOMED, "1"); } catch { /* Not remembered on this device. */ }
  for (const listener of [...listeners]) listener();
}
const listeners = new Set<() => void>();
let hidden: string | undefined;
const read = (): string => { if (hidden === undefined) { try { hidden = localStorage.getItem(KEY) ?? ""; } catch { hidden = ""; } } return hidden; };

export function showCalendar(id: string, shown: boolean): void {
  const next = new Set(read().split(" ").filter(Boolean));
  if (shown) next.delete(id); else next.add(id);
  hidden = [...next].join(" ");
  try { localStorage.setItem(KEY, hidden); } catch { /* Not remembered on this device. */ }
  for (const listener of [...listeners]) listener();
}
const subscribe = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; };
export const useCalendarWelcomed = (): boolean => useSyncExternalStore(subscribe, calendarWelcomed, calendarWelcomed);
export function useHiddenCalendars(): ReadonlySet<string> {
  const value = useSyncExternalStore(subscribe, read, read);
  return useMemo(() => new Set(value.split(" ").filter(Boolean)), [value]);
}
