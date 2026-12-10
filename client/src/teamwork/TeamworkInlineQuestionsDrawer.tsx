import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertCircle,
  Bell,
  Bot as BotIcon,
  CheckCircle2,
  ChevronRight,
  ExternalLink,
  LoaderCircle,
  Lock,
  RotateCcw,
  WifiOff,
  X,
} from "lucide-react";
import type { ClientFrame, Message } from "../../../src/client-protocol/index.js";
import { Avatar, AvatarProvider } from "../Avatar.js";
import type { HubConnection } from "../connection.js";
import { MessageContent } from "../Content.js";
import { t, useLocale } from "../i18n.js";
import {
  buildInlineCardMessage,
  inspectTeamworkPendingMessage,
  isTeamworkHostOnline,
  loadTeamworkPendingMessage,
  mergeTeamworkPendingCardState,
  submissionGuardKey,
  TeamworkInlineSubmissionGuard,
  unresolvedWaitingNodes,
  waitingNodeKind,
  type TeamworkPendingCardCandidate,
  type TeamworkPendingCardState,
  type TeamworkWaitingNode,
} from "./inline-questions.js";

function waitingCueLabel(kind: "question" | "approval" | undefined): string {
  return kind === "question" ? t("等你回答") : t("待你确认");
}

function createSafeCacheFacade(cache: HubConnection["cache"]): HubConnection["cache"] {
  if (
    typeof cache.questionDraft === "function" &&
    typeof cache.saveQuestionDraft === "function" &&
    typeof cache.outbox === "function"
  ) {
    return cache;
  }
  return new Proxy(cache, {
    get(target, prop) {
      if (prop === "questionDraft" && typeof target.questionDraft !== "function") {
        return async () => undefined;
      }
      if (prop === "saveQuestionDraft" && typeof target.saveQuestionDraft !== "function") {
        return async () => undefined;
      }
      if (prop === "outbox" && typeof target.outbox !== "function") {
        return async () => [];
      }
      const value = Reflect.get(target, prop, target);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });
}

interface GuardedSendContext {
  hostPublicKey: string;
  messageVersion: number;
  onSubmitted: () => void;
  onAlreadyResolved: () => void;
  onError: (message: string) => void;
}

function useGuardedInlineConnection(
  realConnection: HubConnection | undefined,
  guard: TeamworkInlineSubmissionGuard,
  context: GuardedSendContext,
): HubConnection | undefined {
  const contextRef = useRef(context);
  contextRef.current = context;

  return useMemo(() => {
    if (!realConnection) return undefined;
    const safeCache = createSafeCacheFacade(realConnection.cache);
    const guardedSend = async (frame: ClientFrame, ...rest: unknown[]) => {
      if (frame.type !== "interaction.submit") {
        return await (realConnection.send as (...args: unknown[]) => Promise<void>)(frame, ...rest);
      }
      const ctx = contextRef.current;
      const key = submissionGuardKey(
        ctx.hostPublicKey,
        frame.conversationId,
        frame.messageId,
        ctx.messageVersion,
      );
      try {
        await guard.submit({
          key,
          connection: realConnection,
          frame,
          onAlreadyResolved: ctx.onAlreadyResolved,
        });
        ctx.onSubmitted();
      } catch (error) {
        const message = error instanceof Error ? error.message : t("提交失败");
        ctx.onError(message);
        throw error;
      }
    };

    return new Proxy(realConnection, {
      get(target, prop) {
        if (prop === "send") return guardedSend;
        if (prop === "cache") return safeCache;
        if (prop === "outboxRevision") return Reflect.get(target, prop, target) ?? 0;
        const value = Reflect.get(target, prop, target);
        return typeof value === "function" ? value.bind(target) : value;
      },
    });
  }, [realConnection, guard]);
}

const connectionIds = new WeakMap<HubConnection, number>();
let nextConnectionId = 1;
function connectionToken(connection: HubConnection | undefined): number {
  if (!connection) return 0;
  let id = connectionIds.get(connection);
  if (!id) {
    id = nextConnectionId++;
    connectionIds.set(connection, id);
  }
  return id;
}

export function useTeamworkWaitingCards(
  waitingNodes: readonly TeamworkWaitingNode[],
  drawerOpen: boolean,
) {
  const [cardStates, setCardStates] = useState<Record<string, TeamworkPendingCardState>>({});
  const [reloadNonce, setReloadNonce] = useState(0);
  const [softRefreshNonce, setSoftRefreshNonce] = useState(0);
  const [submissionTick, setSubmissionTick] = useState(0);
  const guardRef = useRef<TeamworkInlineSubmissionGuard | null>(null);
  if (!guardRef.current) {
    guardRef.current = new TeamworkInlineSubmissionGuard();
  }
  const submissionGuard = guardRef.current;

  useEffect(() => {
    return submissionGuard.subscribe(() => {
      setSubmissionTick(tick => tick + 1);
    });
  }, [submissionGuard]);

  const waitingNodesRef = useRef(waitingNodes);
  waitingNodesRef.current = waitingNodes;

  const waitingSignature = waitingNodes
    .map(
      item =>
        `${item.key}:${connectionToken(item.host?.connection)}:${item.hostOnline ? 1 : 0}:${item.readOnly ? 1 : 0}`,
    )
    .join("|");

  const retryLoad = useCallback((itemKey: string) => {
    setCardStates(prev => ({ ...prev, [itemKey]: { status: "loading" } }));
    setReloadNonce(n => n + 1);
  }, []);

  const refreshQuietly = useCallback(() => {
    setSoftRefreshNonce(n => n + 1);
  }, []);

  const markResolved = useCallback((itemKey: string) => {
    setCardStates(prev => {
      const existing = prev[itemKey];
      if (existing?.status === "resolved") return prev;
      return {
        ...prev,
        [itemKey]: {
          status: "resolved",
          message: existing && "message" in existing ? existing.message : undefined,
        },
      };
    });
  }, []);

  const resetSubmissions = useCallback(() => {
    submissionGuard.reset();
    setCardStates({});
  }, [submissionGuard]);

  useEffect(() => {
    const items = waitingNodesRef.current;
    const validKeys = new Set(items.map(item => item.key));
    setCardStates(prev => {
      let changed = false;
      const next: Record<string, TeamworkPendingCardState> = {};
      for (const [key, value] of Object.entries(prev)) {
        if (validKeys.has(key)) next[key] = value;
        else changed = true;
      }
      for (const item of items) {
        if (!(item.key in next)) {
          next[item.key] = { status: "loading" };
          changed = true;
        }
      }
      return changed ? next : prev;
    });

    if (items.length === 0) return;

    const controller = new AbortController();
    const httpFetched = new Set<string>();
    const inFlightHttp = new Set<string>();
    const latestHttpSeq = new Map<string, number>();
    let nextHttpSeq = 0;
    const lastLiveState = new Map<string, { online: boolean; readOnly: boolean }>();

    const commitCandidates = (
      updates: readonly (readonly [string, TeamworkPendingCardCandidate])[],
    ) => {
      if (controller.signal.aborted || updates.length === 0) return;
      setCardStates(prev => {
        let changed = false;
        let next = prev;
        for (const [key, candidate] of updates) {
          const prior = prev[key];
          const merged = mergeTeamworkPendingCardState(prior, candidate);
          if (merged !== undefined && merged !== prior) {
            if (!changed) {
              next = { ...prev };
              changed = true;
            }
            next[key] = merged;
          }
        }
        return changed ? next : prev;
      });
    };

    const evaluateItem = async (
      item: TeamworkWaitingNode,
      allowHttpFallback: boolean,
    ): Promise<{ candidate: TeamworkPendingCardCandidate; fetchedViaHttp: boolean }> => {
      if (!item.conversationId) {
        return {
          candidate: { status: "unavailable", reason: "no_conversation" },
          fetchedViaHttp: false,
        };
      }
      const connection = item.host?.connection;
      if (!connection || item.host?.blocked) {
        return {
          candidate: { status: "offline", reason: "offline" },
          fetchedViaHttp: false,
        };
      }
      const liveOnline = isTeamworkHostOnline(item.host);
      const liveReadOnly = !!connection.isReadOnly;
      try {
        const loaded = await loadTeamworkPendingMessage(
          connection,
          item.conversationId,
          item.pendingApproval.messageId,
          { signal: controller.signal, allowHttpFallback },
        );
        if (controller.signal.aborted) {
          return { candidate: { status: "loading" }, fetchedViaHttp: false };
        }
        const inspected = inspectTeamworkPendingMessage(loaded.message);
        if (inspected.status === "pending") {
          if (!liveOnline) {
            return {
              candidate: {
                status: "offline",
                reason: "offline",
                kind: inspected.kind,
                message: inspected.message,
                cardMessage: inspected.cardMessage,
              },
              fetchedViaHttp: allowHttpFallback && !loaded.fromCache,
            };
          }
          if (liveReadOnly) {
            return {
              candidate: {
                status: "offline",
                reason: "read_only",
                kind: inspected.kind,
                message: inspected.message,
                cardMessage: inspected.cardMessage,
              },
              fetchedViaHttp: allowHttpFallback && !loaded.fromCache,
            };
          }
          return {
            candidate: {
              status: "ready",
              kind: inspected.kind,
              message: inspected.message,
              cardMessage: inspected.cardMessage,
              questionData: inspected.questionData,
              questionActionId: inspected.questionActionId,
              approvalActions: inspected.approvalActions,
              fromCache: loaded.fromCache,
            },
            fetchedViaHttp: allowHttpFallback && !loaded.fromCache,
          };
        }
        if (inspected.status === "resolved") {
          return {
            candidate: { status: "resolved", message: inspected.message },
            fetchedViaHttp: allowHttpFallback && !loaded.fromCache,
          };
        }
        if (!allowHttpFallback) {
          return {
            candidate: { status: "cache_miss", liveOnline, liveReadOnly },
            fetchedViaHttp: false,
          };
        }
        if (!liveOnline) {
          return {
            candidate: { status: "offline", reason: "offline" },
            fetchedViaHttp: false,
          };
        }
        return {
          candidate: { status: "unavailable", reason: "not_found" },
          fetchedViaHttp: true,
        };
      } catch {
        if (controller.signal.aborted) {
          return { candidate: { status: "loading" }, fetchedViaHttp: false };
        }
        if (!liveOnline) {
          return {
            candidate: { status: "offline", reason: "offline" },
            fetchedViaHttp: false,
          };
        }
        return {
          candidate: { status: "unavailable", reason: "load_failed" },
          fetchedViaHttp: false,
        };
      }
    };

    const refreshItemHttp = (item: TeamworkWaitingNode): Promise<void> => {
      if (controller.signal.aborted || inFlightHttp.has(item.key)) return Promise.resolve();
      const onlineNow = isTeamworkHostOnline(item.host);
      const readOnlyNow = !!item.host?.connection?.isReadOnly;
      lastLiveState.set(item.key, { online: onlineNow, readOnly: readOnlyNow });
      inFlightHttp.add(item.key);
      const seq = ++nextHttpSeq;
      latestHttpSeq.set(item.key, seq);
      return evaluateItem(item, true)
        .then(({ candidate, fetchedViaHttp }) => {
          if (controller.signal.aborted || latestHttpSeq.get(item.key) !== seq) return;
          if (fetchedViaHttp) httpFetched.add(item.key);
          commitCandidates([[item.key, candidate]]);
        })
        .finally(() => {
          if (latestHttpSeq.get(item.key) === seq) {
            inFlightHttp.delete(item.key);
          }
        });
    };

    const refreshAllHttp = () => {
      for (const item of waitingNodesRef.current) {
        void refreshItemHttp(item);
      }
    };

    const CACHE_COALESCE_MS = 60;
    let cacheRefreshSeq = 0;
    let cacheRunning = false;
    let cacheQueued = false;
    let cacheCooldownTimer: number | undefined;
    let cacheInCooldown = false;

    const runCacheRefresh = async () => {
      if (controller.signal.aborted) return;
      cacheRunning = true;
      cacheQueued = false;
      const mySeq = ++cacheRefreshSeq;
      const currentItems = waitingNodesRef.current;
      const itemsNeedingHttp: TeamworkWaitingNode[] = [];
      try {
        const updates = await Promise.all(
          currentItems.map(async item => {
            const onlineNow = isTeamworkHostOnline(item.host);
            const readOnlyNow = !!item.host?.connection?.isReadOnly;
            const prevLive = lastLiveState.get(item.key);
            const cameOnline = prevLive?.online === false && onlineNow;
            const becameWritable = prevLive?.readOnly === true && !readOnlyNow && onlineNow;
            lastLiveState.set(item.key, { online: onlineNow, readOnly: readOnlyNow });

            const { candidate } = await evaluateItem(item, false);
            if (
              onlineNow &&
              !inFlightHttp.has(item.key) &&
              (cameOnline ||
                becameWritable ||
                (candidate.status === "cache_miss" && !httpFetched.has(item.key)))
            ) {
              itemsNeedingHttp.push(item);
            }
            return [item.key, candidate] as const;
          }),
        );
        if (controller.signal.aborted || mySeq !== cacheRefreshSeq) return;
        commitCandidates(updates);
        for (const item of itemsNeedingHttp) {
          void refreshItemHttp(item);
        }
      } finally {
        cacheRunning = false;
        if (!controller.signal.aborted) {
          cacheInCooldown = true;
          cacheCooldownTimer = window.setTimeout(() => {
            cacheCooldownTimer = undefined;
            cacheInCooldown = false;
            if (cacheQueued && !controller.signal.aborted) {
              void runCacheRefresh();
            }
          }, CACHE_COALESCE_MS);
        }
      }
    };

    const scheduleCacheRefresh = () => {
      if (controller.signal.aborted) return;
      if (cacheRunning || cacheInCooldown) {
        cacheQueued = true;
        return;
      }
      void runCacheRefresh();
    };

    refreshAllHttp();

    const connectionConvIds = new Map<HubConnection, string[]>();
    for (const item of items) {
      const conn = item.host?.connection;
      if (!conn) continue;
      let convIds = connectionConvIds.get(conn);
      if (!convIds) {
        convIds = [];
        connectionConvIds.set(conn, convIds);
      }
      if (item.conversationId && !convIds.includes(item.conversationId)) {
        convIds.push(item.conversationId);
      }
    }

    const readConnectionSnapshot = (
      conn: HubConnection,
      convIds: readonly string[],
    ): string | undefined => {
      const hasConvRev = typeof conn.conversationRevision === "function";
      const hasCacheRev = typeof conn.state?.cacheRevision === "number";
      if (!hasConvRev && !hasCacheRev) return undefined;
      const status = conn.state?.status ?? "";
      const ro = conn.isReadOnly ? "1" : "0";
      const closed = conn.isClosed ? "1" : "0";
      const rev = hasConvRev
        ? convIds.map(id => conn.conversationRevision(id)).join(",")
        : String(conn.state.cacheRevision);
      return `${status}:${ro}:${closed}:${rev}`;
    };

    const unsubscribes = [...connectionConvIds.entries()].map(([conn, convIds]) => {
      let lastSnapshot = readConnectionSnapshot(conn, convIds);
      return conn.subscribe(() => {
        if (controller.signal.aborted) return;
        const nextSnapshot = readConnectionSnapshot(conn, convIds);
        if (nextSnapshot !== undefined && nextSnapshot === lastSnapshot) return;
        lastSnapshot = nextSnapshot;
        scheduleCacheRefresh();
      });
    });

    const timer = drawerOpen
      ? window.setInterval(() => {
          if (!controller.signal.aborted) refreshAllHttp();
        }, 2_500)
      : undefined;

    return () => {
      controller.abort();
      unsubscribes.forEach(unsub => unsub());
      if (timer !== undefined) window.clearInterval(timer);
      if (cacheCooldownTimer !== undefined) window.clearTimeout(cacheCooldownTimer);
    };
  }, [waitingSignature, reloadNonce, softRefreshNonce, drawerOpen]);

  return {
    cardStates,
    submissionGuard,
    submissionTick,
    retryLoad,
    refreshQuietly,
    markResolved,
    resetSubmissions,
  };
}

function WaitingCardSurface({
  item,
  cardState,
  submissionGuard,
  submissionTick,
  onOpenConversation,
  onRetryLoad,
  onMarkResolved,
  onAfterSubmit,
}: {
  item: TeamworkWaitingNode;
  cardState: TeamworkPendingCardState | undefined;
  submissionGuard: TeamworkInlineSubmissionGuard;
  submissionTick: number;
  onOpenConversation: (hostId: string, conversationId: string) => void;
  onRetryLoad: (itemKey: string) => void;
  onMarkResolved: (itemKey: string) => void;
  onAfterSubmit: () => void;
}) {
  useLocale();
  const [submitError, setSubmitError] = useState("");
  const [outboxBusy, setOutboxBusy] = useState(false);
  const message: Message | undefined =
    cardState && "message" in cardState ? cardState.message : undefined;
  const messageVersion = message?.version ?? 1;
  const guardKey = item.conversationId
    ? submissionGuardKey(
        item.node.hostPublicKey,
        item.conversationId,
        item.pendingApproval.messageId,
        messageVersion,
      )
    : "";

  // Re-read submission status whenever submissionTick advances.
  void submissionTick;
  const submissionRecord = guardKey
    ? submissionGuard.record(guardKey)
    : { status: "idle" as const };
  const submissionStatus = submissionRecord.status;

  useEffect(() => {
    setSubmitError("");
  }, [item.key, messageVersion]);

  useEffect(() => {
    const connection = item.host?.connection;
    if (!connection || !item.conversationId || !guardKey) return;
    if (cardState?.status === "resolved") return;
    let active = true;
    let lastOutboxRev = connection.outboxRevision;
    const syncOutbox = () => {
      if (typeof connection.cache?.outbox !== "function") return;
      void connection.cache
        .outbox()
        .then(entries => {
          if (!active) return;
          submissionGuard.reconcileOutbox(guardKey, {
            conversationId: item.conversationId!,
            messageId: item.pendingApproval.messageId,
            entries,
          });
        })
        .catch(() => undefined);
    };
    syncOutbox();
    const unsubConn =
      typeof connection.subscribe === "function"
        ? connection.subscribe(() => {
            const nextRev = connection.outboxRevision;
            if (nextRev !== undefined && nextRev === lastOutboxRev) return;
            lastOutboxRev = nextRev;
            syncOutbox();
          })
        : undefined;
    const unsubSettlement =
      typeof connection.subscribeOutboxSettlement === "function"
        ? connection.subscribeOutboxSettlement(receipt => {
            if (!active) return;
            if (
              receipt.entry.frame.type === "interaction.submit" &&
              receipt.entry.frame.conversationId === item.conversationId &&
              receipt.entry.frame.messageId === item.pendingApproval.messageId &&
              !receipt.messageAccepted &&
              !!receipt.entry.error
            ) {
              submissionGuard.clear(guardKey);
            }
          })
        : undefined;
    return () => {
      active = false;
      unsubConn?.();
      unsubSettlement?.();
    };
  }, [
    item.host?.connection,
    item.conversationId,
    item.pendingApproval.messageId,
    guardKey,
    cardState?.status,
    submissionGuard,
  ]);

  const guardedConnection = useGuardedInlineConnection(item.host?.connection, submissionGuard, {
    hostPublicKey: item.node.hostPublicKey,
    messageVersion,
    onSubmitted: () => {
      setSubmitError("");
      onAfterSubmit();
    },
    onAlreadyResolved: () => {
      setSubmitError("");
      onMarkResolved(item.key);
    },
    onError: msg => setSubmitError(msg),
  });

  const liveOnline = isTeamworkHostOnline(item.host);
  const liveReadOnly = !!item.host?.connection?.isReadOnly;
  const isOfflineHost =
    !liveOnline || (cardState?.status === "offline" && cardState.reason === "offline");
  const isReadOnlyHost =
    !isOfflineHost &&
    (liveReadOnly ||
      item.readOnly ||
      (cardState?.status === "offline" && cardState.reason === "read_only"));
  const isSubmitting = submissionStatus === "submitting";
  const isSubmitted = submissionStatus === "submitted";
  const isFailed = submissionStatus === "failed";

  if (!cardState || cardState.status === "loading") {
    return (
      <div className="teamwork-waiting-state" role="status">
        <LoaderCircle size={16} className="spin" aria-hidden="true" />
        <span>{t("正在加载提问卡片…")}</span>
      </div>
    );
  }

  if (cardState.status === "resolved") {
    return (
      <div className="teamwork-waiting-notice is-resolved" role="status">
        <CheckCircle2 size={16} aria-hidden="true" />
        <div>
          <strong>{t("已处理")}</strong>
          <p>{t("该节点的提问已处理，工作流将继续执行。")}</p>
        </div>
      </div>
    );
  }

  if (cardState.status === "unavailable") {
    return (
      <div className="teamwork-waiting-fallback">
        {(item.pendingApproval.title || item.pendingApproval.detail) && (
          <div className="teamwork-waiting-preview">
            {item.pendingApproval.title && <strong>{item.pendingApproval.title}</strong>}
            {item.pendingApproval.detail && <p>{item.pendingApproval.detail}</p>}
          </div>
        )}
        <p className="teamwork-waiting-fallback-note" role="status">
          {t("暂时无法在此加载完整提问卡片，可重试或打开原对话处理。")}
        </p>
        <div className="teamwork-waiting-fallback-actions">
          <button
            type="button"
            className="teamwork-btn"
            onClick={() => onRetryLoad(item.key)}
          >
            <RotateCcw size={13} aria-hidden="true" />
            {t("重试")}
          </button>
          {item.conversationId && (
            <button
              type="button"
              className="teamwork-btn"
              onClick={() => onOpenConversation(item.node.hostId, item.conversationId!)}
            >
              <ExternalLink size={13} aria-hidden="true" />
              {t("打开对话")}
            </button>
          )}
        </div>
      </div>
    );
  }

  const disabledCard = isOfflineHost || isReadOnlyHost || isSubmitting || isSubmitted || isFailed;
  const renderedMessage =
    message && guardedConnection
      ? buildInlineCardMessage(message, { disabled: disabledCard })
      : undefined;

  return (
    <div className="teamwork-waiting-card-body">
      {(isOfflineHost || isReadOnlyHost) && (
        <div className="teamwork-waiting-notice is-offline" role="status">
          {isReadOnlyHost ? (
            <Lock size={15} aria-hidden="true" />
          ) : (
            <WifiOff size={15} aria-hidden="true" />
          )}
          <div>
            <strong>{isReadOnlyHost ? t("只读模式") : t("主机离线")}</strong>
            <p>
              {isReadOnlyHost
                ? t("当前主机为只读模式，无法提交回答。")
                : t("主机「{0}」当前离线，恢复连接后即可提交回答。", item.node.hostName)}
            </p>
          </div>
        </div>
      )}

      {(isSubmitting || isSubmitted) && !isOfflineHost && !isReadOnlyHost && (
        <div className="teamwork-waiting-notice is-submitted" role="status">
          <LoaderCircle size={15} className="spin" aria-hidden="true" />
          <span>{t("已提交，正在等待节点继续执行…")}</span>
        </div>
      )}

      {isFailed && (
        <div className="teamwork-waiting-notice is-failed" role="alert">
          <AlertCircle size={15} aria-hidden="true" />
          <div className="teamwork-waiting-notice-body">
            <span>
              {submissionRecord.expired
                ? t("此卡片操作已失效，请查看最新卡片。")
                : t("发送失败：{0}", submissionRecord.error || t("提交失败"))}
            </span>
            {submissionRecord.clientActionId &&
              (typeof item.host?.connection?.retryFailed === "function" ||
                typeof item.host?.connection?.discardFailed === "function") && (
                <div className="teamwork-waiting-notice-actions">
                  {!submissionRecord.expired &&
                    typeof item.host?.connection?.retryFailed === "function" && (
                      <button
                        type="button"
                        className="teamwork-btn"
                        disabled={outboxBusy || isOfflineHost || isReadOnlyHost}
                        onClick={() => {
                          const conn = item.host?.connection;
                          const actionId = submissionRecord.clientActionId;
                          if (!conn || !actionId) return;
                          setOutboxBusy(true);
                          setSubmitError("");
                          void conn
                            .retryFailed(actionId)
                            .catch(error => {
                              setSubmitError(
                                error instanceof Error ? error.message : t("提交失败"),
                              );
                            })
                            .finally(() => setOutboxBusy(false));
                        }}
                      >
                        <RotateCcw size={13} aria-hidden="true" />
                        {t("重试")}
                      </button>
                    )}
                  {typeof item.host?.connection?.discardFailed === "function" && (
                    <button
                      type="button"
                      className="teamwork-btn"
                      disabled={outboxBusy}
                      onClick={() => {
                        const conn = item.host?.connection;
                        const actionId = submissionRecord.clientActionId;
                        if (!conn || !actionId) return;
                        const wasExpired = !!submissionRecord.expired;
                        setOutboxBusy(true);
                        setSubmitError("");
                        void conn
                          .discardFailed(actionId)
                          .then(() => {
                            submissionGuard.clear(guardKey);
                            if (wasExpired) onAfterSubmit();
                          })
                          .catch(error => {
                            setSubmitError(error instanceof Error ? error.message : t("提交失败"));
                          })
                          .finally(() => setOutboxBusy(false));
                      }}
                    >
                      {t("移除待发送项")}
                    </button>
                  )}
                </div>
              )}
          </div>
        </div>
      )}

      {submitError && (
        <p className="error-text" role="alert">
          {submitError}
        </p>
      )}

      {renderedMessage && guardedConnection ? (
        <div className={`teamwork-waiting-card-surface${disabledCard ? " is-disabled" : ""}`}>
          <MessageContent
            key={item.key}
            message={renderedMessage}
            connection={guardedConnection}
          />
        </div>
      ) : (
        (item.pendingApproval.title || item.pendingApproval.detail) && (
          <div className="teamwork-waiting-preview">
            {item.pendingApproval.title && <strong>{item.pendingApproval.title}</strong>}
            {item.pendingApproval.detail && <p>{item.pendingApproval.detail}</p>}
          </div>
        )
      )}
    </div>
  );
}

export function TeamworkInlineQuestionsDrawer({
  waitingNodes,
  cardStates,
  submissionGuard,
  submissionTick,
  focusedNodeId,
  transitionNotice,
  onSelectNode,
  onOpenConversation,
  onRetryLoad,
  onRefreshAfterSubmit,
  onMarkResolved,
  onClose,
}: {
  waitingNodes: readonly TeamworkWaitingNode[];
  cardStates: Readonly<Record<string, TeamworkPendingCardState>>;
  submissionGuard: TeamworkInlineSubmissionGuard;
  submissionTick: number;
  focusedNodeId: string | undefined;
  transitionNotice: string;
  onSelectNode: (nodeId: string) => void;
  onOpenConversation: (hostId: string, conversationId: string) => void;
  onRetryLoad: (itemKey: string) => void;
  onRefreshAfterSubmit: () => void;
  onMarkResolved: (itemKey: string) => void;
  onClose: () => void;
}) {
  useLocale();
  const activeItems = useMemo(
    () => unresolvedWaitingNodes(waitingNodes, cardStates),
    [waitingNodes, cardStates],
  );
  const focused =
    waitingNodes.find(item => item.node.id === focusedNodeId) ??
    activeItems[0] ??
    waitingNodes[0];

  const focusedState = focused ? cardStates[focused.key] : undefined;
  const focusedKind = focused ? waitingNodeKind(focused, focusedState) : undefined;
  const focusedOfflineHost =
    !!focused &&
    (!isTeamworkHostOnline(focused.host) ||
      (focusedState?.status === "offline" && focusedState.reason === "offline"));
  const focusedReadOnlyHost =
    !!focused &&
    !focusedOfflineHost &&
    (focused.readOnly ||
      !!focused.host?.connection?.isReadOnly ||
      (focusedState?.status === "offline" && focusedState.reason === "read_only"));
  const nextActiveItem = focused
    ? activeItems.find(item => item.node.id !== focused.node.id)
    : undefined;

  return (
    <aside
      className="teamwork-drawer teamwork-waiting-drawer"
      aria-label={t("待你处理的节点")}
    >
      <header className="teamwork-drawer-header">
        <h3>
          <Bell size={15} aria-hidden="true" />
          <span>{t("待你处理")}</span>
          {activeItems.length > 0 && (
            <span className="teamwork-badge-count is-waiting">{activeItems.length}</span>
          )}
        </h3>
        <button
          type="button"
          className="teamwork-node-mini-btn"
          aria-label={t("关闭")}
          onClick={onClose}
        >
          <X size={15} aria-hidden="true" />
        </button>
      </header>

      <div className="teamwork-drawer-body teamwork-waiting-drawer-body">
        {transitionNotice && (
          <div className="teamwork-waiting-notice is-resolved" role="status">
            <CheckCircle2 size={15} aria-hidden="true" />
            <span>{transitionNotice}</span>
          </div>
        )}

        {waitingNodes.length === 0 ? (
          <div className="teamwork-waiting-empty" role="status">
            <CheckCircle2 size={24} aria-hidden="true" />
            <strong>{t("已处理")}</strong>
            <p>{t("当前没有等待你处理的节点，工作流正在继续执行。")}</p>
            <button type="button" className="teamwork-btn" onClick={onClose}>
              {t("返回画布")}
            </button>
          </div>
        ) : (
          <>
            {waitingNodes.length > 1 && (
              <div
                className="teamwork-waiting-queue"
                role="tablist"
                aria-label={t("等待中的节点")}
              >
                {waitingNodes.map(item => {
                  const state = cardStates[item.key];
                  const kind = waitingNodeKind(item, state);
                  const resolved = state?.status === "resolved";
                  const isOfflineHost =
                    !isTeamworkHostOnline(item.host) ||
                    (state?.status === "offline" && state.reason === "offline");
                  const isReadOnlyHost =
                    !isOfflineHost &&
                    (item.readOnly ||
                      !!item.host?.connection?.isReadOnly ||
                      (state?.status === "offline" && state.reason === "read_only"));
                  const selected = focused?.node.id === item.node.id;
                  return (
                    <button
                      key={item.key}
                      type="button"
                      role="tab"
                      aria-selected={selected}
                      className={`teamwork-waiting-queue-item${selected ? " is-active" : ""}${resolved ? " is-resolved" : ""}${isOfflineHost ? " is-offline" : ""}`}
                      onClick={() => onSelectNode(item.node.id)}
                    >
                      <span className="teamwork-waiting-queue-title">
                        <span className="teamwork-waiting-dot" aria-hidden="true" />
                        <strong>{item.node.conversationTitle || item.node.botName}</strong>
                      </span>
                      <small>
                        {item.node.hostName} ·{" "}
                        {resolved
                          ? t("已处理")
                          : isOfflineHost
                            ? t("已断开")
                            : isReadOnlyHost
                              ? t("只读模式")
                              : waitingCueLabel(kind)}
                      </small>
                    </button>
                  );
                })}
              </div>
            )}

            {focused && (
              <>
                <div className="teamwork-waiting-node-card">
                  <div className="teamwork-waiting-node-head">
                    <div className="teamwork-waiting-node-identity">
                      {focused.host?.connection ? (
                        <AvatarProvider
                          connection={focused.host.connection}
                          conversations={focused.host.directory?.conversations ?? []}
                          directory={focused.host.directory?.bots ?? []}
                        >
                          <Avatar
                            kind="bot"
                            id={focused.node.botId}
                            name={focused.node.botName}
                            size={32}
                          />
                        </AvatarProvider>
                      ) : (
                        <BotIcon size={24} aria-hidden="true" />
                      )}
                      <div className="teamwork-waiting-node-copy">
                        <strong>{focused.node.conversationTitle || focused.node.botName}</strong>
                        <small>
                          {focused.node.hostName} · {focused.node.botName}
                        </small>
                      </div>
                    </div>

                    <div className="teamwork-waiting-node-actions">
                      <span
                        className={`teamwork-node-status ${
                          focusedState?.status === "resolved"
                            ? "is-completed"
                            : focusedOfflineHost
                              ? "is-disconnected"
                              : "is-blocked"
                        }`}
                      >
                        {focusedState?.status === "resolved"
                          ? t("已处理")
                          : focusedOfflineHost
                            ? t("已断开")
                            : focusedReadOnlyHost
                              ? t("只读模式")
                              : waitingCueLabel(focusedKind)}
                      </span>
                      {focused.conversationId && (
                        <button
                          type="button"
                          className="teamwork-btn teamwork-waiting-open-chat"
                          onClick={() =>
                            onOpenConversation(focused.node.hostId, focused.conversationId!)
                          }
                        >
                          <ExternalLink size={13} aria-hidden="true" />
                          {t("打开对话")}
                        </button>
                      )}
                    </div>
                  </div>
                  {focused.node.role && (
                    <p className="teamwork-waiting-node-role">{focused.node.role}</p>
                  )}
                </div>

                <WaitingCardSurface
                  key={focused.key}
                  item={focused}
                  cardState={focusedState}
                  submissionGuard={submissionGuard}
                  submissionTick={submissionTick}
                  onOpenConversation={onOpenConversation}
                  onRetryLoad={onRetryLoad}
                  onMarkResolved={onMarkResolved}
                  onAfterSubmit={onRefreshAfterSubmit}
                />

                {focusedState?.status === "resolved" && nextActiveItem && (
                  <button
                    type="button"
                    className="teamwork-btn is-primary teamwork-waiting-next-btn"
                    onClick={() => onSelectNode(nextActiveItem.node.id)}
                  >
                    <span>
                      {t("处理下一个节点：{0}", nextActiveItem.node.conversationTitle || nextActiveItem.node.botName)}
                    </span>
                    <ChevronRight size={14} aria-hidden="true" />
                  </button>
                )}
              </>
            )}
          </>
        )}
      </div>
    </aside>
  );
}
