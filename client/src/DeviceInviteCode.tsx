import { useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { Globe, Monitor, RefreshCw, Smartphone } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import { HOST_ROUTES_PATH, HOST_ROUTE_FIREWALL_PATH, HOST_ROUTE_SELF_CHECK_PATH, hostRouteSelfCheckViewSchema, hostRoutesViewSchema, type HostRouteSelfCheckEntry } from "../../src/client-protocol/host-routes.js";
import { isLoopbackOrUnspecified } from "../../src/client-protocol/loopback-address.js";
import { selectPairingInviteRoutes, windowsFirewallStatusSchema, type NetworkCandidateMeta, type WindowsFirewallStatus } from "../../src/client-protocol/network-candidates.js";
import { isDirectRoute, isEdgeTlsRoute, isRelayRoute, legacyV1Routes, MAX_VPS_ROUTES } from "../../src/client-protocol/routes.js";
import type { HubConnection } from "./connection.js";
import type { Route } from "./storage.js";
import { anySignal, timeoutSignal } from "./abort-signals.js";
import { DesktopHostInvite } from "./DesktopHostInvite.js";
import { ConnectionInviteCode } from "./ConnectionInviteCode.js";
import { WindowsFirewallNotice } from "./WindowsFirewallNotice.js";
import { classifyRouteKind } from "./route-diagnostics.js";
import { describeNetworkCandidate, routeHostname, savePreferredPairingAddress } from "./network-address-label.js";
import { nativePlatform } from "./native.js";
import { connectionPairingPayload } from "./pairing-link.js";
import { isPortConflict, routeSelfCheckCautionMessage, routeSelfCheckConflictMessage } from "./route-self-check.js";
import { isBrowserTrustedRoute, isWebBrowser } from "./web-browser.js";
import { usePairingColumns } from "./pairing-columns.js";
import { t, useLocale } from "./i18n.js";
import "./device-invite.css";

type InviteTarget = "phone" | "computer" | "browser";

/** Displaying an invite only reads existing routes. Opening a listener remains
 * an explicit action in DesktopHostInvite; never restart a host to show a QR. */
export function DeviceInviteCode({ connection, localHost, computerInvite, busyChange, claimed, waiting, identity }: { connection: HubConnection; localHost: boolean; computerInvite?: boolean; busyChange?: (busy: boolean) => void; claimed?: (inviteId: string) => void; waiting?: (waiting: boolean) => void; /** Shown after the other folded details. */ identity?: ReactNode }) {
  useLocale();
  const state = useSyncExternalStore(notify => connection.subscribe(notify), () => connection.state);
  const key = connection.identity.hubPublicKey!;
  const available = state.status === "online" && state.user?.role === "owner" && !!state.hostRoutesAvailable;
  const selfCheckAvailable = available && !!state.hostRouteSelfCheckAvailable;
  const [read, setRead] = useState<{ key: string; routes: Route[]; failed?: boolean; unavailable?: boolean; unavailableNames?: Route["name"][]; selectionRequired?: boolean }>();
  const [selfCheck, setSelfCheck] = useState<{ key: string; token: number; results?: HostRouteSelfCheckEntry[]; failed?: boolean }>();
  const [preparing, setPreparing] = useState(false);
  useEffect(() => { busyChange?.(preparing); return () => busyChange?.(false); }, [preparing, busyChange]);
  const [repairKey, setRepairKey] = useState<string>();
  useEffect(() => { setRepairKey(undefined); }, [key, localHost]);
  const repairing = repairKey === key && localHost;
  const [prepared, setPrepared] = useState<{ key: string; changedPort?: boolean; route: Route; allRoutes: Route[]; candidates: NetworkCandidateMeta[]; windowsFirewall?: WindowsFirewallStatus; unavailableRouteCount?: number; routeConflicts?: HostRouteSelfCheckEntry[]; manualTailscale?: boolean }>();
  const [retry, setRetry] = useState(0), [configure, setConfigure] = useState(false), [selected, setSelected] = useState("");
  const requestPortChange = localHost && available ? () => {
    setConfigure(false); setRepairKey(key);
  } : undefined;
  // Apps up to 1.6.0 read only a v1 code (one direct address) and call any
  // other code damaged, so several candidates are the owner's explicit choice.
  const [multiAddress, setMultiAddress] = useState(false);
  const [target, setTarget] = useState<InviteTarget>(computerInvite ? "computer" : "phone"), targetMode = target === "browser" ? "browser" : "app";
  const wide = usePairingColumns(), [linkSlot, setLinkSlot] = useState<HTMLElement | null>(null);
  const [reading, setReading] = useState(false);
  useEffect(() => {
    setRead(previous => previous?.key === key && !previous.failed ? previous : undefined);
    setPrepared(previous => previous?.key === key ? previous : undefined);
    if (!available) return;
    const abort = new AbortController();
    setReading(true);
    void connection.http(HOST_ROUTES_PATH, { signal: anySignal([abort.signal, timeoutSignal(8000)]) }).then(raw => {
      const view = hostRoutesViewSchema.parse(raw);
      if (view.hostPublicKey !== key) throw new Error("invite_host_mismatch");
      const unavailableNames: Route["name"][] = [];
      if (view.notices.includes("lan_not_listening")) unavailableNames.push("Direct");
      if (view.notices.includes("tailscale_not_listening")) unavailableNames.push("Tailscale");
      if (!abort.signal.aborted) setRead({ key, routes: view.routes.map(entry => entry.route), unavailable: unavailableNames.length > 0, unavailableNames, selectionRequired: view.notices.includes("lan_selection_required") });
    }).catch(() => { if (!abort.signal.aborted) setRead({ key, routes: [], failed: true }); }).finally(() => { if (!abort.signal.aborted) setReading(false); });
    return () => abort.abort();
  }, [connection, key, available, retry]);
  const loading = available && read?.key !== key;
  const failed = available && read?.key === key && read.failed;
  const saved = read?.key === key ? [...read.routes, ...connection.identity.routes.filter(route => isRelayRoute(route) && !read.routes.some(other => other.url === route.url))] : available ? [] : connection.identity.routes;
  const preparedRoutes = prepared?.key === key ? prepared.allRoutes : [];
  const source = prepared?.key === key
    ? [prepared.route, ...preparedRoutes.filter(route => route.url !== prepared.route.url), ...saved.filter(route => route.url !== prepared.route.url && !preparedRoutes.some(item => item.url === route.url))]
    : saved;
  const routes = source.filter(route => {
    try {
      const url = new URL(route.url);
      // A late route snapshot may still contain the old shared listener.
      if (prepared?.key === key && prepared.changedPort && isDirectRoute(route)
        && classifyRouteKind(route) !== "public" && url.port !== new URL(prepared.route.url).port) return false;
      return url.protocol === "https:" && !isLoopbackOrUnspecified(url.hostname);
    } catch { return false; }
  });
  const directs = routes.filter(isDirectRoute);
  const hasCheckableDirect = directs.length > 0;
  useEffect(() => {
    if (!selfCheckAvailable || read?.key !== key || read.failed || !hasCheckableDirect) {
      setSelfCheck(undefined);
      return;
    }
    const token = retry;
    setSelfCheck(previous => previous?.key === key && previous.token === token ? previous : undefined);
    const abort = new AbortController();
    void connection.http(HOST_ROUTE_SELF_CHECK_PATH, { signal: anySignal([abort.signal, timeoutSignal(6000)]) }).then(raw => {
      const view = hostRouteSelfCheckViewSchema.parse(raw);
      if (view.hostPublicKey !== key) throw new Error("invite_host_mismatch");
      if (!abort.signal.aborted) setSelfCheck({ key, token, results: view.results });
    }).catch(() => { if (!abort.signal.aborted) setSelfCheck({ key, token, failed: true }); });
    return () => abort.abort();
  }, [connection, key, selfCheckAvailable, read?.key, read?.failed, hasCheckableDirect, retry]);
  // Whether Windows lets a phone reach this computer. Only its own host can
  // tell, and only by reading: changing a rule stays with the owner.
  const firewallAvailable = available && localHost && nativePlatform() === "windows" && directs.some(route => route.name === "Direct");
  const [firewall, setFirewall] = useState<{ key: string; status: WindowsFirewallStatus }>();
  useEffect(() => {
    if (!firewallAvailable) { setFirewall(undefined); return; }
    const abort = new AbortController();
    void connection.http(HOST_ROUTE_FIREWALL_PATH, { signal: anySignal([abort.signal, timeoutSignal(15_000)]) }).then(raw => {
      const status = windowsFirewallStatusSchema.parse(raw);
      if (!abort.signal.aborted) setFirewall({ key, status });
    }).catch(() => undefined); // A host without this check shows no hint.
    return () => abort.abort();
  }, [connection, key, firewallAvailable, retry]);
  const selfCheckResults = selfCheck?.key === key && selfCheck.token === retry ? selfCheck.results : undefined;
  const conflictedUrls = new Set([
    ...(selfCheckResults?.filter(item => item.conflict).map(item => item.url) ?? []),
    ...(prepared?.key === key ? (prepared.routeConflicts ?? []).map(item => item.url) : []),
  ]);
  // Keep QR v1's bounded relay list, preserving the connection in use first.
  // Keep LAN/Tailscale/VPS invites free of Cloudflare routes so v1.6.0 Apps can
  // still decode them: a Cloudflare route gets its own v1 code, never a v2 code,
  // and a browser link of its own.
  const allRelays = routes.filter(isRelayRoute).sort((a, b) => Number(b.url === state.route?.url) - Number(a.url === state.route?.url));
  const relays = legacyV1Routes(allRelays).slice(0, MAX_VPS_ROUTES);
  const cfRelays = allRelays.filter(isEdgeTlsRoute).slice(0, MAX_VPS_ROUTES);
  const isLoopbackHost = (url: string) => {
    try { return ["127.0.0.1", "localhost", "[::1]"].includes(new URL(url).hostname); }
    catch { return false; }
  };
  const choices = [...directs, ...(relays.length ? [relays[0]!] : []), ...(cfRelays.length ? [cfRelays[0]!] : [])];
  const localLoopback = connection.identity.routes.find(route =>
    isDirectRoute(route)
    && isLoopbackHost(route.url)
    && isBrowserTrustedRoute(route)
    && (localHost || (isWebBrowser() && state.route?.url === route.url)),
  );
  const browserChoices = [...choices, ...(localLoopback && !choices.some(r => r.url === localLoopback.url) ? [localLoopback] : [])];
  const activeChoices = targetMode === "browser" ? browserChoices : choices;
  const candidateByUrl = new Map((prepared?.key === key ? prepared.candidates : []).map(item => [item.url, item]));
  const usable = activeChoices.filter(route =>
    (localLoopback && route.url === localLoopback.url)
    || (prepared?.key === key && (route.url === prepared.route.url || preparedRoutes.some(item => item.url === route.url)))
    || !(read?.key === key && read.unavailableNames?.includes(route.name)),
  );
  const defaults = usable.length ? usable : activeChoices;
  const preferredBrowser = defaults.find(isBrowserTrustedRoute);
  const chosen = activeChoices.find(route => route.url === selected) ?? (targetMode === "browser" ? preferredBrowser : undefined) ?? defaults.find(route => route.url === state.route?.url) ?? (localHost ? defaults.find(route => route.name === "Direct") : undefined) ?? defaults.find(route => route.name === "Tailscale") ?? defaults[0];
  const chosenIsLoopback = !!chosen && !!localLoopback && chosen.url === localLoopback.url;
  const chosenNeedsSelfCheck = targetMode === "app" && !!chosen && isDirectRoute(chosen) && !chosenIsLoopback && !(prepared?.key === key && prepared.route.url === chosen.url);
  const selfCheckPending = selfCheckAvailable && chosenNeedsSelfCheck && !(selfCheck?.key === key && selfCheck.token === retry);
  const chosenSelfCheck = chosen && targetMode === "app" ? selfCheckResults?.find(item => item.url === chosen.url) : undefined;
  const chosenBlockedByTlsConflict = !!chosenSelfCheck?.conflict;
  const canChangePort = !!requestPortChange && chosen?.name === "Tailscale" && chosenSelfCheck?.name === "Tailscale"
    && chosenBlockedByTlsConflict && isPortConflict(chosenSelfCheck.reason);
  const chosenCaution = chosenSelfCheck && !chosenSelfCheck.ok && !chosenSelfCheck.conflict ? routeSelfCheckCautionMessage(chosenSelfCheck) : undefined;
  const browserTrusted = chosen ? isBrowserTrustedRoute(chosen) : false;
  const trustedRelays = relays.filter(isBrowserTrustedRoute);
  const inviteDirects = chosen ? directs.filter(route => route.url === chosen.url || !conflictedUrls.has(route.url)) : directs;
  const title = (route: Route) => {
    if (isLoopbackHost(route.url)) return t("本机浏览器");
    if (route.name === "VPS") return t("VPS 中转");
    if (route.name === "Cloudflare") return "Cloudflare Tunnel";
    const kind = classifyRouteKind(route);
    return kind === "tailscale" ? t("Tailscale") : kind === "lan" ? t("同一局域网") : t("主机直连");
  };
  const optionLabel = (route: Route) => {
    if (isRelayRoute(route) || isLoopbackHost(route.url)) return title(route);
    if (route.name === "Direct" && classifyRouteKind(route) === "public") return [title(route), routeHostname(route.url)].join(" · ");
    const candidate = candidateByUrl.get(route.url);
    if (candidate) return describeNetworkCandidate(route, candidate);
    if (route.name === "Tailscale") return describeNetworkCandidate(route);
    return activeChoices.filter(other => other.name === route.name && !isLoopbackHost(other.url)).length > 1 ? describeNetworkCandidate(route) : title(route);
  };
  // A browser link names the one address the browser will open, plus VPS relays
  // it can trust; a Cloudflare link names only itself. Only an App code can carry
  // several direct candidates.
  const inviteRoutes = chosen
    ? targetMode === "browser"
      ? isEdgeTlsRoute(chosen) ? [chosen] : [chosen, ...trustedRelays.filter(route => route.url !== chosen.url)]
      : isEdgeTlsRoute(chosen)
        ? cfRelays
        : chosen.name === "VPS"
          ? relays
          : selectPairingInviteRoutes(inviteDirects, relays, {
              primaryUrl: chosen.url,
              candidates: prepared?.key === key ? prepared.candidates : undefined,
              version: multiAddress ? 2 : 1,
            })
    : [];
  const directInviteCount = inviteRoutes.filter(isDirectRoute).length;
  const canOfferMultiAddress = targetMode === "app" && !!chosen && !chosenBlockedByTlsConflict && !selfCheckPending && isDirectRoute(chosen) && selectPairingInviteRoutes(inviteDirects, relays, {
    primaryUrl: chosen.url,
    candidates: prepared?.key === key ? prepared.candidates : undefined,
    version: 2,
  }).filter(isDirectRoute).length > 1;
  const handleReady = (route: Route, unavailableRouteCount?: number, allRoutes?: Route[], candidates?: NetworkCandidateMeta[], windowsFirewall?: WindowsFirewallStatus, routeConflicts?: HostRouteSelfCheckEntry[], manualTailscale?: boolean) => {
    if (repairing) {
      setRead(undefined); setSelfCheck(undefined); setMultiAddress(false); setRepairKey(undefined);
      invitation.current = undefined;
    }
    setPrepared({ key, changedPort: repairing, route, allRoutes: allRoutes?.length ? allRoutes : [route], candidates: candidates ?? [], windowsFirewall, unavailableRouteCount, routeConflicts: routeConflicts?.length ? routeConflicts : undefined, manualTailscale });
    setSelected(route.url);
    setConfigure(false);
    setRetry(value => value + 1);
  };
  const loopbackBrowser = targetMode === "browser" && chosenIsLoopback;
  const untrustedBrowser = targetMode === "browser" && !browserTrusted;
  const showCode = !!chosen && !loading && !failed && !untrustedBrowser && !selfCheckPending && !chosenBlockedByTlsConflict;
  // One invitation serves every address, target and re-read on this page. Once
  // shown it stays mounted and is only hidden, because unmounting revokes it.
  const invitation = useRef<{ key: string; payload: ReturnType<typeof connectionPairingPayload> }>(undefined);
  if (showCode) invitation.current = { key, payload: connectionPairingPayload(key, inviteRoutes, connection.identity.deployment, chosen.url, { version: multiAddress && targetMode === "app" ? 2 : 1 }) };
  const kept = invitation.current?.key === key ? invitation.current.payload : undefined;
  if (configure || repairing) return <div className={repairing ? "device-invite device-invite-repair" : "device-invite"}>
    <button type="button" disabled={preparing} onClick={() => {
      if (repairing) {
        setRepairKey(undefined); setPrepared(undefined); setRead(undefined); invitation.current = undefined;
      }
      setConfigure(false); setRetry(value => value + 1);
    }}>{t("返回连接二维码")}</button>
    {repairing && !available && <p role="status" className="settings-note">{t("正在等待本机重新连接并共享线路…")}</p>}
    <DesktopHostInvite key={repairing ? "repair" : "configure"} compact connection={connection} hubKey={key}
      changePort={repairing} disabled={repairing && !available} requestPortChange={repairing ? undefined : requestPortChange} busyChange={setPreparing} onReady={handleReady}/>
  </div>;
  // Reads what the host offers now. It starts nothing: an address that is not
  // listening yet still goes through "set up another connection".
  const reread = () => { setPrepared(undefined); setRetry(value => value + 1); };
  // The host's own report stays visible, next to the network choice it concerns.
  const unavailableWarning = !prepared && read?.key === key && read.unavailable && <p role="alert" className="settings-warning">{t("主机报告本地线路当前不可用。请检查网络后重新生成，或选择其他可用连接方式。")}</p>;
  const columns = wide && (!!chosen || loading || !!failed);
  const steps = target === "computer" ? [
    t("在新电脑上选「我已有一台使用 TaroBird 的电脑」。已开始使用？打开「设备与网络 → 添加电脑 → 我有连接信息」。"),
    t("在新电脑点「粘贴连接信息」或扫码，然后点「配对此设备」。"),
    t("对方提交后，这里会自动进入下一步，输入那台电脑上的 8 位配对码。"),
  ] : target === "browser" ? [
    loopbackBrowser ? t("复制链接，在这台电脑的浏览器中打开。") : t("复制链接，在目标浏览器中打开；手机也可以用系统相机扫码。"),
    t("在打开的页面点「配对此设备」。"),
    t("对方提交后，这里会自动进入下一步，输入浏览器上的 8 位配对码。"),
  ] : [
    t("在手机或平板上打开 TaroBird，点「扫描连接二维码」。"),
    t("对准二维码，再在手机上点「下一步：配对此设备」。"),
    t("对方提交后，这里会自动进入下一步，输入手机上的 8 位配对码。"),
  ];
  const targets = [
    { id: "phone" as const, label: t("手机或平板"), icon: Smartphone },
    { id: "computer" as const, label: t("另一台电脑"), icon: Monitor },
    { id: "browser" as const, label: t("浏览器"), icon: Globe },
  ];
  const note = !chosen || !showCode ? undefined : targetMode === "browser"
    ? loopbackBrowser ? t("复制上方一次性链接并在这台电脑的浏览器中打开（仅限本机访问，无法用手机扫码），再在已配对设备核对 8 位配对码确认。浏览器会出现在设备列表中，可随时吊销。") : t("用桌面或手机浏览器打开一次性链接（或直接用系统相机扫码），再在已配对设备核对 8 位配对码确认。浏览器会出现在设备列表中，可随时吊销。")
    : isDirectRoute(chosen) && classifyRouteKind(chosen) === "tailscale" ? t("新设备和主机都需开启 Tailscale，并允许互相访问。")
      : chosen.name === "Cloudflare" ? t("新设备联网即可通过你自建的 Cloudflare Tunnel 连接主机。")
        : chosen.name === "VPS" ? t("新设备联网即可通过已配置的中转连接主机。")
          : classifyRouteKind(chosen) === "lan" ? t("新设备与主机需连接同一 Wi-Fi 或局域网。")
            : t("请确认新设备可以访问这台主机的 HTTPS 地址。");
  const multiOption = canOfferMultiAddress && <label className="pairing-qr-compat"><input type="checkbox" checked={multiAddress} onChange={(e) => setMultiAddress(e.target.checked)}/><span>{t("加入多个候选地址（仅适用于高于 1.6.0 的 App）")}</span></label>;
  const otherWays = localHost && chosen && !loading && !failed && !canChangePort;
  return <section className="device-invite" data-columns={columns || undefined} aria-label={t("连接二维码")}>
    <div className="device-invite-setup">
      <div className="device-invite-mode" role="group" aria-label={t("新设备类型")}>
        {targets.map(({ id, label, icon: Icon }) => <button key={id} type="button" aria-pressed={target === id} onClick={() => setTarget(id)}><Icon size={15} aria-hidden="true"/>{label}</button>)}
      </div>
      {columns ? <ol className="device-invite-guide">{steps.map((step, index) => <li key={index}><span aria-hidden="true">{index + 1}</span>{step}</li>)}</ol> : <p className="pairing-instruction">{steps[0]}</p>}
      {state.status !== "online" && <p role="status" className="settings-warning">{t("当前主机离线。这里显示的是已保存的连接信息；请先恢复连接，再确认新设备。")}</p>}
      {!prepared && read?.key === key && read.selectionRequired && <p role="status" className="settings-note">{t("这台主机有多个局域网地址。请在主机电脑选择新设备所在的网络，再生成连接二维码。")}</p>}
      {chosen && !loading && !failed && <div className="device-invite-route"><div className="device-invite-route-row">{activeChoices.length > 1 ? <label>{targetMode === "browser" ? t("浏览器通过哪条线路访问？") : t("新设备通过什么网络连接？")}<select value={chosen.url} onChange={event => { setSelected(event.target.value); if (targetMode === "app" && event.target.value !== relays[0]?.url && event.target.value !== cfRelays[0]?.url) savePreferredPairingAddress(key, event.target.value); }}>{activeChoices.map(route => <option key={route.url} value={route.url}>{optionLabel(route)}</option>)}</select></label> : <p><small>{t("连接线路")}</small><strong>{title(chosen)}</strong></p>}
        {available && <button type="button" className="secondary device-invite-reread" aria-label={t("重新读取线路")} title={t("重新读取线路")} disabled={reading || preparing} onClick={reread}><RefreshCw size={16} className={reading ? "spin" : undefined} aria-hidden="true"/></button>}</div>{unavailableWarning}</div>}
    </div>
    <div className="device-invite-stage">
      {loading ? <p role="status">{t("正在读取可用的连接二维码…")}</p> : failed ? <div role="alert"><p>{t("未能读取主机的连接信息，请重试。现有连接不会改变。")}</p><button type="button" onClick={() => setRetry(value => value + 1)}>{t("重试")}</button></div> : !chosen ? <>
        {unavailableWarning}
        <p className="settings-note">{localHost ? t("首次设置：选择连接方式并生成二维码。") : t("此主机尚未提供可分享的连接地址。请在主机电脑打开「添加设备」，生成连接二维码。")}</p>
        {localHost && <DesktopHostInvite compact requestPortChange={requestPortChange} connection={connection} hubKey={key} busyChange={setPreparing} onReady={handleReady}/>}
      </> : untrustedBrowser ? <div role="status" className="settings-warning device-invite-browser-cert">
        <p>{chosen.name === "Tailscale" ? t("这条 Tailscale 线路使用主机自签名证书（或私有 IP），浏览器不会信任它。请勿绕过浏览器的证书安全警告。") : chosen.name === "VPS" ? t("这条中转线路使用私有证书或非公网受信任地址，浏览器不会信任它。请勿绕过浏览器的证书安全警告。") : t("这条直连线路使用主机自签名证书，浏览器不会信任它。请勿绕过浏览器的证书安全警告。")}</p>
        <p>{localLoopback ? t("要从其他设备的浏览器打开，请切换到具备受信任 HTTPS 证书的线路（如 VPS 中转、Cloudflare Tunnel、Tailscale HTTPS），或在本机直接选择「本机浏览器」。") : t("要从浏览器打开，请切换到具备受信任 HTTPS 证书的线路（如 VPS 中转、Cloudflare Tunnel 或 Tailscale HTTPS 域名），或使用原生 TaroBird App。")}</p>
      </div> : selfCheckPending ? <><div className="pair-qr-placeholder" aria-hidden="true"><BusyMark size={34}/></div><p role="status">{t("正在检查主机线路证书…")}</p></> : chosenBlockedByTlsConflict && chosenSelfCheck ? <div role="alert" className="settings-warning device-invite-tls-warning">
        <p>{routeSelfCheckConflictMessage(chosenSelfCheck, canChangePort)}</p>
        <div className="device-invite-tls-actions">
          {canChangePort && <button type="button" className="primary" onClick={requestPortChange}>{t("更换端口并重新生成二维码")}</button>}
          <button type="button" onClick={() => setRetry(value => value + 1)}>{t("重新检查")}</button>
          {localHost && <button type="button" className={canChangePort ? undefined : "primary"} onClick={() => setConfigure(true)}>{t("设置其他连接方式")}</button>}
        </div>
      </div> : null}
      {kept && <ConnectionInviteCode key="invitation" hidden={!showCode} connection={connection} claimed={claimed} waiting={waiting} linkSlot={columns ? linkSlot : undefined} browserUrl={targetMode === "browser" ? chosen?.url : undefined} hideQr={loopbackBrowser} payload={kept}/>}
    </div>
    <div className="device-invite-rest">
      {columns && <div ref={setLinkSlot} className="pair-link-slot"/>}
      {showCode && targetMode === "app" && prepared?.key === key && prepared.manualTailscale && chosen?.url === prepared.route.url && <p role="status" className="settings-note tailscale-manual-ready-note">{t("已确认本机入口就绪；手机能否连上，还取决于代理是否允许接入，请用手机扫码确认。")}</p>}
      {showCode && chosenCaution && <p role="status" className="settings-note">{chosenCaution}</p>}
      {showCode && directInviteCount > 1 && <p className="settings-note pairing-multi-note" role="status">{t("二维码已包含 {0} 个可用候选地址{1}，新设备会同时尝试并选择最快的一条。", directInviteCount, relays.length ? t("和备用中转") : "")}</p>}
      {!columns && multiOption}
      {chosen?.name === "Direct" && <WindowsFirewallNotice status={firewall?.key === key ? firewall.status : prepared?.key === key ? prepared.windowsFirewall : undefined} hasFallback={relays.length > 0 || directs.some(route => route.name === "Tailscale")}/>}
      {note && <p className="settings-note device-invite-note">{note}{targetMode === "app" && !columns && <> {t("扫码后仍需核对 8 位配对码并确认，才会授权新设备。")}</>}</p>}
      {prepared?.key === key && chosen && (chosen.url === prepared.route.url || preparedRoutes.some(item => item.url === chosen.url)) && prepared.routeConflicts?.filter(conflict => !(chosenBlockedByTlsConflict && chosenSelfCheck?.url === conflict.url)).map(conflict => {
        const recover = requestPortChange && targetMode === "app" && conflict.name === "Tailscale" && isPortConflict(conflict.reason);
        return <div key={conflict.url} role="alert" className="settings-warning">
          {routeSelfCheckConflictMessage(conflict, recover)}
          {recover && <button type="button" onClick={requestPortChange}>{t("更换端口并重新生成二维码")}</button>}
        </div>;
      })}
      {prepared?.key === key && chosen?.url === prepared.route.url && (prepared.unavailableRouteCount ?? 0) > 0 && <p role="status" className="settings-note">{t("{0} 个地址暂未就绪，已显示可用地址。", prepared.unavailableRouteCount)}</p>}
      <div className="device-invite-folds">
        {(otherWays || columns && multiOption) && <details className="device-invite-options"><summary>{t("其他连接方式")}</summary>{columns && multiOption}{otherWays && <><p>{t("已有线路不适用时，可在这里配置局域网或 Tailscale。")}</p><button type="button" onClick={() => setConfigure(true)}>{t("设置其他连接方式")}</button></>}</details>}
        {identity}
      </div>
    </div>
  </section>;
}
