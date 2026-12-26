import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CalendarPart } from "../../src/client-protocol/calendar.js";
import { anySignal, timeoutSignal } from "./abort-signals.js";
import type { HubConnection } from "./connection.js";
import { errorCode } from "./google-account.js";

const REFRESH_MS = 5 * 60_000, KEPT = 12;
type Answer<E> = { events: E[]; truncated: boolean };

/** Entries that Hosts read elsewhere for a range of time. This session's answers stay in memory per Host
 * and range, so that switching months shows them at once; nothing of them is stored on the device. */
export class CalendarSource<E extends { id: string }, A extends Answer<E>> {
  private readonly loaded = new WeakMap<object, Map<string, A>>();
  private readonly sessions = new WeakMap<object, string>();
  private readonly pending = new WeakMap<object, Map<string, AbortController>>();
  private readonly changes = new WeakMap<object, number>();
  private readonly listeners = new Set<() => void>();

  constructor(private readonly route: string, private readonly schema: { parse(value: unknown): A }, readonly part: CalendarPart) {}

  ranges(connection: HubConnection): Map<string, A> {
    const session = JSON.stringify([connection.sessionEpoch, connection.state.user?.id]);
    if (this.sessions.get(connection) !== session) {
      this.clear(connection);
      this.sessions.set(connection, session);
    }
    let ranges = this.loaded.get(connection);
    if (!ranges) this.loaded.set(connection, ranges = new Map());
    return ranges;
  }
  clear(connection: HubConnection): void {
    for (const request of this.pending.get(connection)?.values() ?? []) request.abort();
    this.pending.delete(connection);
    this.loaded.delete(connection);
    this.changes.set(connection, (this.changes.get(connection) ?? 0) + 1);
  }
  // Writes can resolve after the account has been disconnected or the user has changed.
  guard(connection: HubConnection): () => void {
    const ranges = this.ranges(connection);
    return () => {
      if (!connection.calendarAvailable || this.ranges(connection) !== ranges) throw new DOMException("Calendar closed", "AbortError");
    };
  }
  async load(connection: HubConnection, from: number, to: number, again: boolean): Promise<void> {
    const ranges = this.ranges(connection);
    const pending = this.pending.get(connection) ?? new Map<string, AbortController>();
    this.pending.set(connection, pending);
    const before = this.changes.get(connection), key = `${from}-${to}`;
    pending.get(key)?.abort();
    const request = new AbortController();
    pending.set(key, request);
    let answer: A;
    try { answer = this.schema.parse(await connection.http(`${this.route}?${new URLSearchParams({ from: String(from), to: String(to), ...(again && this.part === "feeds" ? { again: "1" } : {}) })}`, { signal: anySignal([request.signal, timeoutSignal(60_000)]) })); }
    catch (error) { if (request.signal.aborted) return; throw error; }
    finally { if (pending.get(key) === request) pending.delete(key); }
    // An answer from before the person's own change would undo it on screen.
    if (request.signal.aborted || this.changes.get(connection) !== before || this.ranges(connection) !== ranges) return;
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
