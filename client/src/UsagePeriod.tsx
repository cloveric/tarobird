import { useMemo, useState, type Dispatch, type SetStateAction } from "react";
import { ChevronLeft, ChevronRight } from "lucide-react";
import { t } from "./i18n.js";
import { currentUtcMonthKey, defaultCustomDateRange, isDateRangeValid, type UsageOverviewRange } from "./usage-overview.js";
import { shiftUtcMonth } from "./usage-series.js";
import { useUsageDateLabel } from "./UsageChart.js";

export type UsagePeriod = {
  mode: UsageOverviewRange["kind"];
  range: UsageOverviewRange;
  currentMonth: string;
  setMode: (mode: UsageOverviewRange["kind"]) => void;
  setMonth: (month: string) => void;
  dates: { startDate: string; endDate: string };
  setDates: Dispatch<SetStateAction<{ startDate: string; endDate: string }>>;
};

export function useUsagePeriod(now: Date): UsagePeriod {
  const currentMonth = currentUtcMonthKey(now);
  const [mode, setMode] = useState<UsageOverviewRange["kind"]>("month");
  // No chosen month means the current one, also after the UTC month changes.
  const [chosen, setChosen] = useState<string>();
  const [dates, setDates] = useState(() => defaultCustomDateRange(now));
  const month = chosen ?? currentMonth, { startDate, endDate } = dates;
  const range = useMemo<UsageOverviewRange>(
    () => mode === "month" ? { kind: "month", month } : mode === "date_range" ? { kind: "date_range", startDate, endDate } : { kind: "all_time" },
    [mode, month, startDate, endDate],
  );
  return { mode, range, currentMonth, setMode, setMonth: (value) => setChosen(value === currentMonth ? undefined : value), dates, setDates };
}

export function UsagePeriodPicker({ period, earliest }: { period: UsagePeriod; earliest: string }) {
  const dateLabel = useUsageDateLabel(), { mode, range, dates, setDates } = period;
  return <div className="usage-period">
    {range.kind === "month" && <div className="usage-month">
      <button type="button" className="usage-icon-button" aria-label={t("上个月")} title={t("上个月")} disabled={range.month <= earliest} onClick={() => period.setMonth(shiftUtcMonth(range.month, -1))}><ChevronLeft size={16} aria-hidden="true"/></button>
      <span aria-live="polite">{dateLabel(range.month)}</span>
      <button type="button" className="usage-icon-button" aria-label={t("下个月")} title={t("下个月")} disabled={range.month >= period.currentMonth} onClick={() => period.setMonth(shiftUtcMonth(range.month, 1))}><ChevronRight size={16} aria-hidden="true"/></button>
    </div>}
    {range.kind === "date_range" && <div className="usage-dates">
      <input type="date" aria-label={t("开始日期")} value={dates.startDate} onChange={(event) => { const startDate = event.target.value; setDates((previous) => ({ ...previous, startDate })); }}/>
      <span aria-hidden="true">–</span>
      <input type="date" aria-label={t("结束日期")} value={dates.endDate} onChange={(event) => { const endDate = event.target.value; setDates((previous) => ({ ...previous, endDate })); }}/>
    </div>}
    <UsageSwitch label={t("时间范围")} value={mode} onChange={period.setMode} options={[["month", t("按月")], ["date_range", t("日期")], ["all_time", t("全部")]]}/>
  </div>;
}

export function UsageDateError({ range }: { range: UsageOverviewRange }) {
  return range.kind === "date_range" && !isDateRangeValid(range.startDate, range.endDate)
    ? <p className="usage-date-error" role="alert">{t("开始日期不能晚于结束日期，请重新选择。")}</p> : null;
}

export function UsageSwitch<Value extends string>({ label, value, options, onChange }: { label: string; value: Value; options: readonly (readonly [Value, string])[]; onChange: (value: Value) => void }) {
  return <div className="usage-switch" role="group" aria-label={label}>
    {options.map(([key, text]) => <button key={key} type="button" aria-pressed={key === value} onClick={() => onChange(key)}>{text}</button>)}
  </div>;
}
