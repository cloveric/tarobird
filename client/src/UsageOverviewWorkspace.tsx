import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { ArrowLeft, Check, ChevronDown, Info, Pencil, Plus, RefreshCw, Trash2, X } from "lucide-react";
import { botDashboardSchema, type BotDashboard } from "../../src/client-protocol/dashboard.js";
import { anySignal, timeoutSignal } from "./abort-signals.js";
import { Avatar, AvatarProvider } from "./Avatar.js";
import { useBackAction } from "./back-navigation.js";
import { BotName } from "./BotName.js";
import type { Bot, HubConnection } from "./connection.js";
import { HubHttpError } from "./http-error.js";
import { localeIntlTag, t, useLocale } from "./i18n.js";
import {
  aggregateUsageOverview,
  createUsageProjectGroup,
  deleteUsageProjectGroup,
  findMatchingUsageProjectGroup,
  hasUsageLedgerWarning,
  loadUsageProjectGroups,
  renameUsageProjectGroup,
  resolveUsageTotalDisplayState,
  saveUsageProjectGroups,
  sumUsageBuckets,
  usageBotKey,
  type UsageBotRowMetrics,
  type UsageBotSnapshot,
  type UsageHostDescriptor,
  type UsageProjectGroup,
  type UsageUnavailableReason,
} from "./usage-overview.js";
import { earliestUsageMonth, formatUsageShare, usageBotColors, usageBucketAmount, usageBucketAt, usageBucketTokens, usageTimeline, type UsageMeasure, type UsageSeries } from "./usage-series.js";
import { cacheShare, UsageAmount, usageAmountSource, UsageBotDetail, usageChartTitle, UsageFigures, usageGapNotes, usageKindSeries, UsageMeasureSwitch, usageRatesNote, type UsageAmountParts, type UsageFigure } from "./UsageBotDetail.js";
import { UsageChart, usageColor, UsageDot, UsageLegend, UsageSparkline } from "./UsageChart.js";
import { usePhoneViewport } from "./usage-viewport.js";
import { UsageDateError, UsagePeriodPicker, UsageSwitch, useUsagePeriod } from "./UsagePeriod.js";
import "./usage-overview.css";

export type UsageOverviewHostSource = {
  id: string;
  name: string;
  connection?: HubConnection;
  bots: readonly Bot[];
};

export type UsageOverviewWorkspaceProps = {
  hosts: readonly UsageOverviewHostSource[];
  close: () => void;
  /** Optional desktop sidebar expand button when the main sidebar is collapsed. */
  sidebarToggle?: ReactNode;
  /** Optional clock override for deterministic tests. */
  now?: Date;
};

type FetchedBotRecord = {
  status: "loading" | "ready" | "no_records" | "unavailable";
  unavailableReason?: UsageUnavailableReason;
  usage: BotDashboard["usage"];
  configEngine?: string | null;
  configModel?: string | null;
  warnings: string[];
  fetchedAt?: number;
};

type ResolvedHost = {
  id: string;
  name: string;
  connection?: HubConnection;
  online: boolean;
  owner: boolean;
  bots: Bot[];
  signature: string;
};

const FETCH_CONCURRENCY = 6;
const FETCH_TIMEOUT_MS = 20_000;
const NO_CONVERSATIONS: readonly never[] = [];
const NO_SERIES: readonly never[] = [];

function unavailableReasonLabel(reason: UsageUnavailableReason | undefined): string {
  switch (reason) {
    case "host_offline":
      return t("主机离线");
    case "bot_offline":
      return t("Bot 离线");
    case "ledger_unreadable":
      return t("账本不可读");
    case "forbidden":
      return t("需要管理员权限");
    case "request_failed":
    default:
      return t("读取失败");
  }
}

function resolveHosts(hosts: readonly UsageOverviewHostSource[]): ResolvedHost[] {
  return hosts.map((host) => {
    const conn = host.connection;
    const online = conn?.state.status === "online";
    const userRole = conn?.state.user?.role;
    const owner = !userRole || userRole === "owner";
    const rawBots = conn && (conn.state.bots.length > 0 || online) ? conn.state.bots : host.bots;
    const bots = rawBots.filter((bot) => !bot.deletedAt);
    const botSig = bots.map((bot) => `${bot.id}:${bot.online}`).join(",");
    return {
      id: host.id,
      name: host.name,
      connection: conn,
      online,
      owner,
      bots,
      signature: `${host.id}|${online ? 1 : 0}|${owner ? 1 : 0}|${botSig}`,
    };
  });
}

function classifyFetchError(error: unknown, connection: HubConnection): UsageUnavailableReason {
  if (error instanceof HubHttpError) {
    if (error.code === "bot_offline" || error.status === 503) return "bot_offline";
    if (error.status === 403 || error.code === "bot_forbidden") return "forbidden";
    return "request_failed";
  }
  return connection.state.status !== "online" ? "host_offline" : "request_failed";
}

function HostCheckbox({
  checked,
  indeterminate,
  disabled,
  label,
  onChange,
}: {
  checked: boolean;
  indeterminate: boolean;
  disabled: boolean;
  label: string;
  onChange: () => void;
}) {
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (inputRef.current) inputRef.current.indeterminate = indeterminate;
  }, [indeterminate]);
  return (
    <input
      ref={inputRef}
      type="checkbox"
      checked={checked}
      disabled={disabled}
      aria-label={label}
      onChange={onChange}
    />
  );
}

export function UsageOverviewWorkspace({ hosts, close, sidebarToggle, now }: UsageOverviewWorkspaceProps) {
  const locale = useLocale();
  const isMobile = usePhoneViewport();
  const rootRef = useRef<HTMLDivElement>(null);
  const initialNow = useMemo(() => now ?? new Date(), [now]);
  const [clockNow, setClockNow] = useState<Date>(() => initialNow);
  useEffect(() => {
    if (now) setClockNow(now);
  }, [now]);

  // Subscribe to each host connection, but only trigger re-renders when host
  // online state, user role, or Bot list actually changes (not on message bursts).
  const [hostRevision, setHostRevision] = useState(0);
  const lastSignatureRef = useRef("");
  const resolvedHosts = useMemo(() => {
    void hostRevision;
    return resolveHosts(hosts);
  }, [hosts, hostRevision]);

  const combinedSignature = resolvedHosts.map((host) => host.signature).join("||");
  lastSignatureRef.current = combinedSignature;

  useEffect(() => {
    const connections = hosts.flatMap((host) => (host.connection ? [host.connection] : []));
    const check = () => {
      const nextSig = resolveHosts(hosts).map((host) => host.signature).join("||");
      if (nextSig !== lastSignatureRef.current) {
        lastSignatureRef.current = nextSig;
        setHostRevision((value) => value + 1);
      }
    };
    const unsubs = connections.map((connection) => connection.subscribe(check));
    check();
    return () => {
      for (const unsub of unsubs) unsub();
    };
  }, [hosts]);

  // Dashboard usage cache keyed by usageBotKey(hostId, botId).
  const [records, setRecords] = useState<Record<string, FetchedBotRecord>>({});
  const [refreshing, setRefreshing] = useState(false);
  const [lastRefreshedAt, setLastRefreshedAt] = useState<number>();
  const fetchGenerationRef = useRef(0);
  const abortRef = useRef<AbortController | null>(null);
  const hostsRef = useRef(resolvedHosts);
  hostsRef.current = resolvedHosts;

  const fetchAll = useCallback(async () => {
    const generation = ++fetchGenerationRef.current;
    abortRef.current?.abort();
    const controller = new AbortController();
    abortRef.current = controller;

    if (!now) setClockNow(new Date());
    const currentHosts = hostsRef.current;
    const tasks: Array<{ key: string; host: ResolvedHost; bot: Bot }> = [];
    const immediate: Record<string, FetchedBotRecord> = {};

    for (const host of currentHosts) {
      for (const bot of host.bots) {
        const key = usageBotKey(host.id, bot.id);
        if (!host.connection || !host.online) {
          immediate[key] = {
            status: "unavailable",
            unavailableReason: "host_offline",
            usage: null,
            warnings: [],
          };
        } else if (!host.owner) {
          immediate[key] = {
            status: "unavailable",
            unavailableReason: "forbidden",
            usage: null,
            warnings: [],
          };
        } else {
          tasks.push({ key, host, bot });
        }
      }
    }

    setRecords((prev) => {
      const next: Record<string, FetchedBotRecord> = { ...immediate };
      for (const { key } of tasks) {
        const existing = prev[key];
        next[key] =
          existing && (existing.status === "ready" || existing.status === "no_records")
            ? existing
            : { status: "loading", usage: null, warnings: [] };
      }
      return next;
    });

    if (tasks.length === 0) {
      setRefreshing(false);
      setLastRefreshedAt(Date.now());
      return;
    }

    setRefreshing(true);
    let cursor = 0;

    const runWorker = async () => {
      while (cursor < tasks.length) {
        if (controller.signal.aborted || fetchGenerationRef.current !== generation) return;
        const item = tasks[cursor++]!;
        const connection = item.host.connection!;
        let record: FetchedBotRecord;
        try {
          const raw = await connection.http<unknown>(
            `/api/bots/${encodeURIComponent(item.bot.id)}/dashboard`,
            { signal: anySignal([controller.signal, timeoutSignal(FETCH_TIMEOUT_MS)]) },
          );
          const parsed = botDashboardSchema.parse(raw);
          if (parsed.usage) {
            record = {
              status: "ready",
              usage: parsed.usage,
              configEngine: parsed.config?.engine,
              configModel: parsed.config?.model,
              warnings: parsed.warnings,
              fetchedAt: Date.now(),
            };
          } else if (hasUsageLedgerWarning(parsed.warnings)) {
            record = {
              status: "unavailable",
              unavailableReason: "ledger_unreadable",
              usage: null,
              configEngine: parsed.config?.engine,
              configModel: parsed.config?.model,
              warnings: parsed.warnings,
            };
          } else {
            record = {
              status: "no_records",
              usage: null,
              configEngine: parsed.config?.engine,
              configModel: parsed.config?.model,
              warnings: parsed.warnings,
              fetchedAt: Date.now(),
            };
          }
        } catch (error) {
          if (controller.signal.aborted || fetchGenerationRef.current !== generation) return;
          record = {
            status: "unavailable",
            unavailableReason: classifyFetchError(error, connection),
            usage: null,
            warnings: [],
          };
        }
        if (controller.signal.aborted || fetchGenerationRef.current !== generation) return;
        setRecords((prev) => ({ ...prev, [item.key]: record }));
      }
    };

    const workers = Array.from({ length: Math.min(FETCH_CONCURRENCY, tasks.length) }, () => runWorker());
    await Promise.all(workers);
    if (!controller.signal.aborted && fetchGenerationRef.current === generation) {
      setRefreshing(false);
      setLastRefreshedAt(Date.now());
    }
  }, [now]);

  // Fetch on mount and whenever any host reconnects or bot list changes.
  useEffect(() => {
    void fetchAll();
    return () => {
      abortRef.current?.abort();
    };
  }, [combinedSignature, fetchAll]);

  // Month buckets are UTC. A long month exceeds the signed 32-bit timer limit,
  // and a sleeping device can wake after the scheduled boundary.
  useEffect(() => {
    if (now) return;
    let timer: ReturnType<typeof setTimeout>;
    const month = clockNow.toISOString().slice(0, 7);
    const nextMonth = Date.UTC(clockNow.getUTCFullYear(), clockNow.getUTCMonth() + 1, 1);
    const checkMonth = () => {
      clearTimeout(timer);
      const current = new Date();
      if (current.toISOString().slice(0, 7) !== month) {
        void fetchAll();
        return;
      }
      timer = setTimeout(checkMonth, Math.min(2_147_483_647, nextMonth - current.getTime()));
    };
    checkMonth();
    document.addEventListener("visibilitychange", checkMonth);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", checkMonth);
    };
  }, [clockNow, fetchAll, now]);

  const period = useUsagePeriod(clockNow), { range } = period;

  // Selection state ("all" tracks every discovered Bot; "custom" tracks an explicit set).
  const [selectionMode, setSelectionMode] = useState<"all" | "custom">("all");
  const [selectedKeys, setSelectedKeys] = useState<Set<string>>(() => new Set());

  // Saved named project groups (localStorage).
  const [groups, setGroups] = useState<UsageProjectGroup[]>(() => loadUsageProjectGroups());
  const [creatingGroup, setCreatingGroup] = useState(false);
  const [newGroupName, setNewGroupName] = useState("");
  const [renamingGroupId, setRenamingGroupId] = useState<string | null>(null);
  const [renameGroupName, setRenameGroupName] = useState("");

  const persistGroups = useCallback((next: UsageProjectGroup[]) => {
    setGroups(next);
    saveUsageProjectGroups(next);
  }, []);

  // Build snapshots & host descriptors for pure aggregation.
  const { snapshots, hostDescriptors, allBotKeys } = useMemo(() => {
    const nextSnapshots: UsageBotSnapshot[] = [];
    const nextHosts: UsageHostDescriptor[] = [];
    const keys: string[] = [];

    for (const host of resolvedHosts) {
      nextHosts.push({
        id: host.id,
        name: host.name,
        online: host.online,
        ...(!host.online
          ? { unavailableReason: "host_offline" as const }
          : !host.owner
            ? { unavailableReason: "forbidden" as const }
            : {}),
      });
      for (const bot of host.bots) {
        const key = usageBotKey(host.id, bot.id);
        keys.push(key);
        const fetched = records[key];
        const status = !host.online
          ? "unavailable"
          : !host.owner
            ? "unavailable"
            : fetched?.status ?? "loading";
        const unavailableReason = !host.online
          ? "host_offline"
          : !host.owner
            ? "forbidden"
            : fetched?.unavailableReason;
        nextSnapshots.push({
          hostId: host.id,
          hostName: host.name,
          hostOnline: host.online,
          botId: bot.id,
          botName: bot.name,
          engine: bot.engine || fetched?.configEngine || "",
          model: bot.model || fetched?.configModel || "",
          status,
          unavailableReason,
          usage: host.online && host.owner ? (fetched?.usage ?? null) : null,
          warnings: fetched?.warnings ?? [],
        });
      }
    }
    return { snapshots: nextSnapshots, hostDescriptors: nextHosts, allBotKeys: keys };
  }, [resolvedHosts, records]);

  const summary = useMemo(
    () => aggregateUsageOverview(snapshots, hostDescriptors, selectedKeys, selectionMode, range),
    [snapshots, hostDescriptors, selectedKeys, selectionMode, range],
  );

  const allBotKeySet = useMemo(() => new Set(allBotKeys), [allBotKeys]);

  const effectiveSelectedKeys = useMemo(
    () => (selectionMode === "all" ? new Set(allBotKeys) : selectedKeys),
    [selectionMode, allBotKeys, selectedKeys],
  );

  const knownSelectedKeys = useCallback(
    () => new Set([...effectiveSelectedKeys].filter((key) => allBotKeySet.has(key))),
    [effectiveSelectedKeys, allBotKeySet],
  );

  const activeGroup = useMemo(
    () =>
      selectionMode === "all"
        ? undefined
        : findMatchingUsageProjectGroup(groups, selectedKeys, selectionMode, allBotKeys),
    [groups, selectedKeys, selectionMode, allBotKeys],
  );

  const rowsByHost = useMemo(() => {
    const map = new Map<string, UsageBotRowMetrics[]>();
    for (const row of summary.rows) {
      const list = map.get(row.hostId);
      if (list) list.push(row);
      else map.set(row.hostId, [row]);
    }
    return map;
  }, [summary.rows]);

  const selectAllBots = () => {
    setSelectionMode("all");
    setSelectedKeys(new Set(allBotKeys));
  };

  const clearSelection = () => {
    setSelectionMode("custom");
    setSelectedKeys(new Set());
  };

  const toggleBot = (key: string) => {
    const next = knownSelectedKeys();
    if (next.has(key)) next.delete(key);
    else next.add(key);
    setSelectionMode("custom");
    setSelectedKeys(next);
  };

  const toggleHostBots = (hostId: string) => {
    const hostRows = rowsByHost.get(hostId) ?? [];
    if (!hostRows.length) return;
    const hostKeys = hostRows.map((row) => row.key);
    const allChecked = hostKeys.every((key) => effectiveSelectedKeys.has(key));
    const next = knownSelectedKeys();
    for (const key of hostKeys) {
      if (allChecked) next.delete(key);
      else next.add(key);
    }
    setSelectionMode("custom");
    setSelectedKeys(next);
  };

  const applyProjectGroup = (group: UsageProjectGroup) => {
    setSelectionMode("custom");
    setSelectedKeys(new Set(group.botKeys));
  };

  const submitCreateGroup = () => {
    const keys = [...knownSelectedKeys()];
    const { groups: next, created } = createUsageProjectGroup(groups, newGroupName, keys);
    if (!created) return;
    persistGroups(next);
    setNewGroupName("");
    setCreatingGroup(false);
    setSelectionMode("custom");
    setSelectedKeys(new Set(created.botKeys));
  };

  const submitRenameGroup = (id: string) => {
    const next = renameUsageProjectGroup(groups, id, renameGroupName);
    persistGroups(next);
    setRenamingGroupId(null);
    setRenameGroupName("");
  };

  const removeGroup = (id: string) => {
    persistGroups(deleteUsageProjectGroup(groups, id));
    if (renamingGroupId === id) {
      setRenamingGroupId(null);
      setRenameGroupName("");
    }
  };

  // The Bot list under the header button, and the page of one Bot.
  const [picking, setPicking] = useState(false);
  const [openKey, setOpenKey] = useState<string>();
  const pickerRef = useRef<HTMLDivElement>(null);
  const pickerButtonRef = useRef<HTMLButtonElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const listScroll = useRef(0);
  const [measure, setMeasure] = useState<UsageMeasure>("tokens");
  const [split, setSplit] = useState<"bot" | "kind">("bot");
  const closePicker = useCallback(() => {
    setPicking(false);
    setCreatingGroup(false);
    setNewGroupName("");
    setRenamingGroupId(null);
    setRenameGroupName("");
  }, []);
  useEffect(() => {
    if (!picking) return;
    const outside = (event: Event) => {
      const target = event.target as Node;
      if (!pickerRef.current?.contains(target) && !pickerButtonRef.current?.contains(target)) closePicker();
    };
    document.addEventListener("pointerdown", outside);
    return () => document.removeEventListener("pointerdown", outside);
  }, [picking, closePicker]);
  const openBot = (key: string) => {
    listScroll.current = scrollRef.current?.scrollTop ?? 0;
    setOpenKey(key);
  };
  const detailOpen = openKey !== undefined && allBotKeySet.has(openKey);
  useEffect(() => {
    if (scrollRef.current) scrollRef.current.scrollTop = detailOpen ? 0 : listScroll.current;
  }, [detailOpen]);

  // Focus & Escape / Android back navigation.
  useEffect(() => {
    rootRef.current?.focus({ preventScroll: true });
  }, []);

  const handleBack = useCallback(() => {
    if (creatingGroup) {
      setCreatingGroup(false);
      setNewGroupName("");
      return;
    }
    if (renamingGroupId) {
      setRenamingGroupId(null);
      setRenameGroupName("");
      return;
    }
    if (picking) {
      closePicker();
      pickerButtonRef.current?.focus({ preventScroll: true });
      return;
    }
    if (detailOpen) {
      setOpenKey(undefined);
      rootRef.current?.focus({ preventScroll: true });
      return;
    }
    close();
  }, [creatingGroup, renamingGroupId, picking, closePicker, detailOpen, close]);

  useBackAction(rootRef, handleBack);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.isComposing || event.keyCode === 229) return;
      if (document.querySelector("dialog[open]")) return;
      event.preventDefault();
      handleBack();
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [handleBack]);

  const timeFormatter = useMemo(
    () =>
      new Intl.DateTimeFormat(localeIntlTag(locale), {
        hour: "2-digit",
        minute: "2-digit",
        second: "2-digit",
      }),
    [locale],
  );

  // Who is missing from the numbers. Unavailable is never counted as zero.
  const unavailableHostIds = useMemo(
    () => new Set(summary.unavailableHosts.map((item) => item.hostId)),
    [summary.unavailableHosts],
  );
  const names = (list: readonly string[]) => list.join(locale === "en" ? ", " : "、");
  const hostNames = (reason: UsageUnavailableReason) =>
    summary.selectedUnavailableHosts.filter((host) => host.reason === reason).map((host) => host.hostName);
  const offlineHosts = hostNames("host_offline"), restrictedHosts = hostNames("forbidden");
  const unreadBots = summary.unavailableSelectedBots.filter((row) => !unavailableHostIds.has(row.hostId)).map((row) => row.botName);
  const notices = [
    ...(offlineHosts.length ? [t("{0} 离线，没有计入合计", names(offlineHosts))] : []),
    ...(restrictedHosts.length ? [t("{0} 需要管理员权限，没有计入合计", names(restrictedHosts))] : []),
    ...(unreadBots.length ? [t("{0} 暂未获取，没有计入合计", names(unreadBots))] : []),
    ...(summary.hasFallbackBackup ? [t("部分已勾选 Bot 的当前账本不可读，正在使用最近有效备份，数据可能较旧。")] : []),
  ];

  const scopeTitle = selectionMode === "all" ? t("全部 Bot") : activeGroup ? activeGroup.name : t("已选");
  const displayState = resolveUsageTotalDisplayState(summary);
  const ready = displayState === "normal" || displayState === "unmetered_only";
  const stateText = displayState === "loading" ? t("读取中…")
    : displayState === "unavailable" ? t("暂未获取")
    : displayState === "invalid_date_range" ? t("请选择有效的起止日期（UTC）")
    : displayState === "empty_selection" ? t("还没有选择 Bot") : "";
  const amount: UsageAmountParts = {
    reported: summary.hasRecordedCost ? summary.totalCostUsd : undefined,
    estimated: summary.estimatedCostUsd,
    unpriced: summary.unpricedRequestCount,
    used: summary.requestCount > 0 || summary.unmeteredRequestCount > 0 || summary.totalTokens > 0,
  };
  const uncounted = summary.unpricedRequestCount + summary.unmeteredRequestCount;
  const turns = summary.requestCount + summary.unmeteredRequestCount;
  const blank = displayState === "loading" || displayState === "unavailable" ? stateText : "—";
  const tokensText = displayState === "normal" ? summary.totalTokens.toLocaleString() : displayState === "unmetered_only" ? t("未上报") : blank;
  const figure = (id: string, label: string, value: ReactNode, note?: ReactNode): UsageFigure =>
    ({ id, label, value: ready ? value : blank, note: ready ? note : undefined, muted: !ready });
  const figures: UsageFigure[] = isMobile ? [
    { id: "tokens", label: "Tokens", value: tokensText, muted: displayState !== "normal", note: ready ? <>tokens · {t("参考金额")} <UsageAmount parts={amount}/></> : displayState === "loading" ? undefined : stateText },
    figure("cache", t("缓存占输入"), cacheShare(summary.inputTokens, summary.cachedTokens)),
    figure("turns", t("轮次"), turns.toLocaleString()),
    figure("uncounted", t("没有计入金额"), t("{0} 次", uncounted.toLocaleString())),
  ] : [
    { id: "tokens", label: "Tokens", value: tokensText, muted: displayState !== "normal",
      note: ready ? `${t("输入 {0}", summary.inputTokens.toLocaleString())} · ${t("输出 {0}", summary.outputTokens.toLocaleString())}` : displayState === "loading" ? undefined : stateText },
    figure("amount", t("参考金额"), <UsageAmount parts={amount}/>, usageAmountSource(amount)),
    figure("cache", t("缓存占输入"), cacheShare(summary.inputTokens, summary.cachedTokens), t("缓存 {0}", summary.cachedTokens.toLocaleString())),
    figure("turns", t("轮次"), turns.toLocaleString(), summary.requestCount ? t("平均每轮 {0}", Math.round(summary.totalTokens / summary.requestCount).toLocaleString()) : undefined),
  ];

  // One column per day (or month), one colour per Bot.
  const chart = useMemo(() => {
    const isSelected = (key: string) => effectiveSelectedKeys.has(key);
    const byKey = new Map(snapshots.map((snapshot) => [usageBotKey(snapshot.hostId, snapshot.botId), snapshot]));
    const { order, colors } = usageBotColors(snapshots, isSelected);
    const ledgers = order.flatMap((key) => byKey.get(key)!.usage ? [{ key, name: byKey.get(key)!.botName, usage: byKey.get(key)!.usage }] : []);
    const timeline = usageTimeline(range, ledgers.map((item) => item.usage), clockNow);
    const bots = ledgers.map((item) => ({ ...item, buckets: timeline.keys.map((key) => usageBucketAt(item.usage, timeline, key, range)) }));
    return { timeline, colors, bots, trend: new Map(bots.map((item) => [item.key, item.buckets.slice(0, timeline.begun).map(usageBucketTokens)])) };
  }, [snapshots, effectiveSelectedKeys, range, clockNow]);
  const { timeline } = chart;
  const series = useMemo<UsageSeries[]>(() => split === "bot"
    ? chart.bots.map(({ key, name, buckets }) => ({
        id: key, label: name, color: usageColor(chart.colors.get(key)), other: !chart.colors.has(key),
        values: buckets.map(measure === "tokens" ? usageBucketTokens : usageBucketAmount),
      })).filter((item) => item.values.some((value) => value > 0))
    : usageKindSeries(timeline.keys.map((_, index) => sumUsageBuckets(chart.bots.flatMap(({ buckets }) => buckets[index] ? [buckets[index]!] : []))), measure, usageColor(0)),
  [chart, timeline, measure, split, locale]);
  const earliest = useMemo(() => earliestUsageMonth(snapshots.map((snapshot) => snapshot.usage), clockNow), [snapshots, clockNow]);

  const rowOrder = (row: UsageBotRowMetrics) => row.status === "unavailable" ? 1 : 0;
  const rows = summary.rows.filter((row) => row.selected)
    .sort((a, b) => rowOrder(a) - rowOrder(b) || b.totalTokens - a.totalTokens || b.costUsd + b.estimatedCostUsd - a.costUsd - a.estimatedCostUsd);
  const emptyHosts = selectionMode === "all" ? resolvedHosts.filter((host) => (!host.online || !host.owner) && !rowsByHost.get(host.id)?.length) : [];
  const amountOf = (row: UsageBotRowMetrics): UsageAmountParts =>
    ({ reported: row.costStatus === "recorded" ? row.costUsd : undefined, estimated: row.estimatedCostUsd, unpriced: row.unpricedRequestCount, used: row.hasActivity });
  const share = (row: UsageBotRowMetrics) => summary.totalTokens ? 100 * row.totalTokens / summary.totalTokens : 0;
  const hostById = new Map(resolvedHosts.map((host) => [host.id, host]));
  const avatar = (row: UsageBotRowMetrics, size: number) => {
    const host = hostById.get(row.hostId), face = <Avatar kind="bot" id={row.botId} name={row.botName} size={size}/>;
    return host?.connection ? <AvatarProvider connection={host.connection} conversations={NO_CONVERSATIONS} directory={host.bots}>{face}</AvatarProvider> : face;
  };
  const engineModel = (row: UsageBotRowMetrics) => row.model || row.engine;

  const openRow = openKey === undefined ? undefined : summary.rows.find((row) => row.key === openKey);
  const openUsage = openRow && snapshots.find((snapshot) => usageBotKey(snapshot.hostId, snapshot.botId) === openRow.key)?.usage;

  const refreshButton = <button type="button" className="usage-icon-button" aria-label={t("刷新")} disabled={refreshing}
    title={lastRefreshedAt !== undefined ? t("更新于 {0}", timeFormatter.format(new Date(lastRefreshedAt))) : t("刷新")}
    onClick={() => { void fetchAll(); }}><RefreshCw size={15} className={refreshing ? "spin" : undefined} aria-hidden="true"/></button>;

  const groupForm = (value: string, label: string, setValue: (value: string) => void, submit: () => void, cancel: () => void, save: string, disabled: boolean) =>
    <form className="usage-group-form" onSubmit={(event) => { event.preventDefault(); submit(); }}>
      <input type="text" autoFocus value={value} maxLength={60} aria-label={label} placeholder={t("输入项目组名称，例如：发版小组")}
        onChange={(event) => setValue(event.target.value)}
        onKeyDown={(event) => { if (event.key === "Enter" && (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229)) event.preventDefault(); }}/>
      <button type="button" className="usage-icon-button" aria-label={t("取消")} title={t("取消")} onClick={cancel}><X size={14} aria-hidden="true"/></button>
      <button type="submit" className="usage-icon-button" aria-label={save} title={save} disabled={disabled || !value.trim()}><Check size={15} aria-hidden="true"/></button>
    </form>;

  const picker = <div className="usage-picker">
    <button ref={pickerButtonRef} type="button" className="usage-picker-button" aria-haspopup="dialog" aria-expanded={picking} aria-label={t("选择要汇总的 Bot：{0}，{1} 个", scopeTitle, summary.selectedCount)}
      onClick={() => picking ? closePicker() : setPicking(true)}>
      <span>{scopeTitle}</span><small>{summary.selectedCount}</small><ChevronDown size={14} aria-hidden="true"/>
    </button>
    {picking && <div ref={pickerRef} className="usage-picker-panel" role="dialog" aria-label={t("项目分组与 Bot 选择")}>
      <div className="usage-groups">
        <button type="button" className="usage-group" aria-pressed={selectionMode === "all"} onClick={selectAllBots}><span>{t("全部 Bot")}</span><small>{summary.totalBotCount}</small></button>
        {groups.map((group) => renamingGroupId === group.id
          ? <div key={group.id}>{groupForm(renameGroupName, t("项目组名称"), setRenameGroupName, () => submitRenameGroup(group.id), () => { setRenamingGroupId(null); setRenameGroupName(""); }, t("保存"), false)}</div>
          : <div key={group.id} className="usage-group-row">
            <button type="button" className="usage-group" aria-pressed={activeGroup?.id === group.id} onClick={() => applyProjectGroup(group)}><span>{group.name}</span><small>{group.botKeys.length}</small></button>
            <button type="button" className="usage-icon-button" aria-label={t("重命名项目组：{0}", group.name)} title={t("重命名")} onClick={() => { setCreatingGroup(false); setRenamingGroupId(group.id); setRenameGroupName(group.name); }}><Pencil size={13} aria-hidden="true"/></button>
            <button type="button" className="usage-icon-button" aria-label={t("删除项目组：{0}", group.name)} title={t("删除")} onClick={() => removeGroup(group.id)}><Trash2 size={13} aria-hidden="true"/></button>
          </div>)}
        {creatingGroup
          ? groupForm(newGroupName, t("新项目组名称"), setNewGroupName, submitCreateGroup, () => { setCreatingGroup(false); setNewGroupName(""); }, t("保存项目组"), summary.selectedCount === 0)
          : <button type="button" className="usage-group usage-group-new" disabled={summary.selectedCount === 0} onClick={() => { setRenamingGroupId(null); setNewGroupName(""); setCreatingGroup(true); }}><Plus size={14} aria-hidden="true"/><span>{t("把已选的 Bot 存为项目组")}</span></button>}
      </div>
      <div className="usage-choices">
        <p><span>{t("已选 {0} 个 Bot", summary.selectedCount)}</span>
          <button type="button" className="usage-text-button" disabled={summary.totalBotCount === 0} onClick={selectAllBots}>{t("全选")}</button>
          <button type="button" className="usage-text-button" disabled={summary.selectedCount === 0 && !summary.hasUnavailableEmptyHost} onClick={clearSelection}>{t("清空")}</button></p>
        {resolvedHosts.map((host) => {
          const hostRows = rowsByHost.get(host.id) ?? [], checked = hostRows.filter((row) => row.selected).length;
          return <div key={host.id} data-usage-host={host.id}>
            <label className="usage-choice is-host">
              <HostCheckbox checked={hostRows.length > 0 && checked === hostRows.length} indeterminate={checked > 0 && checked < hostRows.length} disabled={!hostRows.length} label={t("全选 {0} 的 Bot", host.name)} onChange={() => toggleHostBots(host.id)}/>
              <span>{host.name}</span>{!host.online && <small>{t("离线")}</small>}
            </label>
            {hostRows.map((row) => <label key={row.key} className="usage-choice">
              <input type="checkbox" checked={row.selected} aria-label={t("计入汇总：{0} · {1}", row.hostName, row.botName)} onChange={() => toggleBot(row.key)}/>
              {avatar(row, 20)}<span>{row.botName}</span>{row.status === "unavailable" && host.online && <small>{t("暂未获取")}</small>}
            </label>)}
            {!hostRows.length && <p className="usage-muted">{host.online ? t("此主机暂无 Bot") : t("主机离线，暂未获取 Bot 列表")}</p>}
          </div>;
        })}
      </div>
    </div>}
  </div>;

  const missingRow = (row: UsageBotRowMetrics) => t("暂未获取（{0}，未计为 0）", unavailableReasonLabel(row.unavailableReason));
  const missingHost = (host: ResolvedHost) => t("暂未获取（{0}，未计为 0）", host.online ? t("需要管理员权限") : t("主机离线"));
  const number = (row: UsageBotRowMetrics, value: number) =>
    row.requestCount > 0 || row.totalTokens > 0 ? value.toLocaleString() : <span className="usage-muted">{row.unmeteredRequestCount ? t("未上报") : "—"}</span>;

  const table = <table className="usage-table" aria-label={t("各 Bot 用量明细")}>
    <thead><tr><th>Bot</th><th className="is-trend">{usageChartTitle(timeline)}</th><th className="is-share">{t("占比")}</th><th className="is-kind">{t("输入")}</th><th className="is-kind">{t("输出")}</th><th className="is-kind">{t("缓存")}</th><th>{t("合计")}</th><th>{t("参考金额")}</th></tr></thead>
    <tbody>
      {rows.map((row) => {
        const color = usageColor(chart.colors.get(row.key));
        const name = <>{avatar(row, 26)}<BotName id={row.botId} name={row.botName} bot={{ engine: row.engine, model: row.model }}/></>;
        if (row.status === "unavailable" || row.status === "loading") return <tr key={row.key} data-usage-row={row.key} className="is-unavailable">
          <td><span className="usage-bot"><UsageDot color="var(--usage-other)"/>{name}<small>{row.hostName}</small></span></td>
          <td colSpan={7}>{row.status === "loading" ? t("读取中…") : missingRow(row)}</td>
        </tr>;
        return <tr key={row.key} data-usage-row={row.key} onClick={() => openBot(row.key)}>
          <td><span className="usage-bot"><UsageDot color={color}/><button type="button" onClick={(event) => { event.stopPropagation(); openBot(row.key); }}>{name}</button><small>{row.hostName}</small>{row.usageSource === "last-good" && <small title={t("当前账本不可读，正在展示最近有效备份，数据可能较旧。")}>{t("备份")}</small>}</span></td>
          <td className="is-trend"><UsageSparkline values={chart.trend.get(row.key) ?? []} color={color}/></td>
          <td className="is-share">{row.totalTokens > 0 && <span className="usage-share"><i><i style={{ width: `${Math.max(2, share(row))}%`, background: color }}/></i>{formatUsageShare(row.totalTokens, summary.totalTokens)}</span>}</td>
          <td className="is-kind">{number(row, row.inputTokens)}</td><td className="is-kind">{number(row, row.outputTokens)}</td><td className="is-kind">{number(row, row.cachedTokens)}</td>
          <td><strong>{number(row, row.totalTokens)}</strong></td>
          <td><UsageAmount parts={amountOf(row)}/></td>
        </tr>;
      })}
      {emptyHosts.map((host) => <tr key={`host:${host.id}`} className="is-unavailable is-host"><td>{host.name}</td><td colSpan={7}>{missingHost(host)}</td></tr>)}
    </tbody>
  </table>;

  const list = <ul className="usage-list" aria-label={t("各 Bot 用量明细")}>
    {rows.map((row) => <li key={row.key} data-usage-row={row.key}>
      {row.status === "unavailable" || row.status === "loading"
        ? <div className="usage-list-row is-unavailable">{avatar(row, 30)}<span><strong>{row.botName}</strong><small>{row.status === "loading" ? t("读取中…") : missingRow(row)}</small></span></div>
        : <button type="button" className="usage-list-row" onClick={() => openBot(row.key)}>
          {avatar(row, 30)}<span><strong>{row.botName}</strong><small>{row.hostName}</small></span>
          <UsageSparkline values={chart.trend.get(row.key) ?? []} color={usageColor(chart.colors.get(row.key))} width={58} height={20}/>
          <span className="is-numbers"><strong>{number(row, row.totalTokens)}</strong><small><UsageAmount parts={amountOf(row)}/></small></span>
        </button>}
    </li>)}
    {emptyHosts.map((host) => <li key={`host:${host.id}`}><div className="usage-list-row is-unavailable is-host"><span><strong>{host.name}</strong><small>{missingHost(host)}</small></span></div></li>)}
  </ul>;

  const gapNotes = usageGapNotes({ unmetered: summary.unmeteredRequestCount, unpriced: summary.unpricedRequestCount, legacy: summary.legacyRequestCount });
  const emptyChart = !ready ? stateText : measure === "amount" ? t("这段时间没有可用的金额") : summary.totalTokens > 0 ? t("这段时间没有按日期的记录") : t("这段时间没有用量记录");
  const overview = <>
    {notices.length > 0 && <ul className="usage-notices" role="status">{notices.map((notice) => <li key={notice}><Info size={14} aria-hidden="true"/>{notice}</li>)}</ul>}
    <UsageFigures figures={figures} compact={isMobile}/>
    <section className="usage-chart-section">
      <header><h2>{usageChartTitle(timeline)}</h2><UsageLegend series={series}/>
        <UsageSwitch label={t("柱子的分法")} value={split} onChange={setSplit} options={[["bot", t("按 Bot")], ["kind", t("按类型")]]}/>
        <UsageMeasureSwitch measure={measure} onChange={setMeasure}/></header>
      <UsageChart timeline={timeline} series={ready ? series : NO_SERIES} measure={measure} compact={isMobile} height={isMobile ? 132 : 196} empty={emptyChart}
        label={`${usageChartTitle(timeline)} · ${measure === "tokens" ? "Tokens" : t("金额")}`}/>
    </section>
    {rows.length || emptyHosts.length ? isMobile ? list : table : <p className="usage-empty">{summary.totalBotCount ? t("还没有选择 Bot") : t("当前没有可展示的 Bot。")}</p>}
    {ready && <footer className="usage-footnotes">
      {summary.estimatedCostUsd > 0 && <p>{t("≈ 按官网标价估算，不计入预算，也不代表订阅账单")}</p>}
      <p>{t("日期按 UTC 计算")}</p>
      {(gapNotes.length > 0 || summary.estimateRatesDate) && <details><summary>{uncounted ? t("{0} 次没有计入金额", uncounted.toLocaleString()) : t("金额说明")}</summary>
        {gapNotes.map((note) => <p key={note}>{note}</p>)}
        {summary.estimateRatesDate && <p>{usageRatesNote(summary.estimateRatesDate)}</p>}
      </details>}
    </footer>}
  </>;

  const detail = openRow && (openRow.status === "unavailable"
    ? <p className="usage-empty">{missingRow(openRow)}</p>
    : openRow.status === "loading" ? <p className="usage-empty">{t("读取中…")}</p>
    : <>
      {openRow.usageSource === "last-good" && <ul className="usage-notices" role="status"><li><Info size={14} aria-hidden="true"/>{t("当前账本不可读，正在展示最近有效备份，数据可能较旧。")}</li></ul>}
      <UsageBotDetail key={openRow.key} usage={openUsage ?? null} range={range} now={clockNow} compact={isMobile} color={usageColor(chart.colors.get(openRow.key))} allTokens={openRow.selected ? summary.totalTokens : undefined}/>
    </>);

  const backLabel = openRow ? t("返回全部 Bot 的用量") : t("返回");
  const identity = openRow && <>{avatar(openRow, 28)}<h1>{openRow.botName}</h1>
    <span className="usage-identity"><BotName id={openRow.botId} name={engineModel(openRow)} bot={{ engine: openRow.engine, model: openRow.model }}/><span>· {openRow.hostName}</span></span></>;
  const periodPicker = <UsagePeriodPicker period={period} earliest={earliest}/>;
  return (
    <div ref={rootRef} tabIndex={-1} className={`usage-overview-shell usage-colors${isMobile ? " is-mobile" : ""}`} data-testid="usage-overview-workspace">
      <header className="usage-overview-topbar">
        {sidebarToggle}
        {(isMobile || openRow) && <button type="button" className="usage-icon-button is-back" aria-label={backLabel} title={backLabel} onClick={handleBack}><ArrowLeft size={isMobile ? 19 : 16} aria-hidden="true"/></button>}
        {identity ?? <><h1>{t("用量")}</h1>{picker}</>}
        <span className="usage-topbar-space"/>
        {!isMobile && periodPicker}
        {refreshButton}
        {!isMobile && <button type="button" className="usage-icon-button" aria-label={t("关闭用量")} title={t("关闭用量")} onClick={close}><X size={16} aria-hidden="true"/></button>}
      </header>
      <div ref={scrollRef} className="usage-overview-body">
        <main className="usage-overview-page" aria-label={t("用量汇总明细")}>
          {isMobile && periodPicker}
          <UsageDateError range={range}/>
          {openRow ? detail : overview}
        </main>
      </div>
    </div>
  );
}
