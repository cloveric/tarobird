import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import type { AssistantRequest } from "../../src/client-protocol/outside-assistants.js";
import type { HubConnection } from "./connection.js";

export type ApprovalHost = { id: string; name: string; connection: HubConnection };
// "Later" on this device only: the request itself stays open on the Host.
const later = new Set<string>(), listeners = new Set<() => void>();
let revision = 0;
const changed = () => { revision++; for (const listener of [...listeners]) listener(); };
const key = (connection: HubConnection, id: string) => `${connection.identity.hubPublicKey}:${id}`;
export function putOffAssistantRequest(connection: HubConnection, id: string): void {
  later.add(key(connection, id));
  while (later.size > 64) later.delete(later.values().next().value!);
  changed();
}
export function showAssistantRequest(connection: HubConnection, id: string): void { later.delete(key(connection, id)); changed(); }

// Clocks of two devices may differ, so a request ages from when it arrived here.
const arrived = new Map<string, number>();
function expiry(id: string, request: AssistantRequest): number {
  let at = arrived.get(id);
  if (at === undefined) { arrived.set(id, at = Date.now()); while (arrived.size > 64) arrived.delete(arrived.keys().next().value!); }
  return at + Math.max(0, request.expiresAt - request.createdAt);
}
/** The request the owner should see now, across all connected Hosts. */
export function useAssistantRequest(hosts: readonly ApprovalHost[]): { host: ApprovalHost; request: AssistantRequest } | undefined {
  const [, tick] = useState(0);
  const subscribe = useCallback((notify: () => void) => {
    listeners.add(notify);
    const stops = hosts.map(host => host.connection.subscribe(notify));
    return () => { listeners.delete(notify); for (const stop of stops) stop(); };
  }, [hosts]);
  const find = () => {
    for (const host of hosts) {
      if (host.connection.state.status !== "online") continue;
      for (const request of host.connection.state.assistantRequests ?? []) {
        const id = key(host.connection, request.id);
        if (!later.has(id) && expiry(id, request) > Date.now()) return { host, request };
      }
    }
    return undefined;
  };
  useSyncExternalStore(subscribe, () => { const found = find(); return `${revision}:${found ? `${found.host.id}:${found.request.id}` : ""}`; });
  const found = find(), until = found && expiry(key(found.host.connection, found.request.id), found.request);
  useEffect(() => {
    if (until === undefined) return;
    const timer = setTimeout(() => tick(value => value + 1), Math.max(0, until - Date.now()) + 50);
    return () => clearTimeout(timer);
  }, [until]);
  return found;
}
