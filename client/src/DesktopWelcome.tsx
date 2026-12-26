import { defaultDeviceName } from "./device-presentation.js";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { invoke } from "./desktop-bridge.js";
import { ArrowLeft, ArrowRight, CircleCheck, Globe, ShieldCheck } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import { ProjectInvitation } from "./ProjectInvitation.js";
import { BrandMark } from "./BrandScenes.js";
import { CloudAccountEntry } from "./CloudMembershipSettings.js";
import type { PairingProps } from "./HostApp.js";
import { cache } from "./storage.js";
import { nativePlatform } from "./native.js";
import { setLocale, t, useLocale } from "./i18n.js";
import { detectClis } from "./cli-setup.js";
import type { HubConnection } from "./connection.js";
import { NEW_BOT_ENGINE_LABELS } from "./new-bot-hints.js";
import type { Locale } from "./system-locale.js";
import { hostNameSchema } from "../../src/client-protocol/host-profile.js";
import { LocalHostSetup, localHostSetupMessage, type DesktopHostStatus } from "./local-host-setup.js";
import "./desktop-welcome.css";

const LANGUAGES: Record<Locale, string> = { zh: "中文", en: "English", ja: "日本語" };

/** What this computer already has. A CLI is named only once the running host has
 * actually found it; finding it says nothing about being signed in. */
function LocalService({ starting, running, connection }: { starting: boolean; running: boolean; connection?: HubConnection }) {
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
  if (starting) return <p className="desktop-welcome-service" role="status" data-starting><BusyMark size={15}/>{t("正在启动本机服务…")}</p>;
  if (!running && !online) return null;
  const list = names.slice(0, 3).join(locale === "en" ? ", " : "、");
  return <p className="desktop-welcome-service" role="status"><CircleCheck size={15} aria-hidden="true"/>{!names.length ? t("本机服务已启动")
    : t("本机服务已启动 · 已检测到 {0}", names.length > 3 ? t("{0}，另有 {1} 款", list, names.length - 3) : list)}</p>;
}

// First use can mount before the local owner connection is ready. Wait for
// the same one-time receipt as the chat invitations, never for navigation.
function WelcomeInvitation({ connection }: { connection: HubConnection }) {
  const ready = useSyncExternalStore(
    useCallback(listener => connection.subscribe(listener), [connection]),
    () => connection.state.status === "online" && connection.state.user?.role === "owner",
  );
  return ready ? <ProjectInvitation placement="welcome"/> : null;
}

export function DesktopWelcome({ remote, connected, save, beforePair, discard, cancel, pending = false, localHostReady = false, localHost, localHostSetup, firstUse = false, changeLocale = setLocale }: PairingProps & { remote: () => void; pending?: boolean; localHostReady?: boolean }) {
  const locale = useLocale();
  const [ownSetup] = useState(() => new LocalHostSetup()), setup = localHostSetup ?? ownSetup;
  const progress = useSyncExternalStore(setup.subscribe, () => setup.state);
  const [working, setWorking] = useState<"local" | "remote">(), [failure, setFailure] = useState(""), [running, setRunning] = useState(false);
  const busy = !!working, error = failure || (localHostReady ? "" : progress.error);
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
  // 「返回本机」 is for a host that is already in use. Until the first-use option has been
  // chosen once, the same button opens the prepared host and finishes its setup.
  const returning = localHostReady && !firstUse;
  const prepared = localHostReady ? localHost?.identity ?? progress.device : undefined;
  const start = async (joinExisting = false) => {
    if (busy) return;
    setWorking(joinExisting ? "remote" : "local"); setFailure("");
    try {
      const device = prepared ?? await setup.run(hostName.current ?? defaultDeviceName(nativePlatform()), { save: save ?? (identity => cache.saveIdentity(identity)), beforePair, discard });
      if (joinExisting) remote();
      // A failed setup reports itself, also when it was started automatically.
      else await Promise.resolve(connected(device)).catch(error => setFailure(localHostSetupMessage(error)));
    } catch { /* shown through the shared setup state */ }
    finally { setWorking(undefined); }
  };
  return <main className="pairing-page desktop-welcome-page">
    <section className="desktop-welcome"><BrandMark/>
      <h1>{t("把你的 AI 助手，安顿在这台电脑里")}</h1>
      <p className="desktop-welcome-lead">{t("用你已有的本地 CLI 工具，给每个助手独立的工作区与记忆。")}</p>
      <LocalService starting={progress.busy} running={running || firstUse} connection={localHost}/>
      <div className="desktop-welcome-actions">
        <button type="button" className="primary" disabled={busy || (returning ? !cancel : localHostReady && !prepared)} onClick={() => { if (returning) cancel?.(); else void start(); }}>
          {working === "local" ? t("正在准备主机…") : returning ? t("返回本机") : t("第一次使用 TaroBird")}{working === "local" ? <BusyMark size={16}/> : <ArrowRight size={16} aria-hidden="true"/>}</button>
        <button type="button" className="secondary" disabled={busy} onClick={() => { if (pending || localHostReady) remote(); else void start(true); }}>
          {working === "remote" ? t("正在准备这台电脑…") : pending ? t("继续连接另一台电脑") : returning ? t("连接另一台电脑") : t("我已有一台使用 TaroBird 的电脑")}{working === "remote" && <BusyMark size={16}/>}</button>
      </div>
      {cancel && <button type="button" className="desktop-welcome-back" disabled={busy} onClick={cancel}><ArrowLeft size={15} aria-hidden="true"/>{t("返回会话")}</button>}
      {error && <div className="desktop-welcome-error"><p role="alert" className="error-text">{error}</p><button type="button" className="secondary" disabled={busy} onClick={remote}>{t("先连接另一台电脑")}</button><p className="muted">{t("此方式先使用远程 Bot，本机尚未加入网络；准备好本机后可继续加入。")}</p></div>}
      <CloudAccountEntry/>
    </section>
    <label className="desktop-welcome-language"><Globe size={14} aria-hidden="true"/><span>Language ·</span>
      <select value={locale} onChange={event => changeLocale(event.target.value as Locale)}>{(Object.keys(LANGUAGES) as Locale[]).map(id => <option key={id} value={id}>{LANGUAGES[id]}</option>)}</select></label>
    {firstUse && localHost && <WelcomeInvitation connection={localHost}/>}
    <footer className="desktop-welcome-privacy"><ShieldCheck size={14} aria-hidden="true"/><span>{nativePlatform() === "macos" ? t("仅你确认的设备可访问 · 首次启动 macOS 可能询问钥匙串") : t("仅你确认的设备可访问")}</span></footer>
  </main>;
}
