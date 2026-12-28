import { useEffect, useState, useSyncExternalStore } from "react";
import { ChevronDown, Square } from "lucide-react";
import type { Message } from "../../src/client-protocol/index.js";
import type { PromptQueueSnapshot } from "../../src/client-protocol/prompt-queue.js";
import { backgroundTaskNotice } from "../../src/client-protocol/background-task.js";
import { isRunActive, nativeRun, type RunSummary } from "../../src/client-protocol/run.js";
import { runPlanPreview, type RunPlanPreview } from "../../src/client-protocol/run-plan.js";
import type { HubConnection } from "./connection.js";
import { HubHttpError } from "./http-error.js";
import { GoalMark, type GoalTarget } from "./GoalToggle.js";
import { queuePreview } from "./PromptQueue.js";
import { RunPlanList, summarizeRunPlan } from "./RunPlanPanel.js";
import { goalObjective, runEntryTitle, runPhaseLabel } from "./run-presentation.js";
import { STOP_CONFIRMATION_MS } from "./run-stop.js";
import { GoalStopConflict, type TurnStopRequest } from "./use-turn-stop.js";
import { t, useLocale } from "./i18n.js";
import "./goal-dock.css";

type Goal = {
  target: GoalTarget; botId: string; conversationId: string; source: string;
  objective: string; run: RunSummary; preview?: RunPlanPreview; parallel: boolean;
};

// A newer ordinary reply can run alongside the goal. Look for each independently
// in the conversation snapshot, even when the reply has scrolled out of view.
export function composerRuns(messages: readonly Message[], conversationId: string) {
  let plan: { messageId: string; botId: string; runId: string; preview: RunPlanPreview } | undefined;
  let goal: Goal | undefined;
  let running = 0;
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i]!;
    if (message.conversationId !== conversationId || message.authorType !== "bot" || message.historyContext ||
      message.forwardedFrom || message.status === "error" || message.status === "deleted") continue;
    if (message.status === "streaming" || message.status === "pending") running++;
    if (plan && (goal || message.status !== "streaming")) continue;
    for (let j = message.blocks.length - 1; j >= 0; j--) {
      const block = message.blocks[j]!;
      if (block.type !== "card" || block.extra?.scopedRun !== undefined || !block.extra?.nativeRun) continue;
      const run = nativeRun(block);
      if (!run || !isRunActive(run.phase) || run.endedAt != null) continue;
      const preview = runPlanPreview(block, run);
      if (!plan && preview && !(run.phase === "stopping" && block.elements.some(e => e.id === "run_goal_banner"))) plan = { messageId: message.id, botId: message.authorId, runId: run.id, preview };
      if (!goal && message.status === "streaming" && run.phase !== "stopping" && !backgroundTaskNotice(block)) {
        const objective = goalObjective(block.elements.find((e, index) => index > 0 && e.type === "markdown" && e.id === "run_goal_banner"));
        if (objective) goal = {
          target: { messageId: message.id, runId: run.id }, conversationId, botId: message.authorId,
          source: message.replyTo ?? run.id, objective, run, preview, parallel: false,
        };
      }
      if (goal && plan) break;
    }
  }
  if (goal) goal.parallel = running > 1;
  return { goal, plan };
}

// PromptQueue owns the read and the controls. Share its current snapshot only
// with this goal, without another poll or a Workspace render on each update.
export function createGoalQueue() {
  let current: { snapshot: PromptQueueSnapshot; open: () => void } | undefined;
  const listeners = new Set<() => void>();
  return {
    get: () => current,
    set(snapshot: PromptQueueSnapshot | undefined, open: () => void) {
      current = snapshot ? { snapshot, open } : undefined;
      listeners.forEach(listener => listener());
    },
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
  };
}

export function GoalDock({ goal, queue, requestStop, connection, botName, expanded, toggle }: {
  goal: Goal; queue: ReturnType<typeof createGoalQueue>; requestStop: TurnStopRequest; expanded: boolean; toggle: () => void; connection: HubConnection; botName?: string;
}) {
  useLocale();
  const pending = useSyncExternalStore(queue.subscribe, queue.get);
  const waiting = pending?.snapshot.items.filter(item => item.state === "queued") ?? [];
  const { run, objective, preview } = goal;
  const awaiting = run.phase === "waiting_approval" || run.phase === "waiting_answer";
  const retrying = run.current?.name === "engine_retry";
  const live = !awaiting && !retrying && run.phase !== "delivering" && run.current?.status !== "waiting";
  const phase = run.current && run.phase === "working" ? runEntryTitle(run.current) : runPhaseLabel(run.phase);
  const label = live ? t("目标进行中") : phase;
  const progress = preview && summarizeRunPlan({ ...preview, live: true });

  return <section className={`run-plan-dock goal-dock ${expanded ? "is-expanded" : "is-collapsed"}`} aria-label={t("当前目标")}>
    <div className="goal-dock-bar">
      <button type="button" className="run-plan-dock-header" aria-expanded={expanded}
        title={expanded ? t("收起目标") : t("展开目标")} onClick={toggle}>
        <GoalMark live={live} awaiting={awaiting}/>
        <span className="run-plan-heading">
          <span className="run-plan-title">{label}</span>
          <ChevronDown className="run-plan-chevron" size={14} aria-hidden="true"/>
          <span className="run-plan-subtitle">{[botName, expanded ? (live ? phase : "") : objective].filter(Boolean).join(" · ")}</span>
        </span>
        {progress && <span className="run-plan-count">{progress.countLabel}</span>}
      </button>
      {pending && waiting.length > 0 && <button type="button" className="goal-dock-pending"
        aria-label={t("管理待执行消息，共 {0} 条", waiting.length)} aria-haspopup="dialog" onClick={pending.open}>
        <span className="run-plan-count">{t("待执行 {0}", waiting.length)}</span>
      </button>}
      {!connection.isReadOnly && <GoalStop key={run.id} goal={goal} requestStop={requestStop}/>}
    </div>
    {expanded && <div className="run-plan-dock-body" tabIndex={0}>
      <div className="goal-dock-objective">{objective}</div>
      {preview && <RunPlanList items={preview.items} runId={run.id} mode="live"/>}
      {waiting.length > 0 && <div className="goal-dock-queue">
        <strong>{t("待执行消息")}</strong>
        <ol>{waiting.map(({ message, paused }) => <li key={message.id}>
          {paused && <span>{t("已暂停")} · </span>}{queuePreview(message)}
        </li>)}</ol>
      </div>}
    </div>}
  </section>;
}

function GoalStop({ goal, requestStop }: { goal: Goal; requestStop: TurnStopRequest }) {
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!stopping) return;
    const timer = setTimeout(() => {
      setStopping(false);
      setError(t("尚未收到停止确认。请核对运行状态，需要时可再次停止。"));
    }, STOP_CONFIRMATION_MS);
    return () => clearTimeout(timer);
  }, [stopping]);
  const stop = async () => {
    setError("");
    try {
      await requestStop(goal.conversationId, goal.botId, () => setStopping(true), goal.target);
    } catch (cause) {
      setStopping(false);
      setError(cause instanceof GoalStopConflict ? t("目标状态已变化，请核对后再试。")
        : cause instanceof HubHttpError && cause.status === 404 ? t("请更新主机以单独停止目标。")
        : t("尚未收到停止确认。请核对运行状态，需要时可再次停止。"));
    }
  };
  return <>
    <button type="button" className="goal-dock-stop" disabled={stopping} onClick={() => void stop()}>
      <Square size={10} fill="currentColor" aria-hidden="true"/>{stopping ? t("正在停止") : t("停止")}
    </button>
    {error && <div role="status" className="goal-dock-notice">{error}</div>}
  </>;
}
