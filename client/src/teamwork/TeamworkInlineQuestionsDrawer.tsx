import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Bell,
  Bot as BotIcon,
  CheckCircle2,
  ChevronRight,
  ExternalLink,
  LoaderCircle,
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
  submissionGuardKey,
  TeamworkInlineSubmissionGuard,
  unresolvedWaitingNodes,
  waitingNodeKind,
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
    let generation = 0;
    const httpFetched = new Set<string>();
    const lastOnline = new Map<string, boolean>();

    const evaluateItem = async (
      item: TeamworkWaitingNode,
      allowHttpFallback: boolean,
    ): Promise<TeamworkPendingCardState> => {
      if (!item.conversationId) {
        return { status: "unavailable", reason: "no_conversation" };
      }
      const connection = item.host?.connection;
      if (!connection || item.host?.blocked) {
        return { status: "offline", reason: "offline" };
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
        if (controller.signal.aborted) return { status: "loading" };
        if (allowHttpFallback && !loaded.fromCache) httpFetched.add(item.key);
        const inspected = inspectTeamworkPendingMessage(loaded.message);
        if (inspected.status === "pending") {
          if (!liveOnline) {
            return {
              status: "offline",
              reason: "offline",
              kind: inspected.kind,
              message: inspected.message,
              cardMessage: inspected.cardMessage,
            };
          }
          if (liveReadOnly) {
            return {
              status: "offline",
              reason: "read_only",
              kind: inspected.kind,
              message: inspected.message,
              cardMessage: inspected.cardMessage,
            };
          }
          return {
            status: "ready",
            kind: inspected.kind,
            message: inspected.message,
            cardMessage: inspected.cardMessage,
            questionData: inspected.questionData,
            questionActionId: inspected.questionActionId,
            approvalActions: inspected.approvalActions,
            fromCache: loaded.fromCache,
          };
        }
        if (inspected.status === "resolved") {
          return { status: "resolved", message: inspected.message };
        }
        if (!liveOnline) {
          return { status: "offline", reason: "offline" };
        }
        return { status: "unavailable", reason: "not_found" };
      } catch {
        if (controller.signal.aborted) return { status: "loading" };
        if (!liveOnline) return { status: "offline", reason: "offline" };
        return { status: "unavailable", reason: "load_failed" };
      }
    };

    const refreshAll = async (allowHttpFallback: boolean) => {
      const currentGen = ++generation;
      const currentItems = waitingNodesRef.current;
      const results = await Promise.all(
        currentItems.map(async item => {
          const onlineNow = isTeamworkHostOnline(item.host);
          const cameOnline = lastOnline.get(item.key) === false && onlineNow;
          lastOnline.set(item.key, onlineNow);
          const useHttp = allowHttpFallback || cameOnline || !httpFetched.has(item.key);
          const state = await evaluateItem(item, useHttp);
          return [item.key, state] as const;
        }),
      );
      if (controller.signal.aborted || currentGen !== generation) return;
      setCardStates(prev => {
        const next: Record<string, TeamworkPendingCardState> = { ...prev };
        for (const [key, state] of results) {
          const prior = prev[key];
          // Keep an existing loaded card visible if a transient background refresh fails while online.
          if (
            state.status === "unavailable" &&
            state.reason === "load_failed" &&
            prior &&
            (prior.status === "ready" || prior.status === "resolved")
          ) {
            continue;
          }
          next[key] = state;
        }
        return next;
      });
    };

    void refreshAll(true);

    const uniqueConnections = new Set<HubConnection>();
    for (const item of items) {
      if (item.host?.connection) uniqueConnections.add(item.host.connection);
    }
    const unsubscribes = [...uniqueConnections].map(conn =>
      conn.subscribe(() => {
        if (!controller.signal.aborted) void refreshAll(false);
      }),
    );

    const timer = drawerOpen
      ? window.setInterval(() => {
          if (!controller.signal.aborted) void refreshAll(true);
        }, 2_500)
      : undefined;

    return () => {
      controller.abort();
      unsubscribes.forEach(unsub => unsub());
      if (timer !== undefined) window.clearInterval(timer);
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
  const submissionStatus = guardKey ? submissionGuard.status(guardKey) : "idle";

  useEffect(() => {
    setSubmitError("");
  }, [item.key, messageVersion]);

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
  const isOffline = !liveOnline || cardState?.status === "offline";
  const isReadOnly = liveReadOnly || (cardState?.status === "offline" && cardState.reason === "read_only");
  const isSubmitting = submissionStatus === "submitting";
  const isSubmitted = submissionStatus === "submitted";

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

  const disabledCard = isOffline || isReadOnly || isSubmitting || isSubmitted;
  const renderedMessage =
    message && guardedConnection
      ? buildInlineCardMessage(message, { disabled: disabledCard })
      : undefined;

  return (
    <div className="teamwork-waiting-card-body">
      {isOffline && (
        <div className="teamwork-waiting-notice is-offline" role="status">
          <WifiOff size={15} aria-hidden="true" />
          <div>
            <strong>{isReadOnly ? t("只读模式") : t("主机离线")}</strong>
            <p>
              {isReadOnly
                ? t("当前主机为只读模式，无法提交回答。")
                : t("主机「{0}」当前离线，恢复连接后即可提交回答。", item.node.hostName)}
            </p>
          </div>
        </div>
      )}

      {(isSubmitting || isSubmitted) && !isOffline && (
        <div className="teamwork-waiting-notice is-submitted" role="status">
          <LoaderCircle size={15} className="spin" aria-hidden="true" />
          <span>{t("已提交，正在等待节点继续执行…")}</span>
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
                  const offline = !isTeamworkHostOnline(item.host) || state?.status === "offline";
                  const selected = focused?.node.id === item.node.id;
                  return (
                    <button
                      key={item.key}
                      type="button"
                      role="tab"
                      aria-selected={selected}
                      className={`teamwork-waiting-queue-item${selected ? " is-active" : ""}${resolved ? " is-resolved" : ""}${offline ? " is-offline" : ""}`}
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
                          : offline
                            ? t("已断开")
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
                            : !isTeamworkHostOnline(focused.host)
                              ? "is-disconnected"
                              : "is-blocked"
                        }`}
                      >
                        {focusedState?.status === "resolved"
                          ? t("已处理")
                          : !isTeamworkHostOnline(focused.host)
                            ? t("已断开")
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
