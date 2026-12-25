import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CalendarPart } from "../../src/client-protocol/calendar.js";
import { timeoutSignal } from "./abort-signals.js";
import type { HubConnection } from "./connection.js";
import { errorCode } from "./google-account.js";

const REFRESH_MS = 5 * 60_000, KEPT = 12;
type Answer<E> = { events: E[]; truncated: boolean };

/** Entries that Hosts read elsewhere for a range of time. This session's answers stay in memory per Host
 * and range, so that switching months shows them at once; nothing of them is stored on the device. */
export class CalendarSource<E extends { id: string }, A extends Answer<E>> {
  private readonly loaded = new WeakMap<object, Map<string, A>>();
  private readonly changes = new WeakMap<object, number>();
  private readonly listeners = new Set<() => void>();

  constructor(private readonly route: string, private readonly schema: { parse(value: unknown): A }, readonly part: CalendarPart) {}

  ranges(connection: HubConnection): Map<string, A> {
    let ranges = this.loaded.get(connection);
    if (!ranges) this.loaded.set(connection, ranges = new Map());
    return ranges;
  }
  async load(connection: HubConnection, from: number, to: number, again: boolean): Promise<void> {
    const before = this.changes.get(connection), key = `${from}-${to}`;
    const answer = this.schema.parse(await connection.http(`${this.route}?${new URLSearchParams({ from: String(from), to: String(to), ...(again && this.part === "feeds" ? { again: "1" } : {}) })}`, { signal: timeoutSignal(60_000) }));
    // An answer from before the person's own change would undo it on screen.
    if (this.changes.get(connection) !== before) return;
    const ranges = this.ranges(connection);
    ranges.delete(key); ranges.set(key, answer);
    while (ranges.size > KEPT) ranges.delete(ranges.keys().next().value!);
  }
  /** The person changed something. It shows at once in every month, and all of them are read again. */
  change(connection: HubConnection, next: (answer: A) => A): void {
    this.changes.set(connection, (this.changes.get(connection) ?? 0) + 1);
    const ranges = this.ranges(connection);
    for (const [key, answer] of ranges) ranges.set(key, next(answer));
    for (const listener of [...this.listeners]) listener();
  }
  subscribe(listener: () => void): () => void { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; }
}

export type CalendarRange<A> = { answers: { connection: HubConnection; answer: A }[]; loading: boolean; error?: string; /** `again`: the person asked for the newest state. */ reload: (again?: boolean) => Promise<void> };
/** Entries between two moments from every given Host: read when shown, when something changed, when the
 * App comes back to the front, and every few minutes. The last answer stays while a new one is read. */
export function useCalendarRange<E extends { id: string }, A extends Answer<E>>(source: CalendarSource<E, A>, connections: readonly HubConnection[], from: number, to: number): CalendarRange<A> {
  const [state, setState] = useState<{ loading: boolean; error?: string }>({ loading: false }), [drawn, redraw] = useState(0), latest = useRef(0);
  const reload = useCallback(async (again = false) => {
    if (!connections.length) return;
    const serial = ++latest.current;
    setState(old => ({ ...old, loading: true }));
    const errors = await Promise.all(connections.map(connection => source.load(connection, from, to, again).then(() => { redraw(count => count + 1); return undefined; }, errorCode)));
    if (serial === latest.current) setState({ loading: false, error: errors.find(error => error !== undefined) });
  }, [source, connections, from, to]);
  useEffect(() => {
    setState({ loading: false });
    if (!connections.length) return;
    const visible = () => { if (!document.hidden) void reload(); }, changed = () => { redraw(count => count + 1); void reload(); };
    void reload();
    const off = [source.subscribe(changed), ...connections.map(connection => connection.subscribeCalendar(part => { if (part === source.part) changed(); }))], timer = setInterval(visible, REFRESH_MS);
    document.addEventListener("visibilitychange", visible);
    return () => { latest.current++; for (const stop of off) stop(); clearInterval(timer); document.removeEventListener("visibilitychange", visible); };
  }, [source, connections, reload]);
  const answers = useMemo(() => connections.flatMap(connection => {
    const ranges = source.ranges(connection), known = ranges.get(`${from}-${to}`), last = [...ranges.values()].at(-1);
    if (known) return [{ connection, answer: known }];
    // While another month is read, what neighbouring months already know about these days is shown.
    return last ? [{ connection, answer: { ...last, truncated: false, events: [...new Map([...ranges.values()].flatMap(range => range.events).map(event => [event.id, event])).values()] } }] : [];
  }), [source, connections, from, to, drawn, state]);
  return { answers, ...state, reload };
}
