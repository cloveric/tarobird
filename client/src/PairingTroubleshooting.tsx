import { useState, useSyncExternalStore, type ReactNode } from "react";
import { ClipboardPaste, Copy, ImagePlus, ScanLine, Settings } from "lucide-react";
import type { Route } from "../../src/client-protocol/routes.js";
import { classifyRouteKind } from "./route-diagnostics.js";
import { pairingReport, type PairingLog } from "./pairing-log.js";
import { nativePlatform } from "./native.js";
import { usesPinnedTransport } from "./transport.js";
import { t, useLocale } from "./i18n.js";

export type ImportMode = "scan" | "text" | "image";

/** Likely reasons first, each with what to do about it. Only reasons that fit
 * the routes being tried are listed; nothing here claims to have checked one. */
export function PairingTroubleshooting({ routes, log, retry, lastMode, busy, children }: {
  routes: readonly Pick<Route, "name" | "url">[]; log: PairingLog;
  /** Import again, starting with the way used last. */
  retry?: (mode: ImportMode) => void; lastMode?: ImportMode; busy?: boolean;
  /** Follows the point about a changed address. */
  children?: ReactNode;
}) {
  useLocale();
  const platform = nativePlatform(), kinds = new Set(routes.map(route => route.name === "VPS" || route.name === "Cloudflare" ? "relay" : classifyRouteKind(route)));
  const lan = kinds.has("lan"), tailnet = kinds.has("tailscale");
  const [settingsFailed, setSettingsFailed] = useState(false);
  const openSettings = () => { void import("./notification-system-settings.js").then(module => module.openSystemAppSettings()).catch(() => setSettingsFailed(true)); };
  const reasons = [
    ...(lan ? [{ title: t("两台设备在同一个网络吗？"), text: t("访客 Wi-Fi、酒店和公司网络常会把设备隔开。可以改用手机热点、Tailscale 或中转线路。") }] : []),
    ...(lan && platform === "ios" ? [{ title: t("允许「本地网络」了吗？"), text: settingsFailed ? t("无法打开系统设置，请手动前往：设置 → TaroBird → 本地网络。") : t("在系统设置的 TaroBird 页面确认「本地网络」已打开。iOS 不让 App 查询它，这里看不到当前状态。"),
      action: <button type="button" className="secondary" onClick={openSettings}><Settings size={15} aria-hidden="true"/>{t("前往系统设置")}</button> }] : []),
    ...(tailnet ? [{ title: t("两台设备都开着 Tailscale 吗？"), text: t("要登录同一个 Tailscale 网络，并允许互相访问。") }] : []),
    ...(lan || tailnet ? [{ title: t("主机是 Windows 电脑吗？"), text: t("网络设成「公用」，或防火墙拦住了端口，都会连不上。在那台电脑打开「添加设备」，按上面的提示处理。") }] : []),
    { title: t("主机醒着吗，换过网络吗？"), text: t("唤醒那台电脑，确认 TaroBird 正在运行。离开时让电脑保持唤醒，才能从外面连上。") },
  ];
  const ways = [
    { mode: "scan" as const, icon: ScanLine, again: t("再扫一次"), other: t("改用扫码") },
    { mode: "text" as const, icon: ClipboardPaste, again: t("再粘贴一次"), other: t("改用粘贴连接信息") },
    { mode: "image" as const, icon: ImagePlus, again: t("重新选择图片"), other: "" },
  ];
  const last = ways.find(way => way.mode === lastMode) ?? ways[1]!, other = ways[last.mode === "text" ? 0 : 1]!;
  return <div className="pairing-troubleshooting">
    <ol>{reasons.map((reason, index) => <li key={reason.title}><span aria-hidden="true">{index + 1}</span><div><strong>{reason.title}</strong><p>{reason.text}</p>{"action" in reason && reason.action}</div></li>)}</ol>
    {children}
    {retry && <div className="pairing-retry">
      <button type="button" className="secondary" disabled={busy} onClick={() => retry(last.mode)}><last.icon size={16} aria-hidden="true"/>{last.again}</button>
      <button type="button" className="secondary" disabled={busy} onClick={() => retry(other.mode)}><other.icon size={16} aria-hidden="true"/>{other.other}</button>
    </div>}
    <PairingLogView log={log}/>
  </div>;
}

function PairingLogView({ log }: { log: PairingLog }) {
  const lines = useSyncExternalStore(log.subscribe, log.read);
  const [copied, setCopied] = useState<"" | "ok" | "failed">("");
  const report = pairingReport(lines, nativePlatform(), usesPinnedTransport());
  const copy = async () => { try { await navigator.clipboard.writeText(report); setCopied("ok"); } catch { setCopied("failed"); } };
  if (!lines.length) return null;
  return <details className="pairing-options pairing-log"><summary>{t("连接记录")}</summary>
    <pre tabIndex={0} aria-label={t("连接记录")}>{report}</pre>
    <p className="muted">{t("只有时间、线路类型、版本和诊断码，不含地址、连接码、配对码、密钥或证书。")}</p>
    <button type="button" className="secondary" onClick={() => void copy()}><Copy size={15} aria-hidden="true"/>{t("复制连接记录")}</button>
    <small role="status">{copied === "ok" ? t("已复制") : copied === "failed" ? t("无法写入剪贴板，请手动选择上面的文字。") : ""}</small>
  </details>;
}
