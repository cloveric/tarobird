import type { HubConnection } from "./connection.js";

// Created only by an explicit viewer entry click. Restoring a pane, refreshing
// status or remounting the same viewer must never replay that click.
export function screenOpenRequest(connection: HubConnection, control: boolean) {
  const { deviceId, hubPublicKey } = connection.identity;
  const deadline = performance.now() + 15_000;
  let used = false;
  return {
    control,
    validFor(target: HubConnection) {
      return target === connection && target.identity.deviceId === deviceId
        && target.identity.hubPublicKey === hubPublicKey && performance.now() < deadline;
    },
    take() {
      if (used) return false;
      used = true;
      return true;
    },
  };
}
export type ScreenOpenRequest = ReturnType<typeof screenOpenRequest>;
