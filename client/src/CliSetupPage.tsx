import { ArrowRight, Check, CircleCheck, Copy, ExternalLink, RefreshCw, SquareTerminal } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import type { HostEngine } from "../../src/client-protocol/engine-settings.js";
import { firstRunArt } from "./bot-avatar-images.js";
import { BrandIcon } from "./BotName.js";
import { CLI_SETUP, detectClis, SETUP_PLATFORMS, signInCommand, type EngineRows, type SetupPlatform } from "./cli-setup.js";
import { writeClipboardText } from "./clipboard-write.js";
import type { HubConnection } from "./connection.js";
import { CreationDialog } from "./CreationDialog.js";
import { CustomAgentRegistrationDialog } from "./CustomAgentsSettings.js";
import { openDesktopUrl } from "./desktop-bridge.js";
import { EngineSettings } from "./EngineSettings.js";
import { t, useLocale } from "./i18n.js";
import { resolveModelBrand } from "./model-brand.js";
import { NEW_BOT_ENGINE_LABELS } from "./new-bot-hints.js";
import "./new-bot.css";
import "./cli-setup.css";

const order = Object.keys(NEW_BOT_ENGINE_LABELS).filter((id): id is HostEngine => id in CLI_SETUP);
const platforms = Object.keys(SETUP_PLATFORMS) as SetupPlatform[];
// The command line under the name already says `omp`.
const label = (id: HostEngine) => id === "omp" ? "oh-my-pi" : NEW_BOT_ENGINE_LABELS[id];

function Mark({ engine }: { engine: HostEngine }) {
  const brand = resolveModelBrand({ engine })?.brand;
  return <span className="cli-setup-mark" data-model-brand={brand}>{brand ? <BrandIcon brand={brand}/> : <SquareTerminal size={18} aria-hidden="true"/>}</span>;
}

/** First run: a card over the main window, framed like the first-Bot card that
 * follows it. It names the CLIs this computer has; without any, it explains the
 * vendors' own installers. It installs nothing and promises no one-click installation. */
export function CliSetupPage({ connection, rows: initial, next, skip }: {
  connection: HubConnection; rows: EngineRows; next: () => void; skip: () => void;
}) {
  useLocale();
  const state = useSyncExternalStore(listener => connection.subscribe(listener), () => connection.state);
  const host = state.hostPlatform && state.hostPlatform in SETUP_PLATFORMS ? state.hostPlatform as SetupPlatform : "darwin";
  const [rows, setRows] = useState(initial), [platform, setPlatform] = useState(host), [picked, setPicked] = useState<HostEngine>();
  const [checking, setChecking] = useState(false), [notice, setNotice] = useState<"missing" | "failed">(), [copy, setCopy] = useState<{ text: string; failed?: true }>();
  const [dialog, setDialog] = useState<"agent" | "path">(), [pathsBusy, setPathsBusy] = useState(false);
  const [chosen, setChosen] = useState(0), steps = useRef<HTMLElement>(null);
  const heading = useRef<HTMLHeadingElement>(null), request = useRef<AbortController>(undefined), detail = useId();
  const executable = (id: HostEngine) => { const row = rows.find(item => item.id === id); return row?.available ? row.executable ?? "" : undefined; };
  const installed = order.filter(id => executable(id) !== undefined), ready = installed.length > 0;
  const selected = picked ?? installed[0] ?? "claude", present = installed.includes(selected);
  const online = state.status === "online", engine = CLI_SETUP[selected];
  const system = platform === "win32" ? "win32" : "unix", command = engine.install[system];
  const run = present ? signInCommand(selected, executable(selected), host === "win32") : engine.run[system];
  const copied = (text: string) => copy?.text === text && !copy.failed;
  const copyText = (text: string) => { void writeClipboardText(text).then(() => setCopy({ text }), () => setCopy({ text, failed: true })); };
  useLayoutEffect(() => { heading.current?.focus({ preventScroll: true }); }, [ready]);
  useLayoutEffect(() => () => request.current?.abort(), []);
  // In a narrow window the steps follow the list: show those just asked for.
  useLayoutEffect(() => {
    if (chosen) steps.current?.scrollIntoView({ block: "nearest", behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });
  }, [chosen]);
  useEffect(() => {
    if (!copy || copy.failed) return;
    const timer = setTimeout(() => setCopy(undefined), 2000); return () => clearTimeout(timer);
  }, [copy]);
  const check = async (refresh: boolean) => {
    request.current?.abort();
    const current = request.current = new AbortController();
    setChecking(true); setNotice(undefined);
    try {
      const result = await detectClis(connection, refresh, current.signal);
      if (current.signal.aborted) return;
      const found = result.rows.some(row => row.available);
      if (result.usable && !found) { next(); return; }
      setRows(result.rows);
      if (!found) setNotice("missing"); else if (!ready) { setPicked(undefined); setCopy(undefined); }
    } catch { if (!current.signal.aborted) setNotice("failed"); }
    finally { if (request.current === current) setChecking(false); }
  };
  const commandBox = (text: string, name: string) => <div className="cli-setup-code"><code>{text}</code><button type="button" aria-label={copied(text) ? t("已复制") : name} title={copied(text) ? t("已复制") : name} onClick={() => copyText(text)}>
    {copied(text) ? <Check size={15} aria-hidden="true"/> : <Copy size={15} aria-hidden="true"/>}</button></div>;
  const docs = (className: string) => <button type="button" className={className} onClick={() => { void openDesktopUrl(engine.docs).catch(() => undefined); }}>{t("打开官网文档")}<ExternalLink size={13} aria-hidden="true"/></button>;
  return <div className="cli-setup-page"><section className="cli-setup-content" role="dialog" aria-modal="true" aria-labelledby={`${detail}-heading`}>
    <header className="creation-intro"><img src={firstRunArt} alt="" draggable={false}/><div>
      <h1 ref={heading} id={`${detail}-heading`} tabIndex={-1}>{ready ? t("已检测到可用的 AI 命令行工具（CLI）") : t("安装并登录一个 AI 命令行工具（CLI）")}</h1>
      <p>{ready ? t("可以直接用来创建 Bot。想再装别的，点名字看步骤。") : t("这台电脑上还没检测到 CLI。TaroBird 不内置模型，用的是你自己的 CLI 和账号，任选一款装好就行。")}</p>
    </div></header>
    <div className="cli-setup-body">
    <div className="cli-setup-grid" role="group" aria-label={t("支持的 AI 命令行工具")}>
      {[...installed, ...order.filter(id => !installed.includes(id))].map(id => { const row = rows.find(item => item.id === id);
        return <button key={id} type="button" data-engine={id} aria-pressed={id === selected} aria-controls={detail} onClick={() => { setPicked(id); setCopy(undefined); setChosen(count => count + 1); }}>
          <Mark engine={id}/><strong>{label(id)}</strong>{row?.available ? <small data-found=""><Check size={13} aria-hidden="true"/>{t("已检测到")}</small> : <small>{row?.platformUnsupported ? t("当前系统暂不支持") : t(CLI_SETUP[id].vendor)}</small>}
        </button>; })}
    </div>
    <section ref={steps} id={detail} className="cli-setup-detail" aria-labelledby={`${detail}-title`}>
      <header>
        <h2 id={`${detail}-title`}><Mark engine={selected}/>{label(selected)}</h2>
        {!present && <div className="cli-setup-platforms" role="group" aria-label={t("安装步骤对应的系统")}>
          {platforms.map(id => <button key={id} type="button" aria-pressed={platform === id} onClick={() => { setPlatform(id); setCopy(undefined); }}>{SETUP_PLATFORMS[id]}</button>)}
        </div>}
      </header>
      {present ? <>
        <p className="cli-setup-present"><CircleCheck size={16} aria-hidden="true"/>{t("已安装在这台电脑上。")}</p>
        <div className="cli-setup-signin"><h3>{engine.run.slashLogin ? t("还没登录的话，运行后输入 /login 登录") : t("还没登录的话，运行并按提示登录")}</h3>{commandBox(run, t("复制登录命令"))}</div>
      </> : <><p className="cli-setup-before">{t(engine.before)}</p>
      <ol>
        <li><h3>{command ? platform === "win32" ? t("在 PowerShell 里安装") : t("在终端里安装") : t("从官网下载安装")}</h3>{command ? commandBox(command, t("复制安装命令")) : docs("secondary")}</li>
        <li><h3>{engine.run.slashLogin ? t("运行后输入 /login 登录") : t("运行并按提示登录")}</h3>{commandBox(run, t("复制登录命令"))}</li>
      </ol></>}
      {copy?.failed && <p role="alert" className="error-text">{t("复制失败，请选择文字后复制。")}</p>}
      {(present || command) && docs("cli-setup-link")}
    </section>
    </div>
    <footer>
      <p className="cli-setup-notice" role="status">{checking ? t("正在检测这台电脑上的 CLI…") : !online ? t("连接中断，恢复后可重新检测。")
      : notice === "missing" ? t("还没有检测到可用的 CLI。请确认安装已完成，或指定程序路径。") : notice === "failed" ? t("这次检测没有完成，请重试。") : ""}</p>
      <button type="button" className="cli-setup-link" disabled={!online} onClick={() => setDialog("path")}>{t("装过了但没检测到？")}</button>
      {state.customAgentsAvailable && <button type="button" className="cli-setup-link" disabled={!online} onClick={() => setDialog("agent")}>{t("用其他 CLI（ACP）")}</button>}
      {ready && <button type="button" className="cli-setup-link" disabled={checking || !online} onClick={() => void check(true)}>{t("重新检测")}</button>}
      <button type="button" className="cli-setup-skip" onClick={skip}>{t("先跳过")}</button>
      {ready ? <button key="next" type="button" className="primary" onClick={next}>{t("下一步：创建 Bot")}<ArrowRight size={15} aria-hidden="true"/></button>
      : <button key="check" type="button" className="primary" disabled={checking || !online} onClick={() => void check(true)}><RefreshCw size={15} className={checking ? "spin" : undefined} aria-hidden="true"/>{t("装好了，重新检测")}</button>}
    </footer>
  </section>
  {dialog === "agent" && <CustomAgentRegistrationDialog connection={connection} close={() => setDialog(undefined)} onSaved={() => { setDialog(undefined); void check(false); }}/>}
  {dialog === "path" && <CreationDialog title={t("指定程序路径")} close={() => setDialog(undefined)} closeLabel={t("返回")} back busy={pathsBusy} className="bot-setup cli-setup-paths">
    <EngineSettings connection={connection} active allowBackgroundReads onBusy={setPathsBusy} onDetected={ids => { if (ids.some(id => !installed.includes(id))) { setDialog(undefined); void check(false); } }} onSaved={() => { setDialog(undefined); void check(false); }}/>
  </CreationDialog>}
  </div>;
}
