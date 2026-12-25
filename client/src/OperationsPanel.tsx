import { SettingsPageHeader, captureSettingsPageFocus, useSettingsPageViewport } from "./SettingsPageHeader.js";
import { AvatarEditor } from "./Avatar.js";
import { useBackAction } from "./back-navigation.js";
import { useBotLabels } from "./BotReferences.js";
import { BotDashboard } from "./BotDashboard.js";
import { DiagnosticsPanel } from "./DiagnosticsPanel.js";
import { t, useLocale } from "./i18n.js";
import { botRestartStatusSchema, type BotRestartStatus, type RestartBlocker } from "../../src/client-protocol/bot-restart.js";
import { ENGINE_SETTINGS_REPAIR_HINT } from "../../src/client-protocol/engine-settings.js";
import { ArrowLeft, ChartNoAxesColumn, ChevronDown, ChevronRight, FileText, Layers, Monitor, RefreshCw, RotateCw, Search, X } from "lucide-react";
import { RuntimeHostContext } from "./RuntimeHost.js";
import { subscribeMediaQuery } from "./global-event-hub.js";
import { formatEngineDisplayName } from "./workspace-visuals.js";
import "./phone-operations.css";
import { queueRequest } from "./prompt-queue-request.js";
import { useCallback, useContext, useSyncExternalStore, useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import type { HubConnection, Bot } from "./connection.js";
type Usage = { estimatedCostUsd?: number; reportedCostRequestCount?: number; unpricedRequestCount?: number; totalCachedTokens?: number; totalInputTokens: number; totalOutputTokens: number; totalCostUsd: number; requestCount: number; unmeteredRequestCount?: number };
type OperationBot = Bot & { status?: { engine?: string; activeTurns: number; queued: number; approvals: number; usage: Usage | null; usageSource?: "current" | "last-good" | null } | null; restart?: BotRestartStatus };
type UnconfirmedRestart = { botId: string; generation: string };
type LocalRestartRequest = { previousGeneration?: string; phase?: "requesting" | "unconfirmed" };
type Status = { hub: { uptimeSeconds: number; memoryBytes: number; routes: string[]; clients: number }; instances: OperationBot[] };

const blockerLabels: Record<RestartBlocker["type"], string> = {
  run: "运行中的任务", approval: "待处理审批", async_question: "待回答的问题",
  native_choice: "待完成的引擎选择", batch: "输入整理", queue: "Bot 正在处理的队列",
  cron: "运行中的定时任务", bus: "协作请求", transport: "待完成的通信",
  native_work: "引擎后台工作或收尾",
};
function restartInProgress(restart?: BotRestartStatus) {
  return !!restart && !["none", "replaced", "cancelled"].includes(restart.phase);
}
const pageVisible = () => document.visibilityState !== "hidden";
function subscribeVisibility(notify: () => void) {
  document.addEventListener("visibilitychange", notify);
  return () => document.removeEventListener("visibilitychange", notify);
}

// /api/ops reads every worker. Follow only pending restarts, including collapsed phone cards.
// Each accepted snapshot schedules the next read if still pending. Never repeat a mutation.
function RestartMonitor({ connection, bot, apply }: {
  connection: HubConnection; bot: OperationBot; apply: (id: string, next: BotRestartStatus, source: OperationBot) => void;
}) {
  useEffect(() => {
    const lifetime = new AbortController();
    let retryMs = 2_000;
    const check = async () => {
      const request = queueRequest([lifetime.signal], 10_000);
      try {
        const result = await request.wait(connection.http(`/api/bots/${bot.id}/restart`, { signal: request.signal }));
        if (!lifetime.signal.aborted) apply(bot.id, botRestartStatusSchema.parse(result), bot);
      } catch {
        // Keep the last confirmed status during a temporary disconnect.
        if (!lifetime.signal.aborted) {
          timer = setTimeout(check, retryMs);
          retryMs = Math.min(retryMs * 2, 15_000);
        }
      } finally { request.dispose(); }
    };
    let timer = setTimeout(check, 1_500);
    return () => { clearTimeout(timer); lifetime.abort(); };
  }, [connection, bot, apply]);
  return null;
}

function RestartStatus({ restart, request }: { restart: BotRestartStatus; request?: LocalRestartRequest }) {
  const pending = restartInProgress(restart);
  const superseded = request && request.previousGeneration === restart.generation && !pending;
  const phase = superseded ? request.phase : restart.phase;
  if ((!phase || phase === "none") && !restart.maintenance) return null;
  const message = phase && phase !== "none" && {
    requesting: "正在确认重启请求。",
    unconfirmed: "重启请求尚未确认。",
    waiting: "已排定重启，正在等待 Bot 空闲。",
    retiring: "旧进程正在退出。",
    replacing: "旧进程已退出，正在等待新进程。",
    replaced: "旧进程已退出，新进程已启动。",
    cancelled: restart.maintenance ? "已取消本次重启等待。" : "已取消等待，恢复派发。",
  }[phase];
  return <div role="status">
    {message && <p>{t(message)}{pending && restart.waitedSeconds !== undefined && <> {t("已等待 {0} 秒。", restart.waitedSeconds)}</>}</p>}
    {(pending || restart.maintenance) && <p className="muted">{t("等待期间，正在进行的任务照常收到补充消息，其他新消息留在主机队列，重启后处理。")}</p>}
    {restart.maintenance && <p>{t(restart.maintenance === "host_drain" ? "主机正在等待各 Bot 收尾。" : "引擎 CLI 更新仍需要重启。")}</p>}
    {(restart.phase === "waiting" || restart.phase === "unconfirmed") && <p className="muted">
      {restart.blockers === null ? t("当前阻塞原因未知。") : restart.blockers.length === 0 ? t("此 Bot 当前没有待完成的任务或通信。") :
        t("当前阻塞项：{0}", restart.blockers.map(({ type, count }) => t("{0}（{1}）", t(blockerLabels[type]), count)).join(" · "))}
    </p>}
  </div>;
}

function operationError(message: string): string {
  switch (message) {
    case "hub_stopping": return t("Hub 正在关闭，请重新连接后再试。");
    case "bot_worker_stopping": return t("Bot 进程通信已断开，正在等待退出。请刷新服务状态。");
    case "restart_send_failed": return t("重启请求未送达。请检查服务状态后再试。");
    case "restart_confirmation_unavailable":
    case "operation_interrupted": return t("重启结果尚未确认。请先检查服务状态，再决定是否重试。");
    case "restart_cancel_stale":
    case "restart_cancel_unavailable": return t("当前无法取消这次等待，请查看最新重启状态。");
    case "restart_cancel_unconfirmed": return t("取消结果尚未确认，请刷新重启状态。");
    case "operation_failed": return t("操作失败，请查看服务详情后再试。");
    case "engine_settings_unavailable": return t(ENGINE_SETTINGS_REPAIR_HINT);
    default: return message;
  }
}

const phoneQuery = "(max-width:760px),(hover:none) and (pointer:coarse)";
const subscribePhone = (notify: () => void) => subscribeMediaQuery(phoneQuery, notify);
const isPhone = () => matchMedia(phoneQuery).matches;

function PhoneSummary({ status: { hub, instances } }: { status: Status }) {
  const counts = { activeTurns: 0, queued: 0, approvals: 0 };
  let missing = 0;
  for (const bot of instances) {
    if (!bot.online) continue;
    if (!bot.status) { missing++; continue; }
    counts.activeTurns += bot.status.activeTurns;
    counts.queued += bot.status.queued;
    counts.approvals += bot.status.approvals;
  }
  return <>
    <div className="op-totals">
      <span><strong className="op-active">{counts.activeTurns}</strong>{t("运行中")}</span>
      <span><strong>{counts.queued}</strong>{t("排队中")}</span>
      <span><strong className="op-approval">{counts.approvals}</strong>{t("待审批")}</span>
    </div>
    <div className="op-host">
      <Monitor size={17} aria-hidden="true"/><span>{t("已运行 {0} 分钟", Math.floor(hub.uptimeSeconds / 60))}</span>
      <span>{Math.round(hub.memoryBytes / 1024 / 1024)} MB</span><span>{t("{0} 台设备", hub.clients)}</span>
    </div>
    {missing > 0 && <p className="muted">{t("未计入 {0} 个状态未知的 Bot", missing)}</p>}
  </>;
}

function PhoneActivity({ bot }: { bot: OperationBot }) {
  const status = bot.status;
  if (!bot.online) return <span>{t("离线")}</span>;
  if (!status) return <span>{t("状态未知")}</span>;
  if (!status.approvals && !status.activeTurns && !status.queued) return <span>{t("空闲")}</span>;
  return <>
    {status.approvals > 0 && <span className="op-approval">{t("待确认 {0}", status.approvals)}</span>}
    {status.activeTurns > 0 && <span className="op-active">{t("运行中 {0}", status.activeTurns)}</span>}
    {status.queued > 0 && <span>{t("排队 {0}", status.queued)}</span>}
  </>;
}

function UsageSummary({ usage, engine, phone }: { usage: Usage | null; engine: string; phone: boolean }) {
  if (!usage) return <><p>{t("token 用量未知")} · {t("费用未知")}</p><p className="muted">{t("用量账本不可用，消耗未知。")}</p></>;
  const tokens = usage.totalInputTokens + usage.totalOutputTokens + (usage.totalCachedTokens ?? 0);
  // The instance ledger may include earlier engines. Keep recorded totals,
  // but an absent measurement is neither a zero-token turn nor free usage.
  const tokenText = usage.requestCount > 0 || tokens > 0 ? `${tokens.toLocaleString()} tokens` : t("token 用量未知");
  // Older records do not say whether a request had a cost, so a zero total
  // alone is unknown; only a counted reported cost makes it a measured zero.
  const costText = usage.totalCostUsd > 0 || usage.reportedCostRequestCount ? `$${phone ? usage.totalCostUsd.toLocaleString("en-US", { minimumFractionDigits: 4, maximumFractionDigits: 4 }) : usage.totalCostUsd.toFixed(4)}` : usage.estimatedCostUsd ? t("估算 {0}", `$${usage.estimatedCostUsd.toFixed(4)}`) : t("费用未知");
  return <>
    {phone ? <>
      <div className="op-usage">
        <span>{t("累计用量")}<strong>{tokenText}</strong></span>
        <span>{t("已记录费用")}<strong>{costText}</strong></span>
      </div>
      {!!usage.unmeteredRequestCount && <p>{t("{0} 次用量未知", usage.unmeteredRequestCount)}</p>}
    </> : <p>{t("已记录用量：")}{tokenText} · {costText}{usage.unmeteredRequestCount ? t(" · {0} 次用量未知", usage.unmeteredRequestCount) : ""}</p>}
    {(!!usage.estimatedCostUsd || !!usage.unpricedRequestCount) && <p className="muted">{[
      ...(usage.estimatedCostUsd && (usage.totalCostUsd > 0 || usage.reportedCostRequestCount) ? [t("估算 {0}", `$${usage.estimatedCostUsd.toFixed(4)}`)] : []),
      ...(usage.estimatedCostUsd ? [t("按 API 标价估算，不计入预算")] : []),
      ...(usage.unpricedRequestCount ? [t("{0} 次缺少价格", usage.unpricedRequestCount.toLocaleString())] : []),
    ].join(" · ")}</p>}
    <p className="muted">{t("累计记录不包含未上报的用量或费用。")}{engine === "kimi"
      ? t("Kimi 当前不提供逐轮 token 和美元费用。")
      : engine === "pi" ? t("Pi 费用按模型标价估算，订阅登录时不代表实际账单。") : engine === "omp" ? t("omp 费用按模型标价估算，订阅登录时不代表实际账单。") : engine === "opencode" ? t("OpenCode 会记录提供商返回的费用，不同供应商的上报口径可能不同。") : engine !== "claude" ? t("当前引擎不提供美元费用，美元预算无法约束其消耗。") : ""}</p>
  </>;
}
export function OperationsPanel({ connection, close, initialBot, initialView, onlyInitialBot, focusTarget }: {
  connection: HubConnection;
  close: () => void;
  initialBot?: { botId: string; name: string };
  initialView?: "dashboard";
  onlyInitialBot?: boolean;
  focusTarget?: RefObject<HTMLElement | null>;
}) {
  const singleBotId = onlyInitialBot ? initialBot?.botId : undefined;
  useLocale(); const labels = useBotLabels();
  // A sidebar dashboard keeps its own tabs and refresh control when narrowed.
  const phone = useSyncExternalStore(subscribePhone, isPhone) && !singleBotId;
  const visible = useSyncExternalStore(subscribeVisibility, pageVisible);
  const host = useContext(RuntimeHostContext) || connection.state.hostProfile?.name || connection.state.network?.host.name;
  const [query, setQuery] = useState<string | null>(null);
  const searchButton = useRef<HTMLButtonElement>(null);
  const restoreSearchFocus = useRef(false);
  const dismissSearch = () => {
    restoreSearchFocus.current = true;
    setQuery(null);
  };
  useLayoutEffect(() => {
    if (query === null && restoreSearchFocus.current) {
      restoreSearchFocus.current = false;
      searchButton.current?.focus({ preventScroll: true });
    }
  }, [query]);
  useEffect(() => { setQuery(null); }, [connection, phone]);
  const [expandedId, setExpandedId] = useState(initialBot?.botId);
  const panel = useRef<HTMLElement>(null), body = useRef<HTMLDivElement>(null), closeRef = useRef(close); closeRef.current = close;
  useSettingsPageViewport(body);
  useEffect(() => {
    const returnFocus = captureSettingsPageFocus(); panel.current?.focus();
    const key = (e: KeyboardEvent) => {
      if (e.isComposing || e.keyCode === 229) return;
      if (document.querySelector("dialog[open]")) return;
      if (e.key === "Escape") { e.preventDefault(); closeRef.current(); }
      if (e.key !== "Tab") return;
      const controls = [...(panel.current?.querySelectorAll<HTMLElement>("button:not(:disabled),input:not(:disabled),select:not(:disabled),textarea:not(:disabled),summary,[href]") ?? [])].filter((item) => item.getClientRects().length);
      const first = controls[0], last = controls.at(-1), active = document.activeElement;
      if (!panel.current?.contains(active) || active === panel.current) { e.preventDefault(); (e.shiftKey ? last : first)?.focus(); }
      else if (e.shiftKey && active === first) { e.preventDefault(); last?.focus(); }
      else if (!e.shiftKey && active === last) { e.preventDefault(); first?.focus(); }
    };
    document.addEventListener("keydown", key);
    return () => {
      document.removeEventListener("keydown", key);
      const target = focusTarget?.current;
      if (target) target.focus({ preventScroll: true });
      else returnFocus();
    };
  }, [focusTarget]);
  const [dashboard, setDashboard] = useState<{ botId: string; name: string } | undefined>(!singleBotId && initialView === "dashboard" ? initialBot : undefined);
  const [diagnostic, setDiagnostic] = useState<{ botId: string | null; name: string }>();
  const [status, setStatus] = useState<Status>();
  const [error, setError] = useState<string | UnconfirmedRestart>("");
  const [result, setResult] = useState("");
  const [busy, setBusy] = useState(false);
  const [actionBot, setActionBot] = useState<string>();
  const [restartRequests, setRestartRequests] = useState<Record<string, LocalRestartRequest>>({});
  useLayoutEffect(() => { if (body.current) body.current.scrollTop = 0; if (panel.current) panel.current.scrollTop = 0; }, [dashboard?.botId, diagnostic?.botId]);
  const back = () => {
    if (phone && !dashboard && !diagnostic && query !== null) { dismissSearch(); return; }
    if (busy) return;
    if (dashboard) setDashboard(undefined);
    else if (diagnostic) setDiagnostic(undefined);
    else close();
  };
  useBackAction(panel, back);
  const load = useCallback(async () => {
    const data = await connection.http<Status>(singleBotId ? `/api/ops?botId=${encodeURIComponent(singleBotId)}` : "/api/ops");
    // Older hosts return every Bot even when a filter is supplied.
    setStatus(singleBotId ? { ...data, instances: data.instances.filter(bot => bot.id === singleBotId) } : data);
  }, [connection, singleBotId]);
  useEffect(() => { void load().catch((e: unknown) => setError(String(e))); }, [load]);
  const act = async (work: () => Promise<void>, botId?: string) => { setActionBot(botId); setBusy(true); setError(""); setResult(""); try { await work(); } catch (e) { setError(e instanceof Error ? operationError(e.message) : t("操作失败")); } finally { setBusy(false); } };
  const applyRestart = useCallback((botId: string, restart: BotRestartStatus, source?: OperationBot) => {
    // A manual refresh or cancellation may have replaced this snapshot while the read was in flight.
    setStatus(current => current && { ...current, instances: current.instances.map(bot =>
      bot.id === botId && (!source || source === bot) ? { ...bot, restart } : bot) });
  }, []);
  const readRestart = async (botId: string, generation?: string) => {
    const restart = botRestartStatusSchema.parse(await connection.http(`/api/bots/${botId}/restart`, generation
      ? { method: "DELETE", body: JSON.stringify({ generation }) }
      : undefined));
    applyRestart(botId, restart);
    return restart;
  };
  const restartBot = async (bot: OperationBot) => {
    const latest = bot.restart && await readRestart(bot.id);
    if (restartInProgress(bot.restart) || restartInProgress(latest)) return;
    if (!window.confirm(t("安排 {0} 在当前任务完成后重启？", bot.name))) return;
    // The Hub keeps the last completed generation until it observes a new one.
    const markRequest = (phase?: LocalRestartRequest["phase"]) => {
      if (latest) setRestartRequests(current => ({ ...current, [bot.id]: { previousGeneration: latest.generation, phase } }));
    };
    markRequest("requesting");
    try {
      const receipt = await connection.http<{ ok: boolean; result?: { text: string }; error?: string }>(`/api/bots/${bot.id}/restart`, {
        method: "POST", body: JSON.stringify({ receiptId: `restart_${crypto.randomUUID()}` }),
      });
      if (!receipt.ok) throw new Error(receipt.error ?? t("未安排重启"));
      const current = latest && await readRestart(bot.id);
      markRequest();
      if (!current || current.phase === "none" || current.generation === latest?.generation) {
        setResult(receipt.result?.text ?? t("已安排空闲后重启"));
      }
    } catch (error) {
      const uncertain = error instanceof Error && ["restart_confirmation_unavailable", "operation_interrupted"].includes(error.message);
      markRequest(uncertain ? "unconfirmed" : undefined);
      const observed = bot.restart && await readRestart(bot.id).catch(() => undefined);
      // Only a newly observed attempt can resolve a lost receipt. The previous success is unrelated.
      if (uncertain && observed?.generation && observed.generation !== latest?.generation) {
        setError({ botId: bot.id, generation: observed.generation });
        return;
      }
      throw error;
    }
  };
  const cancelRestart = async (bot: OperationBot) => {
    const generation = bot.restart?.generation;
    if (!generation || !window.confirm(t("取消 {0} 的这次重启等待并恢复派发？正在运行的任务会继续。", bot.name))) return;
    try { await readRestart(bot.id, generation); }
    catch (error) { await readRestart(bot.id).catch(() => undefined); throw error; }
  };


  const overview = phone && !dashboard && !diagnostic;
  const needle = overview ? query?.trim().toLowerCase() : "";
  // Filter the displayed rows only. Hidden Bots still need their restart monitor.
  const matches = needle && status ? new Set(status.instances.filter(bot =>
    [labels.get(bot.id), bot.name, bot.model, formatEngineDisplayName(bot.engine)]
      .some(value => value?.toLowerCase().includes(needle))).map(bot => bot.id)) : null;
  const title = phone ? t("Bot 运行状态") : t("运行状态");
  const logs = () => void act(async () => setResult((await connection.http<{ text: string }>("/api/ops/logs")).text));
  const audit = () => setDiagnostic({ botId: null, name: "Hub" });
  const confirmed = typeof error !== "string" && status?.instances.some(bot =>
    bot.id === error.botId && bot.restart?.generation === error.generation &&
    (bot.restart.phase === "replaced" || bot.restart.phase === "cancelled"));
  const feedback = <>
    {result && <pre className="operation-log">{result}</pre>}
    {error && !confirmed && <p className="error-text" role="alert">{typeof error === "string" ? error : operationError("restart_confirmation_unavailable")}</p>}
  </>;
  const inlineFeedback = phone && actionBot && (!matches || matches.has(actionBot))
    && status?.instances.some(bot => bot.id === actionBot);
  const cards = !dashboard && !diagnostic && status?.instances.map(bot => {
    const expanded = !phone || expandedId === bot.id;
    const name = labels.get(bot.id) ?? bot.name;
    return <article className="operation-bot" key={bot.id} hidden={!!matches && !matches.has(bot.id)}>
      {visible && !busy && restartInProgress(bot.restart) &&
        <RestartMonitor connection={connection} bot={bot} apply={applyRestart}/>}
      {phone ? <button type="button" className="op-toggle" aria-expanded={expanded} onClick={() => setExpandedId(expanded ? undefined : bot.id)}>
        <span className="op-identity">
          <strong>{name}</strong>
          <small>{[formatEngineDisplayName(bot.engine), bot.model].filter(Boolean).join(" · ")}</small>
        </span>
        <span className="op-activity">
          <PhoneActivity bot={bot}/>
          {!expanded && restartInProgress(bot.restart) && <span>{t("查看重启状态")}</span>}
        </span>
        {expanded ? <ChevronDown size={17}/> : <ChevronRight size={17}/>}
      </button> : <header><strong><i className={`status-dot ${bot.online ? "online" : ""}`}/> {name}</strong><small>{bot.engine} · {bot.model}</small></header>}
      <AvatarEditor kind="bot" id={bot.id} name={name} label={t("Bot 头像")}/>
      {expanded && <>
        {bot.status && <>
          {!phone && <p>{bot.status.activeTurns} {t("个运行中 ·")}{bot.status.queued} {t("个排队 ·")}{bot.status.approvals} {t("项待确认")}</p>}
          <UsageSummary usage={bot.status.usage} engine={bot.status.engine ?? bot.engine} phone={phone}/>
          {bot.status.usageSource === "last-good" && <p className="muted">{t("当前账本不可读，正在展示最近有效备份，数据可能较旧。")}</p>}
        </>}
        {bot.restart && <RestartStatus restart={bot.restart} request={restartRequests[bot.id]}/>}
        <div className="quick-actions">
          {!singleBotId && <button onClick={() => setDashboard({ botId: bot.id, name: bot.name })}>{phone && <ChartNoAxesColumn size={17}/>}{t("详细概览")}</button>}
          <button onClick={() => setDiagnostic({ botId: bot.id, name: bot.name })}>{phone && <FileText size={17}/>}{t("运行记录")}</button>
          <button disabled={(!bot.online && !bot.managed) || busy} onClick={() => { void act(async () => setResult((await connection.http<{ text: string }>(`/api/bots/${bot.id}/service-status`)).text), bot.id); }}>{phone && <Layers size={17}/>}{t("服务详情")}</button>
          <button className="op-restart" disabled={(!bot.online && !bot.managed) || busy} onClick={() => { void act(() => restartBot(bot), bot.id); }}>
            {phone && <RotateCw size={17}/>}{restartInProgress(bot.restart) ? t("查看重启状态") : t("空闲后重启")}
          </button>
          {bot.restart?.canCancel && <button type="button" disabled={busy} onClick={() => { void act(() => cancelRestart(bot), bot.id); }}>{t("取消等待并恢复派发")}</button>}
        </div>
      </>}
      {inlineFeedback && actionBot === bot.id && feedback}
    </article>;
  });
  return <div className="modal-scrim settings-page-scrim">
    <section ref={panel} tabIndex={-1} className={`settings-panel operations-panel mobile-settings-page${overview ? " phone-ops" : ""}`} role="dialog" aria-modal="true" aria-label={title}
      onKeyDown={e => {
        if (e.key === "Escape" && overview && query !== null && !e.nativeEvent.isComposing && e.keyCode !== 229 && !document.querySelector("dialog[open]")) {
          e.preventDefault(); e.stopPropagation(); dismissSearch();
        }
      }}>
      {overview ? <header className="settings-page-header">
        <button type="button" className="icon-button settings-page-back" aria-label={t("返回")} onClick={back}><ArrowLeft size={21}/></button>
        <h2><span className="op-title">{title}</span>{host && <span className="op-title-host" title={host}>{host}</span>}</h2>
        <button type="button" className="icon-button" aria-label={t("刷新状态")} disabled={busy} onClick={() => void act(load)}><RefreshCw size={20}/></button>
      </header> : <SettingsPageHeader title={title} closeLabel={t("关闭运行状态")} close={close} back={back}/>}
      <div ref={body} className="operations-body">
        {singleBotId && initialBot && <div hidden={!!diagnostic} className="single-bot-dashboard">
          <BotDashboard key={singleBotId} connection={connection} {...initialBot} records={() => setDiagnostic(initialBot)}
            statusTab={{
              disabled: busy || (!status && !error),
              refresh: () => void act(load),
              content: <>
                {status ? status.instances.length
                  ? cards
                  : <p role="status">{t("此 Bot 已不可用，请选择其他 Bot")}</p>
                  : !error && <p role="status">{t("正在读取…")}</p>}
                {feedback}
              </>,
            }}/>
        </div>}
        {dashboard ? <BotDashboard key={dashboard.botId} connection={connection} {...dashboard} back={() => setDashboard(undefined)} records={() => { setDiagnostic(dashboard); setDashboard(undefined); }}/>
          : diagnostic ? <DiagnosticsPanel key={diagnostic.botId ?? "hub"} connection={connection} {...diagnostic} back={() => setDiagnostic(undefined)}/>
          : !singleBotId && <>
            {phone ? status && <>
              <PhoneSummary status={status}/>
              <div className="op-filter">
                {query === null ? <>
                  <h3>{t("全部 Bot")} <span>{status.instances.length}</span></h3>
                  <button type="button" className="icon-button" ref={searchButton} aria-label={t("搜索 Bot 名称或模型")} onClick={() => setQuery("")}><Search size={18}/></button>
                </> : <>
                  <input type="search" autoFocus value={query} aria-label={t("搜索 Bot 名称或模型")} placeholder={t("搜索 Bot 名称或模型")}
                    onChange={e => setQuery(e.currentTarget.value)}/>
                  <button type="button" className="icon-button" aria-label={t("取消")} onClick={dismissSearch}><X size={18}/></button>
                </>}
              </div>
              <div className="op-list">
                {cards}
                {matches?.size === 0 && <p className="op-empty muted" role="status">{t("没有匹配的 Bot")}</p>}
              </div>
              <div className="op-links">
                <button onClick={logs} aria-label={t("查看只读日志")}><FileText size={17}/>{t("只读日志")}</button>
                <button onClick={audit} aria-label={t("查看 Hub 审计")}><Monitor size={17}/>{t("主机审计")}</button>
              </div>
            </> : <>
              <button disabled={busy} onClick={() => { void act(load); }}>{t("刷新状态")}</button>
              {status && <>
                <h3>Hub</h3>
                <div className="operation-metrics">
                  <span>{t("已运行 {0} 分钟", Math.floor(status.hub.uptimeSeconds / 60))}</span>
                  <span>{Math.round(status.hub.memoryBytes / 1024 / 1024)} MB</span>
                  <span>{status.hub.clients} {t("个设备连接")}</span>
                </div>
                <button onClick={logs}>{t("查看只读日志")}</button>
                <button onClick={audit}>{t("查看 Hub 审计")}</button>
                <h3>{t("实例")}</h3>
                {cards}
              </>}
            </>}
            {!inlineFeedback && feedback}
          </>}
      </div>
    </section>
  </div>;
}
