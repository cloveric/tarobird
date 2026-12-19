import { useCallback, useEffect, useRef, useSyncExternalStore } from "react";
import type { HubConnection } from "./connection.js";

// The first-Bot card opens by itself once per local host on this device. The
// claim is saved before it opens, so closing the card leaves the ordinary start
// page for good and a device that cannot remember the claim never opens it.
const KEY = "tarobird:first-bot-offer:v1";
function claim(hostKey: string) {
  try {
    if (localStorage.getItem(KEY) === hostKey) return false;
    localStorage.setItem(KEY, hostKey);
    return localStorage.getItem(KEY) === hostKey;
  } catch { return false; }
}

/** Mounted only while this computer is the sole host and nothing else is open. */
export function FirstBotOffer({ connection, hostKey, open }: { connection: HubConnection; hostKey: string; open: () => void }) {
  const opening = useRef(open); opening.current = open;
  const ready = useSyncExternalStore(useCallback((listener: () => void) => connection.subscribe(listener), [connection]), () => {
    const { status, user, bots, deletedBots } = connection.state;
    return status === "online" && user?.role === "owner" && !connection.isReadOnly && !bots.length && !deletedBots?.length;
  });
  useEffect(() => { if (ready && claim(hostKey)) opening.current(); }, [ready, hostKey]);
  return null;
}
