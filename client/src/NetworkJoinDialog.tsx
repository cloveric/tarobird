import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { Check, Link, Monitor, ShieldCheck } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import type { NetworkDevice, NetworkHost, NetworkManifest } from "../../src/client-protocol/private-network.js";
import type { HubConnection } from "./connection.js";
import { CreationDialog } from "./CreationDialog.js";
import { DesktopHostInvite } from "./DesktopHostInvite.js";
import { HostAddressSyncHelp } from "./HostAddressSyncHelp.js";
import { HostBusyDialog } from "./HostBusyDialog.js";
import { deviceDisplayName } from "./device-presentation.js";
import { describeNetworkCandidate } from "./network-address-label.js";
import { reviewedNetworkHash, type NetworkJoinAttempt } from "./network-join.js";
import { claimNetworkJoin } from "./own-network.js";
import { platformName, PlatformIcon } from "./SettingsParts.js";
import { routeSelfCheckConflictMessage } from "./route-self-check.js";
import type { NetworkReviewChanges } from "./network-review-changes.js";
import type { Route } from "./storage.js";
import { TailscaleAddressField } from "./TailscaleAddressField.js";
import { useDesktopHostAccess } from "./useDesktopHostAccess.js";
import { WindowsFirewallNotice, windowsFirewallNeedsAttention } from "./WindowsFirewallNotice.js";
import { t } from "./i18n.js";
import "./network-join-choice.css";

export type JoinHost = { publicKey: string; name: string; routes: Route[]; manageable: boolean; connection?: HubConnection };

/** The network and its members as they are once this join is complete. A device
 * has one binding per host; the signed member id says which belong together. */
export function joinReviewMembers(manifest: NetworkManifest, sourceKey: string, ownDevice: (device: NetworkDevice) => boolean): { hosts: NetworkHost[]; devices: NetworkDevice[] } {
  const own = new Set(manifest.devices.filter(ownDevice).map(device => device.memberId)), devices = new Map<string, NetworkDevice>();
  for (const device of manifest.devices) if (!device.revoked && !own.has(device.memberId) && !devices.has(device.memberId)) devices.set(device.memberId, device);
  return { hosts: manifest.hosts.filter(host => !host.revoked && host.publicKey !== sourceKey), devices: [...devices.values()] };
}

export function NetworkJoinDialog({ attempt, network, source, authority, localHostKey, pairedWith, chooseAfterPair, hostNote, ownDevice, fingerprint, leavesOwnNetwork, recoveryLead, recoveryBlocker, authorityNotice, consent, setConsent, busy, preparing, error, changes, setPreparing, close, decline, cancel, openRoutes, confirm }: {
  attempt: NetworkJoinAttempt;
  network?: NetworkManifest;
  source: JoinHost;
  authority?: JoinHost;
  localHostKey: string;
  /** Opened right after this computer was paired with that host. */
  pairedWith?: string;
  /** A fresh desktop pairing can finish with a connection instead of joining. */
  chooseAfterPair?: boolean;
  hostNote: (host: NetworkHost) => string;
  /** This App's own device entries, wherever it is paired. */
  ownDevice: (device: NetworkDevice) => boolean;
  fingerprint: (publicKey: string) => string;
  leavesOwnNetwork: boolean;
  recoveryLead?: ReactNode;
  recoveryBlocker: string;
  authorityNotice: string;
  consent: boolean;
  setConsent: (value: boolean) => void;
  busy: boolean;
  preparing: boolean;
  error: string;
  /** The confirmed list is out of date: what is different now. */
  changes?: NetworkReviewChanges;
  setPreparing: (value: boolean) => void;
  close: () => void;
  /** 「暂不加入」: nothing was requested yet, and nothing should offer it again. */
  decline: () => void;
  /** Withdraws the request that is already open on the host. */
  cancel: () => void;
  openRoutes: (publicKey: string) => void;
  /** `recheck`: time has passed since the review, so read the members again
   * before anything is requested. */
  confirm: (recheck?: boolean) => Promise<void>;
}) {
  const hintId = useId();
  const hosts = [source, authority].filter((host): host is JoinHost => !!host);
  const local = hosts.find(host => host.publicKey === localHostKey);
  // Kept for the whole dialog, so its findings (an unfinished address choice, a
  // firewall notice) do not disappear the moment the route is shared.
  const access = useDesktopHostAccess({ hubKey: local?.publicKey ?? "", connection: local?.connection, purpose: "network", disabled: busy || !local, busyChange: setPreparing });
  const locked = busy || preparing, isLocal = source.publicKey === localHostKey;
  const next = hosts.find(host => !host.routes.length), ready = !!authority && !next;
  const prepareHere = !!next && next === local;
  // Only this computer's own connection is missing: one confirmation covers
  // opening it and joining. Opening the other host's would change the very
  // member list under review, so that case keeps its two steps.
  const [opening, setOpening] = useState(false);
  const afterPair = !!(chooseAfterPair && pairedWith && isLocal && !attempt.recover);
  // Keep any pending request, changed review or route setup in the detailed flow.
  const canChoose = afterPair && !attempt.proposal && !attempt.membership && !changes && !error
    && !recoveryBlocker && !access.routes.length && !access.error;
  const [choosing, setChoosing] = useState(canChoose);
  const choiceLocked = locked || opening || access.operationBusy || !!access.blocked;
  const returnToChoice = () => { setConsent(false); setChoosing(true); };
  const oneStep = prepareHere && (opening || isLocal && !attempt.recover && !attempt.proposal && source.manageable && !!authority?.routes.length && authority.manageable);
  const claim = useRef<{ release: () => void } | undefined>(undefined);
  const releaseClaim = () => { claim.current?.release(); claim.current = undefined; };
  useEffect(() => releaseClaim, []);
  const stopOpening = () => { setOpening(false); releaseClaim(); };
  function connectAndJoin() {
    releaseClaim();
    // Held from the consent on: nothing may give this host a network of its own
    // while it restarts.
    const held = claimNetworkJoin(source.publicKey); claim.current = held;
    setOpening(true); void access.prepare("ask", held.ready);
  }
  const manifest = attempt.reviewedManifest ?? (network && reviewedNetworkHash(network) === attempt.seenManifestHash ? network : undefined);
  const networkName = network?.name ?? manifest?.name ?? t("我的网络");
  const members = manifest && joinReviewMembers(manifest, source.publicKey, device => isLocal && ownDevice(device));
  const duplicated = new Set(members ? [...members.hosts.map(host => host.name), source.name].filter((name, index, all) => all.indexOf(name) !== index) : []);
  const newTag = (id: string) => changes?.added.has(id) && <span className="network-joining-tag">{t("新增")}</span>;
  const hostCount = (members?.hosts.length ?? 0) + 1;
  const title = attempt.recover ? t("恢复加入网络") : isLocal ? t("将这台电脑加入同一网络") : t("将「{0}」加入同一网络", source.name);
  const chooseAddress = access.routes.length > 0 && access.selected < 0;
  // Goes on by itself only while nothing needs a look: an address to choose, a
  // warning or a failure leaves the rest to 「确认加入」.
  const needsLook = chooseAddress || access.publicationFailed || !access.routes.length && !!access.error || access.routeConflicts.length > 0
    || access.method === "network" && windowsFirewallNeedsAttention(access.windowsFirewall);
  const connected = ready && source.manageable && !!authority?.manageable && !!access.publishedRoute;
  useEffect(() => {
    if (!opening || access.busy || access.blocked || busy) return;
    if (needsLook || !consent || recoveryBlocker) { stopOpening(); return; }
    if (!connected) return;
    setOpening(false); void confirm(true).finally(releaseClaim);
  }, [opening, access.busy, access.blocked, busy, needsLook, consent, recoveryBlocker, connected]);
  // The button that asks for the choice stays in view; the choice itself may not.
  const prepareArea = useRef<HTMLDivElement>(null);
  useEffect(() => { if (chooseAddress) prepareArea.current?.scrollIntoView({ block: "center" }); }, [chooseAddress]);
  const methodName = (value: "network" | "tailscale") => value === "network" ? t("同一 Wi-Fi") : t("Tailscale 异地连接");

  if (choosing && canChoose) {
    return <CreationDialog mobilePage title={t("已连接「{0}」", pairedWith)} close={close} closeLabel={t("返回设备与网络")} back showHost={false} busy={choiceLocked} className="network-subpage network-join-dialog">
      <div className="network-join-choices">
        <button type="button" aria-labelledby={`${hintId}-connect`} aria-describedby={`${hintId}-connect-detail`} disabled={choiceLocked} onClick={decline}>
          <strong id={`${hintId}-connect`}>{t("仅连接")}</strong>
          <span id={`${hintId}-connect-detail`}>{t("在这台电脑使用「{0}」的 Bot，本机只向原有授权设备开放。", pairedWith)}</span>
        </button>
        <button type="button" aria-labelledby={`${hintId}-join`} aria-describedby={`${hintId}-join-detail`} disabled={choiceLocked} onClick={() => setChoosing(false)}>
          <strong id={`${hintId}-join`}>{t("加入网络")}</strong>
          <span id={`${hintId}-join-detail`}>{t("双方已授权的手机和电脑都可访问网络内的主机。")}</span>
        </button>
      </div>
    </CreationDialog>;
  }

  const prepareBox = local && <div ref={prepareArea} className="network-join-prepare">
    <div className="network-join-method" role="group" aria-label={t("选择连接方式")}>{(["network", "tailscale"] as const).map(value =>
      <button key={value} type="button" aria-pressed={access.method === value} disabled={locked} onClick={() => access.chooseMethod(value)}>{methodName(value)}</button>)}</div>
    <p>{access.method === "network" ? t("电脑和手机在同一 Wi-Fi 或局域网时用这一项。") : t("各设备先安装并连接 Tailscale，加入同一个 Tailscale 网络。不在同一处也能用。")}</p>
    <TailscaleAddressField access={access} disabled={locked}/>
    <p>{t("开启的是加密连接，仍然只有已授权的设备能访问。")}</p>
    {(access.routes.length > 1 || chooseAddress) && <label className="pairing-adapter-select">{access.method === "tailscale" ? t("选择 Tailscale 地址") : t("选择电脑所在网络")}
      <select disabled={locked} value={access.selected} onChange={event => access.setSelected(Number(event.target.value))}>
        {access.selected < 0 && <option value={-1} disabled>{t("请选择连接地址")}</option>}
        {access.routes.map((route, index) => { const candidate = access.candidates.find(item => item.url === route.url); return <option key={route.url} value={index}>{describeNetworkCandidate(route, candidate, { recommended: access.routes.length > 1 && access.candidates.find(item => !item.demoted && !item.virtualBridge)?.url === route.url })}</option>; })}
      </select></label>}
    {chooseAddress && <p role="status">{access.candidates.length ? t("仅检测到虚拟网桥或代理地址，请手动选择与另一台设备在同一网络的地址。") : t("检测到多个地址，请选择与另一台设备在同一网络的地址。")}</p>}
    {access.unavailableRouteCount > 0 && <p role="status">{t("{0} 个地址暂未就绪，已显示可用地址。", access.unavailableRouteCount)}</p>}
  </div>;

  return <CreationDialog mobilePage title={title} close={close} closeLabel={t("返回设备与网络")} back showHost={false} busy={locked} className="network-subpage network-join-dialog">
    {pairedWith && !afterPair && <ol className="network-join-steps" aria-label={t("加入进度")}>{[t("准备本机"), t("已有设备确认"), t("加入网络")].map((label, index) =>
      <li key={label} data-state={index < 2 ? "done" : "current"} aria-current={index === 2 ? "step" : undefined}><span className="network-join-step-mark" aria-hidden="true">{index < 2 ? <Check size={12}/> : index + 1}</span>{label}</li>)}</ol>}
    {attempt.recover ? recoveryLead : <p className="network-join-intro">{afterPair
      ? t("请确认下面都是你自己的设备。新设置的电脑默认开启「全网 Bot 互通」，可在「Bot 消息授权」中关闭。")
      : t("请确认下面都是你自己的设备。各台电脑彼此平等，数据各自留在本地；加入后，两边的已授权手机和电脑都能访问网络内的主机。新设置的电脑默认开启「全网 Bot 互通」，可随时在「Bot 消息授权」中关闭。")}</p>}
    {leavesOwnNetwork && <p className="network-note network-caution">{t("「{0}」现在单独在自己的网络里，加入后会离开它。Bot、对话和文件不受影响。", source.name)}</p>}

    {members && <section className="network-review-members" aria-label={t("网络成员")}>
      <header><h3>{t("网络「{0}」", networkName)}</h3><span>{members.devices.length ? t("加入后 {0} 台主机 · {1} 个已授权设备", hostCount, members.devices.length) : t("加入后 {0} 台主机", hostCount)}</span></header>
      <ul>
        {members.hosts.map(host => <li key={host.publicKey}><span className="network-member-icon"><Monitor size={18} aria-hidden="true"/></span><span><strong>{host.name}{newTag(host.publicKey)}</strong><small>{[t("主机"), host.state === "pending" ? t("待完成加入") : hostNote(host), duplicated.has(host.name) ? fingerprint(host.publicKey) : ""].filter(Boolean).join(" · ")}</small></span></li>)}
        {members.devices.map(device => <li key={device.memberId}><span className="network-member-icon"><PlatformIcon platform={device.platform}/></span><span><strong>{deviceDisplayName(device)}{newTag(device.memberId)}</strong><small>{[platformName(device.platform), ownDevice(device) ? t("此设备") : ["macos", "windows", "linux"].includes(device.platform) ? t("已授权的电脑 App") : t("已授权的设备")].join(" · ")}</small></span></li>)}
        <li data-joining="true"><span className="network-member-icon"><Monitor size={18} aria-hidden="true"/></span><span><strong>{isLocal ? t("{0}（这台电脑）", source.name) : source.name}<span className="network-joining-tag">{t("即将加入")}</span></strong><small>{[t("Bot、对话和文件都留在原处"), duplicated.has(source.name) ? fingerprint(source.publicKey) : ""].filter(Boolean).join(" · ")}</small></span></li>
      </ul>
      <p>{isLocal ? t("网络内已有的手机会自动发现这台电脑；本机旧手机需点一次确认。") : t("网络内已有的手机会自动发现它；它原来的手机需点一次确认。")}</p>
    </section>}

    <details className="network-join-tech"><summary>{t("查看技术详情")}</summary><dl>
      <div><dt>{t("成员登记主机")}</dt><dd>{authority?.name ?? manifest?.hosts.find(host => host.publicKey === attempt.authorityKey)?.name ?? t("未连接")}<small>{t("只负责登记成员和同步授权。日常对话不经过它，设备直接连接各台主机。")}</small></dd></div>
      {[...(members?.hosts ?? []), source].map(host => <div key={host.publicKey}><dt>{host.name}</dt><dd>{fingerprint(host.publicKey)}</dd></div>)}
      <div><dt>{t("成员清单指纹")}</dt><dd>{attempt.seenManifestHash.slice(0, 16)}</dd></div>
    </dl></details>

    <section className="network-join-routes" aria-label={t("连接线路")}>
      <header><h3>{t("连接线路")}</h3><HostAddressSyncHelp/></header>
      {hosts.map(host => <div className="network-join-route" key={host.publicKey}>
        <div className="network-join-route-head"><strong>{host.name}</strong>{host === local && <span className="network-tag" data-kind="local">{t("本机")}</span>}<span className="network-route-state" data-ready={!!host.routes.length}>{host.routes.length ? <><Check size={13} aria-hidden="true"/>{t("已共享 {0} 条线路", host.routes.length)}</> : t("尚未共享线路")}</span>
          <button type="button" className="network-text-button" disabled={locked} onClick={() => openRoutes(host.publicKey)}>{t("检查或同步地址")}</button></div>
        {host === local && (host.routes.length
          ? <details><summary>{t("更换本机连接方式")}</summary><DesktopHostInvite hubKey={host.publicKey} connection={host.connection} purpose="network" disabled={busy} busyChange={setPreparing}/></details>
          : prepareBox)}
        {host === local && <>
          {access.routes.length > 0 && access.method === "network" && <WindowsFirewallNotice status={access.windowsFirewall} hasFallback={host.routes.some(route => route.name === "VPS")}/>}
          {access.routeConflicts.map(conflict => <p key={conflict.url} className="settings-warning" role="alert">{routeSelfCheckConflictMessage(conflict)}</p>)}
        </>}
      </div>)}
      <p className="network-note">{t("两台电脑之间要能互相连上。共享只是把地址告诉网络成员，不检测是否连通。")}</p>
    </section>

    <footer className="network-join-tray">
      {!authority ? <p role="status">{t("尚未连接负责登记成员的主机。请检查它是否在线，并刷新网络；已有授权会自动恢复。若从未连接过它，请先通过「连接另一台主机」完成配对。")}</p> : !authority.manageable && authorityNotice ? <p role="status">{authorityNotice}</p> : null}
      {!ready && <p id={hintId} role="status">{oneStep ? t("确认后会先开启本机连接线路（{0}），再加入。会短暂重启本机服务，不会重启电脑；若有 Bot 正在工作，会先让你选择。", methodName(access.method))
        : prepareHere ? t("还差一步：先准备本机连接线路（{0}），再确认加入。会短暂重启本机服务，不会重启电脑；若有 Bot 正在工作，会先让你选择。", methodName(access.method)) : next ? t("还差一步：请先准备或共享「{0}」的连接线路。", next.name) : t("还差一步：请先准备或共享上方缺少的连接线路。")}</p>}
      {attempt.membership && <p role="status">{t("已保存加入批准，但主机之间的连接确认尚未完成。请检查两台主机共享的线路，再重试；无需重新配对。")}</p>}
      {recoveryBlocker && <p role="alert" className="error-text">{recoveryBlocker}</p>}
      <label className="network-consent"><input type="checkbox" checked={consent} disabled={busy || (oneStep ? preparing || chooseAddress : !ready) || !!recoveryBlocker} aria-describedby={!ready ? hintId : undefined} onChange={event => setConsent(event.target.checked)}/><span>{attempt.recover ? t("确认由协调主机允许并让「{0}」恢复加入此网络，主机上的 Bot 和数据保留原位", source.name)
        : isLocal ? t("我已核对上方设备列表，同意将这台电脑加入同一网络（两边的已授权手机和电脑都能访问网络内的主机）") : t("我已核对上方设备列表，同意将「{0}」加入同一网络（两边的已授权手机和电脑都能访问网络内的主机）", source.name)}</span></label>
      {access.error && <p role="alert" className="error-text">{access.error}</p>}
      {changes ? <div role="alert" className="error-text network-review-changes"><div>
        <p>{changes.lines.length ? t("网络成员已变化，请核对后重新确认加入：") : t("网络的登记信息刚刚更新，主机和设备没有变化。请重新确认加入。")}</p>
        {!!changes.lines.length && <ul>{changes.lines.slice(0, 4).map(line => <li key={line}>{line}</li>)}{changes.lines.length > 4 && <li>{t("另有 {0} 项变化，请查看上方列表", changes.lines.length - 4)}</li>}</ul>}
      </div></div> : error && error !== recoveryBlocker && <p role="alert" className="error-text">{error}</p>}
      <div className="network-join-actions">
        {attempt.proposal ? <button type="button" disabled={locked || !source.manageable} onClick={cancel}>{t("取消这次加入")}</button>
          : canChoose ? <button type="button" disabled={choiceLocked} onClick={returnToChoice}>{t("返回选择")}</button>
          : <button type="button" disabled={locked} onClick={decline}>{pairedWith ? t("暂不加入（仅连接 {0}）", pairedWith) : t("暂不加入")}</button>}
        {oneStep && !chooseAddress ? <button type="button" className="primary" disabled={locked || !consent || !!recoveryBlocker} aria-describedby={hintId} onClick={connectAndJoin}>{access.operationBusy ? <BusyMark size={16}/> : <ShieldCheck size={16} aria-hidden="true"/>}<span>{access.operationBusy ? t("正在开启连接…") : t("开启连接并加入")}</span></button>
          : prepareHere ? <button type="button" className="primary" disabled={locked || chooseAddress} aria-describedby={hintId} onClick={() => void access.prepare()}>{access.operationBusy ? <BusyMark size={16}/> : <Link size={16} aria-hidden="true"/>}<span>{access.operationBusy ? t("正在准备连接…") : chooseAddress ? t("请先选择上方的连接地址") : access.routes.length ? t("重新准备线路") : t("准备本机连接线路")}</span></button>
          : next ? <button type="button" className="primary" disabled={locked || !next.manageable} aria-describedby={hintId} onClick={() => openRoutes(next.publicKey)}><Link size={16} aria-hidden="true"/><span>{t("准备「{0}」的连接线路", next.name)}</span></button>
          : <button type="button" className="primary" disabled={locked || !consent || !source.manageable || !authority?.manageable || !ready || !!recoveryBlocker} onClick={() => void confirm()}><ShieldCheck size={16} aria-hidden="true"/><span>{busy ? t("正在加入…") : attempt.proposal ? t("重试加入") : attempt.recover ? t("确认恢复加入") : t("确认加入（共 {0} 台主机）", hostCount)}</span></button>}
      </div>
    </footer>
    <HostBusyDialog access={access} joining={opening} cancelled={stopOpening}/>
  </CreationDialog>;
}
