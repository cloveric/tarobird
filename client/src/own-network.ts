import type { HubConnection } from "./connection.js";
import { readDesktopJoinIntent } from "./desktop-join-intent.js";
import { defaultNetworkName } from "./network-name.js";
import { hasPendingNetworkJoin } from "./network-join-storage.js";
import { readOnboarding } from "./onboarding.js";

type NetworkConnection = Pick<HubConnection, "identity" | "refreshNetwork" | "networkCommand">;
export type OwnNetworkResult = "member" | "created" | "joining" | "unavailable";

// Hosts up to 1.11.6 drop an unanswered join proposal when a network is created
// on them, newer ones refuse with `network_join_in_progress`; neither shows the
// proposal in its view. Both directions are therefore also ordered here, by
// host key: a join that has begun stops a creation that has not been sent, and
// a join waits for a creation that has.
const creating = new Map<string, Promise<OwnNetworkResult>>();
const joins = new Map<string, number>();

/** Call before the first join request of `hostKey`. Resolves once no network is
 * being created there; `release` ends the claim. */
export function claimNetworkJoin(hostKey: string): { ready: Promise<void>; release: () => void } {
  joins.set(hostKey, (joins.get(hostKey) ?? 0) + 1);
  let held = true;
  return {
    ready: Promise.resolve(creating.get(hostKey)).then(() => undefined, () => undefined),
    release: () => {
      if (!held) return;
      held = false;
      const left = (joins.get(hostKey) ?? 1) - 1;
      if (left) joins.set(hostKey, left); else joins.delete(hostKey);
    },
  };
}
export function networkJoinInProgress(hostKey: string): boolean {
  return joins.has(hostKey) || readDesktopJoinIntent()?.sourceKey === hostKey || hasPendingNetworkJoin(hostKey);
}

/** Gives this computer's host its own network, so phones and computers can be
 * added. Safe to call at any time: a host that belongs to a network, or is
 * joining one, is left alone, and concurrent calls share one request. */
export function ensureOwnNetwork(connection: NetworkConnection): Promise<OwnNetworkResult> {
  const hostKey = connection.identity.hubPublicKey ?? "";
  const running = creating.get(hostKey);
  if (running) return running;
  const work = (async (): Promise<OwnNetworkResult> => {
    if (networkJoinInProgress(hostKey)) return "joining";
    const view = await connection.refreshNetwork();
    if (!view) return "unavailable";
    if (view.membership || view.sync !== "standalone") return "member";
    // The read above took time; nothing may wait between this check and the request.
    if (networkJoinInProgress(hostKey)) return "joining";
    try { await connection.networkCommand({ operation: "create", name: defaultNetworkName(view.host.name) }); return "created"; }
    catch (error) {
      // Another device asked for this join, or this App did before a restart.
      if (error instanceof Error && error.message === "network_join_in_progress") return "joining";
      // A lost answer, or the same network created by hand a moment earlier.
      if ((await connection.refreshNetwork().catch(() => undefined))?.membership) return "member";
      throw error;
    }
  })().finally(() => { creating.delete(hostKey); });
  creating.set(hostKey, work);
  return work;
}

/** 「添加设备」 on this computer's host: only an unfinished first use still
 * needs its network. Leaving a network on purpose is respected. */
export async function ensureOnboardingNetwork(connection: NetworkConnection): Promise<OwnNetworkResult | undefined> {
  return readOnboarding()?.hostKey === connection.identity.hubPublicKey ? ensureOwnNetwork(connection) : undefined;
}
