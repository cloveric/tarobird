import { useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  ArrowLeft,
  Bookmark,
  Check,
  ChevronDown,
  ChevronUp,
  Info,
  Layers,
  Monitor,
  Pencil,
  Plus,
  RefreshCw,
  SlidersHorizontal,
  Trash2,
  X,
} from "lucide-react";
import { botDashboardSchema, type BotDashboard } from "../../src/client-protocol/dashboard.js";
import { anySignal, timeoutSignal } from "./abort-signals.js";
import { useBackAction } from "./back-navigation.js";
import type { Bot, HubConnection } from "./connection.js";
import { HubHttpError } from "./http-error.js";
import { localeIntlTag, t, useLocale } from "./i18n.js";
import {
  aggregateUsageOverview,
  createUsageProjectGroup,
  defaultCustomDateRange,
  deleteUsageProjectGroup,
  findMatchingUsageProjectGroup,
  formatUsageUsd,
  hasUsageLedgerWarning,
  loadUsageProjectGroups,
  renameUsageProjectGroup,
  resolveUsageTotalDisplayState,
  saveUsageProjectGroups,
  usageBotKey,
  type UsageBotRowMetrics,
  type UsageBotSnapshot,
  type UsageHostDescriptor,
  type UsageOverviewRange,
  type UsageOverviewRangeKind,
  type UsageProjectGroup,
  type UsageUnavailableReason,
} from "./usage-overview.js";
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

function engineModelText(engine: string, model: string): string {
  if (engine && model) return `${engine} · ${model}`;
  return engine || model || "—";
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

export function UsageOverviewWorkspace({ hosts, close, now }: UsageOverviewWorkspaceProps) {
  const locale = useLocale();
  const rootRef = useRef<HTMLDivElement>(null);
  const backRef = useRef<HTMLButtonElement>(null);
  const railId = useId();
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

  // Time range state.
  const defaultDates = useMemo(() => defaultCustomDateRange(initialNow), [initialNow]);
  const [rangeKind, setRangeKind] = useState<UsageOverviewRangeKind>("this_month");
  const [customStart, setCustomStart] = useState(defaultDates.startDate);
  const [customEnd, setCustomEnd] = useState(defaultDates.endDate);

  const range: UsageOverviewRange = useMemo(() => {
    if (rangeKind === "date_range") {
      return { kind: "date_range", startDate: customStart, endDate: customEnd };
    }
    return { kind: rangeKind };
  }, [rangeKind, customStart, customEnd]);

  // Selection state ("all" tracks every discovered Bot; "custom" tracks an explicit set).
  const [selectionMode, setSelectionMode] = useState<"all" | "custom">("all");
  const [selectedKeys, setSelectedKeys] = useState<Set<string>>(() => new Set());

  // Saved named project groups (localStorage).
  const [groups, setGroups] = useState<UsageProjectGroup[]>(() => loadUsageProjectGroups());
  const [creatingGroup, setCreatingGroup] = useState(false);
  const [newGroupName, setNewGroupName] = useState("");
  const [renamingGroupId, setRenamingGroupId] = useState<string | null>(null);
  const [renameGroupName, setRenameGroupName] = useState("");
  const [mobileRailOpen, setMobileRailOpen] = useState(false);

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
    () => aggregateUsageOverview(snapshots, hostDescriptors, selectedKeys, selectionMode, range, clockNow),
    [snapshots, hostDescriptors, selectedKeys, selectionMode, range, clockNow],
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

  // Focus & Escape / Android back navigation.
  useEffect(() => {
    backRef.current?.focus({ preventScroll: true });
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
    if (mobileRailOpen) {
      setMobileRailOpen(false);
      return;
    }
    close();
  }, [creatingGroup, renamingGroupId, mobileRailOpen, close]);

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

  // Build unavailable notices cleanly: offline/unreadable Hosts + individual unavailable Bots on online Hosts.
  const offlineHostIds = new Set(summary.unavailableHosts.map((item) => item.hostId));
  const selectedUnavailableOnOnlineHosts = summary.unavailableSelectedBots.filter(
    (row) => !offlineHostIds.has(row.hostId),
  );
  const selectedOfflineHosts = summary.selectedUnavailableHosts;
  const selectedOfflineHostIds = new Set(selectedOfflineHosts.map((item) => item.hostId));
  const unselectedOfflineHosts = summary.unavailableHosts.filter(
    (host) => !selectedOfflineHostIds.has(host.hostId),
  );
  const unselectedUnavailableOnOnlineHosts = summary.rows.filter(
    (row) => !row.selected && row.status === "unavailable" && !offlineHostIds.has(row.hostId),
  );

  const hasSelectedUnavailableWarning =
    selectedOfflineHosts.length > 0 || selectedUnavailableOnOnlineHosts.length > 0;
  const hasBackgroundUnavailableInfo =
    unselectedOfflineHosts.length > 0 || unselectedUnavailableOnOnlineHosts.length > 0;

  const partialReasons: string[] = [];
  if (summary.hasTokenOnlyBots) partialReasons.push(t("含仅统计 token 的 Bot"));
  if (summary.hasUnmeteredTurns) partialReasons.push(t("含未上报轮次"));
  if (summary.hasUnavailableSelectedBots || summary.hasUnavailableEmptyHost) {
    partialReasons.push(t("含暂未获取的 Bot"));
  }

  const scopeTitle =
    selectionMode === "all"
      ? t("全部 Bot")
      : activeGroup
        ? activeGroup.name
        : t("自定义项目组");

  const rangeCaption =
    rangeKind === "this_month" || rangeKind === "last_month"
      ? t("UTC 月份：{0}", summary.rangeLabel)
      : rangeKind === "date_range"
        ? summary.invalidDateRange
          ? t("请选择有效的起止日期（UTC）")
          : t("UTC 日期：{0}", summary.rangeLabel)
        : t("UTC 累计全部");

  const displayState = resolveUsageTotalDisplayState(summary);
  const isReadyTotal = displayState === "normal" || displayState === "unmetered_only";

  const renderTotalCostCell = () => {
    switch (displayState) {
      case "invalid_date_range":
      case "empty_selection":
        return <span className="usage-cell-muted">—</span>;
      case "loading":
        return <span className="usage-cell-muted">{t("读取中…")}</span>;
      case "unavailable":
        return <span className="usage-pill is-unavailable">{t("暂未获取")}</span>;
      case "unmetered_only":
      case "normal": {
        if (summary.hasRecordedCost) {
          return (
            <span className="usage-cell-stack">
              <span>{formatUsageUsd(summary.totalCostUsd)}</span>
              {summary.isPartialCost && <span className="usage-pill is-partial">{t("部分金额")}</span>}
            </span>
          );
        }
        if (summary.hasTokenOnlyBots) {
          return (
            <span className="usage-cell-stack">
              <span className="usage-pill is-neutral">{t("仅统计 token")}</span>
              {summary.isPartialCost && <span className="usage-pill is-partial">{t("部分金额")}</span>}
            </span>
          );
        }
        if (summary.hasUnmeteredTurns) {
          return (
            <span className="usage-cell-stack">
              <span className="usage-pill is-warn">{t("未上报费用")}</span>
              <span className="usage-pill is-partial">{t("部分金额")}</span>
            </span>
          );
        }
        if (summary.isPartialCost) {
          return (
            <span className="usage-cell-stack">
              <span className="usage-cell-muted">—</span>
              <span className="usage-pill is-partial">{t("部分金额")}</span>
            </span>
          );
        }
        return <span className="usage-cell-muted">—</span>;
      }
    }
  };

  const renderRowCostCell = (row: UsageBotRowMetrics) => {
    if (summary.invalidDateRange) return <span className="usage-cell-muted">—</span>;
    switch (row.costStatus) {
      case "loading":
        return <span className="usage-cell-muted">{t("读取中…")}</span>;
      case "unavailable":
        return <span className="usage-pill is-unavailable">{t("暂未获取")}</span>;
      case "recorded":
        return (
          <span className="usage-cell-stack">
            <span>{formatUsageUsd(row.costUsd)}</span>
            {row.hasPartialCost && <span className="usage-pill is-partial">{t("部分金额")}</span>}
          </span>
        );
      case "token_only":
        return <span className="usage-pill is-neutral">{t("仅统计 token")}</span>;
      case "unmetered_only":
        return <span className="usage-pill is-warn">{t("未上报费用")}</span>;
      case "no_usage":
      default:
        return <span className="usage-cell-muted">—</span>;
    }
  };

  const totalTokensDisplay = (() => {
    switch (displayState) {
      case "invalid_date_range":
      case "empty_selection":
        return "—";
      case "loading":
        return t("读取中…");
      case "unavailable":
        return t("暂未获取");
      case "unmetered_only":
        return t("未上报");
      case "normal":
        return summary.totalTokens.toLocaleString();
    }
  })();

  const totalRequestsDisplay = (() => {
    switch (displayState) {
      case "invalid_date_range":
      case "empty_selection":
        return "—";
      case "loading":
        return t("读取中…");
      case "unavailable":
        return t("暂未获取");
      case "unmetered_only":
      case "normal":
        return summary.requestCount.toLocaleString();
    }
  })();

  const totalCostKpiText = (() => {
    switch (displayState) {
      case "invalid_date_range":
      case "empty_selection":
        return "—";
      case "loading":
        return t("读取中…");
      case "unavailable":
        return t("暂未获取");
      case "unmetered_only":
      case "normal":
        return summary.hasRecordedCost
          ? formatUsageUsd(summary.totalCostUsd)
          : summary.hasTokenOnlyBots
            ? t("仅统计 token")
            : summary.hasUnmeteredTurns
              ? t("未上报费用")
              : "—";
    }
  })();

  const showPartialKpiBadge = isReadyTotal && summary.isPartialCost;

  const renderTotalTokenBreakdownCell = (value: number) => {
    if (displayState === "unavailable") {
      return <span className="usage-cell-muted">{t("暂未获取")}</span>;
    }
    if (displayState !== "normal") {
      return <span className="usage-cell-muted">—</span>;
    }
    return value.toLocaleString();
  };

  const renderTotalTokensCell = () => {
    if (displayState === "unavailable") {
      return <span className="usage-pill is-unavailable">{t("暂未获取")}</span>;
    }
    if (displayState !== "normal") {
      return <span className="usage-cell-muted">{totalTokensDisplay}</span>;
    }
    return totalTokensDisplay;
  };

  const renderTotalRequestsCell = () => {
    switch (displayState) {
      case "invalid_date_range":
      case "empty_selection":
        return <span className="usage-cell-muted">—</span>;
      case "loading":
        return <span className="usage-cell-muted">{t("读取中…")}</span>;
      case "unavailable":
        return <span className="usage-cell-muted">{t("暂未获取")}</span>;
      case "unmetered_only":
      case "normal":
        return (
          <span className="usage-cell-stack">
            <span>{summary.requestCount.toLocaleString()}</span>
            {summary.unmeteredRequestCount > 0 && (
              <span className="usage-pill is-warn">
                {t("+{0} 未上报", summary.unmeteredRequestCount.toLocaleString())}
              </span>
            )}
          </span>
        );
    }
  };

  const totalRowSubtitle =
    summary.unavailableSelectedCount > 0 && summary.unavailableEmptyHostCount > 0
      ? t(
          "已勾选 {0} 个可用 Bot · 另有 {1} 个 Bot 与 {2} 台主机暂未获取",
          summary.availableSelectedCount,
          summary.unavailableSelectedCount,
          summary.unavailableEmptyHostCount,
        )
      : summary.unavailableSelectedCount > 0
        ? t(
            "已勾选 {0} 个可用 Bot · 另有 {1} 个暂未获取",
            summary.availableSelectedCount,
            summary.unavailableSelectedCount,
          )
        : summary.unavailableEmptyHostCount > 0
          ? t(
              "已勾选 {0} 个可用 Bot · 另有 {1} 台主机暂未获取",
              summary.availableSelectedCount,
              summary.unavailableEmptyHostCount,
            )
          : t("已勾选 {0} 个可用 Bot", summary.availableSelectedCount);

  const emptyOfflineHosts = resolvedHosts.filter(
    (host) => (!host.online || !host.owner) && (rowsByHost.get(host.id)?.length ?? 0) === 0,
  );

  return (
    <div ref={rootRef} className="usage-overview-shell" data-testid="usage-overview-workspace">
      <header className="usage-overview-topbar">
        <div className="usage-overview-topbar-left">
          <button
            ref={backRef}
            type="button"
            className="usage-overview-btn quiet"
            onClick={close}
          >
            <ArrowLeft size={16} aria-hidden="true" />
            <span>{t("返回")}</span>
          </button>
          <h1>{t("用量汇总")}</h1>
          <span className="usage-overview-scope-chip" title={scopeTitle}>
            {scopeTitle} · {t("{0}/{1}", summary.selectedCount, summary.totalBotCount)}
          </span>
        </div>
        <div className="usage-overview-topbar-right">
          {lastRefreshedAt !== undefined && (
            <span className="usage-overview-updated">
              {t("更新于 {0}", timeFormatter.format(new Date(lastRefreshedAt)))}
            </span>
          )}
          <button
            type="button"
            className="usage-overview-btn"
            disabled={refreshing}
            onClick={() => {
              void fetchAll();
            }}
          >
            <RefreshCw size={14} className={refreshing ? "spin" : undefined} aria-hidden="true" />
            <span>{t("刷新")}</span>
          </button>
        </div>
      </header>

      <div className="usage-overview-body">
        <aside
          id={railId}
          className={`usage-overview-rail${mobileRailOpen ? " is-mobile-open" : ""}`}
          aria-label={t("项目分组与 Bot 选择")}
        >
          <section className="usage-rail-section" aria-label={t("项目组")}>
            <div className="usage-rail-section-head">
              <h2>{t("项目组")}</h2>
            </div>
            <div className="usage-preset-list">
              <div className="usage-preset-row">
                <button
                  type="button"
                  className="usage-preset-btn"
                  aria-pressed={selectionMode === "all"}
                  onClick={selectAllBots}
                >
                  <Layers size={15} aria-hidden="true" />
                  <span>{t("全部 Bot")}</span>
                  <span className="usage-preset-count">{summary.totalBotCount}</span>
                </button>
              </div>
              {groups.map((group) => {
                const isRenaming = renamingGroupId === group.id;
                const isActive = activeGroup?.id === group.id && selectionMode === "custom";
                if (isRenaming) {
                  return (
                    <form
                      key={group.id}
                      className="usage-group-form"
                      onSubmit={(event) => {
                        event.preventDefault();
                        submitRenameGroup(group.id);
                      }}
                    >
                      <input
                        type="text"
                        autoFocus
                        value={renameGroupName}
                        maxLength={60}
                        aria-label={t("项目组名称")}
                        placeholder={t("输入项目组名称")}
                        onChange={(event) => setRenameGroupName(event.target.value)}
                        onKeyDown={(event) => {
                          if (event.key === "Enter" && (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229)) {
                            event.preventDefault();
                          }
                        }}
                      />
                      <div className="usage-group-form-actions">
                        <button
                          type="button"
                          className="usage-overview-btn quiet"
                          onClick={() => {
                            setRenamingGroupId(null);
                            setRenameGroupName("");
                          }}
                        >
                          <X size={13} aria-hidden="true" />
                          <span>{t("取消")}</span>
                        </button>
                        <button
                          type="submit"
                          className="usage-overview-btn primary"
                          disabled={!renameGroupName.trim()}
                        >
                          <Check size={13} aria-hidden="true" />
                          <span>{t("保存")}</span>
                        </button>
                      </div>
                    </form>
                  );
                }
                return (
                  <div key={group.id} className="usage-preset-row">
                    <button
                      type="button"
                      className="usage-preset-btn"
                      aria-pressed={isActive}
                      onClick={() => applyProjectGroup(group)}
                    >
                      <Bookmark size={14} aria-hidden="true" />
                      <span>{group.name}</span>
                      <span className="usage-preset-count">{group.botKeys.length}</span>
                    </button>
                    <span className="usage-preset-actions">
                      <button
                        type="button"
                        className="usage-icon-btn"
                        aria-label={t("重命名项目组：{0}", group.name)}
                        title={t("重命名")}
                        onClick={() => {
                          setCreatingGroup(false);
                          setRenamingGroupId(group.id);
                          setRenameGroupName(group.name);
                        }}
                      >
                        <Pencil size={13} aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        className="usage-icon-btn danger"
                        aria-label={t("删除项目组：{0}", group.name)}
                        title={t("删除")}
                        onClick={() => removeGroup(group.id)}
                      >
                        <Trash2 size={13} aria-hidden="true" />
                      </button>
                    </span>
                  </div>
                );
              })}
            </div>

            {creatingGroup ? (
              <form
                className="usage-group-form"
                onSubmit={(event) => {
                  event.preventDefault();
                  submitCreateGroup();
                }}
              >
                <input
                  type="text"
                  autoFocus
                  value={newGroupName}
                  maxLength={60}
                  aria-label={t("新项目组名称")}
                  placeholder={t("输入项目组名称，例如：官网重构")}
                  onChange={(event) => setNewGroupName(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter" && (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229)) {
                      event.preventDefault();
                    }
                  }}
                />
                <div className="usage-group-form-actions">
                  <button
                    type="button"
                    className="usage-overview-btn quiet"
                    onClick={() => {
                      setCreatingGroup(false);
                      setNewGroupName("");
                    }}
                  >
                    {t("取消")}
                  </button>
                  <button
                    type="submit"
                    className="usage-overview-btn primary"
                    disabled={!newGroupName.trim() || summary.selectedCount === 0}
                  >
                    {t("保存项目组")}
                  </button>
                </div>
              </form>
            ) : (
              <button
                type="button"
                className="usage-save-group-trigger"
                disabled={summary.selectedCount === 0}
                onClick={() => {
                  setRenamingGroupId(null);
                  setCreatingGroup(true);
                  setNewGroupName("");
                }}
              >
                <Plus size={14} aria-hidden="true" />
                <span>{t("保存当前勾选为项目组")}</span>
              </button>
            )}
          </section>

          <section className="usage-rail-section" aria-label={t("按主机勾选 Bot")}>
            <div className="usage-rail-section-head">
              <h2>{t("按主机勾选 Bot")}</h2>
              <span className="usage-rail-quick-actions">
                <button
                  type="button"
                  className="usage-rail-link"
                  disabled={summary.totalBotCount === 0}
                  onClick={selectAllBots}
                >
                  {t("全选")}
                </button>
                <button
                  type="button"
                  className="usage-rail-link"
                  disabled={summary.selectedCount === 0 && !summary.hasUnavailableEmptyHost}
                  onClick={clearSelection}
                >
                  {t("清空")}
                </button>
              </span>
            </div>

            {resolvedHosts.map((host) => {
              const hostRows = rowsByHost.get(host.id) ?? [];
              const selectedInHost = hostRows.filter((row) => row.selected).length;
              const allInHostChecked = hostRows.length > 0 && selectedInHost === hostRows.length;
              const someInHostChecked = selectedInHost > 0 && selectedInHost < hostRows.length;
              return (
                <div key={host.id} className="usage-rail-host" data-usage-host={host.id}>
                  <div className="usage-rail-host-head">
                    <label className="usage-rail-host-toggle">
                      <HostCheckbox
                        checked={allInHostChecked}
                        indeterminate={someInHostChecked}
                        disabled={hostRows.length === 0}
                        label={t("全选 {0} 的 Bot", host.name)}
                        onChange={() => toggleHostBots(host.id)}
                      />
                      <Monitor size={13} aria-hidden="true" />
                      <span className="usage-rail-host-name" title={host.name}>
                        {host.name}
                      </span>
                    </label>
                    <span className={`usage-host-badge ${host.online ? "is-online" : "is-offline"}`}>
                      {host.online ? t("在线") : t("离线")}
                    </span>
                  </div>
                  {hostRows.length > 0 ? (
                    <div className="usage-rail-bot-list">
                      {hostRows.map((row) => (
                        <label
                          key={row.key}
                          className={`usage-rail-bot${row.status === "unavailable" ? " is-unavailable" : ""}`}
                        >
                          <input
                            type="checkbox"
                            checked={row.selected}
                            onChange={() => toggleBot(row.key)}
                          />
                          <span className="usage-rail-bot-info">
                            <span className="usage-rail-bot-name">
                              <span title={row.botName}>{row.botName}</span>
                              {row.status === "unavailable" && (
                                <span
                                  className="usage-pill is-unavailable"
                                  title={unavailableReasonLabel(row.unavailableReason)}
                                >
                                  {t("暂未获取")}
                                </span>
                              )}
                              {row.usageSource === "last-good" && (
                                <span className="usage-pill is-neutral">{t("备份")}</span>
                              )}
                            </span>
                            <span className="usage-rail-bot-meta">
                              {engineModelText(row.engine, row.model)}
                            </span>
                          </span>
                        </label>
                      ))}
                    </div>
                  ) : (
                    <p className="usage-rail-host-empty">
                      {host.online ? t("此主机暂无 Bot") : t("主机离线，暂未获取 Bot 列表")}
                    </p>
                  )}
                </div>
              );
            })}
          </section>
        </aside>

        <main className="usage-overview-main" aria-label={t("用量汇总明细")}>
          <div className="usage-overview-main-inner">
            <div className="usage-mobile-filter-bar">
              <div className="usage-mobile-filter-summary">
                <strong>{scopeTitle}</strong>
                <span>{t("已勾选 {0} / {1} 个 Bot", summary.selectedCount, summary.totalBotCount)}</span>
              </div>
              <button
                type="button"
                className="usage-overview-btn"
                aria-expanded={mobileRailOpen}
                aria-controls={railId}
                onClick={() => setMobileRailOpen((open) => !open)}
              >
                <SlidersHorizontal size={14} aria-hidden="true" />
                <span>{t("选择项目 / Bot")}</span>
                {mobileRailOpen ? <ChevronUp size={14} aria-hidden="true" /> : <ChevronDown size={14} aria-hidden="true" />}
              </button>
            </div>

            <div className="usage-range-bar">
              <div className="usage-range-segmented" role="group" aria-label={t("时间范围")}>
                {(
                  [
                    ["this_month", t("本月")],
                    ["last_month", t("上月")],
                    ["date_range", t("日期范围")],
                    ["all_time", t("全部")],
                  ] as const
                ).map(([kind, label]) => (
                  <button
                    key={kind}
                    type="button"
                    aria-pressed={rangeKind === kind}
                    onClick={() => setRangeKind(kind)}
                  >
                    {label}
                  </button>
                ))}
              </div>
              <span className="usage-range-caption">{rangeCaption}</span>
            </div>

            {rangeKind === "date_range" && (
              <div className="usage-date-inputs">
                <label>
                  <span>{t("开始日期")}</span>
                  <input
                    type="date"
                    aria-label={t("开始日期")}
                    value={customStart}
                    onChange={(event) => setCustomStart(event.target.value)}
                  />
                </label>
                <label>
                  <span>{t("结束日期")}</span>
                  <input
                    type="date"
                    aria-label={t("结束日期")}
                    value={customEnd}
                    onChange={(event) => setCustomEnd(event.target.value)}
                  />
                </label>
                {summary.invalidDateRange && (
                  <p className="usage-date-error" role="alert">
                    {t("开始日期不能晚于结束日期，请重新选择。")}
                  </p>
                )}
              </div>
            )}

            {hasSelectedUnavailableWarning && (
              <div className="usage-banner is-warning" role="status" data-testid="usage-unavailable-banner">
                <AlertTriangle size={16} aria-hidden="true" />
                <div className="usage-banner-body">
                  <strong>{t("部分主机或 Bot 暂未获取（不计为 0）")}</strong>
                  <div className="usage-banner-chips">
                    {selectedOfflineHosts.map((host) => (
                      <span key={`host:${host.hostId}`} className="usage-banner-chip">
                        {host.hostName} · {unavailableReasonLabel(host.reason)}
                      </span>
                    ))}
                    {selectedUnavailableOnOnlineHosts.map((row) => (
                      <span key={`bot:${row.key}`} className="usage-banner-chip">
                        {row.hostName} · {row.botName} · {unavailableReasonLabel(row.unavailableReason)}
                      </span>
                    ))}
                  </div>
                  <span>{t("暂未获取的记录不会按 0 计入合计，恢复连接或刷新后会自动补齐。")}</span>
                </div>
              </div>
            )}

            {!hasSelectedUnavailableWarning && hasBackgroundUnavailableInfo && (
              <div className="usage-banner is-info" role="status" data-testid="usage-unavailable-banner">
                <Info size={16} aria-hidden="true" />
                <div className="usage-banner-body">
                  <span>{t("以下未勾选的主机或 Bot 当前暂未获取（不计为 0）：")}</span>
                  <div className="usage-banner-chips">
                    {unselectedOfflineHosts.map((host) => (
                      <span key={`host:${host.hostId}`} className="usage-banner-chip">
                        {host.hostName} · {unavailableReasonLabel(host.reason)}
                      </span>
                    ))}
                    {unselectedUnavailableOnOnlineHosts.map((row) => (
                      <span key={`bot:${row.key}`} className="usage-banner-chip">
                        {row.hostName} · {row.botName} · {unavailableReasonLabel(row.unavailableReason)}
                      </span>
                    ))}
                  </div>
                </div>
              </div>
            )}

            {summary.hasFallbackBackup && (
              <div className="usage-banner is-info" role="status">
                <Info size={16} aria-hidden="true" />
                <div className="usage-banner-body">
                  <span>{t("部分已勾选 Bot 的当前账本不可读，正在使用最近有效备份，数据可能较旧。")}</span>
                </div>
              </div>
            )}

            <section className="usage-kpi-grid" aria-label={t("汇总指标")}>
              <article className="usage-kpi-card" data-kpi="tokens">
                <div className="usage-kpi-head">
                  <span className="usage-kpi-label">{t("总 tokens")}</span>
                </div>
                <strong
                  className={`usage-kpi-value${displayState !== "normal" ? " is-muted" : ""}`}
                >
                  {totalTokensDisplay}
                </strong>
                <div className="usage-kpi-sub">
                  {displayState === "invalid_date_range" ? (
                    <span>{t("请选择有效的起止日期（UTC）")}</span>
                  ) : displayState === "loading" ? (
                    <span>{t("读取中…")}</span>
                  ) : displayState === "unavailable" ? (
                    <span>{t("暂未获取的 Bot 不计为 0")}</span>
                  ) : displayState === "empty_selection" ? (
                    <span>{t("请在左侧勾选要汇总的 Bot")}</span>
                  ) : displayState === "unmetered_only" ? (
                    <span>{t("所选 Bot 仅有未上报 token 的轮次")}</span>
                  ) : (
                    <>
                      <span>{t("输入 {0}", summary.inputTokens.toLocaleString())}</span>
                      <span>{t("输出 {0}", summary.outputTokens.toLocaleString())}</span>
                      <span>{t("缓存 {0}", summary.cachedTokens.toLocaleString())}</span>
                    </>
                  )}
                </div>
              </article>

              <article className="usage-kpi-card" data-kpi="requests">
                <div className="usage-kpi-head">
                  <span className="usage-kpi-label">{t("统计轮次")}</span>
                </div>
                <strong
                  className={`usage-kpi-value${!isReadyTotal ? " is-muted" : ""}`}
                >
                  {totalRequestsDisplay}
                </strong>
                <div className="usage-kpi-sub">
                  {displayState === "invalid_date_range" ? (
                    <span>{t("请选择有效的起止日期（UTC）")}</span>
                  ) : displayState === "unavailable" ? (
                    <span>{t("暂未获取的 Bot 不计为 0")}</span>
                  ) : (
                    <>
                      {isReadyTotal && summary.unmeteredRequestCount > 0 && (
                        <span className="usage-pill is-warn">
                          {t("含 {0} 次未上报轮次", summary.unmeteredRequestCount.toLocaleString())}
                        </span>
                      )}
                      <span>{t("已统计 {0} 个可用 Bot", summary.availableSelectedCount)}</span>
                    </>
                  )}
                </div>
              </article>

              <article className="usage-kpi-card" data-kpi="cost">
                <div className="usage-kpi-head">
                  <span className="usage-kpi-label">{t("已记录金额")}</span>
                  {showPartialKpiBadge && (
                    <span className="usage-pill is-partial">{t("部分金额")}</span>
                  )}
                </div>
                <strong
                  className={`usage-kpi-value${!isReadyTotal || !summary.hasRecordedCost ? " is-muted" : ""}`}
                >
                  {totalCostKpiText}
                </strong>
                <div className="usage-kpi-sub">
                  {displayState === "invalid_date_range" ? (
                    <span>{t("请选择有效的起止日期（UTC）")}</span>
                  ) : displayState === "unavailable" ? (
                    <span>{t("暂未获取的 Bot 不计为 0")}</span>
                  ) : isReadyTotal && partialReasons.length > 0 ? (
                    <span>{partialReasons.join(" · ")}</span>
                  ) : (
                    <span>{t("仅汇总引擎上报金额，不做价格估算")}</span>
                  )}
                </div>
              </article>
            </section>

            <section className="usage-table-section" aria-label={t("Bot 用量明细")}>
              <div className="usage-table-head">
                <h2>{t("Bot 用量明细")}</h2>
                <span>{t("共 {0} 个 Bot · 已勾选 {1} 个", summary.totalBotCount, summary.selectedCount)}</span>
              </div>

              <div className="usage-table-wrap">
                {summary.rows.length === 0 && emptyOfflineHosts.length === 0 ? (
                  <p className="usage-table-empty">{t("当前没有可展示的 Bot。")}</p>
                ) : (
                  <table className="usage-table" aria-label={t("各 Bot 用量明细")}>
                    <thead>
                      <tr>
                        <th className="is-check" aria-label={t("勾选")} />
                        <th>{t("主机 · Bot · 引擎")}</th>
                        <th className="is-num">{t("输入")}</th>
                        <th className="is-num">{t("输出")}</th>
                        <th className="is-num">{t("缓存")}</th>
                        <th className="is-num">{t("合计 tokens")}</th>
                        <th className="is-num">{t("轮次")}</th>
                        <th className="is-num">{t("已记录金额")}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {summary.rows.map((row) => {
                        const isUnavailable = row.status === "unavailable";
                        const isLoading = row.status === "loading";
                        const showTokens =
                          !summary.invalidDateRange &&
                          !isUnavailable &&
                          !isLoading &&
                          (row.requestCount > 0 || row.totalTokens > 0);
                        return (
                          <tr
                            key={row.key}
                            data-usage-row={row.key}
                            className={`${row.selected ? "" : "is-unchecked"}${isUnavailable ? " is-unavailable" : ""}`.trim()}
                          >
                            <td className="is-check">
                              <input
                                type="checkbox"
                                checked={row.selected}
                                aria-label={t("计入汇总：{0} · {1}", row.hostName, row.botName)}
                                onChange={() => toggleBot(row.key)}
                              />
                            </td>
                            <td className="is-bot">
                              <div className="usage-bot-cell">
                                <div className="usage-bot-cell-title">
                                  <span className="usage-bot-cell-host">{row.hostName}</span>
                                  <span aria-hidden="true">·</span>
                                  <strong>{row.botName}</strong>
                                  {isUnavailable && (
                                    <span className="usage-pill is-unavailable">
                                      {unavailableReasonLabel(row.unavailableReason)}
                                    </span>
                                  )}
                                  {row.usageSource === "last-good" && (
                                    <span className="usage-pill is-neutral">{t("备份")}</span>
                                  )}
                                </div>
                                <span className="usage-bot-cell-sub">
                                  {engineModelText(row.engine, row.model)}
                                </span>
                              </div>
                            </td>
                            <td className="is-num" data-label={t("输入")}>
                              {showTokens ? (
                                row.inputTokens.toLocaleString()
                              ) : (
                                <span className="usage-cell-muted">{isUnavailable ? t("暂未获取") : "—"}</span>
                              )}
                            </td>
                            <td className="is-num" data-label={t("输出")}>
                              {showTokens ? (
                                row.outputTokens.toLocaleString()
                              ) : (
                                <span className="usage-cell-muted">{isUnavailable ? t("暂未获取") : "—"}</span>
                              )}
                            </td>
                            <td className="is-num" data-label={t("缓存")}>
                              {showTokens ? (
                                row.cachedTokens.toLocaleString()
                              ) : (
                                <span className="usage-cell-muted">{isUnavailable ? t("暂未获取") : "—"}</span>
                              )}
                            </td>
                            <td className="is-num usage-cell-total" data-label={t("合计 tokens")}>
                              {isLoading ? (
                                <span className="usage-cell-muted">{t("读取中…")}</span>
                              ) : isUnavailable ? (
                                <span className="usage-pill is-unavailable">{t("暂未获取")}</span>
                              ) : showTokens ? (
                                row.totalTokens.toLocaleString()
                              ) : (
                                <span className="usage-cell-muted">—</span>
                              )}
                            </td>
                            <td className="is-num" data-label={t("轮次")}>
                              {isLoading ? (
                                <span className="usage-cell-muted">{t("读取中…")}</span>
                              ) : isUnavailable ? (
                                <span className="usage-cell-muted">{t("暂未获取")}</span>
                              ) : summary.invalidDateRange || !row.hasActivity ? (
                                <span className="usage-cell-muted">—</span>
                              ) : (
                                <span className="usage-cell-stack">
                                  <span>{row.requestCount.toLocaleString()}</span>
                                  {row.unmeteredRequestCount > 0 && (
                                    <span className="usage-pill is-warn">
                                      {t("+{0} 未上报", row.unmeteredRequestCount.toLocaleString())}
                                    </span>
                                  )}
                                </span>
                              )}
                            </td>
                            <td className="is-num" data-label={t("已记录金额")}>
                              {renderRowCostCell(row)}
                            </td>
                          </tr>
                        );
                      })}
                      {emptyOfflineHosts.map((host) => (
                        <tr key={`offline-host:${host.id}`} className="is-unavailable is-host-placeholder">
                          <td colSpan={8}>
                            <div className="usage-bot-cell">
                              <div className="usage-bot-cell-title">
                                <strong>{host.name}</strong>
                                <span className="usage-pill is-unavailable">
                                  {host.online ? t("需要管理员权限") : t("主机离线")}
                                </span>
                              </div>
                              <span className="usage-bot-cell-sub">
                                {t("暂未获取（不计为 0）")}
                              </span>
                            </div>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                    <tfoot>
                      <tr data-testid="usage-overview-total-row">
                        <td className="is-check" />
                        <td className="is-bot">
                          <div className="usage-total-label">
                            <strong>{t("合计")}</strong>
                            <small>{totalRowSubtitle}</small>
                          </div>
                        </td>
                        <td className="is-num" data-label={t("输入")}>
                          {renderTotalTokenBreakdownCell(summary.inputTokens)}
                        </td>
                        <td className="is-num" data-label={t("输出")}>
                          {renderTotalTokenBreakdownCell(summary.outputTokens)}
                        </td>
                        <td className="is-num" data-label={t("缓存")}>
                          {renderTotalTokenBreakdownCell(summary.cachedTokens)}
                        </td>
                        <td className="is-num usage-cell-total" data-label={t("合计 tokens")}>
                          {renderTotalTokensCell()}
                        </td>
                        <td className="is-num" data-label={t("轮次")}>
                          {renderTotalRequestsCell()}
                        </td>
                        <td className="is-num" data-label={t("已记录金额")}>
                          {renderTotalCostCell()}
                        </td>
                      </tr>
                    </tfoot>
                  </table>
                )}
              </div>
            </section>

            <p className="usage-footnote">
              {t("用量按各 Bot 现有账本的 UTC 日/月分桶汇总，不改动主机记录方式。已记录金额仅加总引擎实际回报的美元费用，不按价格表估算。")}
            </p>
          </div>
        </main>
      </div>
    </div>
  );
}
