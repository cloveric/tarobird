import { mockIPC } from "@tauri-apps/api/mocks";
import { createRoot } from "react-dom/client";
import { ownRelayAddress, type OwnRelayCommand, type OwnRelayView } from "../../../src/client-protocol/own-relay.js";
import { cloudflareCommands, HOST_CLOUDFLARE_PATH, type CloudflareQuickAction, type CloudflareUpdate, type CloudflareView } from "../../../src/client-protocol/cloudflare.js";
import { HubHttpError } from "../../src/http-error.js";
import { RuntimeHostContext } from "../../src/RuntimeHost.js";
import { setLocale } from "../../src/i18n.js";
import { installFocusIntent } from "../../src/focus-intent.js";
import type { HubConnection } from "../../src/connection.js";
import type { Route } from "../../src/storage.js";
import { ComputerPage } from "./computer-page.js";
import { inviteApiFixture } from "./invite-api.js";
import "../../src/styles.css";
import "../../src/brand-theme.css";
import "../../src/palette-tokens.css";
import "../../src/mobile-im.css";
import "../../src/mobile-shell.css";
import "../../src/safe-area.css";
import "../../src/viewport.css";

installFocusIntent();
Object.assign(window, { isTauri: true });
const key = `MCowBQYDK2VwAyEA${"a".repeat(43)}=`;
const direct: Route = { name: "Tailscale", url: "https://100.64.0.1:8788" };
const local: Route = { name: "Direct", url: "http://127.0.0.1:8788" };
const listeners = new Set<() => void>();
const invites = inviteApiFixture();
const defaultCloudflare = (): CloudflareView => ({
  v: 1,
  installed: true,
  version: "cloudflared version 2026.1.0",
  running: false,
  mode: "named",
  protocol: "http2",
  origins: [],
  loopbackTarget: "http://127.0.0.1:8790",
  commands: cloudflareCommands("http://127.0.0.1:8790"),
});
const state = {
  reads: 0, writes: [] as unknown[], updates: 0, native: [] as string[], health: [] as string[],
  failRead: false, failWrite: false, wrongHost: false, offlineRelay: false, hold: false, release: undefined as (() => void) | undefined,
  cloudflare: defaultCloudflare(),
  cloudflareReads: 0, cloudflareWrites: [] as unknown[], cloudflareQuickActions: [] as unknown[],
  cloudflare404: false, cloudflareFailQuick: "" as string,
  own: { v: 1 } as OwnRelayView, ownCommands: [] as OwnRelayCommand[], ownFail: false,
};
const view = () => ({ host: { publicKey: key, routes: [direct] as Route[], name: "ASUS", state: "active" as const, revoked: false }, sync: "standalone" as const, lastSyncedAt: 0 });
const connection = {
  identity: { hubPublicKey: key, routes: [local], name: "ASUS", deviceId: "local" },
  state: { status: "online", route: local, user: { role: "owner" }, pairingInvitesAvailable: true, networkAvailable: true, cloudflareRoutesAvailable: true, network: view() },
  http: async (path: string, init?: RequestInit) => {
    if (path === HOST_CLOUDFLARE_PATH) {
      if (state.cloudflare404) throw new HubHttpError(404, "not_found");
      state.cloudflareReads++;
      return structuredClone(state.cloudflare);
    }
    return invites.http(path, init);
  },
  updateCloudflareSettings: async (patch: CloudflareUpdate) => {
    if (state.cloudflare404) throw new HubHttpError(404, "not_found");
    state.cloudflareWrites.push(patch);
    state.cloudflare = {
      ...state.cloudflare,
      ...(patch.mode ? { mode: patch.mode } : {}),
      ...(patch.protocol ? { protocol: patch.protocol } : {}),
      ...(patch.origins ? { origins: patch.origins } : {}),
    };
    return structuredClone(state.cloudflare);
  },
  cloudflareQuickAction: async (body: CloudflareQuickAction) => {
    if (state.cloudflare404) throw new HubHttpError(404, "not_found");
    state.cloudflareQuickActions.push(body);
    if (state.cloudflareFailQuick) throw new HubHttpError(502, state.cloudflareFailQuick);
    if (body.action === "start") {
      state.cloudflare = {
        ...state.cloudflare,
        mode: "quick",
        protocol: body.protocol ?? state.cloudflare.protocol,
        running: true,
        activeUrl: "https://demo-quick.trycloudflare.com",
      };
    } else {
      const next = { ...state.cloudflare, running: false };
      delete next.activeUrl;
      state.cloudflare = next;
    }
    return structuredClone(state.cloudflare);
  },
  ownRelay: async () => structuredClone(state.own),
  ownRelayCommand: async (command: OwnRelayCommand) => {
    if (state.ownFail) throw Error("fixture_own_relay_failure");
    if (command.action === "prepare" && ownRelayAddress(command.address) !== command.address) throw Error("fixture_own_relay_address");
    state.ownCommands.push(command);
    if (command.action === "remove") { setRoutes(connection.state.network!.host.routes.filter(route => route.url !== state.own.relay?.url)); state.own = { v: 1 }; }
    else state.own = { v: 1, relay: { address: command.address, step: "server", line: `curl -fsSL https://example.com/setup.sh | sh -s -- ${"H4sI".repeat(400)}`, ports: { public: 8443, tunnel: 7443 } } };
    return structuredClone(state.own);
  },
  subscribe: (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
  refreshNetwork: async () => { state.reads++; if (state.failRead) throw Error("fixture_read_failure"); listeners.forEach(listener => listener()); return connection.state.network; },
  networkCommand: async (command: { routes: Route[] }) => { state.writes.push(command); if (state.hold) await new Promise<void>(resolve => { state.release = resolve; }); if (state.failWrite) throw Error("fixture_write_failure"); connection.state = { ...connection.state, network: { ...connection.state.network, host: { ...connection.state.network.host, routes: command.routes } } }; listeners.forEach(listener => listener()); return { view: connection.state.network }; },
  updateRoutes: async () => { state.updates++; throw Error("local_routes_must_not_change"); },
} as unknown as HubConnection;
const setRoutes = (routes: Route[]) => { connection.state = { ...connection.state, network: { ...connection.state.network!, host: { ...connection.state.network!.host, routes } } }; };
/** The Host got this far with the owner's own relay. A finished one is on the list. */
const ownStep = (relay: Partial<NonNullable<OwnRelayView["relay"]>>) => {
  state.own = { v: 1, relay: { ...state.own.relay!, problem: undefined, blocked: undefined, ...relay } };
  const url = state.own.relay!.url;
  if (relay.step === "ready" && url && !connection.state.network!.host.routes.some(route => route.url === url)) setRoutes([...connection.state.network!.host.routes, { name: "VPS", url }]);
};
const ownAvailable = () => { connection.state = { ...connection.state, ownRelayAvailable: true }; listeners.forEach(listener => listener()); };
mockIPC((command, args) => { if (command === "desktop_host") { state.native.push(String(args?.action)); return { running: true, publicKey: key }; } throw Error("unexpected_native_operation"); });
const fetchOriginal = window.fetch.bind(window);
window.fetch = async (input, init) => {
  const url = String(input);
  if (url.startsWith("https://") && url.endsWith("/health")) { state.health.push(url); if (state.offlineRelay) throw Error("offline"); return new Response(JSON.stringify({ publicKey: state.wrongHost ? "other-host" : key }), { status: 200 }); }
  return fetchOriginal(input, init);
};
const root = createRoot(document.getElementById("root")!);
const render = () => root.render(<RuntimeHostContext.Provider value="ASUS"><ComputerPage connection={connection} name="ASUS" localHostKey={key} close={() => root.render(null)}/></RuntimeHostContext.Provider>);
Object.assign(window, { localRelayFixture: { state, connection, invites, render, setLocale, key, ownAvailable, ownStep, notify: () => listeners.forEach(listener => listener()) } });
render();
