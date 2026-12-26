import { useSyncExternalStore } from "react";
import { electronBridge, invoke, isElectron } from "./desktop-bridge.js";

/** The island switch lives in the desktop main process, because the tray, Dock
 * and island menus change it too. This is the document's copy of it. */
export type DesktopIslandSetting = { supported: boolean; enabled: boolean };
let setting: DesktopIslandSetting = { supported: false, enabled: false };
let listening = false;
const listeners = new Set<() => void>();

function accept(next: DesktopIslandSetting): void {
  if (next.supported === setting.supported && next.enabled === setting.enabled) return;
  setting = { supported: next.supported === true, enabled: next.enabled === true };
  for (const listener of listeners) listener();
}

/** Read the switch and follow it. Safe to call again after a failure. */
export async function loadDesktopIsland(): Promise<void> {
  if (!isElectron()) return;
  const platform = window.tarobotDesktop?.platform;
  if (platform !== "darwin" && platform !== "win32") return;
  if (!listening) {
    listening = true;
    electronBridge().on("desktop-island", payload => {
      const event = payload as { type?: unknown; enabled?: unknown } | null;
      if (event?.type === "enabled") accept({ supported: true, enabled: event.enabled === true });
    });
  }
  accept(await invoke<DesktopIslandSetting>("desktop_island", { action: "get" }));
}
export async function setDesktopIsland(enabled: boolean): Promise<void> {
  accept(await invoke<DesktopIslandSetting>("desktop_island", { action: "set", enabled }));
}
export function useDesktopIsland(): DesktopIslandSetting {
  return useSyncExternalStore(listener => { listeners.add(listener); return () => { listeners.delete(listener); }; }, () => setting, () => setting);
}
