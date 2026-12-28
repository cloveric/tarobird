import { useEffect, useRef, useState } from "react";
import { invoke } from "./desktop-bridge.js";
import { mergeNetworkInviteRoute } from "./network-routes.js";
import type { HubConnection } from "./connection.js";
import type { Route } from "./storage.js";
import {
  HOST_ROUTES_PATH,
  HOST_LAN_SELECTION_PATH,
  HOST_ROUTE_SELF_CHECK_PATH,
  hostRouteSelfCheckEntrySchema,
  hostRouteSelfCheckViewSchema,
  hostRoutesViewSchema,
  type HostRouteSelfCheckEntry,
} from "../../src/client-protocol/host-routes.js";
import { timeoutSignal } from "./abort-signals.js";
import { isPortConflict, parseDesktopHostTlsConflict, routeSelfCheckConflictMessage } from "./route-self-check.js";
import { networkCanonical } from "../../src/client-protocol/private-network.js";
import {
  networkCandidateMetaSchema,
  selectPrimaryPairingRoute,
  windowsFirewallStatusSchema,
  type NetworkCandidateMeta,
  type WindowsFirewallStatus,
} from "../../src/client-protocol/network-candidates.js";
import { routesSchema } from "../../src/client-protocol/routes.js";
import { loadPreferredPairingAddress, savePreferredPairingAddress } from "./network-address-label.js";
import { workingBotCount } from "./local-host-run.js";
import { t } from "./i18n.js";

export type DesktopHostAccessReady = (
  route: Route,
  unavailableRouteCount?: number,
  allRoutes?: Route[],
  candidates?: NetworkCandidateMeta[],
  windowsFirewall?: WindowsFirewallStatus,
  routeConflicts?: HostRouteSelfCheckEntry[],
  manualTailscale?: boolean,
) => void;

/** Work that restarting this computer's host would interrupt. `bots: 0` means
 * other work, or a host that cannot tell. */
export type HostBusy = { bots: number; needsAnswer: boolean };
const hostBusy = (value: unknown): HostBusy | undefined => {
  if (!value || typeof value !== "object") return undefined;
  const { bots, needsAnswer } = value as Record<string, unknown>;
  return { bots: typeof bots === "number" && Number.isSafeInteger(bots) && bots > 0 ? bots : 0, needsAnswer: needsAnswer === true };
};
const IDLE_CHECK_MS = 3000, IDLE_RETRY_MS = 30_000;

export type DesktopHostTailscaleErrorReason = "no_tailscale" | "tailscale_interface_present" | "runtime_update_required";

function parseDesktopHostTailscaleError(cause: unknown): DesktopHostTailscaleErrorReason | undefined {
  const raw = typeof cause === "string" ? cause : cause instanceof Error ? cause.message : "";
  if (!raw) return undefined;
  if (raw.includes("tailscale_interface_present")) return "tailscale_interface_present";
  if (raw.includes("no_tailscale")) return "no_tailscale";
  if (raw.includes("runtime_update_required") || raw.includes("desktop_host_update_required")) return "runtime_update_required";
  return undefined;
}

/** Shared explicit listener preparation for invitations and connection settings. */
export function useDesktopHostAccess({
  hubKey,
  connection,
  purpose,
  disabled = false,
  busyChange,
  onReady,
  initialMethod = "network",
  changeTailscalePort = false,
}: {
  initialMethod?: "network" | "tailscale";
  /** Only the explicit port-recovery screen opts in, including its busy retries. */
  changeTailscalePort?: boolean;
  hubKey: string;
  connection?: HubConnection;
  purpose: "pairing" | "network" | "connection";
  disabled?: boolean;
  busyChange?: (busy: boolean) => void;
  onReady?: DesktopHostAccessReady;
}) {
  const [method, setMethod] = useState<"network" | "tailscale">(initialMethod);
  const [routes, setRoutes] = useState<Route[]>([]), [selected, setSelected] = useState(-1);
  const [candidates, setCandidates] = useState<NetworkCandidateMeta[]>([]);
  const [windowsFirewall, setWindowsFirewall] = useState<WindowsFirewallStatus>();
  const [portConflict, setPortConflict] = useState(false);
  const [routeConflicts, setRouteConflicts] = useState<HostRouteSelfCheckEntry[]>([]);
  const [unavailableRouteCount, setUnavailableRouteCount] = useState(0);
  const [publishedRoute, setPublishedRoute] = useState("");
  const [publishingRoute, setPublishingRoute] = useState(false);
  // True only after this route's publication was rejected and will not continue
  // by itself. The 20-second waiting notice is not a failure: publication can
  // still succeed afterwards and hand the invitation to the parent view.
  const [publicationFailed, setPublicationFailed] = useState(false);
  const [busy, setBusy] = useState(false), [error, setError] = useState("");
  const [errorReason, setErrorReason] = useState<DesktopHostTailscaleErrorReason>();
  const [manualTailscale, setManualTailscale] = useState(false);
  // Opening the connection restarts the host. `blocked` asks what to do about
  // the work this would interrupt; `waiting` opens it once that work is done.
  const [blocked, setBlocked] = useState<HostBusy>(), [waiting, setWaiting] = useState(false);
  // Publish only after the owner explicitly opens LAN/Tailscale access.
  // Wait for the restarted local Hub before signing its shareable routes.
  useEffect(() => {
    setPublishingRoute(false); setPublicationFailed(false);
    if (!connection || !routes[selected]) return;
    let disposed = false, publishing = false, published = false, failed = false;
    const timeout = setTimeout(() => { if (!disposed && !published) { setError(t("网络线路仍在同步，完成后会自动更新，请稍候。")); } }, 20000);
    const publish = () => {
      if (disposed || publishing || published || failed || connection.state.status !== "online") return;
      // Pairing remains available on older hosts without network sync. The
      // listener is ready; there is no directory publication to wait for.
      if (purpose !== "network" && connection.state.networkAvailable === false) {
        published = true; clearTimeout(timeout); setPublishedRoute(routes[selected]!.url); setError(""); return;
      }
      if (!connection.state.networkAvailable) return;
      publishing = true; setPublishingRoute(true);
      void (async () => {
        const view = await connection.refreshNetwork();
        if (disposed) return false;
        if (!view) throw new Error("network_view_unavailable");
        const selectedRoute = routes[selected]!;
        const merged = mergeNetworkInviteRoute(view.host.routes, selectedRoute);
        const selectedInShared = merged.some(route => route.url === selectedRoute.url && route.certificateAuthority === selectedRoute.certificateAuthority);
        if (!selectedInShared && !connection.state.hostRoutesAvailable) throw new Error("network_route_preserved");
        const sharedChanged = networkCanonical(merged) !== networkCanonical(view.host.routes);
        if (sharedChanged) {
          await connection.networkCommand({ operation: "routes", routes: merged });
          if (disposed) return false;
        }
        if (!selectedInShared) {
          // Keep the existing signed direct route (LAN when preparing Tailscale,
          // or Tailscale when preparing LAN) without rewriting the signed
          // directory. Record a managed LAN choice via select-lan when supported;
          // for Tailscale or older hosts, read `/api/network/host-routes` to
          // verify the prepared endpoint is published for owner devices.
          const selectManagedLan = selectedRoute.name === "Direct" && !!connection.state.hostLanSelectionAvailable;
          const own = hostRoutesViewSchema.parse(await (selectManagedLan
            ? connection.http(HOST_LAN_SELECTION_PATH, { method: "POST", body: JSON.stringify({ route: selectedRoute }) })
            : connection.http(HOST_ROUTES_PATH)));
          if (own.hostPublicKey !== hubKey || !own.routes.some(entry => entry.route.url === selectedRoute.url
            && entry.route.certificateAuthority === selectedRoute.certificateAuthority)) throw new Error("host_route_not_published");
        }
        return !disposed;
      })().then(ok => { if (ok) { clearTimeout(timeout); published = true; if (!disposed) { setPublishedRoute(routes[selected]!.url); setError(""); } } }).catch(cause => { clearTimeout(timeout); failed = true; if (!disposed) setPublicationFailed(true); if (!disposed) setError(cause instanceof Error && cause.message.includes("managed_lan_route_unavailable") ? t("所选地址已变化或尚未就绪，请重新准备线路并选择地址。") : cause instanceof Error && cause.message === "network_route_preserved" ? purpose === "connection" ? t("本机入口已准备，原有的全网共享线路已保留。自动同步局域网与 Tailscale 多条线路需要先更新本机主机。") : t("连接码已生成。自动同步局域网与 Tailscale 多条线路需要先更新本机主机。") : purpose === "connection" ? t("本机入口已准备，但地址尚未同步。请重试；已配对设备的授权不会改变。") : cause instanceof Error && cause.message === "host_route_not_published" ? t("连接码已生成，但此地址尚未自动共享。请在其他设备扫码添加这条线路。") : t("连接码已生成，但网络线路尚未同步。请刷新连接码重试。")); }).finally(() => { publishing = false; if (!disposed) setPublishingRoute(false); });
    };
    const stop = connection.subscribe(publish); publish();
    return () => { disposed = true; clearTimeout(timeout); stop(); };
  }, [connection, routes, selected, purpose, hubKey]);

  const announced = useRef("");
  useEffect(() => {
    const route = routes[selected];
    if (purpose === "pairing" && route && publishedRoute === route.url && announced.current !== route.url) {
      announced.current = route.url;
      onReady?.(route, unavailableRouteCount, routes, candidates, windowsFirewall, routeConflicts, manualTailscale);
    }
  }, [purpose, routes, candidates, windowsFirewall, routeConflicts, manualTailscale, selected, publishedRoute, unavailableRouteCount, onReady]);

  const operationBusy = busy || publishingRoute || !!routes[selected] && publishedRoute !== routes[selected]!.url && !error && !!connection;
  useEffect(() => { busyChange?.(operationBusy); return () => busyChange?.(false); }, [operationBusy, busyChange]);

  const operation = useRef(0), preparing = useRef(false);
  const pendingTailscaleAddress = useRef<string | undefined>(undefined);
  useEffect(() => {
    setRoutes([]); setCandidates([]); setWindowsFirewall(undefined); setRouteConflicts([]);
    setSelected(-1); setUnavailableRouteCount(0); setError(""); setErrorReason(undefined); setManualTailscale(false); setPublicationFailed(false); setBusy(false);
    setBlocked(undefined); setWaiting(false); setPortConflict(false);
    preparing.current = false;
    pendingTailscaleAddress.current = undefined;
    return () => { ++operation.current; };
  }, [hubKey]);

  /** "interrupt" restarts at once, whatever is running; only the user's own
   * choice in the question above may ask for it. `after` delays the restart. */
  async function prepare(work: "ask" | "interrupt" = "ask", after?: Promise<unknown>, options?: { tailscaleAddress?: string }) {
    if (preparing.current || operationBusy || disabled) return;
    preparing.current = true; const current = ++operation.current;
    if (options !== undefined) pendingTailscaleAddress.current = options.tailscaleAddress;
    if (work === "interrupt") { setBlocked(undefined); setWaiting(false); }
    setBusy(true); setPortConflict(false); setError(""); setErrorReason(undefined); setManualTailscale(false); setPublicationFailed(false); setRoutes([]); setCandidates([]); setWindowsFirewall(undefined); setRouteConflicts([]);
    setSelected(-1); setUnavailableRouteCount(0); setPublishedRoute("");
    try {
      await after;
      if (current !== operation.current) return;
      const local = await invoke<{ running: boolean; publicKey?: string }>("desktop_host", { action: "status" });
      if (current !== operation.current) return;
      if (!local.running || local.publicKey !== hubKey) throw new Error("not_local_host");
      const changePort = changeTailscalePort && purpose === "pairing" && method === "tailscale";
      const tailscaleAddress = method === "tailscale" && !changePort ? pendingTailscaleAddress.current : undefined;
      const device = {
        ...(work === "ask" ? { ifBusy: "report" } : {}),
        ...(changePort ? { reallocatePort: true } : {}),
        ...(tailscaleAddress ? { tailscaleAddress } : {}),
      };
      const hasDevice = Object.keys(device).length > 0;
      const result = await invoke<{
        running: boolean;
        publicKey: string;
        routes: Route[];
        manualTailscale?: boolean;
        candidates?: unknown[];
        windowsFirewall?: unknown;
        unavailableRouteCount?: number;
        routeConflicts?: unknown[];
        busy?: unknown;
      }>("desktop_host", { action: method, ...(hasDevice ? { device } : {}) });
      if (current !== operation.current) return;
      const running = hostBusy(result.busy);
      setBlocked(running);
      if (running) return;
      pendingTailscaleAddress.current = undefined;
      setWaiting(false);
      if (!result.running || result.publicKey !== hubKey || !result.routes.length) throw new Error("invalid_host");
      const readyRoutes = result.routes.map((route) => routesSchema.parse([route])[0]!);
      const parsedCandidates = Array.isArray(result.candidates)
        ? result.candidates
          .map(item => networkCandidateMetaSchema.safeParse(item))
          .filter(item => item.success)
          .map(item => item.data)
        : [];
      const parsedFirewall = result.windowsFirewall !== undefined
        ? windowsFirewallStatusSchema.safeParse(result.windowsFirewall)
        : undefined;
      const parsedConflicts = Array.isArray(result.routeConflicts)
        ? result.routeConflicts.flatMap(item => {
          const parsed = hostRouteSelfCheckEntrySchema.safeParse(item);
          return parsed.success && parsed.data.conflict ? [parsed.data] : [];
        })
        : [];
      setRoutes(readyRoutes);
      setCandidates(parsedCandidates);
      setWindowsFirewall(parsedFirewall?.success ? parsedFirewall.data : undefined);
      setRouteConflicts(parsedConflicts);
      setManualTailscale(method === "tailscale" && result.manualTailscale === true);
      const omitted = Number.isSafeInteger(result.unavailableRouteCount) && result.unavailableRouteCount! > 0 ? result.unavailableRouteCount! : 0;
      setUnavailableRouteCount(omitted);

      if (method === "tailscale") {
        setSelected(0);
      } else if (parsedCandidates.length === 0 && (readyRoutes.length > 1 || omitted > 0)) {
        // Older host runtime without adapter classification/ranking metadata:
        // OS enumeration order does not identify the phone's network. Opening
        // LAN access is not consent to publish an arbitrary first interface.
        setSelected(-1);
      } else {
        const remembered = loadPreferredPairingAddress(hubKey);
        const primary = selectPrimaryPairingRoute(readyRoutes, parsedCandidates, remembered);
        setSelected(primary ? readyRoutes.indexOf(primary) : -1);
      }
    } catch (cause) {
      if (current !== operation.current) return;
      pendingTailscaleAddress.current = undefined;
      setBlocked(undefined); setWaiting(false);
      if (cause instanceof Error && ["not_local_host", "invalid_host"].includes(cause.message)) {
        setError(t("请先启动当前电脑上的主机，并确认正在为这台主机添加设备。"));
        return;
      }
      const tailscaleReason = method === "tailscale" ? parseDesktopHostTailscaleError(cause) : undefined;
      if (tailscaleReason) {
        setErrorReason(tailscaleReason);
        setError(t("未能建立 Tailscale 连接。请确认电脑已安装并连接 Tailscale，然后重试。"));
        return;
      }
      let conflictEntry: { reason: HostRouteSelfCheckEntry["reason"]; port?: number } | undefined;
      const parsedReason = parseDesktopHostTlsConflict(cause);
      if (parsedReason) conflictEntry = { reason: parsedReason };
      // Also query the Host's bounded self-check when available so we recover
      // the exact port number (and still classify conflicts through older native shells).
      if (connection?.state.status === "online" && connection.state.hostRouteSelfCheckAvailable) {
        try {
          const check = hostRouteSelfCheckViewSchema.parse(await connection.http(HOST_ROUTE_SELF_CHECK_PATH, { signal: timeoutSignal(4000) }));
          if (current !== operation.current) return;
          if (check.hostPublicKey === hubKey) {
            const expectedName = method === "tailscale" ? "Tailscale" : "Direct";
            const matched = check.results.find(item => item.conflict && item.name === expectedName);
            if (matched) conflictEntry = matched;
          }
        } catch { /* fallback to native reason or generic message */ }
      }
      if (conflictEntry) {
        const recoverable = purpose === "pairing" && method === "tailscale" && isPortConflict(conflictEntry.reason);
        setPortConflict(recoverable);
        setError(routeSelfCheckConflictMessage(conflictEntry, recoverable));
      } else {
        setError(method === "tailscale"
          ? t("未能建立 Tailscale 连接。请确认电脑已安装并连接 Tailscale，然后重试。")
          : t("未能建立局域网连接。请确认电脑已连接 Wi-Fi 或有线网络，然后重试。"));
      }
    } finally { if (current === operation.current) { preparing.current = false; setBusy(false); } }
  }

  // Watch the Bots' own turn counts and ask the host again only once they are
  // quiet: every such question briefly holds new messages back.
  const retry = useRef(prepare); retry.current = prepare;
  useEffect(() => {
    if (!waiting) return;
    let stopped = false, timer: ReturnType<typeof setTimeout> | undefined;
    const check = async () => {
      const bots = await workingBotCount(connection);
      if (stopped) return;
      if (bots) setBlocked(old => old && old.bots === bots ? old : { bots, needsAnswer: !!old?.needsAnswer });
      else await retry.current();
      if (!stopped) timer = setTimeout(() => void check(), bots ? IDLE_CHECK_MS : IDLE_RETRY_MS);
    };
    timer = setTimeout(() => void check(), IDLE_CHECK_MS);
    return () => { stopped = true; clearTimeout(timer); };
  }, [waiting, connection]);

  function chooseMethod(value: "network" | "tailscale") {
    if (operationBusy || disabled || value === method) return;
    pendingTailscaleAddress.current = undefined;
    setMethod(value); setPortConflict(false); setPublicationFailed(false); setManualTailscale(false); setRoutes([]); setCandidates([]); setWindowsFirewall(undefined); setRouteConflicts([]);
    setSelected(-1); setUnavailableRouteCount(0); setPublishedRoute(""); setError(""); setErrorReason(undefined);
  }

  function chooseRoute(index: number) {
    if (busy || publishingRoute || disabled || !Number.isInteger(index) || !routes[index] || index === selected) return;
    setError(""); setErrorReason(undefined); setPublicationFailed(false); setSelected(index); setPublishedRoute("");
    savePreferredPairingAddress(hubKey, routes[index]!.url);
  }

  return {
    method,
    chooseMethod,
    routes,
    candidates,
    windowsFirewall,
    routeConflicts,
    portConflict,
    selected,
    setSelected: chooseRoute,
    unavailableRouteCount,
    publishedRoute,
    publicationFailed,
    manualTailscale,
    busy,
    publishingRoute,
    operationBusy,
    error,
    errorReason,
    prepare,
    blocked,
    waiting,
    /** Open the connection by itself as soon as the running work is done. */
    waitForIdle: () => { if (blocked) setWaiting(true); },
    /** Leave everything as it is. */
    keepRunning: () => { pendingTailscaleAddress.current = undefined; setBlocked(undefined); setWaiting(false); },
  };
}
