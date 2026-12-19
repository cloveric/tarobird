import type { Route } from "../../src/client-protocol/routes.js";
import { isPrivateLanHost } from "./route-diagnostics.js";
import { t } from "./i18n.js";

/** How this device reaches a host over one route, and what protects that
 * connection. Read from the route itself, never guessed: a direct route is not
 * necessarily Wi-Fi, and a Cloudflare tunnel ends TLS at Cloudflare's edge.
 * Nothing here is end-to-end encryption of the messages. */
export function routeFacts(route: Pick<Route, "name" | "url">): { label: string; protection: string } {
  let host = "", secure = false;
  try { const url = new URL(route.url); host = url.hostname.toLowerCase(); secure = url.protocol === "https:"; } catch { /* shown as unprotected */ }
  const loopback = host === "localhost" || host === "[::1]" || host.startsWith("127.");
  const label = route.name === "Tailscale" ? "Tailscale" : route.name === "VPS" ? t("VPS 中转") : route.name === "Cloudflare" ? "Cloudflare Tunnel"
    : loopback ? t("本机") : isPrivateLanHost(host) ? t("局域网") : t("直连");
  const protection = !secure ? loopback ? t("只在本机内，不经过网络") : t("未加密")
    : route.name === "VPS" ? t("TLS 加密（中转不解密）") : route.name === "Cloudflare" ? t("TLS 加密（经 Cloudflare 边缘）") : t("TLS 加密");
  return { label, protection };
}
