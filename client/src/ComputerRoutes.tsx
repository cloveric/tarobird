import { useEffect, useLayoutEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import { AlarmClock, ChevronRight, Cloud, Network, Server, Wifi } from "lucide-react";
import { cloudflareViewSchema, HOST_CLOUDFLARE_PATH } from "../../src/client-protocol/cloudflare.js";
import type { HubConnection } from "./connection.js";
import { DeploymentGuide } from "./DeploymentGuide.js";
import { ExplanationList } from "./ExplanationList.js";
import { addressUnconfirmed, HostRoutesStatus, useHostRoutesView } from "./HostRoutesStatus.js";
import { HostWakeSettings } from "./HostWakeSettings.js";
import { hostWakeSupported, loadHostWakeMetadata } from "./host-wake.js";
import { LocalCloudflareSettings } from "./LocalCloudflareSettings.js";
import { LocalConnectionSettings } from "./LocalConnectionSettings.js";
import { LocalRelaySettings } from "./LocalRelaySettings.js";
import { RepairHostRoute } from "./RepairHostRoute.js";
import { DirectRouteFields, privateLanRoute, RelaySetupNote, VpsRouteFields } from "./RouteFields.js";
import { savedRouteAccess } from "./route-access.js";
import { routeDiagnosisMessage } from "./route-diagnostics.js";
import { savedRouteState, unanchoredPrivateDirect, useRoutesDraft } from "./routes-draft.js";
import { runtimeHostId } from "./runtime-host-id.js";
import type { Route } from "./storage.js";
import { useDesktopLocalHost } from "./useDesktopLocalHost.js";
import { t, useLocale } from "./i18n.js";
import "./connection-panel.css";

/** One settings page inside a computer. The first four are ways to reach it. */
export type ComputerRouteKind = "lan" | "tailscale" | "server" | "cloudflare" | "wake";
/** `localHost` was confirmed by the desktop App, not guessed from an address. */
export type ComputerRouteTarget = { kind: ComputerRouteKind; localHost: boolean; relayBot?: string };

const KINDS = ["lan", "tailscale", "server", "cloudflare"] as const;
const ROUTE_NAME = { lan: "Direct", tailscale: "Tailscale", server: "VPS", cloudflare: "Cloudflare" } as const;
const ICON = { lan: Wifi, tailscale: Network, server: Server, cloudflare: Cloud, wake: AlarmClock } as const;

const useConnectionState = (connection: HubConnection) => useSyncExternalStore(notify => connection.subscribe(notify), () => connection.state);
const address = (url: string) => { try { return new URL(url).host; } catch { return url; } };

export function computerRouteTitle(kind: ComputerRouteKind, routes: readonly Route[] = []): string {
  switch (kind) {
    // A direct address can also be a public or loopback one.
    case "lan": { const direct = routes.filter(route => route.name === "Direct"); return direct.length && !direct.some(privateLanRoute) ? t("主机直连") : t("局域网"); }
    case "tailscale": return "Tailscale";
    case "server": return t("自己的服务器");
    case "cloudflare": return t("Cloudflare 隧道");
    case "wake": return t("发送时唤醒主机");
  }
}

type Value = { text: string; tone?: "ok" | "warn" | "bad" };
function RouteRow({ kind, title, detail, value, disabled, open }: { kind: ComputerRouteKind; title: string; detail?: string; value?: Value; disabled?: boolean; open: () => void }) {
  const Icon = ICON[kind];
  return <button type="button" className="network-option" data-route-kind={kind} disabled={disabled} onClick={open}>
    <Icon size={18} aria-hidden="true"/><span><strong>{title}</strong>{detail && <small>{detail}</small>}</span>
    {value && (value.tone ? <span className="network-member-status" data-tone={value.tone}><i aria-hidden="true"/>{value.text}</span> : <span className="network-page-value">{value.text}</span>)}
    <ChevronRight size={15} aria-hidden="true"/>
  </button>;
}

/** How other devices reach this computer: the host's own entries. */
function LocalRows({ connection, refresh, disabled, open }: { connection: HubConnection; refresh: number; disabled: boolean; open: (kind: ComputerRouteKind) => void }) {
  const state = useConnectionState(connection), view = useHostRoutesView(connection, refresh);
  const cloudflareReadable = state.status === "online" && state.cloudflareRoutesAvailable === true && state.user?.role === "owner";
  const [cloudflare, setCloudflare] = useState<Value>();
  useEffect(() => {
    if (!cloudflareReadable) { setCloudflare(undefined); return; }
    const controller = new AbortController();
    void connection.http(HOST_CLOUDFLARE_PATH, { signal: controller.signal }).then(raw => {
      const value = cloudflareViewSchema.parse(raw);
      if (!controller.signal.aborted) setCloudflare(value.running ? { text: t("运行中"), tone: "ok" } : { text: value.origins.length ? t("已设置") : t("去设置") });
    }).catch(() => undefined);
    return () => controller.abort();
  }, [connection, cloudflareReadable, refresh]);
  const listener = (mode: "lan" | "tailscale"): Value | undefined => {
    if (!view) return undefined;
    if (!view.local[mode].enabled) return { text: t("去设置") };
    if (!view.local[mode].listening) return { text: t("等待网络连接"), tone: "warn" };
    return addressUnconfirmed(view, mode) ? { text: t("地址需确认"), tone: "warn" } : { text: t("已就绪"), tone: "ok" };
  };
  const servers = state.network?.host.publicKey === connection.identity.hubPublicKey ? state.network!.host.routes.filter(route => route.name === "VPS").length : undefined;
  const value = { lan: listener("lan"), tailscale: listener("tailscale"), server: servers === undefined ? undefined : { text: servers ? t("已设置") : t("去设置") }, cloudflare };
  const detail = { lan: t("同一个 Wi-Fi 下可用"), tailscale: t("外出也能用"), server: servers ? t("外出也能用 · 需要一台云服务器") : t("用自己的云服务器搭建 TaroBird Relay"), cloudflare: t("外出也能用 · 国内延迟较高") };
  return <>{KINDS.map(kind => <RouteRow key={kind} kind={kind} title={computerRouteTitle(kind)} detail={detail[kind]} value={value[kind]} disabled={disabled} open={() => open(kind)}/>)}</>;
}

/** How this device reaches another computer: the addresses saved here. */
function SavedRows({ connection, disabled, busyChange, open }: { connection: HubConnection; disabled: boolean; busyChange: (busy: boolean) => void; open: (kind: ComputerRouteKind) => void }) {
  const state = useConnectionState(connection), routes = connection.identity.routes;
  return <>{KINDS.map(kind => {
    const saved = routes.filter(route => route.name === ROUTE_NAME[kind]), states = saved.map(route => savedRouteState(state, route));
    const current = states.find(value => value?.tone === "current"), best = states.find(value => value?.tone === "ok") ?? states.find(Boolean);
    const value: Value | undefined = !saved.length ? { text: t("添加") } : current ? { text: t("正在使用"), tone: "ok" } : best ? { text: best.label, tone: best.tone as Value["tone"] } : undefined;
    return <RouteRow key={kind} kind={kind} title={computerRouteTitle(kind, routes)} detail={saved.length > 1 ? t("{0} 个地址", saved.length) : saved[0] && [saved[0].label, address(saved[0].url)].filter(Boolean).join(" · ")} value={value} disabled={disabled} open={() => open(kind)}/>;
  })}
  <RepairHostRoute connection={connection} online={state.status === "online"} busyChange={busyChange} row/></>;
}

function RemoteAccessHelp({ disabled, open }: { disabled: boolean; open: (kind: ComputerRouteKind) => void }) {
  return <details className="settings-help network-lan-help">
    <summary>{t("仅局域网 · 如何配置远程连接？")}</summary>
    <p>{t("此设备只保存了这台电脑的局域网地址。同一 TaroBird 网络里的其他主机不会自动中转。外出时，可用 Tailscale 或添加已有的中转地址。")}</p>
    <div className="network-actions">
      <button type="button" className="network-secondary" disabled={disabled} onClick={() => open("tailscale")}>Tailscale</button>
      <button type="button" className="network-secondary" disabled={disabled} onClick={() => open("server")}>{t("VPS 中转")}</button>
      <button type="button" className="network-text-button" onClick={event => {
        const panel = event.currentTarget.closest("details");
        if (panel) { panel.open = false; panel.querySelector("summary")?.focus(); }
      }}>{t("暂不需要")}</button>
    </div>
  </details>;
}

/** The connection part of a computer's details. `refresh` changes when a page
 * opened from here closes, so the rows show what was just saved there. `known`
 * is the reason the page already gives, which is not repeated here. */
export function ComputerRoutes({ connection, known, refresh, disabled, open, busyChange, relayShortcut }: { connection: HubConnection; relayShortcut?: string; known?: string; refresh: number; disabled: boolean; open: (target: ComputerRouteTarget) => void; busyChange: (busy: boolean) => void }) {
  useLocale();
  const state = useConnectionState(connection), online = state.status === "online";
  const local = useDesktopLocalHost(connection.identity.hubPublicKey), hostView = useHostRoutesView(connection, refresh);
  useEffect(() => {
    if (relayShortcut && local.localHost && !disabled) open({ kind: "server", localHost: local.localHost, relayBot: relayShortcut });
  }, [relayShortcut, local.localHost, disabled, open]);
  const openKind = (kind: ComputerRouteKind) => open({ kind, localHost: local.localHost });
  const problem = online ? "" : state.routeDiagnosis ? routeDiagnosisMessage(state.routeDiagnosis) : state.error ?? "";
  const switched = online && !local.localHost && state.routeSelection
    && (state.routeSelection.reason === "quality" ? t("已在空闲时切换：这条线路近期持续响应更快。") : state.routeSelection.reason === "failover" ? t("原连接中断，已通过另一条线路恢复。") : "");
  return <section className="network-detail-section computer-routes" aria-label={local.localHost ? t("其他设备怎么连到这台电脑") : t("连接线路")}>
    {!online && !connection.isReadOnly && <div className="connection-checks" role="region" aria-label={t("连不上时先检查")}>
      <strong>{state.status === "connecting" ? t("正在连接…") : t("连不上时先检查这几项（无需退出网络）：")}</strong>
      {problem && problem !== known && <p role="status">{problem}</p>}
      {!local.localHost && <ul>
        <li>{t("确认目标电脑已开机，且 TaroBird 主机正在运行。")}</li>
        <li>{t("检查当前网络能否访问已保存的地址。外出时可用 Tailscale、可达的 HTTPS 直连地址或中转线路。")}</li>
        <li>{t("看下面每条线路的状态，点开可以核对地址。")}</li>
      </ul>}
      <button type="button" className="network-secondary" disabled={state.status === "connecting"} onClick={() => connection.resume(true)}>{t("重新连接")}</button>
    </div>}
    <h4>{local.localHost ? t("其他设备怎么连到这台电脑") : t("连接线路")}{!local.localHost && local.resolved && <small>{t("自动选择更快的一条")}</small>}</h4>
    {local.resolved && !local.localHost && !connection.isReadOnly && !connection.identity.pendingPairing
      && savedRouteAccess(connection.identity.routes, connection.identity.deployment, online ? state.route : undefined) === "lan-only"
      && <RemoteAccessHelp disabled={disabled} open={openKind}/>}
    {!local.resolved ? <p className="network-note" role="status">{t("正在确认本机身份，暂不修改连接线路。")}{local.failed && <button type="button" className="network-text-button" onClick={local.retry}>{t("重试")}</button>}</p>
      : <div className="network-detail-card">
        {local.localHost ? <LocalRows connection={connection} refresh={refresh} disabled={disabled} open={openKind}/> : <SavedRows connection={connection} disabled={disabled} busyChange={busyChange} open={openKind}/>}
      </div>}
    {switched && <p className="network-note" role="status">{switched}</p>}
    {local.resolved && !local.localHost && <div className="computer-routes-help">
      <HostRoutesStatus connection={connection} view={hostView}/>
      <details className="settings-help"><summary>{t("线路如何切换")}</summary><ExplanationList items={[
        { label: t("自动选择"), description: t("同时检查多条线路，结合近期稳定性和响应速度选择；消息只通过当前线路发送。") },
        { label: t("稳定切换"), description: t("更快的线路持续稳定后，在空闲时切换；发送消息、保存设置或传输文件时不会主动切换。") },
        { label: t("往返延迟"), description: t("显示的是当前已建立连接下到主机的实时心跳往返耗时，不含首次建连与加密握手时间。") },
      ]}/><p className="muted">{t("连接状态不代表 Tailscale 内部的直连或中继方式。所有线路都需要主机在线，并通过 TaroBird 身份验证。")}</p></details>
    </div>}
  </section>;
}

/** Only phones and desktop Apps can wake a sleeping computer. */
export function ComputerWakeRow({ connection, refresh, disabled, open }: { connection: HubConnection; refresh: number; disabled: boolean; open: (target: ComputerRouteTarget) => void }) {
  useLocale();
  const local = useDesktopLocalHost(connection.identity.hubPublicKey), key = connection.identity.hubPublicKey;
  const shown = hostWakeSupported() && local.resolved && !local.localHost && !!key;
  const [configured, setConfigured] = useState<boolean>();
  useEffect(() => {
    if (!shown) return;
    let active = true;
    void (async () => loadHostWakeMetadata(runtimeHostId(key)))().then(value => { if (active) setConfigured(!!value?.configured); }).catch(() => { if (active) setConfigured(undefined); });
    return () => { active = false; };
  }, [shown, key, refresh]);
  return shown ? <RouteRow kind="wake" title={computerRouteTitle("wake")} detail={t("主机睡眠时，发消息先唤醒它")} value={configured === undefined ? undefined : { text: configured ? t("已设置") : t("去设置") }} disabled={disabled} open={() => open({ kind: "wake", localHost: false })}/> : null;
}

/** The saved addresses of one kind. The form is open at once: there is nothing
 * else to do here, and nothing is saved before 保存线路. */
function SavedRoutePage({ connection, kind, dirtyChange, busyChange }: { connection: HubConnection; kind: (typeof KINDS)[number]; dirtyChange: (dirty: boolean) => void; busyChange: (busy: boolean) => void }) {
  const state = useConnectionState(connection), draft = useRoutesDraft(connection);
  const name = ROUTE_NAME[kind], relay = name === "VPS" || name === "Cloudflare";
  const [repairBusy, setRepairBusy] = useState(false);
  const saved = JSON.stringify(connection.identity.routes), reset = draft.reset;
  // A first address starts with its empty row; that alone is no change.
  const empty = relay && !draft.relays.some(route => route.name === name);
  const relays = empty ? [...draft.relays, { name, url: "" } as Route] : draft.relays;
  // Nothing typed yet: follow routes changed elsewhere, such as by a scan.
  useEffect(() => { if (!draft.dirty) reset(); }, [saved]);
  useLayoutEffect(() => { dirtyChange(draft.dirty); }, [draft.dirty, dirtyChange]);
  useLayoutEffect(() => { busyChange(draft.busy || repairBusy); }, [draft.busy, repairBusy, busyChange]);
  const states = connection.identity.routes.filter(route => route.name === name).map(route => ({ route, state: savedRouteState(state, route) })).filter(item => item.state);
  return <>
    {!relay && <div className="network-detail-card computer-route-repair"><RepairHostRoute connection={connection} online={state.status === "online"} busyChange={setRepairBusy} row/></div>}
    {kind === "server" && <p className="settings-note">{t("如果 Bot 运行在可通过公网 HTTPS 访问的 VPS 上，返回主机详情，点「{0}」填写直连地址即可，无需中转。", computerRouteTitle("lan", connection.identity.routes))}</p>}
    <form noValidate className="routes-editor" onSubmit={event => { event.preventDefault(); draft.save(); }}>
      {name === "Direct" || name === "Tailscale"
        ? <DirectRouteFields routes={draft.direct} change={draft.changeDirect} disabled={draft.busy} name={name}/>
        : <VpsRouteFields routes={relays} change={draft.changeRelays} current={state.status === "online" ? state.route?.url : undefined} health={state.routeHealth} disabled={draft.busy} only={name}/>}
      {!relay && states.length > 0 && <ul className="computer-route-states">{states.map(({ route, state: value }) => <li key={route.url}><code>{address(route.url)}</code><small className="route-state" data-tone={value!.tone}>{value!.label}</small></li>)}</ul>}
      {!relay && draft.dirty && unanchoredPrivateDirect(draft.direct.filter(route => route.name === name), connection.identity.routes) && <p className="settings-warning">{t("手动填写的局域网或 Tailscale IP 不会携带主机的私有 TLS 证书，保存后原生 App 会提示「主机证书不受信任」。建议点「取消」，改用上方的「扫码更新地址」，扫描主机「添加设备」中对应网络的二维码。")}</p>}
      {draft.error && <p role="alert" className="error-text">{draft.error}</p>}
      <div className="route-save-bar"><span>{draft.dirty ? t("有未保存的修改") : t("尚未修改")}</span><button type="button" disabled={draft.busy || !draft.dirty} onClick={() => { draft.reset(); draft.setStatus(""); }}>{t("取消")}</button><button className="primary" type="submit" disabled={draft.busy || !draft.dirty}>{draft.busy ? t("正在保存…") : t("保存线路")}</button></div>
    </form>
    {draft.status && <p role="status" className="settings-feedback">{draft.status}</p>}
    {kind === "server" && <div className="computer-routes-help"><RelaySetupNote/><DeploymentGuide/></div>}
  </>;
}

/** The page behind one row. It reports unsaved changes and running work, so
 * neither going back nor closing settings drops them silently. */
export function ComputerRoutePage({ connection, target, dirtyChange, busyChange, openRelayDraft }: { connection: HubConnection; openRelayDraft?: (id: string) => void; target: ComputerRouteTarget; dirtyChange: (dirty: boolean) => void; busyChange: (busy: boolean) => void }): ReactNode {
  useLocale();
  useLayoutEffect(() => () => { dirtyChange(false); busyChange(false); }, [dirtyChange, busyChange]);
  const { kind, localHost } = target;
  if (kind === "wake") return connection.identity.hubPublicKey ? <HostWakeSettings hubPublicKey={connection.identity.hubPublicKey} dirtyChange={dirtyChange} busyChange={busyChange}/> : null;
  if (!localHost) return <SavedRoutePage connection={connection} kind={kind} dirtyChange={dirtyChange} busyChange={busyChange}/>;
  if (kind === "server") return <LocalRelaySettings connection={connection} initialBot={target.relayBot} openDraft={openRelayDraft} dirtyChange={dirtyChange} busyChange={busyChange}/>;
  if (kind === "cloudflare") return <LocalCloudflareSettings connection={connection} dirtyChange={dirtyChange} busyChange={busyChange}/>;
  return <LocalConnectionSettings connection={connection} busyChange={busyChange} method={kind === "tailscale" ? "tailscale" : "network"}/>;
}
