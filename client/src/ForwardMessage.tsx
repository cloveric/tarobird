import { BotName } from "./BotName.js";
import { Avatar, AvatarProvider, ConversationAvatar } from "./Avatar.js";
import "./forward-message.css";
import { BotReferences } from "./BotReferences.js";
import { botLabels } from "./bot-references.js";
import { useCallback, useEffect, useMemo, useReducer, useRef, useState, type FormEvent, type RefObject } from "react";
import { Check, Forward, Monitor, Search } from "lucide-react";
import type { Conversation, Message } from "../../src/client-protocol/index.js";
import type { HubConnection } from "./connection.js";
import { CreationDialog } from "./CreationDialog.js";
import { useConversationMessages } from "./conversation-messages.js";
import { t, useLocale } from "./i18n.js";
import { automaticGroupDiscussion, groupDiscussionViewSchema } from "../../src/client-protocol/group-discussion.js";
import { groupReplyModeFromView, type GroupReplyMode } from "./group-composer-send.js";
import { useGroupReplyMode } from "./group-reply-mode-cache.js";
import { timeoutSignal } from "./abort-signals.js";
import { forwardedAuthorName, rememberForwardedMessage } from "./pending-messages.js";
import { HubHttpError } from "./http-error.js";
import { compareRecentConversations, recentConversationOrder } from "./conversation-inbox.js";
import { createNewChat, forwardedChatTitle, matchNewChats, NewChatBots, newChatChoices, plannedChat } from "./NewChatBots.js";
import {
  cleanupCrossHostUploads,
  postCrossHostForward,
  crossHostForwardErrorMessage,
  crossHostTargetUnavailableReason,
  isPermanentSourceAttachmentError,
  transferCrossHostForward,
  type ForwardHostTarget,
} from "./cross-host-forward.js";

function conversationLabel(c: Conversation, list: readonly Conversation[]): string {
  return c.parentId ? `${list.find((parent) => parent.id === c.parentId)?.title ?? ""} / ${c.title}` : c.title;
}

export function ForwardMessage({
  message,
  conversations,
  activity,
  connection,
  hosts,
  sourceHostId,
  sourceHostName,
  close,
  sent,
  returnFocus,
}: {
  message: Message;
  conversations: Conversation[];
  activity?: ForwardHostTarget["activity"];
  connection: HubConnection;
  hosts?: ForwardHostTarget[];
  sourceHostId?: string;
  sourceHostName?: string;
  close: () => void;
  sent: (id: string, hostId?: string) => void;
  returnFocus: RefObject<HTMLElement | null>;
}) {
  useLocale();
  const [, bump] = useReducer((value: number) => value + 1, 0);

  const hostTargets = useMemo<ForwardHostTarget[]>(() => {
    if (hosts && hosts.length > 0) {
      const currentFirst = hosts.filter((h) => h.currentHost);
      const others = hosts.filter((h) => !h.currentHost);
      return [...currentFirst, ...others];
    }
    return [{
      id: sourceHostId ?? "local",
      name: sourceHostName ?? "",
      connection,
      conversations,
      activity,
      bots: connection.state.bots,
      currentHost: true,
    }];
  }, [hosts, sourceHostId, sourceHostName, connection, conversations, activity]);

  useEffect(() => {
    const seen = new Set<HubConnection>();
    const unsubscribes: Array<() => void> = [];
    for (const host of hostTargets) {
      if (seen.has(host.connection)) continue;
      seen.add(host.connection);
      unsubscribes.push(host.connection.subscribe(bump));
    }
    if (!seen.has(connection)) unsubscribes.push(connection.subscribe(bump));
    return () => { for (const stop of unsubscribes) stop(); };
  }, [hostTargets, connection]);

  const multiHost = hostTargets.length > 1;
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<"host" | "history">("host");
  const historySort = sort === "history";
  // A chosen Bot starts a new conversation; it is created only on confirmation.
  const [selectedTarget, setSelectedTarget] = useState<{ hostId: string } & ({ conversationId: string; botId?: undefined } | { botId: string; conversationId?: undefined })>();
  const [reply, setReply] = useState(false);
  const [bots, setBots] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [posting, setPosting] = useState(false);
  const [unconfirmed, setUnconfirmed] = useState(false);
  const [progressText, setProgressText] = useState("");
  const [error, setError] = useState("");
  const sending = useRef(false);
  const requestId = useRef(`forward_${crypto.randomUUID()}`);
  // Outlives requestId: every retry from this dialog reuses the conversation it created.
  const newChatId = useRef(`forward_chat_${crypto.randomUUID()}`);
  const transferAbort = useRef<AbortController | undefined>(undefined);
  const transferCache = useRef<{
    key: string;
    targetConnection: HubConnection;
    uploadedMap: Map<string, string>;
    conversationId: string;
    clientMsgId: string;
    hostId: string;
    body?: string;
  } | undefined>(undefined);

  const abandonPendingUploads = useCallback(() => {
    const currentCache = transferCache.current;
    transferCache.current = undefined;
    if (currentCache) {
      cleanupCrossHostUploads(currentCache.targetConnection, currentCache.conversationId, currentCache.clientMsgId);
    }
  }, []);

  useEffect(() => () => {
    transferAbort.current?.abort();
    abandonPendingUploads();
  }, [abandonPendingUploads]);

  const normalizedQuery = query.trim().toLocaleLowerCase();
  const hostSections = hostTargets.map((host) => {
    const hostState = host.connection.state;
    const hostBots = hostState.status === "online" ? hostState.bots : host.bots;
    const labels = botLabels(hostBots);
    const conversationsById = new Map(host.conversations.map((c) => [c.id, c]));
    const botsById = new Map(hostBots.map((bot) => [bot.id, bot]));
    const parentTitle = (c: Conversation) => c.parentId ? conversationsById.get(c.parentId)?.title : undefined;
    const label = (c: Conversation) => c.parentId ? `${parentTitle(c) ?? ""} / ${c.title}` : c.title;
    const eligible = host.conversations.filter((c) => !c.archived && (!c.parentId || !conversationsById.get(c.parentId)?.archived));
    const botNames = (c: Conversation) => c.botIds.map((id) => labels.get(id) ?? botsById.get(id)?.name ?? id).join(" · ");
    const showHostName = multiHost || historySort;
    const filtered = normalizedQuery
      ? eligible.filter((c) => `${label(c)} ${botNames(c)} ${showHostName ? host.name : ""}`.toLocaleLowerCase().includes(normalizedQuery))
      : eligible;
    const unavailableReason = crossHostTargetUnavailableReason(host, hostState);
    const showEmptyUnavailable = !!unavailableReason && eligible.length === 0 && (!normalizedQuery || host.name.toLocaleLowerCase().includes(normalizedQuery));
    return { host, hostState, hostBots, botsById, labels, eligible, filtered, label, parentTitle, botNames, unavailableReason, showEmptyUnavailable };
  });

  const visibleSections = hostSections.filter((section) => section.filtered.length > 0 || section.showEmptyUnavailable);
  const historyTargets = historySort ? visibleSections.flatMap((section) => section.filtered.map((conversation) => ({
    section, conversation, ...recentConversationOrder(section.host.id, conversation, section.host.activity?.[conversation.id]),
  }))).sort(compareRecentConversations) : [];

  const targetSection = selectedTarget ? hostSections.find((section) => section.host.id === selectedTarget.hostId) : undefined;
  const targetHost = targetSection?.host;
  const targetConnection = targetHost?.connection ?? connection;
  const targetState = targetConnection.state;
  const newChats = newChatChoices(hostSections.filter((section) => !section.unavailableReason).map((section) => section.host));
  const newChat = selectedTarget?.botId ? newChats.find(({ host, bot }) => host.id === selectedTarget.hostId && bot.id === selectedTarget.botId) : undefined;
  const current = newChat ? plannedChat(newChat) : targetSection?.eligible.find((c) => c.id === selectedTarget!.conversationId);
  const isCrossHost = !!targetHost && !targetHost.currentHost;
  const targetUnavailableReason = targetSection?.unavailableReason ?? "";

  const groupTarget = current?.type === "group" && !targetUnavailableReason ? current.id : "";
  const [cachedMode, acceptMode] = useGroupReplyMode(targetConnection, groupTarget);
  const [readMode, setReadMode] = useState<GroupReplyMode>();
  const [modeError, setModeError] = useState(false);
  const [modeRetry, retryMode] = useState(0);
  const checksMode = !!groupTarget && targetState.groupDiscussionAvailable !== false;
  const mode = targetState.status === "online" ? (readMode?.conversationId === groupTarget ? readMode : undefined) : cachedMode;

  useEffect(() => {
    if (!checksMode || targetState.status !== "online") return;
    let alive = true, reading = false, revision = -1;
    const read = async () => {
      if (reading || !alive) return;
      reading = true; revision = targetConnection.groupDiscussionRevision;
      try {
        const value = groupReplyModeFromView(groupTarget, groupDiscussionViewSchema.parse(await targetConnection.http(`/api/conversations/${groupTarget}/discussion?brief=1`, { signal: timeoutSignal(10_000) })));
        if (alive) { setReadMode(value); acceptMode(value); setModeError(false); }
      } catch { if (alive) { setReadMode(undefined); setModeError(true); } }
      finally { reading = false; }
    };
    setReadMode(undefined); setModeError(false); void read();
    const unsubscribe = targetConnection.subscribe(() => { if (revision !== targetConnection.groupDiscussionRevision) void read(); });
    return () => { alive = false; unsubscribe(); };
  }, [targetConnection, groupTarget, checksMode, targetState.status, acceptMode, modeRetry]);

  // Scoped: only this source conversation's revisions can change its messages.
  const history = useConversationMessages(connection, message.conversationId, true, true);
  const source = history.messages.find((item) => item.id === message.id);
  const sourceAvailable = conversations.some((item) => item.id === message.conversationId);
  const forwardReady = history.ready && sourceAvailable && !!source && ["complete", "error"].includes(source.status);
  const targetBots = targetSection?.hostBots ?? targetState.bots;
  const recipients = bots.filter((id) => current?.botIds.includes(id) && targetBots.some((bot) => bot.id === id));
  const automatic = !!mode && automaticGroupDiscussion(mode.mode);
  const modeProblem = (value: GroupReplyMode | undefined) => !value ? t("暂时无法确认目标群的回复方式，请连接后重试；仍可仅转发保存。")
    : value.activeRun ? t("群内已有进行中的讨论。可仅转发保存；需要 Bot 回复时，请结束讨论后再转发。")
    : automaticGroupDiscussion(value.mode) && !targetState.groupDiscussionRecoveryAvailable ? t("更新主机后可在讨论模式中点名单个 Bot，内容已保留。")
    : automaticGroupDiscussion(value.mode) && recipients.length !== 1 ? t("此群按顺序讨论，转发时请选择一位 Bot 回复。") : "";
  const replyProblem = reply && checksMode ? (!mode && targetState.status === "online" && !modeError ? t("正在读取群聊方式，请稍后发送。") : modeProblem(mode)) : "";

  // Membership can change on another device while this dialog is open. Never
  // retain invisible recipients or silently replace them with a different Bot.
  useEffect(() => {
    if (recipients.length === bots.length) return;
    requestId.current = `forward_${crypto.randomUUID()}`;
    setBots(recipients);
  }, [bots, current, targetBots]);

  const submitRemote = async (
    attempt: NonNullable<typeof transferCache.current>,
    prepare?: (signal: AbortSignal, onPost: (body: string) => void) => Promise<unknown>,
  ) => {
    const controller = new AbortController();
    transferAbort.current = controller;
    try {
      if (attempt.body) {
        setPosting(true);
        setProgressText(t("正在发送转发…"));
        await postCrossHostForward(attempt.targetConnection, attempt.conversationId, attempt.body, controller.signal);
      } else {
        await prepare!(controller.signal, (body) => {
          attempt.body = body;
          setPosting(true);
        });
      }
      transferCache.current = undefined;
      sent(attempt.conversationId, attempt.hostId);
    } catch (error) {
      const code = error instanceof HubHttpError ? error.code : undefined;
      if (attempt.body && (controller.signal.aborted || !(error instanceof HubHttpError) || error.status === 0 || error.status >= 500)) {
        setUnconfirmed(true);
        setError(t("转发结果尚未确认，消息可能已送达。可以重试确认。"));
        return;
      }
      if (code === "idempotency_conflict") {
        setUnconfirmed(true);
        setError(crossHostForwardErrorMessage(error));
        return;
      }
      const wasPosted = !!attempt.body;
      attempt.body = undefined;
      setUnconfirmed(false);
      if (controller.signal.aborted || code === "forward_cancelled" || isPermanentSourceAttachmentError(error) && !(wasPosted && code === "attachment_not_found")) {
        abandonPendingUploads();
        requestId.current = `forward_${crypto.randomUUID()}`;
      } else if (code === "attachment_not_found") {
        attempt.uploadedMap.clear();
      }
      setError(controller.signal.aborted ? t("已取消跨主机转发") : crossHostForwardErrorMessage(error));
    } finally {
      setPosting(false);
      if (transferAbort.current === controller) transferAbort.current = undefined;
    }
  };

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    const pendingPost = unconfirmed ? transferCache.current : undefined;
    if (sending.current || (pendingPost
      ? pendingPost.targetConnection.state.status !== "online"
      : !forwardReady || !source || !current || !targetHost || targetUnavailableReason || (reply && !recipients.length) || replyProblem)) return;
    const clientMsgId = requestId.current;
    sending.current = true; setBusy(true); setError(""); setProgressText("");
    try {
      if (pendingPost?.body) {
        await submitRemote(pendingPost);
        return;
      }
      if (!source || !current || !targetHost) return;
      // Recheck the selected destination before queueing or posting. The Hub still
      // guards a discussion starting after this read; no automatic recipient fallback.
      if (reply && checksMode) {
        let latest = mode;
        if (targetState.status === "online") {
          try { latest = groupReplyModeFromView(current.id, groupDiscussionViewSchema.parse(await targetConnection.http(`/api/conversations/${current.id}/discussion?brief=1`, { signal: timeoutSignal(10_000) }))); }
          catch { throw new Error(t("暂时无法确认目标群的回复方式，请连接后重试；仍可仅转发保存。")); }
        }
        if (latest) { setReadMode(latest); acceptMode(latest); }
        const problem = modeProblem(latest); if (problem) throw new Error(problem);
      }

      const target = newChat
        ? await createNewChat(targetConnection, newChat.bot, `${newChatId.current}_${newChat.bot.id}`, forwardedChatTitle(source))
        : current;
      const sourceConv = conversations.find((item) => item.id === source.conversationId);
      const sourceTitle = sourceConv ? conversationLabel(sourceConv, conversations) : "";

      if (!isCrossHost) {
        rememberForwardedMessage(connection, clientMsgId, source, sourceTitle || undefined, forwardedAuthorName(source, connection.state));
        await connection.send({ v: 1, type: "message.forward", clientMsgId, conversationId: target.id, sourceMessageId: message.id, ...(reply ? { mentions: recipients } : {}) });
        sent(target.id, targetHost.id);
        return;
      }

      const attemptKey = `${clientMsgId}:${targetHost.id}:${target.id}`;
      if (transferCache.current?.key !== attemptKey) {
        abandonPendingUploads();
        transferCache.current = {
          key: attemptKey,
          targetConnection,
          uploadedMap: new Map(),
          conversationId: target.id,
          clientMsgId,
          hostId: targetHost.id,
        };
      }
      const sourceHostEntry = hostTargets.find((h) => h.currentHost);
      await submitRemote(transferCache.current!, (signal, onPost) => transferCrossHostForward({
        sourceConnection: connection,
        sourceHostName: sourceHostName || sourceHostEntry?.name || "",
        sourceBots: sourceHostEntry?.bots ?? connection.state.bots,
        sourceConversationTitle: sourceTitle,
        sourceMessage: source,
        targetConnection,
        targetConversationId: target.id,
        clientMsgId,
        ...(reply ? { mentions: recipients } : {}),
        uploadedMap: transferCache.current!.uploadedMap,
        signal,
        onProgress: setProgressText,
        onPost,
      }));
    } catch (e) {
      setError(crossHostForwardErrorMessage(e));
    } finally {
      sending.current = false; setBusy(false); setProgressText("");
    }
  };

  const targetDestinationText = current && targetHost
    ? (multiHost && isCrossHost
      ? newChat ? t("发送到：{0} · {1}", current.title, targetHost.name) : t("发送到：{0} · {1}", targetHost.name, conversationLabel(current, targetHost.conversations))
      : t("发送到：{0}", conversationLabel(current, targetHost.conversations)))
    : "";

  const targetLabels = targetSection?.labels;
  const canSubmit = !busy && (unconfirmed
    ? transferCache.current?.targetConnection.state.status === "online"
    : forwardReady && !!current && !!targetHost && !targetUnavailableReason && (!reply || recipients.length > 0) && !replyProblem);

  function select(target: NonNullable<typeof selectedTarget>, selectableBots: string[], direct: boolean) {
    abandonPendingUploads();
    requestId.current = `forward_${crypto.randomUUID()}`;
    setSelectedTarget(target);
    setBots(selectableBots.slice(0, 1));
    setReply(direct && selectableBots.length > 0);
    setError("");
  }

  function targetButton(section: (typeof hostSections)[number], c: Conversation, key: string) {
    const { host, botsById, label, parentTitle, botNames, unavailableReason } = section;
    const convLabel = label(c);
    const isSelected = selectedTarget?.hostId === host.id && selectedTarget.conversationId === c.id;
    const firstBot = c.botIds[0] ?? "";
    return (
      <button
        type="button"
        className={`forward-target${unavailableReason ? " is-unavailable" : ""}`}
        key={key}
        aria-pressed={isSelected}
        aria-label={(multiHost || historySort) && host.name ? `${convLabel} · ${host.name}` : convLabel}
        aria-description={unavailableReason || undefined}
        title={unavailableReason || undefined}
        disabled={busy || unconfirmed || !!unavailableReason}
        onClick={() => {
          if (!isSelected) select({ hostId: host.id, conversationId: c.id }, c.botIds.filter((id) => botsById.has(id)), c.type === "direct");
        }}
      >
        <ConversationAvatar conversation={c} size={40}/>
        <span className="forward-target-copy">
          <strong>{c.title}</strong>
          <small>
            {historySort && host.name && <span title={host.name}>{host.name} · </span>}
            {c.parentId ? parentTitle(c)
              : c.type === "group" ? t("群组 · 默认讨论")
              : <BotName id={firstBot} name={botNames(c)} bot={botsById.get(firstBot)} compact/>}
            {host.currentHost && c.id === message.conversationId ? t(" · 当前对话") : ""}
          </small>
          {historySort && unavailableReason && <small className="forward-host-reason">{unavailableReason}</small>}
        </span>
        {isSelected && <Check size={17}/>}
      </button>
    );
  }

  return <CreationDialog className="forward-dialog" showHost={false} title={t("转发消息")} close={close} busy={busy} closeLabel={t("关闭转发")} returnFocus={returnFocus}>
    <form className="forward-form" onSubmit={(event) => { void submit(event); }}>
      {history.failed ? <p className="forward-source-status" role="alert">{t("消息读取失败，请重试")} <button type="button" onClick={history.retry}>{t("重试")}</button></p>
        : !history.ready ? <p className="forward-source-status" role="status">{t("正在加载…")}</p>
        : !source || !sourceAvailable ? <p className="forward-source-status" role="alert">{t("原消息已删除或当前不可访问")}</p>
        : !forwardReady && <p className="forward-source-status" role="status">{t("生成完成后可转发")}</p>}
      <label className="forward-search"><Search size={16}/><input aria-label={t("搜索转发目标")} placeholder={multiHost ? t("搜索主机、Bot、对话、群组或话题") : t("搜索 Bot、对话、群组或话题")} value={query} disabled={busy} onChange={(event) => setQuery(event.target.value)}/></label>
      <NewChatBots key={`new:${normalizedQuery}`} choices={matchNewChats(newChats, normalizedQuery)} showHost={multiHost} disabled={busy || unconfirmed}
        selected={newChat && { hostId: newChat.host.id, botId: newChat.bot.id }}
        choose={({ host, bot }) => { if (newChat?.host.id !== host.id || newChat.bot.id !== bot.id) select({ hostId: host.id, botId: bot.id }, [bot.id], true); }}/>
      <div className="forward-sort" role="group" aria-label={t("排序方式")}>
        <span className="chat-list-label">{t("已有对话")}</span>
        <button type="button" aria-pressed={!historySort} disabled={busy} onClick={() => setSort("host")}>{t("按主机")}</button>
        <button type="button" aria-pressed={historySort} disabled={busy} onClick={() => setSort("history")}>{t("按历史")}</button>
      </div>
      <div className={`forward-targets${historySort ? " forward-targets-history" : ""}`} role="group" aria-label={t("转发目标")}>
        {historySort && historyTargets.map(({ section, conversation, key }) => (
          <AvatarProvider key={key} connection={section.host.connection} conversations={section.host.conversations} directory={section.hostBots}>
            <BotReferences bots={section.hostBots}>{targetButton(section, conversation, key)}</BotReferences>
          </AvatarProvider>
        ))}
        {visibleSections.filter((section) => !historySort || section.showEmptyUnavailable).map((section) => {
          const { host, hostState, hostBots, filtered, unavailableReason, showEmptyUnavailable } = section;
          return (
            <AvatarProvider key={host.id} connection={host.connection} conversations={host.conversations} directory={hostBots}>
              <BotReferences bots={hostBots}>
                <div className="forward-host-section" data-forward-host={host.id}>
                  {(multiHost || historySort) && (
                    <div className="forward-host-heading">
                      <span className="forward-host-title">
                        <Monitor size={13} aria-hidden="true"/>
                        <strong>{host.name}</strong>
                        <i className={`status-dot ${hostState.status === "online" ? "online" : ""}`} aria-hidden="true"/>
                      </span>
                      {unavailableReason && !showEmptyUnavailable && <span className="forward-host-reason">{unavailableReason}</span>}
                    </div>
                  )}
                  {showEmptyUnavailable && <p className="forward-host-empty">{unavailableReason}</p>}
                  {filtered.map((conversation) => targetButton(section, conversation, conversation.id))}
                </div>
              </BotReferences>
            </AvatarProvider>
          );
        })}
        {!visibleSections.length && <p className="muted">{t("没有找到可转发的对话或话题")}</p>}
      </div>
      {current && targetHost && (
        <AvatarProvider connection={targetConnection} conversations={targetHost.conversations} directory={targetSection?.hostBots}>
          <BotReferences bots={targetSection?.hostBots ?? []}>
            <div className="forward-destination">
              <p>{targetDestinationText}</p>
              {targetUnavailableReason && <p role="alert" className="error-text">{targetUnavailableReason}</p>}
              <label>
                <input
                  type="checkbox"
                  checked={reply}
                  disabled={busy || unconfirmed || !!targetUnavailableReason}
                  onChange={(event) => {
                    requestId.current = `forward_${crypto.randomUUID()}`;
                    setReply(event.target.checked);
                  }}
                />
                {t("让 Bot 回复这条转发")}
              </label>
              <small className="forward-delivery-note">
                {reply
                  ? (isCrossHost ? t("附件会一并传到目标主机并交给所选 Bot 读取。") : t("附件会一并交给所选 Bot 读取；离线时将在恢复连接后处理。"))
                  : t("仅保存到目标对话，不会让 Bot 读取或回复。")}
              </small>
              {replyProblem && (
                <p role="status" className="creation-help">
                  {replyProblem}
                  {modeError && targetState.status === "online" && (
                    <button type="button" disabled={busy} onClick={() => retryMode((value) => value + 1)}>{t("重试")}</button>
                  )}
                </p>
              )}
              {reply && automatic && !replyProblem && <small className="forward-delivery-note">{t("此群按顺序讨论，转发时请选择一位 Bot 回复。")}</small>}
              {reply && (
                <div className="reply-bots" role={automatic ? "radiogroup" : "group"} aria-label={t("转发后回复的 Bot")}>
                  {targetBots.filter((bot) => current.botIds.includes(bot.id)).map((bot) => (
                    <button
                      type="button"
                      role={automatic ? "radio" : "checkbox"}
                      aria-label={targetLabels?.get(bot.id) ?? bot.name}
                      aria-checked={bots.includes(bot.id)}
                      disabled={busy || unconfirmed || !!targetUnavailableReason || (checksMode && (!mode || !!mode.activeRun))}
                      key={bot.id}
                      onClick={() => {
                        requestId.current = `forward_${crypto.randomUUID()}`;
                        setBots((old) => automatic ? (old.length === 1 && old[0] === bot.id ? [] : [bot.id]) : old.includes(bot.id) ? old.filter((id) => id !== bot.id) : [...old, bot.id]);
                      }}
                    >
                      <Avatar kind="bot" id={bot.id} name={targetLabels?.get(bot.id) ?? bot.name} size={24}/>
                      <BotName id={bot.id} name={targetLabels?.get(bot.id) ?? bot.name} bot={bot}/>
                      {bots.includes(bot.id) && <Check size={12}/>}
                    </button>
                  ))}
                </div>
              )}
            </div>
          </BotReferences>
        </AvatarProvider>
      )}
      {busy && (isCrossHost || unconfirmed) && (
        <div className="forward-progress" role="status">
          <span>{progressText || t("正在转发…")}</span>
          <button type="button" className="text-button" onClick={() => transferAbort.current?.abort()}>{posting ? t("停止等待") : t("取消")}</button>
        </div>
      )}
      {error && <p role="alert" className="error-text">{error}</p>}
      <button type="submit" className="primary full" disabled={!canSubmit}>
        <Forward size={16}/>
        {busy ? (progressText || t("正在转发…")) : unconfirmed ? t("重试确认转发") : t("确认转发")}
      </button>
    </form>
  </CreationDialog>;
}
