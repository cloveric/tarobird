import { communityNetworkSchema, communityNetworkUrl } from "../../src/client-protocol/local-plugin-package.js";
import { PLUGIN_HOST_PROTOCOL, type PluginHostResponse } from "../../src/client-protocol/plugins.js";
import { attachmentFilename, exportAttachment } from "./attachment-export.js";
import type { InstalledPluginRecord, PluginRegistry } from "./plugin-registry.js";
import { handlePluginHostMessage, resolvePluginTheme } from "./plugin-sandbox-runtime.js";
import type { BotBridgeAdapter } from "./plugin-bot-bridge.js";
import type { createPluginSensitiveActionGate } from "./plugin-sensitive-action.js";

const methods = new Set(["host.hello", "theme.get", "storage.get", "storage.set", "storage.remove", "storage.list", "storage.clear",
  "clipboard.write", "workspace.export", "bot.targets.list", "bot.turn.send", "bot.turn.poll", "bot.turn.cancel"]);

export type Session = {
  active: () => boolean;
  gate: ReturnType<typeof createPluginSensitiveActionGate>;
  signal: AbortSignal;
  botBridge?: BotBridgeAdapter;
  network: (operation: unknown) => Promise<unknown>;
};

export async function communityRequest(registry: PluginRegistry, plugin: InstalledPluginRecord, raw: unknown, session: Session): Promise<PluginHostResponse | null> {
  if (!session.active() || !registry.isCommunityActive(plugin) || !raw || typeof raw !== "object") return null;
  const { protocol, method, id } = raw as Record<string, unknown>;
  if (protocol !== PLUGIN_HOST_PROTOCOL || typeof id !== "string" || !id || id.length > 64) return null;
  if (typeof method === "string" && method.startsWith("network.")) {
    const { protocol: _protocol, id: _id, ...operation } = raw as Record<string, unknown>;
    try {
      if (!plugin.grantedCapabilities.includes("network.domains") || !plugin.grantedDomains.length) throw new Error();
      const op = communityNetworkSchema.parse(operation);
      if ("url" in op) communityNetworkUrl(op.url, op.method === "network.fetch" ? "https:" : "wss:", plugin.grantedDomains);
      return { protocol, id, ok: true, result: await session.network(op) };
    } catch { return { protocol, id, ok: false, error: "network_denied" }; }
  }
  if (typeof method !== "string" || !methods.has(method)) return { protocol, id, ok: false, error: "method_not_allowed" };
  // No locale, conversation or implicit theme in the handshake.
  if (method === "host.hello") return { protocol, id, ok: true, result: {
    pluginId: plugin.manifest.id, grantedCapabilities: plugin.grantedCapabilities, grantedDomains: plugin.grantedDomains,
  } };
  if (method === "bot.turn.send") {
    const { prompt, attachments } = raw as Record<string, unknown>;
    const ambiguous = /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f\u202a-\u202e\u2066-\u2069]/u;
    if (typeof prompt !== "string" || ambiguous.test(prompt) || (Array.isArray(attachments) && attachments.some(file =>
      typeof file?.filename !== "string" || ambiguous.test(file.filename)
      || (file.mime !== undefined && (typeof file.mime !== "string" || !/^[a-z0-9.+_-]+\/[a-z0-9.+_-]+$/i.test(file.mime)))))) {
      return { protocol, id, ok: false, error: "invalid_bot_request" };
    }
  }
  const response = await handlePluginHostMessage(raw, {
    botBridge: session.botBridge,
    active: session.active,
    runSensitiveAction: (action, run) => session.gate.run(plugin.manifest.id,
      action.kind === "export" ? { ...action, filename: attachmentFilename(action.filename) } : action,
      run, session.active),
    exportWorkspace: (filename, content, mime) => exportAttachment(
      new Blob([typeof content === "string" ? content : new Uint8Array(content)], { type: mime }), filename, { signal: session.signal }),
    pluginId: plugin.manifest.id, scopeId: registry.dataScopeFor(plugin), storage: registry.storage,
    grantedCapabilities: plugin.grantedCapabilities, theme: method === "theme.get" && plugin.grantedCapabilities.includes("theme.read")
      ? resolvePluginTheme() : "light", locale: "",
  });
  if (!session.active() || !registry.isCommunityActive(plugin)) return null;
  // No transport, upload, file path or Hub error text crosses into a guest.
  if (method.startsWith("bot.") && response && !response.ok
    && !["capability_denied", "user_consent_required", "bot_bridge_unavailable", "bot_target_unavailable",
      "bot_turn_not_found", "method_not_allowed"].includes(response.error ?? "")) {
    return { protocol, id, ok: false, error: "bot_request_failed" };
  }
  return response;
}
