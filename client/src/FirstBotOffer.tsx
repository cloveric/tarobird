import { useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { detectClis, type EngineRows } from "./cli-setup.js";
import { CliSetupPage } from "./CliSetupPage.js";
import type { HubConnection } from "./connection.js";

// The first-Bot card opens by itself once per local host on this device. The
// claim is saved before it opens, so closing the card leaves the ordinary start
// page for good and a device that cannot remember the claim never opens it.
// Before it, the setup card says which CLIs this computer has, or how to get
// one. Only leaving that card claims the offer, so restarting after an
// installation continues here.
const KEY = "tarobird:first-bot-offer:v1";
const claimed = (hostKey: string) => { try { return localStorage.getItem(KEY) === hostKey; } catch { return true; } };
function claim(hostKey: string) {
  try {
    if (localStorage.getItem(KEY) === hostKey) return false;
    localStorage.setItem(KEY, hostKey);
    return localStorage.getItem(KEY) === hostKey;
  } catch { return false; }
}

/** Mounted only while this computer is the sole host and nothing else is open. */
export function FirstBotOffer({ connection, hostKey, open, cover }: {
  connection: HubConnection; hostKey: string; open: () => void;
  /** The setup card lies over the workspace, which must not take input meanwhile. */
  cover: (covered: boolean) => void;
}) {
  const opening = useRef(open); opening.current = open;
  const [checked, setChecked] = useState<EngineRows>();
  const ready = useSyncExternalStore(useCallback((listener: () => void) => connection.subscribe(listener), [connection]), () => {
    const { status, user, bots, deletedBots } = connection.state;
    return status === "online" && user?.role === "owner" && !connection.isReadOnly && !bots.length && !deletedBots?.length;
  });
  const start = useCallback(() => { setChecked(undefined); if (claim(hostKey)) opening.current(); }, [hostKey]);
  useEffect(() => {
    if (!ready || claimed(hostKey)) return;
    // An older host cannot say what is installed. The card has its own notice.
    if (!connection.state.engineSettingsAvailable) { start(); return; }
    const request = new AbortController();
    void detectClis(connection, false, request.signal).then(result => {
      if (request.signal.aborted) return;
      // Only a custom ACP agent: the setup card has nothing to name.
      if (result.usable && !result.rows.some(row => row.available)) start(); else setChecked(result.rows);
    }, () => { if (!request.signal.aborted) start(); });
    return () => request.abort();
  }, [ready, hostKey, connection, start]);
  const covered = !!checked;
  useLayoutEffect(() => { cover(covered); return () => cover(false); }, [covered, cover]);
  return checked ? <CliSetupPage connection={connection} rows={checked} next={start} skip={() => { claim(hostKey); setChecked(undefined); }}/> : null;
}
