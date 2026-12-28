import { mockIPC } from "@tauri-apps/api/mocks";
import { useState } from "react";
import { createRoot } from "react-dom/client";
import { decodeQrImage } from "../../src/qr-image.js";
import type { HubConnection } from "../../src/connection.js";
import type { Route } from "../../src/storage.js";
import { LocalConnectionSettings } from "../../src/LocalConnectionSettings.js";
import { HubHttpError } from "../../src/http-error.js";
import { DesktopHostInvite } from "../../src/DesktopHostInvite.js";
import { DeviceInviteCode } from "../../src/DeviceInviteCode.js";
import { CreationDialog as FlowDialog } from "../../src/CreationDialog.js";
import { setLocale } from "../../src/i18n.js";
import { HOST_ROUTES_PATH, HOST_LAN_SELECTION_PATH } from "../../../src/client-protocol/host-routes.js";
import { inviteApiFixture } from "./invite-api.js";
import "../../src/styles.css";
import "../../src/brand-theme.css";
import "../../src/palette-tokens.css";
import "../../src/mobile-im.css";
import "../../src/mobile-shell.css";
import "../../src/safe-area.css";
import "../../src/viewport.css";
import "../../src/device-settings.css";

const key = `MCowBQYDK2VwAyEA${"h".repeat(44)}`;
const root = createRoot(document.getElementById("root")!);
const invites = inviteApiFixture();
const inviteConnection = { identity: { deviceId: "tailscale-fixture", hubPublicKey: key },
  state: { status: "online", user: { role: "owner" }, pairingInvitesAvailable: true, networkAvailable: false },
  subscribe: () => () => {}, http: invites.http } as unknown as HubConnection;
const state = { calls: [] as string[], busy: undefined as undefined | { bots: number; needsAnswer: boolean }, opened: [] as unknown[], requests: [] as Array<{ action: string; device: unknown }>, networkSettingsCalls: 0, networkSettingsFail: false, lanAddresses: ["192.168.10.20"], selectedLanUrl: "https://192.168.10.20:8788", candidates: undefined as undefined | Record<string, unknown>[], windowsFirewall: undefined as undefined | Record<string, unknown>, unavailableRouteCount: 0, networkStatus: "online" as "online" | "connecting", fail: false, failError: "", manualTailscale: false, tailscaleAddress: undefined as undefined | string, unpublished: false, wrongHost: false, statusFail: false, statusWrongHost: false, legacy: false, reads: 0, lanSelectionRequired: false, replacementPending: false, switchFailCode: "", switchHttpError: undefined as undefined | { status: number; code: string; afterCommit?: boolean }, dropAckAfterCommit: false, failRefreshAfterDrop: false, syncStatus: "current" as "standalone" | "current" | "waiting", selectionAvailable: true, sharedDirectAvailable: true, local: { lan: { enabled: true, listening: true }, tailscale: { enabled: false, listening: false } }, certificateAuthority: "", hold: undefined as undefined | (() => void) };
mockIPC(async (command, args) => {
  if (command === "desktop_network_settings") {
    state.networkSettingsCalls++;
    if (state.networkSettingsFail) throw Error("network_settings_unavailable");
    return null;
  }
  if (command !== "desktop_host") throw Error("unexpected_command");
  const action = String(args?.action); state.calls.push(action);
  if (action === "status") return { running: true, publicKey: state.wrongHost ? "wrong-host" : key };
  state.requests.push({ action, device: args?.device });
  if (state.hold) await new Promise<void>(resolve => { state.hold = resolve; });
  if (state.failError) throw Error(state.failError);
  if (state.fail) throw Error("desktop_host_operation_failed");
  const device = args?.device as { ifBusy?: string; tailscaleAddress?: string; reallocatePort?: boolean } | undefined;
  if (state.busy && device?.ifBusy === "report") return { running: true, publicKey: key, busy: state.busy };
  state.opened.push(device ?? null);
  state.local[action === "tailscale" ? "tailscale" : "lan"] = { enabled: true, listening: true };
  const isManual = action === "tailscale" && (!!device?.tailscaleAddress || state.manualTailscale);
  if (action === "tailscale" && device?.tailscaleAddress) state.tailscaleAddress = device.tailscaleAddress;
  const tailscaleHost = device?.tailscaleAddress ?? state.tailscaleAddress ?? "100.101.102.103";
  const addresses = action === "tailscale" ? [tailscaleHost] : state.lanAddresses;
  return {
    running: true,
    publicKey: key,
    ...(isManual ? { manualTailscale: true } : {}),
    ...(state.unavailableRouteCount > 0 ? { unavailableRouteCount: state.unavailableRouteCount } : {}),
    ...(action !== "tailscale" && state.candidates ? { candidates: state.candidates } : {}),
    ...(action !== "tailscale" && state.windowsFirewall ? { windowsFirewall: state.windowsFirewall } : {}),
    routes: addresses.map(address => ({ name: action === "tailscale" ? "Tailscale" : "Direct", url: `https://${address}:8788`, certificateAuthority: state.certificateAuthority })),
  };
});
const render = (hubKey = key) => root.render(<FlowDialog title="添加设备" close={() => root.render(null)} className="pairing-wizard"><div className="settings-invite"><DesktopHostInvite hubKey={hubKey} connection={inviteConnection}/></div></FlowDialog>);
const renderChangePort = () => root.render(<FlowDialog title="更换端口" close={() => root.render(null)} className="pairing-wizard"><div className="settings-invite"><DesktopHostInvite key="change-port" hubKey={key} connection={inviteConnection} changePort={true}/></div></FlowDialog>);
const shared: Route[] = [{ name: "Tailscale", url: "https://100.101.102.103:8788" }];
const networkCalls: unknown[] = [];
const selectLanCalls: unknown[] = [];
let routeRelease: (() => void) | undefined;
let holdRoutes = false;
let networkConnection: HubConnection | undefined;
const networkListeners = new Set<() => void>();
const buildHostRoutesView = (includeManaged = true) => {
  const routes: Array<{ source: "shared" | "managed"; route: Route }> = shared.map(route => ({ source: "shared", route }));
  if (includeManaged && !state.unpublished) {
    if (state.local.lan.listening && !state.lanSelectionRequired && !shared.some(route => route.url === state.selectedLanUrl)) {
      routes.push({ source: "managed", route: { name: "Direct", url: state.selectedLanUrl, certificateAuthority: state.certificateAuthority } });
    }
    const tailscaleUrl = `https://${state.tailscaleAddress ?? "100.101.102.103"}:8788`;
    if (state.local.tailscale.listening && !shared.some(route => route.url === tailscaleUrl)) {
      routes.push({ source: "managed", route: { name: "Tailscale", url: tailscaleUrl, certificateAuthority: state.certificateAuthority } });
    }
  }
  const notices: string[] = [];
  if (state.local.lan.enabled && state.lanSelectionRequired) notices.push("lan_selection_required");
  if (state.replacementPending) notices.push("replacement_pending");
  return {
    v: 1,
    hostPublicKey: state.statusWrongHost ? "other-host" : key,
    routes,
    local: state.local,
    notices,
    observedAt: Date.now(),
  };
};
const renderNetwork = (purpose: "pairing" | "network" = "network") => {
  const connection = { identity: { deviceId: "tailscale-network-fixture", hubPublicKey: key, routes: [...shared] }, state: { status: state.networkStatus, user: { role: "owner" }, pairingInvitesAvailable: true, hostRoutesAvailable: !state.legacy, hostLanSelectionAvailable: state.selectionAvailable, networkAvailable: true, network: { host: { publicKey: key, routes: shared } } }, subscribe: (listener: () => void) => { networkListeners.add(listener); return () => { networkListeners.delete(listener); }; }, http: async (path: string, init?: RequestInit) => {
    if (path === HOST_LAN_SELECTION_PATH) {
      if (init?.method !== "POST") throw Error("unexpected_method");
      const { route } = JSON.parse(String(init.body));
      selectLanCalls.push(route);
      if (state.unpublished) return { v: 1, hostPublicKey: key, routes: [], local: state.local, notices: [], observedAt: Date.now() };
      if (!state.lanAddresses.some(address => route.url === `https://${address}:8788`) || route.certificateAuthority !== state.certificateAuthority) throw Error("managed_lan_route_unavailable");
      state.selectedLanUrl = route.url;
      state.lanSelectionRequired = false;
      ++state.reads;
      return buildHostRoutesView(true);
    }
    if (path !== HOST_ROUTES_PATH) return invites.http(path, init);
    ++state.reads;
    return state.unpublished ? { v: 1, hostPublicKey: key, routes: [], local: state.local, notices: [], observedAt: Date.now() } : buildHostRoutesView(true);
  }, refreshNetwork: async () => ({ host: { publicKey: key, routes: [...shared] }, membership: { manifest: { id: "network-fixture" } } }), networkCommand: async (command: { routes: Route[] }) => { networkCalls.push(command); if (holdRoutes) await new Promise<void>(resolve => { routeRelease = resolve; }); shared.splice(0, shared.length, ...command.routes); } } as unknown as HubConnection;
  networkConnection = connection;
  root.render(<FlowDialog title="本机连接" close={() => root.render(null)}><DesktopHostInvite key="network" hubKey={key} connection={connection} purpose={purpose}/></FlowDialog>);
};
const renderDeviceInvite = () => {
  const connection = {
    identity: { deviceId: "tailscale-device-invite-fixture", hubPublicKey: key, deployment: "computer" as const, routes: [...shared] },
    state: { status: state.networkStatus, user: { role: "owner" }, pairingInvitesAvailable: true, hostRoutesAvailable: !state.legacy, hostLanSelectionAvailable: state.selectionAvailable, networkAvailable: true, network: { host: { publicKey: key, routes: shared } } },
    subscribe: (listener: () => void) => { networkListeners.add(listener); return () => { networkListeners.delete(listener); }; },
    http: async (path: string, init?: RequestInit) => {
      if (path === HOST_LAN_SELECTION_PATH) {
        if (init?.method !== "POST") throw Error("unexpected_method");
        const { route } = JSON.parse(String(init.body));
        selectLanCalls.push(route);
        state.selectedLanUrl = route.url;
        state.lanSelectionRequired = false;
        ++state.reads;
        return buildHostRoutesView(true);
      }
      if (path !== HOST_ROUTES_PATH) return invites.http(path, init);
      ++state.reads;
      return buildHostRoutesView(true);
    },
    refreshNetwork: async () => ({ host: { publicKey: key, routes: [...shared] }, membership: { manifest: { id: "network-fixture" } } }),
    networkCommand: async (command: { routes: Route[] }) => { networkCalls.push(command); if (holdRoutes) await new Promise<void>(resolve => { routeRelease = resolve; }); shared.splice(0, shared.length, ...command.routes); },
  } as unknown as HubConnection;
  networkConnection = connection;
  root.render(<FlowDialog title="添加设备" close={() => root.render(null)} className="pairing-wizard"><div className="settings-invite"><DeviceInviteCode connection={connection} localHost={true}/></div></FlowDialog>);
};
let failNextRefresh = false;
const settingsConnection = {
  identity: { hubPublicKey: key }, state: { status: "online", user: { role: "owner" }, hostRoutesAvailable: true, hostLanSelectionAvailable: true, hostSharedDirectAvailable: true, networkAvailable: true },
  subscribe: () => () => {},
  http: async (path: string, init?: RequestInit) => {
    if (path === HOST_LAN_SELECTION_PATH) {
      if (init?.method !== "POST") throw Error("unexpected_method");
      const { route } = JSON.parse(String(init.body));
      selectLanCalls.push(route);
      if (!state.lanAddresses.some(address => route.url === `https://${address}:8788`) || route.certificateAuthority !== state.certificateAuthority) throw Error("managed_lan_route_unavailable");
      state.selectedLanUrl = route.url;
      state.lanSelectionRequired = false;
    }
    ++state.reads; if (state.statusFail) throw Error("read_failed"); return buildHostRoutesView(true); },
  refreshNetwork: async () => {
    if (failNextRefresh) { failNextRefresh = false; throw Error("network_unreachable"); }
    return { host: { publicKey: key, routes: [...shared] }, sync: state.syncStatus, membership: { manifest: { id: "network-fixture" } } };
  },
  networkCommand: async (command: { operation: string; routes?: Route[]; route?: Route }) => {
    networkCalls.push(command);
    if (holdRoutes) await new Promise<void>(resolve => { routeRelease = resolve; });
    if (state.switchFailCode) throw Error(state.switchFailCode);
    if (state.switchHttpError && !state.switchHttpError.afterCommit) {
      const err = state.switchHttpError;
      state.switchHttpError = undefined;
      if (state.failRefreshAfterDrop) { state.failRefreshAfterDrop = false; failNextRefresh = true; }
      throw new HubHttpError(err.status, err.code);
    }
    if (command.operation === "share-direct" && command.route) {
      const relays = shared.filter(r => r.name === "VPS" || r.name === "Cloudflare");
      shared.splice(0, shared.length, command.route, ...relays);
      if (command.route.name === "Direct") state.lanSelectionRequired = false;
    } else if (command.routes) {
      shared.splice(0, shared.length, ...command.routes);
      if (command.routes.some(route => route.name === "Direct")) state.lanSelectionRequired = false;
    }
    if (state.switchHttpError?.afterCommit) {
      const err = state.switchHttpError;
      state.switchHttpError = undefined;
      if (state.failRefreshAfterDrop) { state.failRefreshAfterDrop = false; failNextRefresh = true; }
      throw new HubHttpError(err.status, err.code);
    }
    if (state.dropAckAfterCommit) {
      state.dropAckAfterCommit = false;
      if (state.failRefreshAfterDrop) { state.failRefreshAfterDrop = false; failNextRefresh = true; }
      throw Error("connection_reset_after_commit");
    }
    return { view: { host: { publicKey: key, routes: [...shared] }, sync: state.syncStatus } };
  }
} as unknown as HubConnection;
function SettingsDialog({ method }: { method: "network" | "tailscale" }) {
  const [busy, setBusy] = useState(false);
  return <FlowDialog title={method === "tailscale" ? "Tailscale" : "局域网"} busy={busy} closeLabel="关闭本机对外连接" close={() => root.render(null)}><LocalConnectionSettings connection={settingsConnection} busyChange={setBusy} method={method}/></FlowDialog>;
}
const renderSettings = (method: "network" | "tailscale" = "network") => { settingsConnection.state.hostRoutesAvailable = !state.legacy; settingsConnection.state.hostLanSelectionAvailable = state.selectionAvailable; settingsConnection.state.hostSharedDirectAvailable = !state.legacy && state.sharedDirectAvailable; root.render(<SettingsDialog key={method} method={method}/>); };
// Exercise the same bounded pixel samplers as a real imported pairing image.
const decode = async () => {
  const image = document.querySelector(".pair-qr") as HTMLImageElement;
  return await decodeQrImage(image.src, () => true);
};
Object.assign(window, { tailscaleFixture: { state, shared, invites, render, renderChangePort, renderNetwork, renderDeviceInvite, renderSettings, networkCalls, selectLanCalls, decode, setLocale, setNetworkStatus(status: "online" | "connecting") { networkConnection!.state = { ...networkConnection!.state, status }; networkListeners.forEach(listener => listener()); }, holdRoutes() { holdRoutes = true; }, releaseRoutes() { holdRoutes = false; routeRelease?.(); } } });
