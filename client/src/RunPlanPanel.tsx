import { useEffect, useState } from "react";
import { AlertCircle, Check, CheckCircle2, ChevronDown, ListTodo, LoaderCircle, Minus, X } from "lucide-react";
import type { RunPlanItem } from "../../src/client-protocol/run-plan.js";
import { t, useLocale } from "./i18n.js";

type PresentedPlanItem = {
  content: string;
  visualStatus: "completed" | "skipped" | "in_progress" | "failed" | "pending";
};

function presentPlanItem(item: RunPlanItem): PresentedPlanItem {
  if (item.status === "pending" && /^\[failed\]\s*/i.test(item.content)) {
    const stripped = item.content.replace(/^\[failed\]\s*/i, "").trim();
    return { content: stripped || item.content, visualStatus: "failed" };
  }
  if (item.status === "completed" && /^\[skipped\]\s*/i.test(item.content)) {
    const stripped = item.content.replace(/^\[skipped\]\s*/i, "").trim();
    return { content: stripped || item.content, visualStatus: "skipped" };
  }
  return { content: item.content, visualStatus: item.status };
}

function summarizeRunPlan({
  items,
  total: totalProp,
  completed: completedProp,
  truncated: truncatedProp,
  live,
}: {
  items: readonly RunPlanItem[];
  total?: number;
  completed?: number;
  truncated?: boolean;
  live: boolean;
}) {
  const total = totalProp !== undefined && totalProp >= items.length ? totalProp : items.length;
  const completed = completedProp !== undefined && completedProp >= 0 && completedProp <= total
    ? completedProp
    : items.filter((item) => item.status === "completed").length;
  const knownCounts = totalProp !== undefined && completedProp !== undefined;
  const truncated = Boolean(truncatedProp || total > items.length);
  const presented = items.map(presentPlanItem);
  const inProgressItems = presented.filter((item) => item.visualStatus === "in_progress");
  const failedItems = presented.filter((item) => item.visualStatus === "failed");
  const allDone = completed === total && failedItems.length === 0 && (!truncated || (knownCounts && total > items.length));
  const percent = total > 0 ? Math.round((completed / total) * 100) : 0;
  const countLabel = truncated && !knownCounts ? `${completed}/${total}+` : `${completed}/${total}`;

  let liveSubtitle: string;
  if (live && inProgressItems.length > 1) {
    liveSubtitle = `${t("进行中 {0} 项", inProgressItems.length)} · ${inProgressItems[0]!.content}`;
  } else if (live && inProgressItems.length === 1) {
    liveSubtitle = inProgressItems[0]!.content;
  } else if (failedItems.length > 0) {
    liveSubtitle = failedItems.length > 1
      ? `${t("{0} 项失败", failedItems.length)} · ${failedItems[0]!.content}`
      : `${t("失败")} · ${failedItems[0]!.content}`;
  } else if (allDone) {
    liveSubtitle = t("全部完成");
  } else {
    liveSubtitle = t("已完成 {0}/{1}", completed, total);
  }

  return {
    total,
    completed,
    truncated,
    knownCounts,
    inProgressItems,
    failedItems,
    allDone,
    percent,
    countLabel,
    liveSubtitle,
  };
}

export function RunPlanList({
  items,
  mode = "snapshot",
}: {
  items: readonly RunPlanItem[];
  mode?: "live" | "settled" | "snapshot";
}) {
  useLocale();
  if (!items.length) return null;
  return <ol className="run-plan-list">
    {items.map((item, index) => {
      const { content, visualStatus } = presentPlanItem(item);
      const inProgress = visualStatus === "in_progress";
      const live = inProgress && mode === "live";
      const stateClass = visualStatus === "completed" ? "is-completed"
        : visualStatus === "skipped" ? "is-skipped"
          : visualStatus === "failed" ? "is-failed"
            : live ? "is-in-progress"
              : inProgress ? "is-awaiting-confirmation" : "is-pending";
      return <li key={index} className={`run-plan-item ${stateClass}`}>
        <span className="run-plan-marker" aria-hidden="true">
          {visualStatus === "completed"
            ? <Check size={11} strokeWidth={2.75}/>
            : visualStatus === "skipped"
              ? <Minus size={11} strokeWidth={2.5}/>
              : visualStatus === "failed"
                ? <X size={11} strokeWidth={2.75}/>
                : live ? <LoaderCircle size={12} className="spin"/> : <span className="run-plan-ring"/>}
        </span>
        <span className="run-plan-text">{content}</span>
        {inProgress
          ? <span className="run-plan-badge">{live ? t("进行中") : mode === "settled" ? t("完成未确认") : t("记录为进行中")}</span>
          : visualStatus === "failed"
            ? <span className="run-plan-badge">{t("失败")}</span>
            : visualStatus === "skipped"
              ? <span className="run-plan-badge">{t("已跳过")}</span>
              : <span className="run-plan-sr-only">{visualStatus === "completed" ? t("已完成") : t("待执行")}</span>}
      </li>;
    })}
  </ol>;
}

export function RunPlanPanel({
  runId,
  items,
  active,
  live = active,
  total: totalProp,
  completed: completedProp,
  truncated: truncatedProp,
}: {
  runId?: string;
  items: readonly RunPlanItem[];
  active: boolean;
  live?: boolean;
  total?: number;
  completed?: number;
  truncated?: boolean;
}) {
  useLocale();
  const [userExpanded, setUserExpanded] = useState<boolean | undefined>(undefined);
  // Expanded automatically while working; collapses gently once the turn settles unless the user chose otherwise.
  const expanded = userExpanded ?? active;
  useEffect(() => {
    setUserExpanded(undefined);
  }, [runId]);

  if (!items.length) return null;
  const {
    total,
    completed,
    inProgressItems,
    failedItems,
    allDone,
    percent,
    countLabel,
    liveSubtitle,
  } = summarizeRunPlan({ items, total: totalProp, completed: completedProp, truncated: truncatedProp, live });

  const subtitle = !active && !allDone
    ? t("最后进度")
    : !expanded ? liveSubtitle : undefined;

  return <section
    className={`run-plan-card${allDone ? " is-complete" : ""}${failedItems.length > 0 ? " is-failed" : ""}${expanded ? " is-expanded" : " is-collapsed"}`}
    aria-label={t("任务清单")}
  >
    <button
      type="button"
      className="run-plan-header"
      aria-expanded={expanded}
      onClick={() => setUserExpanded(!expanded)}
    >
      <span className={`run-plan-icon${!allDone && !(live && inProgressItems.length > 0) && failedItems.length > 0 ? " is-failed" : ""}`} aria-hidden="true">
        {allDone
          ? <CheckCircle2 size={14}/>
          : live && inProgressItems.length > 0
            ? <LoaderCircle size={14} className="spin"/>
            : failedItems.length > 0
              ? <AlertCircle size={14}/>
              : <ListTodo size={14}/>}
      </span>
      <span className="run-plan-heading">
        <span className="run-plan-title">{t("任务清单")}</span>
        {subtitle && <span className="run-plan-subtitle">{subtitle}</span>}
      </span>
      <span className="run-plan-count" aria-label={t("已完成 {0} 项，共 {1} 项", completed, total)}>
        {countLabel}
      </span>
      <ChevronDown size={14} className="run-plan-chevron" aria-hidden="true"/>
    </button>
    {(!allDone || expanded) && <div className="run-plan-track" aria-hidden="true">
      <div className="run-plan-fill" style={{ width: `${percent}%` }}/>
    </div>}
    {expanded && <div className="run-plan-body"><RunPlanList items={items} mode={live ? "live" : active ? "snapshot" : "settled"}/></div>}
  </section>;
}

/**
 * Compact collapsible live checklist pinned above the composer during an active
 * turn so long streaming replies never scroll the live to-do progress out of sight.
 */
export function RunPlanDock({
  runId,
  items,
  live,
  total: totalProp,
  completed: completedProp,
  truncated: truncatedProp,
}: {
  runId?: string;
  items: readonly RunPlanItem[];
  live: boolean;
  total?: number;
  completed?: number;
  truncated?: boolean;
}) {
  useLocale();
  const [expanded, setExpanded] = useState(false);
  useEffect(() => {
    setExpanded(false);
  }, [runId]);

  if (!items.length) return null;
  const {
    total,
    completed,
    inProgressItems,
    failedItems,
    allDone,
    percent,
    countLabel,
    liveSubtitle,
  } = summarizeRunPlan({ items, total: totalProp, completed: completedProp, truncated: truncatedProp, live });

  const subtitle = expanded
    ? (live && inProgressItems.length > 1
      ? t("进行中 {0} 项", inProgressItems.length)
      : failedItems.length > 0
        ? t("{0} 项失败", failedItems.length)
        : undefined)
    : liveSubtitle;

  return <section
    className={`run-plan-dock${allDone ? " is-complete" : ""}${failedItems.length > 0 ? " is-failed" : ""}${expanded ? " is-expanded" : " is-collapsed"}`}
    aria-label={t("当前任务清单")}
  >
    <button
      type="button"
      className="run-plan-dock-header"
      aria-expanded={expanded}
      onClick={() => setExpanded((value) => !value)}
    >
      <span className={`run-plan-icon${!allDone && !(live && inProgressItems.length > 0) && failedItems.length > 0 ? " is-failed" : ""}`} aria-hidden="true">
        {allDone
          ? <CheckCircle2 size={14}/>
          : live && inProgressItems.length > 0
            ? <LoaderCircle size={14} className="spin"/>
            : failedItems.length > 0
              ? <AlertCircle size={14}/>
              : <ListTodo size={14}/>}
      </span>
      <span className="run-plan-heading">
        <span className="run-plan-title">{t("任务清单")}</span>
        {subtitle && <span className="run-plan-subtitle">{subtitle}</span>}
      </span>
      <span className="run-plan-count" aria-label={t("已完成 {0} 项，共 {1} 项", completed, total)}>
        {countLabel}
      </span>
      <ChevronDown size={14} className="run-plan-chevron" aria-hidden="true"/>
    </button>
    <div className="run-plan-track" aria-hidden="true">
      <div className="run-plan-fill" style={{ width: `${percent}%` }}/>
    </div>
    {expanded && <div className="run-plan-dock-body"><RunPlanList items={items} mode={live ? "live" : "snapshot"}/></div>}
  </section>;
}
