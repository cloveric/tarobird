import { useEffect, useMemo, useRef, useState, type CSSProperties, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import { localeIntlTag, t, useLocale } from "./i18n.js";
import { formatUsageAmount, usageTicks, type UsageMeasure, type UsageSeries, type UsageTimeline } from "./usage-series.js";
import "./usage-chart.css";

/** Gap between the parts of one column, taken from the parts so that a column ends at its true height. */
const GAP = 1.5;
const TOOLTIP_ROWS = 8;
/** Its CSS width and the distance to its column. */
const TOOLTIP_WIDTH = 226 + 24;

export const usageColor = (index: number | undefined) => index === undefined ? "var(--usage-other)" : `var(--usage-${index + 1})`;
const paint = (color: string) => ({ "--c": color }) as CSSProperties;

export function UsageDot({ color }: { color: string }) {
  return <i className="usage-dot" style={paint(color)} aria-hidden="true"/>;
}

const utc = (key: string) => new Date(`${key.length === 7 ? `${key}-01` : key}T00:00:00.000Z`);
export const isUtcWeekend = (day: string) => [0, 6].includes(utc(day).getUTCDay());

/** Full name of a day or month. The ledger counts in UTC days, so the label must too. */
export function useUsageDateLabel(): (key: string) => string {
  const locale = useLocale();
  return useMemo(() => {
    const tag = localeIntlTag(locale);
    const month = new Intl.DateTimeFormat(tag, { year: "numeric", month: "long", timeZone: "UTC" });
    const day = new Intl.DateTimeFormat(tag, { month: "short", day: "numeric", weekday: "short", timeZone: "UTC" });
    return (key: string) => (key.length === 7 ? month : day).format(utc(key));
  }, [locale]);
}

/** Short labels under the columns; "" where a label would run into its neighbour.
 * A narrow chart also hides the minor ones, see usage-chart.css. */
function axisLabels(timeline: UsageTimeline, compact: boolean, tag: string): { text: string; minor?: boolean }[] {
  const { unit, keys } = timeline;
  if (unit === "month") {
    const name = new Intl.DateTimeFormat(tag, { month: "short", timeZone: "UTC" });
    const every = Math.ceil(keys.length / (compact ? 6 : 14));
    return keys.map((key, index) => ({ text: index % every ? "" : key.endsWith("-01") && keys.length > 1 ? key.slice(0, 4) : name.format(utc(key)) }));
  }
  const severalMonths = keys.length > 0 && keys[0]!.slice(0, 7) !== keys.at(-1)!.slice(0, 7);
  return keys.map((key, index) => {
    const day = Number(key.slice(8)), label = severalMonths && (day === 1 || index === 0) ? `${Number(key.slice(5, 7))}/${day}` : String(day);
    const major = day === 1 || day % 5 === 0 && !(severalMonths && day === 30);
    return keys.length > 31 && !major ? { text: "" } : { text: label, minor: !major && keys.length > 10 };
  });
}

export function UsageLegend({ series }: { series: readonly UsageSeries[] }) {
  const named = series.filter((item) => !item.other), others = series.length - named.length;
  return <ul className="usage-legend">
    {named.map((item) => <li key={item.id}><UsageDot color={item.color}/>{item.label}</li>)}
    {others > 0 && <li><UsageDot color="var(--usage-other)"/>{t("其他 {0} 个", others)}</li>}
  </ul>;
}

export function UsageSparkline({ values, color, width = 104, height = 22 }: { values: readonly number[]; color: string; width?: number; height?: number }) {
  if (!values.length) return null;
  const max = Math.max(...values, 0);
  if (!max) return null;
  const point = (value: number, index: number) => [
    values.length > 1 ? 2 + index / (values.length - 1) * (width - 4) : width / 2,
    height - 2 - value / max * (height - 5),
  ].map((number) => Number(number.toFixed(1))) as [number, number];
  const points = values.map(point), end = points.at(-1)!;
  return <svg className="usage-sparkline" width={width} height={height} viewBox={`0 0 ${width} ${height}`} style={paint(color)} aria-hidden="true">
    <path d={`M${points.map((item) => item.join(" ")).join("L")}`}/>
    <circle cx={end[0]} cy={end[1]} r="2"/>
  </svg>;
}

/** Stacked columns. Exact numbers show for the column under the pointer, a finger, or the arrow keys. */
export function UsageChart({ timeline, series, measure, label, height, compact = false, empty }: {
  timeline: UsageTimeline;
  series: readonly UsageSeries[];
  measure: UsageMeasure;
  label: string;
  height: number;
  compact?: boolean;
  empty: ReactNode;
}) {
  const locale = useLocale(), tag = localeIntlTag(locale), dateLabel = useUsageDateLabel();
  const root = useRef<HTMLDivElement>(null), bars = useRef<HTMLDivElement>(null);
  const [active, setActive] = useState<number>();
  const count = timeline.keys.length;
  const totals = useMemo(() => timeline.keys.map((_, index) => series.reduce((sum, item) => sum + (item.values[index] ?? 0), 0)), [timeline, series]);
  const { top, ticks } = useMemo(() => usageTicks(Math.max(0, ...totals)), [totals]);
  const labels = useMemo(() => axisLabels(timeline, compact, tag), [timeline, compact, tag]);
  const tick = useMemo(() => {
    const format = new Intl.NumberFormat(tag, { notation: "compact", maximumFractionDigits: 1 });
    return (value: number) => measure === "tokens" ? format.format(value) : value < 1 ? formatUsageAmount(value) : `$${format.format(value)}`;
  }, [tag, measure]);
  // The parts of a column share its height; those without a colour of their own are one part.
  const parts = useMemo(() => {
    const named = series.filter((item) => !item.other), others = series.filter((item) => item.other);
    return others.length ? [...named, { id: "other", label: "", color: "var(--usage-other)", values: timeline.keys.map((_, index) => others.reduce((sum, item) => sum + (item.values[index] ?? 0), 0)) }] : named;
  }, [series, timeline]);

  useEffect(() => setActive(undefined), [timeline, measure]);
  // A finger leaves the numbers on screen; the next touch elsewhere puts them away.
  useEffect(() => {
    if (active === undefined) return;
    const outside = (event: Event) => { if (!root.current?.contains(event.target as Node)) setActive(undefined); };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [active === undefined]);

  if (!ticks.length) return <p className="usage-chart-empty" style={{ minHeight: height }}>{empty}</p>;
  const value = (amount: number) => measure === "tokens" ? amount.toLocaleString() : formatUsageAmount(amount);
  const point = (event: PointerEvent) => {
    const box = bars.current?.getBoundingClientRect();
    if (!box?.width) return;
    const index = Math.floor((event.clientX - box.left) / box.width * count);
    setActive(index >= 0 && index < count ? index : undefined);
  };
  const move = (event: KeyboardEvent) => {
    const current = active ?? Math.max(0, timeline.begun - 1);
    const next = { ArrowLeft: current - 1, ArrowDown: current - 1, ArrowRight: current + 1, ArrowUp: current + 1, Home: 0, End: count - 1 }[event.key];
    if (event.key === "Escape" && active !== undefined) { event.preventDefault(); setActive(undefined); return; }
    if (next === undefined) return;
    event.preventDefault();
    setActive(active === undefined && event.key.startsWith("Arrow") ? current : Math.min(count - 1, Math.max(0, next)));
  };
  const rows = (index: number) => series.map((item) => ({ ...item, value: item.values[index] ?? 0 })).filter((item) => item.value > 0).sort((a, b) => b.value - a.value);
  const read = active ?? Math.max(0, timeline.begun - 1);
  // The free side is the later one while it has room: the days to come are empty.
  const later = active !== undefined && (1 - (active + .5) / count) * (bars.current?.clientWidth ?? 0) > TOOLTIP_WIDTH;
  const shown = active === undefined ? [] : rows(active), rest = shown.slice(TOOLTIP_ROWS);
  return <div className={`usage-chart${compact ? " is-compact" : ""}`} data-unit={timeline.unit} ref={root}>
    <div className="usage-plot" style={{ height }} role="slider" tabIndex={0} aria-label={label} aria-orientation="horizontal"
      aria-valuemin={0} aria-valuemax={count - 1} aria-valuenow={read}
      aria-valuetext={[dateLabel(timeline.keys[read]!), value(totals[read]!), ...rows(read).map((item) => `${item.label} ${value(item.value)}`)].join(", ")}
      onKeyDown={move} onBlur={() => setActive(undefined)} onPointerDown={point} onPointerMove={point}
      onPointerLeave={(event) => { if (event.pointerType === "mouse") setActive(undefined); }}>
      {ticks.map((mark) => <span key={mark} className="usage-grid-line" style={{ bottom: mark / top * height }}><span>{tick(mark)}</span></span>)}
      <div className="usage-columns" ref={bars}>
        {timeline.keys.map((key, index) => <div key={key} className={`usage-column${index === active ? " is-active" : ""}`} data-usage-day={key}>
          {parts.map((item) => ({ item, size: (item.values[index] ?? 0) / top * height })).filter(({ size }) => size >= 0.4)
            .map(({ item, size }, position, visible) => <i key={item.id} style={{ ...paint(item.color), height: Math.max(1, position < visible.length - 1 ? size - GAP : size) }}/>)}
        </div>)}
      </div>
    </div>
    <div className="usage-axis" aria-hidden="true">
      {timeline.keys.map((key, index) => <span key={key} className={`${timeline.unit === "day" && isUtcWeekend(key) ? "is-weekend" : ""}${index === active ? " is-active" : ""}`}><span className={labels[index]!.minor ? "is-minor" : undefined}>{labels[index]!.text}</span></span>)}
    </div>
    {active !== undefined && <div className="usage-tooltip" data-side={later ? "end" : "start"} style={{ "--at": (active + .5) / count } as CSSProperties}>
      <p><span>{dateLabel(timeline.keys[active]!)}</span><strong>{value(totals[active]!)}</strong></p>
      {shown.slice(0, TOOLTIP_ROWS).map((item) => <div key={item.id}><UsageDot color={item.color}/><span>{item.label}</span><b>{value(item.value)}</b></div>)}
      {rest.length > 0 && <div><UsageDot color="var(--usage-other)"/><span>{t("其他 {0} 个", rest.length)}</span><b>{value(rest.reduce((sum, item) => sum + item.value, 0))}</b></div>}
    </div>}
  </div>;
}
