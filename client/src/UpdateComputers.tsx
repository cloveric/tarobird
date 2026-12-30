import { Check, ChevronRight, Laptop, Monitor, Server } from "lucide-react";
import { useEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import { openDesktopUrl, isDesktop } from "./desktop-bridge.js";
import { getLocale, t, useLocale } from "./i18n.js";
import { updateErrorMessage } from "./update-errors.js";
import { APP_ONLY_ID, type ComputerRow, type FleetState, type UpdateFleet } from "./update-fleet.js";
import "./update-computers.css";

const guide = () => `https://github.com/cloveric/tarobird/blob/main/docs/client/update-computers${{ zh: ".zh-CN", ja: ".ja", en: "" }[getLocale()]}.md`;

export function useFleet(fleet: UpdateFleet): FleetState { return useSyncExternalStore(fleet.subscribe, fleet.snapshot); }

function ComputerIcon({ row }: { row: ComputerRow }) {
  // Small desktop boxes have no screen of their own.
  if (/mini\b|mac ?studio|\bnuc\b/i.test(row.name) && (!row.kind || row.kind === "app")) return <span className="update-computer-icon" aria-hidden="true"><svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round"><rect x="2.5" y="7" width="19" height="10" rx="2.6"/><path d="M6.4 13.4h.01"/></svg></span>;
  const Icon = row.kind === "cli" || row.kind === "docker" ? Server : /book|laptop|thinkpad|笔记本/i.test(row.name) ? Laptop : Monitor;
  return <span className="update-computer-icon" aria-hidden="true"><Icon size={18} strokeWidth={1.7}/></span>;
}
function detail(row: ComputerRow): { text: string; tone?: "wait" | "error" } {
  const version = row.version ?? "";
  switch (row.state) {
    case "queued": return { text: t("最后更新，会重启一次") };
    case "opening": return { text: t("正在打开 TaroBird…") };
    case "starting": return { text: t("正在检查更新…") };
    case "downloading": return { text: row.percent === undefined ? t("正在下载更新…") : t("正在下载 {0}%", String(row.percent)) };
    case "waiting": return { text: row.running ? t("等 {0} 个任务做完再更新", String(row.running)) : t("等任务做完再更新"), tone: "wait" };
    case "installing": return { text: t("正在安装，会重启一次") };
    case "closed": return { text: t("先打开那台电脑上的 TaroBird"), tone: "wait" };
    case "failed": return { text: updateErrorMessage(row.error ?? "github_update_failed"), tone: "error" };
    case "old": return { text: t("版本较旧，先在那台电脑手动更新一次") };
    case "unknown": return { text: t("正在读取…") };
    default: return { text: row.running && row.state === "available" ? t("{0} · {1} 个任务在跑", version, String(row.running)) : version };
  }
}
function Guide() {
  return isDesktop() ? <button type="button" className="update-computer-link" onClick={() => { void openDesktopUrl(guide()); }}>{t("手动更新")}</button>
    : <a className="update-computer-link" href={guide()} target="_blank" rel="noopener noreferrer">{t("手动更新")}</a>;
}
/** The right side: a state in words, or the one thing that can be done now. */
function RowEnd({ row, fleet }: { row: ComputerRow; fleet: UpdateFleet }) {
  switch (row.state) {
    case "available": return <span className="update-computer-state">{t("可更新")}</span>;
    case "latest": return <span className="update-computer-state">{t("已是最新")}</span>;
    case "updated": return <span className="update-computer-state is-done"><Check size={14} aria-hidden="true"/>{t("已更新")}</span>;
    case "queued": return <span className="update-computer-state">{t("排队中")}</span>;
    case "offline": return <span className="update-computer-state">{t("离线")}</span>;
    case "waiting": case "closed": return <button type="button" onClick={() => { void fleet.skip(row.id); }} aria-label={t("跳过 {0}", row.name)}>{t("跳过")}</button>;
    case "failed": return <button type="button" onClick={() => { void fleet.start(row.id); }} aria-label={t("重试更新 {0}", row.name)}>{t("重试")}</button>;
    case "manual": case "old": return <Guide/>;
    default: return null;
  }
}

/** Every computer of the owner with its version, and one button for all of them.
 * `localEnd` replaces the state of this computer while its own update, started
 * only here, offers something to press. */
export function UpdateComputers({ fleet, idle, localEnd, localDetail, storeUpdates = true, heading }: {
  fleet: UpdateFleet; /** Shown in place of the button when there is nothing to update. */ idle?: ReactNode;
  localEnd?: ReactNode; localDetail?: string; /** Phones get their App from a store. */ storeUpdates?: boolean; heading: string;
}) {
  useLocale();
  const state = useFleet(fleet), [notesOpen, setNotesOpen] = useState(false);
  useEffect(() => { void fleet.refresh(); }, [fleet]);
  const { target, notes, running } = state, single = state.updatable === 1;
  // For this computer alone its own row has the button.
  const startable = state.updatable > 1 || state.rows.some(row => !row.local && (row.state === "available" || row.state === "failed"));
  return <>
    <header className="update-computers-head">
      <div>
        <h3>{heading}</h3>
        <p className="muted" role="status">{running
          ? <>{target ? t("正在更新到 {0}", target) : t("正在更新")}{state.total > 1 && <> · {t("已完成 {0} / {1}", String(state.done), String(state.total))}</>}</>
          : target ? <>{t("新版本 {0}", target)}{notes && <> · <button type="button" className="update-computer-link" aria-expanded={notesOpen} onClick={() => setNotesOpen(open => !open)}>{t("更新说明")}<ChevronRight size={12} aria-hidden="true"/></button></>}</>
          : state.rows.some(row => row.state === "old") ? t("有电脑要先手动更新一次") : t("已是最新版本")}</p>
      </div>
      {running ? <button type="button" onClick={() => { void fleet.stop(); }}>{t("停止")}</button>
        : startable ? <button type="button" className="primary" onClick={() => { void fleet.startAll(); }}>{single ? t("更新") : t("全部更新")}</button> : idle}
    </header>
    {notesOpen && notes && !running && <pre className="update-notes">{notes}</pre>}
    <ul className="update-computers" aria-label={t("电脑")}>{state.rows.map(row => {
      const own = row.local && !row.busy, { text, tone } = own && localDetail ? { text: localDetail, tone: undefined } : detail(row);
      return <li key={row.id} data-state={row.state}>
        <ComputerIcon row={row}/>
        <div className="update-computer-text">
          <strong><span>{row.name}</span>{row.local && row.id !== APP_ONLY_ID && <span className="update-computer-here">{t("这台")}</span>}</strong>
          {text && <small data-tone={tone}>{text}</small>}
          {row.state === "downloading" && <span className="update-computer-bar" aria-hidden="true"><i className={row.percent === undefined ? "is-indeterminate" : ""} style={row.percent === undefined ? undefined : { width: `${row.percent}%` }}/></span>}
        </div>
        <div className="update-computer-end">{own && localEnd ? localEnd : <RowEnd row={row} fleet={fleet}/>}</div>
      </li>;
    })}</ul>
    <p className="muted update-computers-note">{t("任务做完才会重启，聊天记录和 Bot 都保留。")}{storeUpdates && t("手机在应用商店更新。")}</p>
  </>;
}
