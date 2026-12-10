import type { TeamworkRun } from "../../../src/client-protocol/teamwork.js";

/**
 * Deduplicate and order runs newest-first (by startedAt descending, preserving
 * the Host's original order on equal timestamps).
 */
export function orderTeamworkRuns(
  runs: readonly TeamworkRun[],
  activeRun?: TeamworkRun,
): TeamworkRun[] {
  const seen = new Set<string>();
  const combined: Array<{ run: TeamworkRun; index: number }> = [];
  const push = (run: TeamworkRun | undefined) => {
    if (!run || seen.has(run.id)) return;
    seen.add(run.id);
    combined.push({ run, index: combined.length });
  };
  for (const run of runs) push(run);
  push(activeRun);
  combined.sort((a, b) => {
    const diff = (b.run.startedAt ?? 0) - (a.run.startedAt ?? 0);
    return diff !== 0 ? diff : a.index - b.index;
  });
  return combined.map(entry => entry.run);
}

/**
 * Pick the run whose goal should be displayed on the main page above the goal box:
 * active running run first, else newest run in history, else activeRun.
 */
export function selectLatestGoalRun(
  runs: readonly TeamworkRun[],
  runningRun?: TeamworkRun,
  activeRun?: TeamworkRun,
): TeamworkRun | undefined {
  if (runningRun) return runningRun;
  const ordered = orderTeamworkRuns(runs, activeRun);
  return ordered[0] ?? activeRun;
}

/**
 * Display text for a run's goal: trimmed goal text, or watchLabel ("监听流")
 * for listen-mode / empty-goal runs.
 */
export function teamworkRunGoalText(
  run: Pick<TeamworkRun, "goal">,
  watchLabel: string,
): string {
  const trimmed = run.goal?.trim();
  return trimmed ? run.goal : watchLabel;
}

/** Whether a run has a non-empty goal that can be copied back into the goal box. */
export function canReuseTeamworkRunGoal(
  run: Pick<TeamworkRun, "goal"> | undefined,
  running: boolean,
): boolean {
  return !running && Boolean(run?.goal?.trim());
}

/** Format a run timestamp compactly: HH:MM:SS for today, MM/DD HH:MM for earlier days. */
export function formatTeamworkRunTime(
  startedAt: number,
  locale?: string,
  now = Date.now(),
): string {
  if (!Number.isFinite(startedAt) || startedAt <= 0) return "";
  const date = new Date(startedAt);
  const current = new Date(now);
  const sameDay = date.getFullYear() === current.getFullYear()
    && date.getMonth() === current.getMonth()
    && date.getDate() === current.getDate();
  try {
    if (sameDay) {
      return date.toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" });
    }
    return date.toLocaleString(locale, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  } catch {
    return date.toLocaleTimeString();
  }
}
