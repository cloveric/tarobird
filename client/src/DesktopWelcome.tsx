import { defaultDeviceName } from "./device-presentation.js";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { invoke } from "./desktop-bridge.js";
import { ArrowLeft, ArrowRight, CircleCheck, Globe, LoaderCircle, ShieldCheck } from "lucide-react";
import { BrandMark } from "./BrandScenes.js";
import { CloudAccountEntry } from "./CloudMembershipSettings.js";
import type { PairingProps } from "./HostApp.js";
import { createIdentity } from "./identity.js";
import { cache, type Identity } from "./storage.js";
import { deleteNativeIdentity, nativePlatform } from "./native.js";
import { setLocale, t, useLocale } from "./i18n.js";
import { detectClis } from "./cli-setup.js";
import type { HubConnection } from "./connection.js";
import { NEW_BOT_ENGINE_LABELS } from "./new-bot-hints.js";
import type { Locale } from "./system-locale.js";
import { linuxSecretServiceMessage } from "./connection-verification.js";
import { wireDevicePlatform } from "../../src/client-protocol/device-platform.js";
import { hostNameSchema } from "../../src/client-protocol/host-profile.js";
import { startupAttempt } from "./startup-diagnostics.js";
import { localControllerMessage, localHostStartIssueMessage } from "./local-controller-message.js";
import type { DesktopStartIssue } from "../../src/client-protocol/desktop-runtime.js";
import type { LocalControllerIssue } from "./local-controller.js";
import "./desktop-welcome.css";

export type DesktopHostStatus = { available: boolean; running: boolean; url?: string; publicKey?: string; hostName?: string; directoryState?: string; startIssue?: DesktopStartIssue };
const LANGUAGES: Record<Locale, string> = { zh: "中文", en: "English", ja: "日本語" };

/** What this computer already has. A CLI is named only once the running host has
 * actually found it; finding it says nothing about being signed in. */
function LocalService({ running, connection }: { running: boolean; connection?: HubConnection }) {
  const locale = useLocale();
  const online = useSyncExternalStore(useCallback((listener: () => void) => connection?.subscribe(listener) ?? (() => undefined), [connection]),
    () => connection?.state.status === "online" && connection.state.user?.role === "owner" && !!connection.state.engineSettingsAvailable);
  const [names, setNames] = useState<string[]>([]);
  useEffect(() => {
    setNames([]);
    if (!connection || !online) return;
    const request = new AbortController();
    void detectClis(connection, false, request.signal).then(({ rows }) => { if (!request.signal.aborted) setNames(rows.filter(row => row.available).map(row => NEW_BOT_ENGINE_LABELS[row.id])); }, () => undefined);
    return () => request.abort();
  }, [connection, online]);
  if (!running && !online) return null;
  const list = names.slice(0, 3).join(locale === "en" ? ", " : "、");
  return <p className="desktop-welcome-service" role="status"><CircleCheck size={15} aria-hidden="true"/>{!names.length ? t("本机服务已启动")
    : t("本机服务已启动 · 已检测到 {0}", names.length > 3 ? t("{0}，另有 {1} 款", list, names.length - 3) : list)}</p>;
}

export function DesktopWelcome({ remote, connected, save, beforePair, discard, cancel, pending = false, localHostReady = false, localHost, changeLocale = setLocale }: PairingProps & { remote: () => void; pending?: boolean; localHostReady?: boolean }) {
  const locale = useLocale();
  const [joiningExisting, setJoiningExisting] = useState(false);
  const [busy, setBusy] = useState(false), [error, setError] = useState(""), [running, setRunning] = useState(false);
  // The host keeps its own name; a new one is named after this computer and can
  // be renamed in the device settings.
  const hostName = useRef<string>(undefined);
  useEffect(() => {
    let active = true;
    void invoke<DesktopHostStatus>("desktop_host", { action: "status" }).then(host => {
      const name = hostNameSchema.safeParse(host?.hostName);
      if (active && name.success) hostName.current = name.data;
      if (active) setRunning(!!host?.running);
    }).catch(() => undefined);
    return () => { active = false; };
  }, []);
  const start = async (joinExisting = false) => {
    if (busy) return;
    const name = hostName.current ?? defaultDeviceName(nativePlatform());
    setJoiningExisting(joinExisting); setBusy(true); setError(""); let device: Identity | undefined;
    try {
      const host = await invoke<DesktopHostStatus>("desktop_host", { action: "start", device: { hostName: name } });
      // A newer database is refused before any Hub starts; retrying cannot help.
      if (!host.running && host.startIssue) throw new Error(localHostStartIssueMessage(host.startIssue));
      if (!host.running || !host.url || !host.publicKey) throw new Error(`desktop_host_operation_failed${host.directoryState ? `|reason=state_${host.directoryState}` : ""}`);
      const authoritativeName = hostNameSchema.safeParse(host.hostName);
      const savedName = authoritativeName.success ? authoritativeName.data : name;
      await beforePair?.(host.publicKey);
      device = await createIdentity(savedName, [{ name: "Direct", url: host.url }]);
      device.hubPublicKey = host.publicKey; device.deployment = "computer";
      await invoke("desktop_host", { action: "pair", device: { deviceId: device.deviceId, keyRef: device.keyRef, name: device.name, platform: wireDevicePlatform(device.platform), publicKey: device.publicKey } });
      if (save) await save(device, savedName); else await cache.saveIdentity(device);
      if (joinExisting) remote();
      else await connected(device);
    } catch (e) {
      if (device) { if (discard) await discard(device).catch(() => undefined); else if (device.keyRef) await deleteNativeIdentity(device.keyRef).catch(() => undefined); }
      const diagnostic = startupAttempt("start", e), directoryIssue = diagnostic.reason?.startsWith("state_") && diagnostic.reason !== "state_validation_failed" ? diagnostic.reason.slice(6) as LocalControllerIssue : undefined;
      setError(linuxSecretServiceMessage(e, nativePlatform()) ?? (directoryIssue ? localControllerMessage(directoryIssue) : String(e).includes("runtime_missing") ? t("此安装包缺少主机组件，请下载包含主机的桌面版本。") : e instanceof Error && !e.message.startsWith("desktop_host_") ? e.message : t("主机未能启动，请重试。已有数据不会被覆盖。")));
    } finally { setBusy(false); }
  };
  const working = busy ? joiningExisting ? "remote" : "local" : undefined;
  return <main className="pairing-page desktop-welcome-page">
    <section className="desktop-welcome"><BrandMark/>
      <h1>{t("把你的 AI 助手，安顿在这台电脑里")}</h1>
      <p className="desktop-welcome-lead">{t("用你已有的本地 CLI 工具，给每个助手独立的工作区与记忆。")}</p>
      <LocalService running={running} connection={localHost}/>
      <div className="desktop-welcome-actions">
        <button type="button" className="primary" disabled={busy || localHostReady && !cancel} onClick={() => { if (localHostReady) cancel?.(); else void start(); }}>
          {working === "local" ? t("正在准备主机…") : localHostReady ? t("返回本机") : t("开始使用")}{working === "local" ? <LoaderCircle className="spin" size={16}/> : <ArrowRight size={16} aria-hidden="true"/>}</button>
        <button type="button" className="secondary" disabled={busy} onClick={() => { if (pending || localHostReady) remote(); else void start(true); }}>
          {working === "remote" ? t("正在准备这台电脑…") : pending ? t("继续连接另一台电脑") : t("连接另一台电脑")}{working === "remote" && <LoaderCircle className="spin" size={16}/>}</button>
      </div>
      {cancel && <button type="button" className="desktop-welcome-back" disabled={busy} onClick={cancel}><ArrowLeft size={15} aria-hidden="true"/>{t("返回会话")}</button>}
      {error && <div className="desktop-welcome-error"><p role="alert" className="error-text">{error}</p><button type="button" className="secondary" disabled={busy} onClick={remote}>{t("先连接另一台电脑")}</button><p className="muted">{t("此方式先使用远程 Bot，本机尚未加入网络；准备好本机后可继续加入。")}</p></div>}
      <CloudAccountEntry/>
    </section>
    <label className="desktop-welcome-language"><Globe size={14} aria-hidden="true"/><span>Language ·</span>
      <select value={locale} onChange={event => changeLocale(event.target.value as Locale)}>{(Object.keys(LANGUAGES) as Locale[]).map(id => <option key={id} value={id}>{LANGUAGES[id]}</option>)}</select></label>
    <footer className="desktop-welcome-privacy"><ShieldCheck size={14} aria-hidden="true"/><span>{nativePlatform() === "macos" ? t("仅你确认的设备可访问 · 首次启动 macOS 可能询问钥匙串") : t("仅你确认的设备可访问")}</span></footer>
  </main>;
}
