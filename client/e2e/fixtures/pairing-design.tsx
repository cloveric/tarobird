// Real UI components, isolated from native host startup and saved identities.
import "../../src/styles.css";
import "../../src/brand-theme.css";
import "../../src/palette-tokens.css";
import "../../src/mobile-im.css";
import "../../src/mobile-shell.css";
import "../../src/safe-area.css";
import "../../src/viewport.css";
import "../../src/message-images.css";
import "../../src/expressive-themes.css";
import "../../src/cli-typography.css";
import "../../src/bot-name.css";
import "../../src/layout-density.css";
import "../../src/quoted-reply.css";
import "../../src/motion.css";
import "../../src/porcelain-details.css";
import "../../src/desktop-window-chrome.css";
import "../../src/ios-adaptive.css";
import { createRoot } from "react-dom/client";
import { useEffect, useState } from "react";
import { Capacitor } from "@capacitor/core";
import { setLocale } from "../../src/i18n.js";
const params = new URLSearchParams(location.search);
const lang = params.get("lang"); if (lang === "en" || lang === "ja") setLocale(lang);
const desktopPlatform = params.get("platform");
Capacitor.getPlatform = () => desktopPlatform ? "web" : params.get("os") === "ios" ? "ios" : "android";
const { restoreAppearance, applyAppearance } = await import("../../src/appearance.js");
const { defaultPreferences } = await import("../../src/storage.js");
restoreAppearance();
const theme = params.get("theme"), palette = params.get("palette");
applyAppearance({ ...defaultPreferences, theme: theme === "dark" || theme === "system" ? theme : "light", ...(palette ? { palette: palette as typeof defaultPreferences.palette } : {}) });
if (desktopPlatform) {
  Object.assign(globalThis, { isTauri: true });
  if (desktopPlatform === "windows") Object.defineProperty(navigator, "userAgent", { value: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" });
  const { mockIPC } = await import("@tauri-apps/api/mocks");
  mockIPC((command, args: any) => {
    if (command === "net_document") return "pairing-design";
    if (command === "desktop_host" && args?.action === "status" && params.has("running")) return { available: true, running: true, hostName: "macmini" };
    if (command === "desktop_host") return Promise.reject("desktop_host_runtime_missing");
    return Promise.reject("native_request_timeout");
  });
}
const [{ DesktopWelcome }, { Pairing }] = await Promise.all([import("../../src/DesktopWelcome.js"), import("../../src/Pairing.js")]);
const { HubConnection } = await import("../../src/connection.js");
// ?pending shows the request before any answer, ?pending=<route> after the host
// answered over that route and waits for the approval.
const waitingRoutes = { lan: { name: "Direct", url: "https://192.168.10.20:8788" }, tailscale: { name: "Tailscale", url: "https://100.64.0.1:8788" }, vps: { name: "VPS", url: "https://relay.example" }, cloudflare: { name: "Cloudflare", url: "https://tunnel.example" } } as const;
const answered = waitingRoutes[params.get("pending") as keyof typeof waitingRoutes];
const pendingConnection = params.has("pending") ? new HubConnection({ deviceId: "design-device", name: params.get("view") === "phone" ? "iPhone" : "Preview desktop", publicKey: "device", hubPublicKey: "host-8f21c9a4", routes: [answered ?? { name: "Direct", url: "http://127.0.0.1:8788" }], pendingPairing: { code: answered ? "48291073" : "12345678", expiresAt: Date.now() + (answered ? 272_000 : 300_000) } }) : undefined;
if (answered) Object.assign(pendingConnection!.state, { status: "connecting", awaitingApproval: true, route: answered });
function Fixture() {
  const [remote, setRemote] = useState(params.get("view") === "phone");
  // What HostApp hands over after the system opened a tarocub://pair link.
  const [link, setLink] = useState<{ serial: number; source: "deep-link"; payload: any }>();
  useEffect(() => { Object.assign(window, { openPairingLink: (payload: unknown) => setLink(old => ({ serial: (old?.serial ?? 0) + 1, source: "deep-link", payload })) }); }, []);
  if (desktopPlatform) return <Pairing connected={() => undefined} pendingConnection={pendingConnection} pendingHostName="macmini"/>;
  return remote ? <Pairing browserImport={link} consumeBrowserImport={() => undefined} connected={() => undefined} pendingConnection={pendingConnection} pendingHostName="macmini" cancel={params.get("view") === "phone" ? undefined : () => setRemote(false)}/> : <DesktopWelcome connected={() => undefined} remote={() => setRemote(true)}/>;
}
createRoot(document.getElementById("root")!).render(<Fixture/>);
