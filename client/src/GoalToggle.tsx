import { createContext } from "react";
import { ChevronRight } from "lucide-react";
import { t } from "./i18n.js";
import "./goal-toggle.css";

export type GoalTarget = { messageId: string; runId: string };
export const DockedGoalContext = createContext<GoalTarget | undefined>(undefined);

type GoalToggleProps = {
  goal: string; expanded: boolean; toggle: () => void; elapsed: string;
  live: boolean; awaiting: boolean; label: string;
};

export function GoalToggle({ goal, expanded, toggle, elapsed, live, awaiting, label }: GoalToggleProps) {
  const action = expanded ? t("收起目标") : t("展开目标");
  return <button type="button" className="native-run-status goal-toggle" aria-expanded={expanded}
    aria-label={`${action} · ${label} · ${goal}`} title={expanded ? action : goal} onClick={toggle}>
    <GoalMark live={live} awaiting={awaiting}/>
    <span className="goal-status">{label}</span>
    {!expanded && <span className="goal-summary">{goal}</span>}
    <time>{elapsed}</time>
    <ChevronRight className="goal-chevron" size={14} aria-hidden="true"/>
  </button>;
}

export function GoalMark({ live, awaiting }: { live: boolean; awaiting: boolean }) {
  return <svg className={`goal-mark ${live ? "is-live" : awaiting ? "is-waiting" : "is-still"}`}
      width="21" height="21" viewBox="0 0 28 28" aria-hidden="true">
      <circle className="goal-ring" cx="14" cy="14" r="10.9"/>
      {live && <circle className="goal-ring" cx="14" cy="14" r="10.9"/>}
      <circle className="goal-dot" cx="14" cy="14" r="4.2"/>
    </svg>;
}
