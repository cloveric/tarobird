import { createContext } from "react";
import type { ConnectedHost } from "./host-connections.js";
import type { ApprovedDevice } from "./DeviceApprovedNotice.js";

type Target = { host: Pick<ConnectedHost["host"], "publicKey" | "networkBlocked">; connection?: { state: Pick<NonNullable<ConnectedHost["connection"]>["state"], "status" | "user" | "network"> } };
/** New devices belong to the network, so they are added on the host that keeps
 * its members; without a network, on the current host. */
export function addDeviceTarget(hosts: readonly Target[], current: Target | undefined): { key?: string; ready: boolean } {
  const key = current?.connection?.state.network?.membership?.manifest.authorityKey ?? current?.host.publicKey;
  const target = hosts.find(entry => entry.host.publicKey === key);
  return { key, ready: !!target?.connection && !target.host.networkBlocked && target.connection.state.status === "online" && target.connection.state.user?.role === "owner" };
}

/** Adding a device belongs to the whole App, not to the page it starts from. */
export type AddDevice = {
  /** Opens the add-device dialog of the host that keeps the current network's
   * members, or explains why that host cannot add one now. */
  open?: () => void;
  /** Shows the receipt for a new device above whatever is open. */
  approved: (device: ApprovedDevice) => void;
};
export const AddDeviceContext = createContext<AddDevice | undefined>(undefined);
