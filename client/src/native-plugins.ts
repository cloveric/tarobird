import { invoke, isElectron, listen } from "./desktop-bridge.js";
import type { PluginHostRequest, PluginHostResult } from "./plugin-conversations.js";

type Localized = { zh: string; en: string; ja?: string };
export type NativePluginPermission = "microphone" | "system-audio" | "conversations" | "network" | "local-programs";
export type NativePlugin = { id: string; enabled: boolean; problem?: string; version?: string; name?: Localized; description?: Localized; permissions?: NativePluginPermission[] };
export type NativePluginSnapshot = { supported: boolean; plugins: NativePlugin[] };
export type NativePluginInstall = { installed: false } | { installed: true; id: string; action: "install" | "update" | "repair" };

const NONE: NativePluginSnapshot = { supported: false, plugins: [] };
let snapshot = NONE, started = false;
const listeners = new Set<() => void>();
const bridge = () => isElectron() ? window.tarobotDesktop : undefined;
const apply = (value: NativePluginSnapshot) => { snapshot = value; for (const listener of listeners) listener(); };

/** Main owns the list; this page only mirrors it. */
export const nativePluginStore = {
  getSnapshot: () => snapshot,
  // An empty initial placeholder does not prove an ID is free.
  hasInventory: () => !bridge()?.installNativePlugin || snapshot !== NONE,
  subscribe: (listener: () => void) => {
    listeners.add(listener);
    if (!started && bridge()?.installNativePlugin) {
      started = true;
      let pushed = false;
      void listen<NativePluginSnapshot>("native-plugins", event => { pushed = true; apply(event.payload); });
      void invoke<NativePluginSnapshot>("native_plugins_read").then(value => { if (!pushed) apply(value); }, () => { started = false; });
    }
    return () => { listeners.delete(listener); };
  },
};

/** The pack script always writes this field first; HTML packages never do. */
export async function isNativePluginFile(file: File): Promise<boolean> {
  return (await file.slice(0, 64).text()).startsWith('{"format":"tarobird-native-plugin"');
}
export async function installNativePlugin(file: File): Promise<NativePluginInstall> {
  const install = bridge()?.installNativePlugin;
  if (!install) throw new Error("native_plugin_unsupported");
  return await install(file) as NativePluginInstall;
}
export const openNativePlugin = (id: string) => invoke<null>("native_plugin_open", { id });
export const enableNativePlugin = (id: string, enabled: boolean) => invoke<NativePluginSnapshot>("native_plugin_enable", { id, enabled });
export const removeNativePlugin = (id: string) => invoke<{ removed: boolean }>("native_plugin_remove", { id });

let host: { listen: (receive: (request: PluginHostRequest) => void) => () => void; answer: (id: string, result: PluginHostResult) => void } | undefined;
export function nativePluginHost() {
  const { hostPlugins, answerPlugin } = bridge() ?? {};
  if (!hostPlugins || !answerPlugin) return undefined;
  return host ??= { listen: receive => hostPlugins(request => receive(request as PluginHostRequest)), answer: (id, result) => answerPlugin(id, result) };
}
