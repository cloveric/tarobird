import { useMemo, useSyncExternalStore } from "react";

/** Sources that are switched off in the calendar on this device: `own`, `google` or the ID of a followed calendar. */
const KEY = "tarobird-calendar-hidden-v1";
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
export function useHiddenCalendars(): ReadonlySet<string> {
  const value = useSyncExternalStore(listener => { listeners.add(listener); return () => { listeners.delete(listener); }; }, read, read);
  return useMemo(() => new Set(value.split(" ").filter(Boolean)), [value]);
}
