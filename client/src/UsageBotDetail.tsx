import { useMemo, useState, type CSSProperties, type ReactNode } from "react";
import { legacyUsageRequests, type BotDashboard, type DashboardUsageBucket } from "../../src/client-protocol/dashboard.js";
import { t } from "./i18n.js";
import { extractUsageBucketForRange, formatUsageUsd, type UsageOverviewRange } from "./usage-overview.js";
import { formatUsageAmount, formatUsageShare, usageBucketAmount, usageBucketAt, usageBucketTokens, usageTimeline, type UsageMeasure, type UsageSeries, type UsageTimeline } from "./usage-series.js";
import { isUtcWeekend, UsageChart, UsageDot, UsageLegend } from "./UsageChart.js";
import { UsageSwitch } from "./UsagePeriod.js";

type Ledger = BotDashboard["usage"];

export type UsageAmountParts = {
  /** Undefined when no engine reported an amount. A reported zero is an amount. */
  reported?: number;
  estimated: number;
  unpriced: number;
  /** Whether there is any recorded or missing usage the amount could be about. */
  used: boolean;
};

export function usageAmountParts(bucket: DashboardUsageBucket | undefined): UsageAmountParts {
  return {
    reported: bucket && (bucket.totalCostUsd > 0 || bucket.reportedCostRequestCount) ? bucket.totalCostUsd : undefined,
    estimated: bucket?.estimatedCostUsd ?? 0,
    unpriced: bucket?.unpricedRequestCount ?? 0,
    used: !!bucket && (bucket.requestCount > 0 || bucket.unmeteredRequestCount > 0 || usageBucketTokens(bucket) > 0),
  };
}

const splitText = ({ reported, estimated }: UsageAmountParts) => [
  ...(reported !== undefined ? [t("引擎上报 {0}", formatUsageUsd(reported))] : []),
  ...(estimated > 0 ? [t("估算 {0}", formatUsageUsd(estimated))] : []),
].join(" · ");

/** "$1.20" is what the engine reported; "≈ $1.20" contains an estimate. Nothing known is never $0. */
export function UsageAmount({ parts }: { parts: UsageAmountParts }) {
  const { reported, estimated, unpriced, used } = parts;
  if (reported === undefined && !(estimated > 0)) {
    return <span className="usage-muted">{unpriced ? t("没有标价") : used ? t("未上报") : "—"}</span>;
  }
  return <span className={estimated > 0 ? "usage-estimate" : undefined} title={splitText(parts)}>
    {estimated > 0 ? "≈ " : ""}{formatUsageAmount((reported ?? 0) + estimated)}
  </span>;
}

/** What stands under the amount: where it comes from. */
export function usageAmountSource({ reported, estimated }: UsageAmountParts): ReactNode {
  // In a narrow window the line breaks between the two, never inside one of them.
  if (reported !== undefined && estimated > 0) return <><span>{t("引擎上报 {0}", formatUsageAmount(reported))}</span> · <span>{t("估算 {0}", formatUsageAmount(estimated))}</span></>;
  return reported !== undefined ? t("引擎上报") : estimated > 0 ? t("按官网标价估算") : t("没有可用的金额");
}

export type UsageFigure = { id: string; label: string; value: ReactNode; note?: ReactNode; muted?: boolean };

/** The headline numbers. On a phone the first one stands alone and the rest share a row. */
export function UsageFigures({ figures, compact }: { figures: readonly UsageFigure[]; compact: boolean }) {
  const cell = (figure: UsageFigure) => <div key={figure.id} data-usage-figure={figure.id} className={figure.muted ? "is-muted" : undefined}>
    <small>{figure.label}</small><strong>{figure.value}</strong>{figure.note && <p>{figure.note}</p>}
  </div>;
  if (!compact) return <section className="usage-figures" aria-label={t("汇总指标")}>{figures.map(cell)}</section>;
  const [first, ...rest] = figures;
  return <section className="usage-figures is-compact" aria-label={t("汇总指标")}>{first && cell(first)}<div className="usage-figure-row">{rest.map(cell)}</div></section>;
}

export const cacheShare = (input: number, cached: number) => formatUsageShare(cached, input + cached);

/** The kinds of tokens, or the two sources of an amount, as shades of one colour. */
export function usageKindSeries(buckets: readonly (DashboardUsageBucket | undefined)[], measure: UsageMeasure, color: string): UsageSeries[] {
  const light = `color-mix(in srgb, ${color} 38%, var(--bg))`, strong = `color-mix(in srgb, ${color} 62%, var(--text))`;
  const kinds: [string, string, string, (bucket: DashboardUsageBucket) => number][] = measure === "tokens" ? [
    ["cached", t("缓存"), light, (bucket) => bucket.totalCachedTokens],
    ["input", t("输入"), color, (bucket) => bucket.totalInputTokens],
    ["output", t("输出"), strong, (bucket) => bucket.totalOutputTokens],
  ] : [
    ["reported", t("引擎上报"), color, (bucket) => bucket.totalCostUsd],
    ["estimated", t("估算"), light, (bucket) => bucket.estimatedCostUsd ?? 0],
  ];
  return kinds.map(([id, label, shade, read]) => ({ id, label, color: shade, values: buckets.map((bucket) => bucket ? read(bucket) : 0) }));
}

/** Turns an amount says nothing about, one line per reason. */
/** An average next to a count that also holds turns without tokens reads as a wrong sum, so that gap is named instead. */
export function usageTurnsNote(value: { requestCount: number; unmeteredRequestCount: number }, tokens: number): string | undefined {
  if (!value.requestCount) return undefined;
  return value.unmeteredRequestCount ? t("{0} 次没有上报用量", value.unmeteredRequestCount.toLocaleString())
    : t("平均每轮 {0}", Math.round(tokens / value.requestCount).toLocaleString());
}

export function usageGapNotes(value: { unmetered: number; unpriced: number; legacy: number }): string[] {
  return [
    ...(value.unmetered ? [t("{0} 次没有上报用量，tokens 和金额都未知。", value.unmetered.toLocaleString())] : []),
    ...(value.unpriced ? [t("{0} 次有 tokens，但没有可用的标价。", value.unpriced.toLocaleString())] : []),
    ...(value.legacy ? [t("{0} 次是旧记录，分不清金额是上报还是缺失，不会重新估价。", value.legacy.toLocaleString())] : []),
  ];
}

export function usageRatesNote(date: string): string {
  return t("标价来自 OpenAI、Google 和 DeepSeek 官网，核对于 {0}。", date);
}

export function UsageMeasureSwitch({ measure, onChange }: { measure: UsageMeasure; onChange: (measure: UsageMeasure) => void }) {
  return <UsageSwitch label={t("数值")} value={measure} onChange={onChange} options={[["tokens", "Tokens"], ["amount", t("金额")]]}/>;
}

export const usageChartTitle = (timeline: UsageTimeline) => timeline.unit === "day" ? t("每天") : t("每月");

/** Everything one Bot's ledger recorded in a period. */
export function UsageBotDetail({ usage, range, now, color, compact = false, allTokens }: {
  usage: Ledger;
  range: UsageOverviewRange;
  now: Date;
  color: string;
  compact?: boolean;
  /** Tokens of every selected Bot, for this Bot's share. */
  allTokens?: number;
}) {
  const [measure, setMeasure] = useState<UsageMeasure>("tokens");
  const bucket = extractUsageBucketForRange(usage, range);
  const { timeline, buckets } = useMemo(() => {
    const next = usageTimeline(range, [usage], now);
    return { timeline: next, buckets: next.keys.map((key) => usageBucketAt(usage, next, key, range)) };
  }, [usage, range, now]);
  const series = useMemo(() => usageKindSeries(buckets, measure, color), [buckets, measure, color]);
  const tokens = usageBucketTokens(bucket), parts = usageAmountParts(bucket);
  if (!bucket || !parts.used && !tokens && !usageBucketAmount(bucket)) return <p className="usage-empty">{t("这段时间没有用量记录，消耗未知。")}</p>;
  const measured = bucket.requestCount > 0 || tokens > 0, turns = bucket.requestCount + bucket.unmeteredRequestCount;
  const figures: UsageFigure[] = [
    { id: "tokens", label: "Tokens", value: measured ? tokens.toLocaleString() : t("未上报"), muted: !measured,
      note: [...(compact ? ["tokens"] : []), ...(allTokens ? [t("占全部 {0}", formatUsageShare(tokens, allTokens))] : [])].join(" · ") },
    { id: "amount", label: t("参考金额"), value: <UsageAmount parts={parts}/>, note: compact ? undefined : usageAmountSource(parts) },
    { id: "cache", label: t("缓存占输入"), value: cacheShare(bucket.totalInputTokens, bucket.totalCachedTokens), note: compact ? undefined : t("缓存 {0}", bucket.totalCachedTokens.toLocaleString()) },
    { id: "turns", label: t("轮次"), value: turns.toLocaleString(), note: compact ? undefined : usageTurnsNote(bucket, tokens) },
  ];
  const kinds = usageKindSeries([bucket], "tokens", color);
  const notes = usageGapNotes({ unmetered: bucket.unmeteredRequestCount, unpriced: parts.unpriced, legacy: legacyUsageRequests(bucket) });
  const rows = timeline.keys.flatMap((key, index) => buckets[index] ? [{ key, bucket: buckets[index]! }] : []).reverse();
  return <div className={`usage-detail${compact ? " is-compact" : ""}`}>
    <UsageFigures figures={figures} compact={compact}/>
    <div className="usage-detail-columns">
      <div>
        <section className="usage-chart-section">
          <header><h2>{usageChartTitle(timeline)}</h2><UsageLegend series={series}/><UsageMeasureSwitch measure={measure} onChange={setMeasure}/></header>
          <UsageChart timeline={timeline} series={series} measure={measure} compact={compact} height={compact ? 132 : 206} label={`${usageChartTitle(timeline)} · ${measure === "tokens" ? "Tokens" : t("金额")}`}
            empty={measure === "amount" ? t("这段时间没有可用的金额") : t("这段时间没有按日期的记录")}/>
        </section>
        {tokens > 0 && <section className="usage-kinds">
          <h2>{t("用在哪里")}</h2>
          <div className="usage-kinds-bar" aria-hidden="true">{kinds.filter((item) => item.values[0]).map((item) => <i key={item.id} style={{ "--c": item.color, flexGrow: item.values[0] } as CSSProperties}/>)}</div>
          <dl>{kinds.map((item) => <div key={item.id}><dt><UsageDot color={item.color}/>{item.label}</dt><dd>{item.values[0]!.toLocaleString()}<span>{formatUsageShare(item.values[0]!, tokens)}</span></dd></div>)}</dl>
        </section>}
        {(notes.length > 0 || bucket.estimateRatesDate) && <div className="usage-notes">
          {notes.map((note) => <p key={note}>{note}</p>)}
          {bucket.estimateRatesDate && <p>{usageRatesNote(bucket.estimateRatesDate)}</p>}
        </div>}
      </div>
      {rows.length > 0 && <table className="usage-table usage-days">
        <thead><tr><th>{timeline.unit === "day" ? t("日期") : t("月份")}</th><th>{t("轮次")}</th>{compact ? <th>Tokens</th> : <><th>{t("输入")}</th><th>{t("输出")}</th><th>{t("缓存")}</th></>}<th>{t("金额")}</th></tr></thead>
        <tbody>{rows.map(({ key, bucket: item }) => <tr key={key} data-usage-day={key} className={timeline.unit === "day" && isUtcWeekend(key) ? "is-weekend" : undefined}>
          <td>{timeline.unit === "day" && range.kind === "month" ? key.slice(5) : key}</td>
          <td>{(item.requestCount + item.unmeteredRequestCount).toLocaleString()}</td>
          {compact ? <td>{usageBucketTokens(item).toLocaleString()}</td> : <><td>{item.totalInputTokens.toLocaleString()}</td><td>{item.totalOutputTokens.toLocaleString()}</td><td>{item.totalCachedTokens.toLocaleString()}</td></>}
          <td><UsageAmount parts={usageAmountParts(item)}/></td>
        </tr>)}</tbody>
      </table>}
    </div>
  </div>;
}
