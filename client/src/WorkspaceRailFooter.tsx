import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { Check, Download, ExternalLink, RefreshCw } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import {
  cliInstallResultSchema, cliUpdatesSchema, type CliInstallRequest, type CliUpdates,
} from "../../src/client-protocol/cli-updates.js";
import type { HostEngine } from "../../src/client-protocol/engine-settings.js";
import { BrandIcon } from "./BotName.js";
import { resolveModelBrand } from "./model-brand.js";
import { anySignal, timeoutSignal } from "./abort-signals.js";
import { useConnectionSelection } from "./connection-selection.js";
import type { HubConnection } from "./connection.js";
import { openDesktopUrl } from "./desktop-bridge.js";
import { DesktopMenu, DesktopMenuPortalContext } from "./DesktopMenu.js";
import { HubHttpError } from "./http-error.js";
import { formatList, t, useLocale } from "./i18n.js";
import { nativePlatform } from "./native.js";
import { formatEngineDisplayName } from "./workspace-visuals.js";
import "./cli-updates.css";

const CHECK_INTERVAL_MS = 4 * 60 * 60 * 1000;
const UPDATES_ROUTE = "/api/settings/engines/updates";

// Only app-owned URLs can open a browser. Hosts provide versions, never destinations.
const UPDATE_DOCS: Partial<Record<HostEngine, string>> = {
  codex: "https://github.com/openai/codex",
  omp: "https://github.com/can1357/oh-my-pi",
};

const INSTALL_ERRORS = {
  cli_update_unsupported: "此主机无法直接更新此 CLI，请在主机上手动更新。",
  cli_update_node_required: "Node.js 版本不兼容。请先升级 DeepSeek 使用的 Node.js，再点「重新检查」。",
  cli_update_changed: "CLI 版本已变化，请重新检查。",
  cli_update_busy: "主机正在更新 CLI，请稍后重试。",
  cli_update_failed: "CLI 更新失败，请重试。",
  cli_update_timeout: "CLI 更新超时，请重新检查后重试。",
  unknown: "无法确认 CLI 更新结果，请重新检查。",
} as const;

type CliUpdate = CliUpdates["updates"][number];
type InstallResult =
  | { status: "success"; target: CliInstallRequest; installed: string }
  | { status: "error"; target: CliInstallRequest; code: keyof typeof INSTALL_ERRORS };
type UpdateView = {
  connection: HubConnection;
  ownerId: string;
  updates: CliUpdate[];
  unavailable: HostEngine[];
  checked: boolean;
  checking: boolean;
  checkFailed: boolean;
  installing?: HostEngine;
  installs: Partial<Record<HostEngine, InstallResult>>;
};

function sameTarget(left: CliUpdate, right: CliUpdate): boolean {
  return left.engine === right.engine && left.installed === right.installed && left.latest === right.latest && left.installId === right.installId;
}

function canRetryInstall(code: keyof typeof INSTALL_ERRORS): boolean {
  return code === "cli_update_failed" || code === "cli_update_busy";
}

function isInstallable(view: UpdateView, update: CliUpdate): boolean {
  if (update.canInstall !== true || !update.installId || view.checkFailed || view.unavailable.includes(update.engine)) return false;
  const result = view.installs[update.engine];
  if (!result || !sameTarget(result.target, update)) return true;
  return result.status === "error" && canRetryInstall(result.code);
}

function cliUpdateAccessDenied(error: unknown): boolean {
  return error instanceof HubHttpError && (error.status === 403 || error.code === "device_revoked");
}

function cliUpdatesOwner(connection: HubConnection): string | undefined {
  const { user, cliUpdatesAvailable } = connection.state;
  return user?.role === "owner" && cliUpdatesAvailable === true && !connection.isReadOnly ? user.id : undefined;
}

function CliMark({ engine }: { engine: HostEngine }) {
  const brand = resolveModelBrand({ engine })?.brand;
  return brand ? <span className="cli-mark" data-model-brand={brand}><BrandIcon brand={brand}/></span> : null;
}

/** This mounts only inside the active conversation rail. CPU and memory have their own lifecycle. */
export function WorkspaceRailFooter({ connection, hostName, resources }: {
  connection: HubConnection;
  hostName: string;
  resources?: ReactNode;
}) {
  useLocale();
  const platform = nativePlatform();
  const desktop = platform === "macos" || platform === "windows";
  const { ownerId, online } = useConnectionSelection(connection, host => ({
    ownerId: desktop ? cliUpdatesOwner(host) : undefined,
    online: host.state.status === "online",
  }));
  const [view, setView] = useState<UpdateView>();
  const [open, setOpen] = useState(false);
  const controls = useRef<{ refresh: () => void; install: (update: CliUpdate) => void; schedule: () => void }>(undefined);
  const trigger = useRef<HTMLButtonElement>(null);
  const menuId = useId();

  useEffect(() => {
    setView(undefined);
    setOpen(false);
    if (!ownerId) return;

    const scope = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    let lastAttempt: number | undefined;
    let refreshRequested = false;
    let current: UpdateView = { connection, ownerId, updates: [], unavailable: [], checked: false, checking: false, checkFailed: false, installs: {} };
    setView(current);

    const ownsView = () => !scope.signal.aborted && cliUpdatesOwner(connection) === ownerId;
    const canRequest = () => ownsView() && connection.state.status === "online" && !document.hidden;
    function publish(changes: Partial<UpdateView>) {
      current = { ...current, ...changes };
      setView(current);
    }

    function forgetUpdates() {
      publish({ updates: [], unavailable: [], installs: {}, checked: false, checkFailed: true });
    }

    async function check(force: boolean) {
      lastAttempt = Date.now();
      publish({ checking: true });
      try {
        const signal = anySignal([scope.signal, timeoutSignal(30_000)]);
        const raw = await connection.http(`${UPDATES_ROUTE}?actions=1&nodeInfo=1${force ? "&refresh=1" : ""}`, { signal });
        signal.throwIfAborted();
        const { updates, unavailable } = cliUpdatesSchema.parse(raw);
        if (!ownsView()) return;
        // An unavailable check says nothing about that engine's existing update.
        const retained = current.updates.filter(update => unavailable.includes(update.engine) && !updates.some(fresh => fresh.engine === update.engine));
        const installs = { ...current.installs };
        for (const result of Object.values(installs)) {
          if (result.status !== "error" || unavailable.includes(result.target.engine)) continue;
          const fresh = updates.find(update => sameTarget(update, result.target));
          if (!fresh || !canRetryInstall(result.code)) delete installs[result.target.engine];
        }
        publish({ updates: [...updates, ...retained].sort((a, b) => a.engine.localeCompare(b.engine)), unavailable, installs, checked: true, checkFailed: false });
      } catch (error) {
        if (ownsView()) {
          if (cliUpdateAccessDenied(error)) forgetUpdates();
          else publish({ checkFailed: true });
        }
      } finally {
        if (ownsView()) {
          publish({ checking: false });
          schedule();
        }
      }
    }

    async function install(update: CliUpdate) {
      if (!canRequest() || current.checking || current.installing) return;
      const row = current.updates.find(candidate => sameTarget(candidate, update));
      if (!row?.installId || !isInstallable(current, row)) return;
      const { engine, installed, latest, installId } = row;
      const target = { engine, installed, latest, installId };
      publish({ installing: target.engine });
      const { signal } = scope;
      try {
        const raw = await connection.http(`${UPDATES_ROUTE}/install`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(target),
          signal,
        });
        signal.throwIfAborted();
        const result = cliInstallResultSchema.parse(raw);
        if (result.engine !== target.engine) throw new Error("cli_install_engine_mismatch");
        if (ownsView()) {
          publish({ installs: { ...current.installs, [target.engine]: { status: "success", target, installed: result.installed } } });
          refreshRequested = true;
        }
      } catch (error) {
        if (ownsView()) {
          if (cliUpdateAccessDenied(error)) {
            forgetUpdates();
            return;
          }
          const wireCode = error instanceof HubHttpError ? error.code : "";
          const code = Object.hasOwn(INSTALL_ERRORS, wireCode) ? wireCode as keyof typeof INSTALL_ERRORS : "unknown";
          publish({ installs: { ...current.installs, [target.engine]: { status: "error", target, code } } });
        }
      } finally {
        if (ownsView()) {
          publish({ installing: undefined });
          schedule();
        }
      }
    }

    function schedule() {
      clearTimeout(timer);
      if (!canRequest() || current.checking || current.installing) return;
      const remaining = lastAttempt === undefined ? 0 : lastAttempt + CHECK_INTERVAL_MS - Date.now();
      if (refreshRequested || remaining <= 0) {
        const force = refreshRequested;
        refreshRequested = false;
        void check(force);
      } else timer = setTimeout(schedule, remaining);
    }

    controls.current = {
      refresh: () => {
        if (!canRequest() || current.checking || current.installing) return;
        refreshRequested = true;
        schedule();
      },
      install: update => { void install(update); },
      schedule,
    };
    document.addEventListener("visibilitychange", schedule);
    // Let React finish effect setup before starting the request, including development replays.
    queueMicrotask(schedule);
    return () => {
      scope.abort();
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", schedule);
      controls.current = undefined;
    };
  }, [connection, ownerId]);

  useEffect(() => {
    if (online) queueMicrotask(() => controls.current?.schedule());
  }, [online]);

  const result = ownerId && view?.connection === connection && view.ownerId === ownerId ? view : undefined;
  const updates = result?.updates ?? [];
  const count = updates.length;
  // Keep an open panel anchored while its last update clears so the user can read the result.
  const showUpdates = result && (count > 0 || open);
  if (!resources && !showUpdates) return null;
  const label = count === 0 ? t("CLI 更新") : count === 1 ? t("1 个 CLI 更新") : t("{0} 个 CLI 更新", count);
  const busy = !online || result?.checking || !!result?.installing;
  return (
    <footer className="workspace-rail-footer">
      {showUpdates && (
        <>
          <button
            ref={trigger}
            type="button"
            className="cli-updates-trigger"
            aria-label={label}
            aria-expanded={open}
            aria-controls={open ? menuId : undefined}
            title={label}
            onClick={() => setOpen(value => !value)}
          >
            <Download size={14} aria-hidden="true"/>
            {!!count && <span aria-hidden="true">{count}</span>}
          </button>
          {open && (
            <DesktopMenuPortalContext.Provider value={true}>
              <DesktopMenu
                id={menuId}
                label={t("CLI 更新")}
                open
                close={() => setOpen(false)}
                trigger={trigger}
                placement="up-start"
                className="cli-updates-panel"
              >
                <div className="cli-updates-panel-header">
                  <div>
                    <h3>{t("CLI 更新")}</h3>
                    <p title={hostName}>{t("主机：{0}", hostName)}</p>
                  </div>
                  <button
                    type="button"
                    className="cli-updates-action"
                    data-menu-keep
                    aria-disabled={busy}
                    onClick={() => { if (!busy) controls.current?.refresh(); }}
                  >
                    <RefreshCw size={13} aria-hidden="true"/>
                    <span>{result.checking ? t("正在检查…") : t("重新检查")}</span>
                  </button>
                </div>
                <div className="cli-updates-check-status" role="status">
                  {!online && t("连接恢复后即可操作")}
                  {online && result.checkFailed && t("CLI 更新检查失败，请重试。")}
                  {online && !result.checkFailed && !!result.unavailable.length && t("暂时无法检查：{0}", formatList(result.unavailable.map(engine => formatEngineDisplayName(engine) ?? engine)))}
                  {online && result.checked && !result.checking && !result.checkFailed && !result.unavailable.length && !count && t("没有可用的 CLI 更新。")}
                </div>
                <ul className="cli-updates-list">
                  {updates.map(update => {
                    const { engine, installed, latest, canInstall, installId } = update;
                    const name = formatEngineDisplayName(engine) ?? engine;
                    const url = UPDATE_DOCS[engine];
                    const outcome = result.installs[engine];
                    const installing = result.installing === engine;
                    const retry = outcome?.status === "error" && sameTarget(outcome.target, update);
                    const eligible = isInstallable(result, update);
                    const actionLabel = installing ? t("正在更新 {0}…", name) : retry ? t("重试更新 {0}", name) : t("更新 {0}", name);
                    const supportsInstall = canInstall === true && !!installId;
                    const completed = outcome?.status === "success" && sameTarget(outcome.target, update);
                    const node = engine === "deepseek" && canInstall === false ? update.nodeUpgrade : undefined;
                    const nodeHint = node && (node.alternative
                      ? t("DeepSeek 正在使用 Node.js {0}。请升级到 {1} 起的 {2}.x 版本或 {3} 及以上版本，再点「重新检查」。", node.installed, node.minimum, node.minimum.split(".")[0]!, node.alternative)
                      : t("DeepSeek 正在使用 Node.js {0}。请升级到 {1} 或更高版本，再点「重新检查」。", node.installed, node.minimum));
                    const manual = canInstall === false ? t(INSTALL_ERRORS.cli_update_unsupported) : t("请更新主机，或在主机上手动更新 CLI。");
                    return (
                      <li key={engine}>
                        <div className="cli-updates-row">
                          <CliMark engine={engine}/>
                          <div className="cli-updates-version">
                            <strong>{name}</strong>
                            <small dir="ltr">{installed} → <span>{latest}</span></small>
                          </div>
                          {(installing || supportsInstall && !completed) && (
                            <button
                              type="button"
                              className="cli-updates-action cli-updates-install"
                              aria-busy={installing}
                              data-menu-keep
                              aria-label={actionLabel}
                              aria-disabled={busy || !eligible}
                              onClick={() => { if (!busy && eligible) controls.current?.install(update); }}
                            >
                              {installing && <BusyMark size={13}/>}
                              {installing ? t("正在更新…") : retry ? t("重试") : t("更新")}
                            </button>
                          )}
                          {!supportsInstall && !url && canInstall === false && <span className="cli-updates-manual" title={nodeHint ?? manual}>{node ? t("请先升级 Node.js") : t("手动更新")}</span>}
                          {!supportsInstall && url && (
                            <button
                              type="button"
                              className="cli-updates-action"
                              aria-label={t("查看 {0} 的 CLI 更新指南", name)}
                              title={t("查看 {0} 的 CLI 更新指南", name)}
                              onClick={() => { void openDesktopUrl(url).catch(() => undefined); }}
                            >
                              {t("指南")}<ExternalLink size={12} aria-hidden="true"/>
                            </button>
                          )}
                        </div>
                        <div className="cli-updates-row-status" role="status">
                          {!installing && (nodeHint ?? (outcome?.status === "success" ? t("已更新至 {0}", outcome.installed)
                            : retry ? t(INSTALL_ERRORS[outcome.code]) : !supportsInstall && (url || canInstall !== false) ? manual : undefined))}
                        </div>
                      </li>
                    );
                  })}
                  {Object.entries(result.installs).map(([engine, outcome]) => outcome.status === "success" && !updates.some(update => update.engine === engine) && (
                    <li key={engine}>
                      <div className="cli-updates-row">
                        <CliMark engine={outcome.target.engine}/>
                        <div className="cli-updates-version">
                          <strong>{formatEngineDisplayName(outcome.target.engine) ?? engine}</strong>
                          <small role="status">{t("已更新至 {0}", outcome.installed)}</small>
                        </div>
                        <Check size={16} aria-hidden="true"/>
                      </div>
                    </li>
                  ))}
                </ul>
              </DesktopMenu>
            </DesktopMenuPortalContext.Provider>
          )}
        </>
      )}
      {resources}
    </footer>
  );
}
