import { useEffect, useId, useLayoutEffect, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { Channel } from "@tauri-apps/api/core";
import { ChevronRight, Clock, Download, X } from "lucide-react";
import { bytes } from "./file-size.js";
import { t, useLocale } from "./i18n.js";
import { githubUpdateError, UpdateController, type UpdateEvent, type UpdateState } from "./update-controller.js";
import { createDesktopUpdateBackend, GitHubUpdateLoginController } from "./github-update-backend.js";
import { createElectronUpdateBackend } from "./electron-update-backend.js";
import { invoke, isDesktop, isElectron, openDesktopUrl } from "./desktop-bridge.js";
import { CreationDialog } from "./CreationDialog.js";
import { isAndroidUpdater, startAndroidUpdateChecks } from "./android-updates.js";
import { AppUpdateAgent, AppWithoutHost, type AgentHost } from "./app-update-agent.js";
import { updateErrorMessage } from "./update-errors.js";
import { APP_ONLY_ID, UpdateFleet, type FleetConnection, type FleetHost } from "./update-fleet.js";
import { UpdateComputers, useFleet } from "./UpdateComputers.js";

const electronPlatform = typeof window === "undefined" ? undefined : window.tarobotDesktop?.platform;
const desktopUpdateCardsSupported = electronPlatform === "darwin" || electronPlatform === "win32";
const updater = new UpdateController(isElectron() ? createElectronUpdateBackend()
  : createDesktopUpdateBackend({ invoke, channel: () => new Channel<UpdateEvent>(), publicCheck: async () => (await import("@tauri-apps/plugin-updater")).check({ timeout: 15_000 }) }), desktopUpdateCardsSupported);

/** All computers of the owner, and the part this one does when it is asked to update. */
const fleet = new UpdateFleet(), agent = new AppUpdateAgent(updater), appOnly = new AppWithoutHost();
updater.subscribe(() => { const { nextVersion, notes } = updater.state; fleet.setFound(nextVersion, notes); });
export type UpdateHost = Omit<FleetHost, "connection"> & { connection?: FleetConnection & AgentHost };
/** `paired`: the computers this App is paired with. `withoutHost`: none of them is this one. */
export function useComputerUpdates(paired: UpdateHost[], withoutHost: boolean): void {
  useLocale();
  const current = isDesktop() && withoutHost && paired.length ? [{ id: APP_ONLY_ID, name: t("这台电脑"), local: true, connection: appOnly }, ...paired] : paired;
  const kept = useRef(current);
  // The list is rebuilt for every message; follow the computers only when they change.
  if (kept.current.length !== current.length || current.some((host, index) => { const old = kept.current[index]!; return host.id !== old.id || host.name !== old.name || host.local !== old.local || host.connection !== old.connection; })) kept.current = current;
  const hosts = kept.current;
  useEffect(() => { fleet.setHosts(hosts); }, [hosts]);
  const local = isDesktop() ? hosts.find(host => host.local)?.connection : undefined;
  useEffect(() => local && agent.attach(local), [local]);
}

let settingsPanelCount = 0;
const settingsPanelListeners = new Set<() => void>();
const subscribeSettingsPanel = (listener: () => void) => {
  settingsPanelListeners.add(listener);
  return () => { settingsPanelListeners.delete(listener); };
};
const settingsPanelOpen = () => settingsPanelCount > 0;
function registerSettingsPanel() {
  settingsPanelCount++;
  settingsPanelListeners.forEach(listener => listener());
  return () => {
    settingsPanelCount = Math.max(0, settingsPanelCount - 1);
    settingsPanelListeners.forEach(listener => listener());
  };
}

function updateProgressPercent(state: UpdateState): number | undefined {
  return state.total && state.total > 0 ? Math.min(100, Math.round(((state.bytes ?? 0) / state.total) * 100)) : undefined;
}
function downloadProgress(state: UpdateState): string {
  const percent = updateProgressPercent(state);
  if (percent !== undefined) return ` ${percent}%`;
  return state.bytes ? ` ${bytes(state.bytes)}` : "";
}
function installingStatusText(state: UpdateState): string {
  if (state.installStage === "waiting") return t("正在等待 Bot 任务结束，未开始的消息会保留…");
  if (state.installStage === "replacing") return t("正在安装更新，聊天记录和配对会保留…");
  if (state.installStage === "restarting") return t("正在恢复本机主机并核对数据…");
  return `${t("正在下载并验证签名…")}${downloadProgress(state)}`;
}

export { updateErrorMessage };
export function useDesktopUpdateState(): UpdateState {
  return useSyncExternalStore(updater.subscribe, updater.snapshot);
}
export function startDesktopUpdateChecks(): () => void {
  if (isAndroidUpdater()) return startAndroidUpdateChecks();
  if (!isDesktop()) return () => undefined;
  void updater.check(); const timer = setInterval(() => { void updater.check(); }, 86_400_000);
  return () => clearInterval(timer);
}
/** Compact non-blocking download progress shown above the desktop sidebar footer while Settings is closed. */
export function DesktopUpdateSidebarStatus({ onOpenSettings }: { onOpenSettings: () => void }) {
  useLocale();
  const state = useDesktopUpdateState();
  const settingsOpen = useSyncExternalStore(subscribeSettingsPanel, settingsPanelOpen);
  const asked = useSyncExternalStore(agent.subscribe, agent.snapshot);
  if (!isDesktop() || settingsOpen) return null;
  // Asked from another device or by 「全部更新」: it goes on by itself, so say what it waits for.
  if (asked.active && state.phase === "ready") return <div className="desktop-update-sidebar-status" role="status" aria-live="polite">
    <button type="button" className="desktop-update-sidebar-main" onClick={onOpenSettings}>
      <span className="desktop-update-sidebar-row"><Clock size={13} aria-hidden="true"/><span>{asked.waiting ? t("等 {0} 个任务做完再更新", String(asked.waiting)) : t("等任务做完再更新")}</span></span>
    </button>
    <button type="button" className="desktop-update-sidebar-cancel" aria-label={t("跳过这次更新")} title={t("跳过这次更新")} onClick={() => { void agent.skip().catch(() => undefined); }}>
      <X size={13} aria-hidden="true"/>
    </button>
  </div>;
  if (state.phase !== "downloading") return null;
  const percent = updateProgressPercent(state);
  return <div className="desktop-update-sidebar-status" role="status" aria-live="polite">
    <button type="button" className="desktop-update-sidebar-main" onClick={onOpenSettings}>
      <span className="desktop-update-sidebar-row">
        <Download size={13} aria-hidden="true"/>
        <span>{percent !== undefined ? t("更新下载中 {0}%", String(percent)) : t("正在下载更新…") + downloadProgress(state)}</span>
      </span>
      <span className="desktop-update-progress-track" aria-hidden="true">
        <span className={`desktop-update-progress-fill${percent === undefined ? " is-indeterminate" : ""}`} style={percent !== undefined ? { width: `${percent}%` } : undefined}/>
      </span>
    </button>
    <button type="button" className="desktop-update-sidebar-cancel" aria-label={t("取消下载")} title={t("取消下载")} onClick={() => { void updater.cancelDownload(); }}>
      <X size={13} aria-hidden="true"/>
    </button>
  </div>;
}
function DesktopUpdateCard({ phase, version, notes }: { phase: "available" | "ready"; version: string; notes?: string }) {
  const { updatable, rows } = useFleet(fleet), all = phase === "available" && updatable > 1 && rows.some(row => row.local);
  const titleId = useId();
  const ready = phase === "ready";
  // hosts.css anchors the card above the composer only while it is shown.
  useLayoutEffect(() => {
    const root = document.documentElement;
    root.setAttribute("data-desktop-update-card", "");
    return () => root.removeAttribute("data-desktop-update-card");
  }, []);
  const dismiss = () => { if (ready) updater.dismissReadyPrompt(); else updater.dismissAvailablePrompt(); };
  return <div className="desktop-update-card-position">
    <section className={`desktop-update-toast desktop-update-card is-${phase}`} aria-labelledby={titleId}>
      <header className="desktop-update-card-header">
        <div role="status"><h2 id={titleId}>{ready ? t("TaroBird {0} 已下载", version) : t("发现新版本 TaroBird {0}", version)}</h2></div>
        <button type="button" className="desktop-update-card-close" aria-label={t("关闭")} title={t("关闭")} onClick={dismiss}>
          <X size={15} aria-hidden="true"/>
        </button>
      </header>
      {!ready && <p>{all ? t("你有 {0} 台电脑可以更新。任务做完才会重启，聊天记录都保留。", String(updatable)) : t("下载在后台进行，你可以继续使用 TaroBird。")}</p>}
      {notes?.trim() && <details className="desktop-update-card-notes">
        <summary><ChevronRight size={13} aria-hidden="true"/>{t("更新说明")}</summary>
        <div className="desktop-update-card-notes-text" tabIndex={0}>{notes}</div>
      </details>}
      <div className="desktop-update-toast-actions">
        {all ? <>
          <button type="button" className="primary" onClick={() => { updater.dismissAvailablePrompt(); void fleet.startAll(); }}>{t("全部更新")}</button>
          <button type="button" onClick={() => { void updater.download(); }}>{t("只更新这台")}</button>
        </> : <button type="button" className="primary" onClick={() => { if (ready) void updater.install(); else void updater.download(); }}>
          {ready ? t("立即重启更新") : t("下载更新")}
        </button>}
        {ready && <button type="button" onClick={dismiss}>{t("稍后")}</button>}
      </div>
    </section>
  </div>;
}

/** Non-blocking desktop update prompts and outside-Settings progress/error fallback. */
export function DesktopUpdateNotice({ hasSidebarFooter = true, onOpenSettings }: { hasSidebarFooter?: boolean; onOpenSettings?: () => void }) {
  useLocale();
  const state = useDesktopUpdateState();
  const settingsOpen = useSyncExternalStore(subscribeSettingsPanel, settingsPanelOpen);
  const [dismissedErrorId, setDismissedErrorId] = useState<number>();
  useEffect(() => {
    if (settingsOpen && state.actionErrorId !== undefined) {
      setDismissedErrorId(state.actionErrorId);
    }
  }, [settingsOpen, state.actionErrorId]);
  const asked = useSyncExternalStore(agent.subscribe, agent.snapshot);
  if (!isDesktop() || settingsOpen) return null;
  if (asked.active && state.phase === "ready") {
    return hasSidebarFooter ? null : <div className="desktop-update-toast" role="status" aria-live="polite">
      <span className="desktop-update-toast-text">{asked.waiting ? t("等 {0} 个任务做完，就更新到 TaroBird {1}", String(asked.waiting), state.nextVersion ?? "") : t("马上更新到 TaroBird {0}", state.nextVersion ?? "")}</span>
      <div className="desktop-update-toast-actions"><button type="button" onClick={() => { void agent.skip().catch(() => undefined); }}>{t("跳过")}</button></div>
    </div>;
  }
  if (desktopUpdateCardsSupported && !asked.active && state.nextVersion && (state.phase === "available" && state.availablePromptVisible || state.phase === "ready" && state.readyPromptVisible)) {
    return <DesktopUpdateCard key={`${state.phase}:${state.nextVersion}`} phase={state.phase} version={state.nextVersion} notes={state.notes}/>;
  }
  if (state.phase === "available" && state.noticeOnly && state.noticePromptVisible && state.releaseUrl) {
    return <div className="desktop-update-toast" role="status" aria-live="polite">
      <span className="desktop-update-toast-text">{t("发现新版本 TaroBird {0}", state.nextVersion ?? "")}</span>
      <div className="desktop-update-toast-actions">
        <button type="button" className="primary" onClick={() => { updater.dismissNoticePrompt(); void openDesktopUrl(state.releaseUrl!); }}>{t("打开发布页")}</button>
        <button type="button" onClick={() => updater.dismissNoticePrompt()}>{t("稍后")}</button>
      </div>
    </div>;
  }
  if (state.phase === "ready" && state.readyPromptVisible) {
    return <div className="desktop-update-toast" role="status" aria-live="polite">
      <span className="desktop-update-toast-text">{t("TaroBird {0} 已下载", state.nextVersion ?? "")}</span>
      <div className="desktop-update-toast-actions">
        <button type="button" className="primary" onClick={() => { void updater.install(); }}>{t("立即重启更新")}</button>
        <button type="button" onClick={() => updater.dismissReadyPrompt()}>{t("稍后")}</button>
      </div>
    </div>;
  }
  if (state.phase === "downloading" && !hasSidebarFooter) {
    const percent = updateProgressPercent(state);
    return <div className="desktop-update-toast" role="status" aria-live="polite">
      <span className="desktop-update-toast-text">{percent !== undefined ? t("正在下载 TaroBird {0} · {1}%", state.nextVersion ?? "", String(percent)) : t("正在下载 TaroBird {0}…", state.nextVersion ?? "") + downloadProgress(state)}</span>
      <div className="desktop-update-toast-actions">
        {onOpenSettings && <button type="button" onClick={onOpenSettings}>{t("查看")}</button>}
        <button type="button" onClick={() => { void updater.cancelDownload(); }}>{t("取消下载")}</button>
      </div>
    </div>;
  }
  if (state.phase === "installing") {
    return <div className="desktop-update-toast" role="status" aria-live="polite">
      <span className="desktop-update-toast-text">{installingStatusText(state)}</span>
      {state.installStage === "waiting" && <div className="desktop-update-toast-actions">
        <button type="button" onClick={() => { void updater.cancelInstall(); }}>{t("取消更新，继续任务")}</button>
      </div>}
    </div>;
  }
  if (state.phase === "installed" || state.phase === "restart-required") {
    return <div className="desktop-update-toast" role={state.phase === "restart-required" ? "alert" : "status"}>
      <span className="desktop-update-toast-text">{state.error ? updateErrorMessage(state.error) : t("更新已安装，重新启动后生效。")}</span>
      <div className="desktop-update-toast-actions">
        <button type="button" className="primary" onClick={() => { void updater.restart(); }}>{t("重新启动 TaroBird")}</button>
      </div>
    </div>;
  }
  if (state.phase === "recovery-required") {
    return <div className="desktop-update-toast is-error" role="alert">
      <span className="desktop-update-toast-text">{updateErrorMessage("github_update_recovery")}</span>
    </div>;
  }
  if (state.actionErrorId !== undefined && state.actionErrorId !== dismissedErrorId && state.error) {
    const busy = state.error === "github_update_busy";
    return <div className={busy ? "desktop-update-toast" : "desktop-update-toast is-error"} role={busy ? "status" : "alert"}>
      <span className="desktop-update-toast-text">{updateErrorMessage(state.error)}</span>
      <div className="desktop-update-toast-actions">
        {state.phase === "ready" && <button type="button" className="primary" onClick={() => { setDismissedErrorId(state.actionErrorId); void updater.install(); }}>{t("立即重启更新")}</button>}
        <button type="button" onClick={() => setDismissedErrorId(state.actionErrorId)}>{t("关闭")}</button>
      </div>
    </div>;
  }
  return null;
}
function UpdateProblem({ code }: { code: string }) {
  return code === "github_update_busy"
    ? <p className="muted" role="status">{updateErrorMessage(code)}</p>
    : <p className="error-text" role="alert">{updateErrorMessage(code)}</p>;
}

export function DesktopUpdates({ visible = true }: { visible?: boolean } = {}) {
  useLocale(); const state = useDesktopUpdateState();
  const [login] = useState(() => new GitHubUpdateLoginController({ invoke, open: openDesktopUrl, authorized: () => updater.check() }));
  const loginState = useSyncExternalStore(login.subscribe, login.snapshot);
  const [accountBusy, setAccountBusy] = useState(false), [accountError, setAccountError] = useState<string>();
  const [confirmInstall, setConfirmInstall] = useState(false);
  useLayoutEffect(() => {
    if (!visible) return;
    return registerSettingsPanel();
  }, [visible]);
  useEffect(() => () => { void login.cancel(); }, [login]);
  const { rows, updatable } = useFleet(fleet);
  if (!isDesktop()) return null;
  const busy = state.phase === "checking" || state.phase === "downloading" || state.phase === "installing" || accountBusy;
  const restartRequired = state.phase === "installed" || state.phase === "restart-required";
  const updateBlocked = restartRequired || state.phase === "recovery-required";
  const signingIn = loginState.phase === "starting" || loginState.phase === "waiting";
  const percent = updateProgressPercent(state);
  const logout = async () => {
    setAccountBusy(true); setAccountError(undefined);
    try { await login.cancel(); await invoke("github_update_logout"); await updater.check(); }
    catch (error) { setAccountError(githubUpdateError(error)); }
    finally { setAccountBusy(false); }
  };
  // While this computer cannot be told apart from the others, its own updater stays as it was.
  const list = rows.length > 1 && rows.some(row => row.local), checkable = state.phase !== "disabled" && !(state.provider === "github" && !state.authenticated && !state.public);
  const check = checkable && <button type="button" disabled={busy || updateBlocked} onClick={() => { void updater.check(); }}>{state.phase === "checking" ? t("正在检查更新…") : t("检查更新")}</button>;
  /** What can be pressed for this computer alone, while no update of all is going on. */
  const own = (): { end?: ReactNode; detail?: string } => {
    if (state.phase === "available" && state.noticeOnly) return state.releaseUrl ? { end: <button type="button" onClick={() => { void openDesktopUrl(state.releaseUrl!); }}>{t("打开发布页")}</button> } : {};
    if (state.phase === "available") return { end: <button type="button" onClick={() => { if (state.canBackgroundDownload) void updater.download(); else setConfirmInstall(true); }}>{updatable > 1 ? t("只更新这台") : state.canBackgroundDownload ? t("下载更新") : t("下载并安装")}</button> };
    if (state.phase === "downloading") return { end: <button type="button" onClick={() => { void updater.cancelDownload(); }}>{t("取消下载")}</button> };
    if (state.phase === "ready") return { detail: t("TaroBird {0} 已下载", state.nextVersion ?? ""), end: <button type="button" className="primary" onClick={() => { void updater.install(); }}>{t("立即重启更新")}</button> };
    if (state.phase === "installing") return { detail: installingStatusText(state), end: state.installStage === "waiting" ? <button type="button" onClick={() => { void updater.cancelInstall(); }}>{t("取消更新，继续任务")}</button> : <span/> };
    if (restartRequired) return { detail: t("更新已安装，重新启动后生效。"), end: <button type="button" className="primary" onClick={() => { void updater.restart(); }}>{t("重新启动 TaroBird")}</button> };
    return {};
  };
  const mine = list ? own() : {};
  return <section className="desktop-updates">{list ? <UpdateComputers fleet={fleet} heading={t("应用更新")} idle={check} localEnd={mine.end} localDetail={mine.detail}/> : <><h3>{t("应用更新")}</h3><p>TaroBird {state.version ?? ""}</p></>}
    {state.phase === "disabled" ? <p className="muted">{state.disabledByPolicy ? t("已禁用应用内更新检查，请通过系统包管理器更新 TaroBird。") : state.releaseRepositoryMissing ? t("此版本构建时未设置发布仓库，应用内更新检查已关闭。") : t("此开发版本尚未配置签名更新源。")}</p> : <>
      {state.provider === "github" && !state.public && <>
        {state.authenticated ? <><p>{t("已登录 GitHub：{0}", state.login ?? "GitHub")}</p><button disabled={busy || updateBlocked} onClick={() => { void logout(); }}>{t("退出 GitHub 登录")}</button></> : <>
          <p className="muted">{state.phase === "ready" ? t("登录 GitHub 后可检查新版本。") : t("登录 GitHub 后可检查和安装私有更新。")}</p>
          {!signingIn && <button disabled={busy || updateBlocked} onClick={() => { setAccountError(undefined); void login.start(); }}>{t("登录 GitHub")}</button>}
          {loginState.phase === "starting" && <p role="status">{t("正在准备 GitHub 登录…")}</p>}
          {loginState.phase === "waiting" && <div className="github-update-login">
            <p>{t("在 GitHub 验证页面输入以下验证码，然后在浏览器中批准登录。")}</p>
            <p><code aria-label={t("GitHub 验证码")}>{loginState.userCode}</code></p>
            <button onClick={() => { void login.openAuthorization(); }}>{t("打开 GitHub 验证页面")}</button>
            <p role="status">{t("等待 GitHub 授权…")}</p>
          </div>}
          {signingIn && <button onClick={() => { void login.cancel(); }}>{t("取消 GitHub 登录")}</button>}
          {loginState.error && <UpdateProblem code={loginState.error}/>}
        </>}
      </>}
      {!list && <>{check}
      {state.phase === "current" && <p>{t("已是最新版本")}</p>}
      {state.nextVersion && <p>{t("新版本 {0}", state.nextVersion)}</p>}
      {state.notes && <pre className="update-notes">{state.notes}</pre>}
      {state.phase === "available" && state.noticeOnly && <>
        <p className="muted">{t("Linux 版暂不支持应用内自动替换安装，请前往发布页下载更新。")}</p>
        {state.releaseUrl && <button className="primary" onClick={() => { void openDesktopUrl(state.releaseUrl!); }}>{t("打开发布页")}</button>}
      </>}
      {state.phase === "available" && !state.noticeOnly && state.canBackgroundDownload && <>
        <button className="primary" disabled={busy || updateBlocked} onClick={() => { void updater.download(); }}>{t("下载更新")}</button>
        <p className="muted">{t("下载会在后台进行，可关闭设置继续聊天。")}</p>
      </>}
      {state.phase === "available" && !state.noticeOnly && !state.canBackgroundDownload && <button className="primary" disabled={busy || updateBlocked} onClick={() => setConfirmInstall(true)}>{t("下载并安装")}</button>}</>}
      {confirmInstall && state.phase === "available" && !state.noticeOnly && !state.canBackgroundDownload && <CreationDialog title={t("安装 TaroBird {0}", state.nextVersion ?? "")} close={() => setConfirmInstall(false)} closeLabel={t("取消")} showHost={false} className="confirmation-dialog">
        <p>{t("更新会替换应用，保留聊天记录、Bot 和配对。请先保存当前操作，安装后重新启动应用。")}</p>
        <footer><button onClick={() => setConfirmInstall(false)}>{t("稍后再说")}</button><button className="primary" onClick={() => { setConfirmInstall(false); void updater.install(); }}>{t("开始更新")}</button></footer>
      </CreationDialog>}
      {!list && <>{state.phase === "downloading" && <>
        <p role="status">{t("正在后台下载并验证签名…")}{downloadProgress(state)}</p>
        <div className="desktop-update-progress-track" aria-hidden="true"><div className={`desktop-update-progress-fill${percent === undefined ? " is-indeterminate" : ""}`} style={percent !== undefined ? { width: `${percent}%` } : undefined}/></div>
        <button onClick={() => { void updater.cancelDownload(); }}>{t("取消下载")}</button>
      </>}
      {state.phase === "ready" && <>
        <p role="status">{state.error === "github_update_busy" ? t("TaroBird {0} 已下载", state.nextVersion ?? "") : t("TaroBird {0} 已下载，可随时重启更新。", state.nextVersion ?? "")}</p>
        <button className="primary" disabled={busy || updateBlocked} onClick={() => { void updater.install(); }}>{t("立即重启更新")}</button>
      </>}
      {state.phase === "installing" && <p role="status">{installingStatusText(state)}</p>}
      {state.phase === "installing" && state.installStage === "waiting" && <button onClick={() => { void updater.cancelInstall(); }}>{t("取消更新，继续任务")}</button>}
      {state.phase === "installing" && state.provider === "github" && state.installStage === "downloading" && <button onClick={() => { void updater.cancelInstall(); }}>{t("取消下载")}</button>}
      {state.phase === "installed" && <p>{t("更新已安装，重新启动后生效。")}</p>}
      {restartRequired && <button className="primary" onClick={() => { void updater.restart(); }}>{t("重新启动 TaroBird")}</button>}</>}
      {state.error && <UpdateProblem code={state.error}/>}
      {accountError && <UpdateProblem code={accountError}/>}
    </>}</section>;
}

/** On a phone or in a browser: the same computers, started from here. */
export function ComputerUpdates() {
  useLocale();
  if (!useFleet(fleet).rows.length || isDesktop()) return null;
  return <section className="desktop-updates"><UpdateComputers fleet={fleet} heading={isAndroidUpdater() ? t("电脑更新") : t("应用更新")} storeUpdates={!isAndroidUpdater()}/></section>;
}
