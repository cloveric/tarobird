import type { HubConnection } from "./connection.js";
import { PLUGIN_HOST_PROTOCOL } from "../../src/client-protocol/plugins.js";
import { createPluginBotBridge } from "./plugin-bot-bridge.js";
import { invoke } from "./desktop-bridge.js";
import { createPluginSensitiveActionGate } from "./plugin-sensitive-action.js";
import { communityRequest, type Session } from "./community-plugin-runtime.js";
import { useLayoutEffect, useRef, useMemo, useCallback, useSyncExternalStore } from "react";
import type { InstalledPluginRecord, PluginRegistry } from "./plugin-registry.js";
import { PLUGIN_SANDBOX_BOOTSTRAP_SCRIPT } from "./plugin-sandbox-runtime.js";
import { t, useLocale } from "./i18n.js";

// Fixed prefix before any guest bytes. Never use the official DOMParser wrapper
// here: even speculative loads must originate in the offline, opaque guest.
const prefix = (wasm: boolean) => `<!doctype html><meta charset="utf-8"><meta http-equiv="x-dns-prefetch-control" content="off">
<meta name="referrer" content="no-referrer">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'${wasm ? " 'wasm-unsafe-eval'" : ""}; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; worker-src 'none'; frame-src 'none'; child-src 'none'; base-uri 'none'; form-action 'none'; object-src 'none'">
<script>${PLUGIN_SANDBOX_BOOTSTRAP_SCRIPT}
for (const type of ["copy", "cut"]) addEventListener(type, e => { e.preventDefault(); e.stopImmediatePropagation(); }, true);
Object.defineProperty(Document.prototype, "execCommand", { value: () => false });
</script>`;

export function CommunityPluginFrame({ plugin, registry, title, visible, connection, conversationId }: {
  plugin: InstalledPluginRecord; registry: PluginRegistry; title?: string; visible: boolean; connection?: HubConnection; conversationId?: string;
}) {
  useLocale();
  const wasm = plugin.grantedCapabilities.includes("runtime.wasm");
  const botConnection = plugin.grantedCapabilities.includes("bot.bridge") ? connection : undefined;
  const owner = useSyncExternalStore(
    useCallback(listener => botConnection?.subscribe(listener) ?? (() => {}), [botConnection]),
    () => botConnection?.state.status === "online" && !botConnection.isReadOnly ? botConnection.state.user?.id : undefined,
  );
  const port = useRef<MessagePort | null>(null);
  const gate = useMemo(() => createPluginSensitiveActionGate(), [plugin]);
  const current = useRef<Session | null>(null);
  useLayoutEffect(() => {
    if (!visible) return;
    const abort = new AbortController();
    const lease = crypto.randomUUID();
    const active = () => !abort.signal.aborted && registry.isCommunityActive(plugin);
    const network = (operation: unknown) => invoke("desktop_community_network", { operation, lease, domains: plugin.grantedDomains });
    const botBridge = botConnection && owner ? createPluginBotBridge({
      connection: botConnection, currentConversationId: conversationId, communitySignal: abort.signal, isActive: active,
      onTurnUpdate(snapshot) {
        if (active()) port.current?.postMessage({ protocol: PLUGIN_HOST_PROTOCOL, type: "bot.turn.update", ...snapshot });
      },
    }) : undefined;
    current.current = { active, network, gate, botBridge, signal: abort.signal };
    return () => {
      current.current = null;
      gate.cancel();
      abort.abort();
      botBridge?.dispose();
      if (plugin.grantedDomains.length) void network("retire").catch(() => {});
    };
  }, [visible, plugin, registry, gate, botConnection, owner, conversationId]);
  useLayoutEffect(() => () => { port.current?.close(); port.current = null; }, [plugin, registry]);
  if (!registry.isCommunityActive(plugin)) return null;
  return <div className="community-plugin-host">
    <small>{t("非官方 · 未签名")} · <bdi>{plugin.manifest.id}</bdi></small>
    <iframe className="plugin-sandbox-frame" src={wasm ? "tarobot-widget://sandbox/community-wasm.html" : "tarobot-widget://sandbox/community-sandbox.html"}
      title={title} sandbox="allow-scripts" referrerPolicy="no-referrer"
      allow="camera 'none'; microphone 'none'; geolocation 'none'; clipboard-read 'none'; clipboard-write 'none'; display-capture 'none'"
      onLoad={event => {
        const target = event.currentTarget.contentWindow;
        if (!target || port.current || !registry.isCommunityActive(plugin)) return;
        const { port1, port2 } = new MessageChannel();
        port.current = port1;
        port1.onmessage = async ({ data }) => {
          const session = current.current;
          if (port.current !== port1 || !session) return;
          const reply = await communityRequest(registry, plugin, data, session);
          if (reply && port.current === port1 && session.active()) port1.postMessage(reply);
        };
        target.postMessage(prefix(wasm) + plugin.bundleHtml, "*", [port2]);
      }}/>
  </div>;
}
