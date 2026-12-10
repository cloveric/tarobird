import type {
  TeamworkEdge,
  TeamworkEdgeRelation,
  TeamworkEdgeRuntimeStatus,
} from "../../../src/client-protocol/teamwork.js";
import { topologyRelation } from "../../../src/client-protocol/teamwork-relations.js";
import { t } from "../i18n.js";
import { EDGE_LABEL_MAX_WIDTH, type AdaptiveEdgeGeometry, type EdgeLabelMode } from "./geometry.js";

export type EdgeDisplayStatus = TeamworkEdgeRuntimeStatus | "stopped";

/** Minimum pill width (px) at which a completed edge keeps its inline duration
 * next to the check icon and truncated text. Narrower shrunk pills move the
 * duration into the tooltip so the text stays legible. */
export const EDGE_DURATION_MIN_WIDTH = 104;

export function relationLabel(relation: TeamworkEdgeRelation): string {
  if (relation === "broadcast") return t("并行分发");
  if (relation === "merge") return t("多路汇聚");
  if (relation === "review_loop") return t("审查回路");
  return t("串联交接");
}

export function edgePillText(
  edge: Pick<TeamworkEdge, "id" | "fromNodeId" | "toNodeId" | "relation" | "taskPrompt">,
  edges: readonly Pick<TeamworkEdge, "id" | "fromNodeId" | "toNodeId" | "relation">[],
  status: EdgeDisplayStatus,
  browserUnavailableLabel?: string,
): string {
  if (status === "stopped") return t("已停止");
  if (status === "blocked_permission") return t("未开跨主机权限 · 点此开启");
  if (status === "disconnected") return browserUnavailableLabel || t("连接已断开");
  return edge.taskPrompt.trim() || relationLabel(topologyRelation(edge, edges));
}

export function edgeHasStatusIcon(status: EdgeDisplayStatus): boolean {
  return status !== "idle";
}

export function formatEdgeDuration(durationMs: number): string {
  return `${(durationMs / 1000).toFixed(1)}s`;
}

/** Unclamped approximate rendered width of an edge pill (11px text) before the
 * 172px CSS cap. Used both for layout sizing and to detect long-line truncation. */
export function estimateRawPillWidth(text: string, status: EdgeDisplayStatus, hasDuration: boolean): number {
  let width = 0;
  for (const ch of text) width += /[\u2e80-\u9fff\uf900-\ufaff\uff00-\uffef\u3000-\u30ff]/.test(ch) ? 11 : 6.3;
  const icon = edgeHasStatusIcon(status) ? 17 : 0;
  return Math.ceil(width) + 20 + icon + (hasDuration ? 30 : 0);
}

/** Approximate rendered width of an edge pill (11px text, 172px max) so
 * labels can be kept off cards and off each other. */
export function estimatePillWidth(text: string, status: EdgeDisplayStatus, hasDuration: boolean): number {
  return Math.min(EDGE_LABEL_MAX_WIDTH, estimateRawPillWidth(text, status, hasDuration));
}

/** Whether a completed edge renders its duration badge inline inside the pill. */
export function shouldShowEdgeDuration(
  labelMode: EdgeLabelMode,
  labelMaxWidth: number,
  status: EdgeDisplayStatus,
  durationMs: number | undefined,
): boolean {
  if (status !== "completed" || durationMs === undefined) return false;
  if (labelMode === "chip") return false;
  if (labelMode === "full") return true;
  return labelMaxWidth >= EDGE_DURATION_MIN_WIDTH;
}

export interface EdgeTooltipData {
  /** Whether a floating tooltip should appear on hover, focus, or selection. */
  showTooltip: boolean;
  /** Optional status/duration header shown above the prompt inside the tooltip. */
  statusLine?: string;
  /** Main full text (task prompt, or status/relation fallback when no prompt is set). */
  body: string;
  /** Single-line summary for `aria-label` and native `title`. */
  accessibleLabel: string;
}

function edgeStatusSummary(status: EdgeDisplayStatus, durationMs: number | undefined): string | undefined {
  if (status === "running") return t("执行中");
  if (status === "completed") {
    return durationMs !== undefined ? `${t("已完成")} · ${formatEdgeDuration(durationMs)}` : t("已完成");
  }
  if (status === "failed") return t("失败");
  return undefined;
}

export function buildEdgeTooltipData(
  edge: Pick<TeamworkEdge, "id" | "fromNodeId" | "toNodeId" | "relation" | "taskPrompt">,
  edges: readonly Pick<TeamworkEdge, "id" | "fromNodeId" | "toNodeId" | "relation">[],
  status: EdgeDisplayStatus,
  pillText: string,
  geom: Pick<AdaptiveEdgeGeometry, "labelMode" | "labelMaxWidth">,
  durationMs?: number,
): EdgeTooltipData {
  const prompt = edge.taskPrompt.trim();
  const fallback = relationLabel(topologyRelation(edge, edges));
  const hasDuration = status === "completed" && durationMs !== undefined;
  const inlineDuration = shouldShowEdgeDuration(geom.labelMode, geom.labelMaxWidth, status, durationMs);
  const durationHidden = hasDuration && !inlineDuration;
  const rawWidth = estimateRawPillWidth(pillText, status, inlineDuration);
  const truncated = geom.labelMode !== "full" || rawWidth > geom.labelMaxWidth;

  if (status === "blocked_permission" || status === "disconnected" || status === "stopped") {
    const statusLine = prompt ? pillText : undefined;
    const body = prompt || pillText;
    return {
      showTooltip: truncated || Boolean(prompt),
      statusLine,
      body,
      accessibleLabel: statusLine ? `${statusLine} · ${body}` : body,
    };
  }

  const statusLine = edgeStatusSummary(status, durationMs);
  const body = prompt || fallback;
  return {
    showTooltip: truncated || durationHidden,
    statusLine,
    body,
    accessibleLabel: statusLine ? `${statusLine} · ${body}` : body,
  };
}
