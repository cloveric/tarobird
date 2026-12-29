import { addGlobalListener } from "./global-event-hub.js";
import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Check, ChevronLeft, ChevronRight, Inbox, Search, X } from "lucide-react";
import { useBackAction } from "./back-navigation.js";
import type { Conversation } from "../../src/client-protocol/index.js";
import type { HubConnection } from "./connection.js";
import { t, useLocale } from "./i18n.js";
import { formatFileLimit, uploadFile } from "./files.js";
import { botLabels } from "./bot-references.js";
import type { ForwardHostTarget } from "./cross-host-forward.js";
import { shareInbox, supportsShareInbox } from "./share-inbox.js";
import { checkSharedItem, readSharedListing, sendSharedItem, type SharedItem, type ShareBridge, type ShareDelivery } from "./share-controller.js";
import { HostLocation } from "./RuntimeHost.js";
import { AvatarProvider, ConversationAvatar } from "./Avatar.js";
import { FileTypeIcon } from "./FileTypeIcon.js";
import "./share-review.css";
import { useShareDraft } from "./share-drafts.js";
import { createNewChat, matchNewChats, NewChatBots, newChatChoices, plannedChat, type NewChatChoice } from "./NewChatBots.js";
import { compareRecentConversations, recentConversationOrder } from "./conversation-inbox.js";

/** Same rule as the composer and Hub: an archived group also closes its topics. */
function archivedReason(conversations: Conversation[], target: Conversation): string | undefined {
  if (target.parentId && conversations.find((c) => c.id === target.parentId)?.archived) return t("这个群组已归档，请先恢复群组。");
  return target.archived ? t("已归档，历史记录仍可查看。恢复后可继续讨论。") : undefined;
}
function targetTitle(conversations: Conversation[], target: Conversation): string {
  const parent = target.parentId ? conversations.find((c) => c.id === target.parentId) : undefined;
  return `${parent ? `${parent.title} / ` : ""}${target.title}${archivedReason(conversations, target) ? ` · ${t("已归档")}` : ""}`;
}
type ShareHost = Pick<ForwardHostTarget, "id" | "name" | "connection" | "conversations" | "activity" | "currentHost">;
type ShareRoute = Pick<ShareDelivery, "hubKey" | "deviceId">;

function pairedHost(host: ShareHost, route: ShareRoute) {
  const { identity } = host.connection;
  return identity.hubPublicKey === route.hubKey && identity.deviceId === route.deviceId;
}
function reachable({ connection }: ShareHost) {
  return connection.state.status === "online" && !connection.isReadOnly && !connection.identity.pendingPairing;
}
function liveBotIds(host: ShareHost) {
  return new Set(host.connection.state.bots.filter(bot => bot.online > 0 && !bot.deletedAt).map(bot => bot.id));
}
function recipientOnline(host: ShareHost, chat: Conversation, mentions: string[]) {
  if (!reachable(host)) return false;
  const online = liveBotIds(host);
  return chat.botIds.some(id => online.has(id)) && mentions.every(id => online.has(id));
}
// Avatars are scoped to the target connection, even for identical Bot or chat IDs.
function Directory({ host, children }: { host: ShareHost; children: ReactNode }) {
  return host.currentHost ? children : <AvatarProvider connection={host.connection} conversations={host.conversations}>{children}</AvatarProvider>;
}
type ShareSort = "host" | "history";
// Like an existing destination, a new one needs a Bot that can answer now, and
// a Host whose pairing the delivery can be pinned to.
function shareChoices(hosts: ShareHost[]) {
  return newChatChoices(hosts).filter(({ host, bot }) => bot.online > 0 && !!host.connection.identity.hubPublicKey);
}

function SharePicker({ hosts, selected, recipient, newBot, choose, start, sort, setSort }: {
  hosts: ShareHost[]; selected?: ShareHost; recipient: string; newBot?: string; choose: (host: ShareHost, id: string) => void; start: (choice: NewChatChoice<ShareHost>) => void;
  sort: ShareSort; setSort: (sort: ShareSort) => void;
}) {
  const [query, setQuery] = useState("");
  const key = query.trim().toLowerCase();
  const history = sort === "history";
  const newChats = matchNewChats(shareChoices(hosts), key);
  const sections = hosts.filter(reachable).map(host => {
    const bots = botLabels(host.connection.state.bots);
    const online = liveBotIds(host);
    const matches = host.conversations.filter(c => !archivedReason(host.conversations, c)
      && c.botIds.some(id => online.has(id))
      && (!key || host.name.toLowerCase().includes(key) || targetTitle(host.conversations, c).toLowerCase().includes(key)
        || c.botIds.some(id => online.has(id) && bots.get(id)?.toLowerCase().includes(key))));
    return { host, matches, bots, online };
  }).filter(section => section.matches.length);
  const ordered = history ? sections.flatMap(({ host, matches, bots, online }) => matches.map(chat => ({
    host, chat, bots, online, ...recentConversationOrder(host.id, chat, host.activity?.[chat.id]),
  }))).sort(compareRecentConversations) : [];
  function option(host: ShareHost, chat: Conversation, bots: ReturnType<typeof botLabels>, online: ReadonlySet<string>) {
    const ids = history ? chat.botIds.filter(id => online.has(id)) : chat.type === "direct" ? chat.botIds.slice(0, 1) : [];
    const names = [...new Set(ids.map(id => bots.get(id)))].filter(name => name && name !== chat.title);
    const detail = [hosts.length > 1 || history ? host.name : undefined, ...names].filter(Boolean).join(" · ");
    const active = host === selected && chat.id === recipient;
    return <button key={chat.id} type="button" value={chat.id} className="share-option" aria-pressed={active} onClick={() => choose(host, chat.id)}>
      <ConversationAvatar conversation={chat} size={32}/>
      <span><b>{targetTitle(host.conversations, chat)}</b>{detail && <small>{detail}</small>}</span>
      {active && <Check size={16} aria-hidden="true"/>}
    </button>;
  }
  return <div className="share-picker">
    <div className="share-search">
      <Search size={16} aria-hidden="true"/>
      <input aria-label={t("搜索会话、Bot 或主机")} type="search" placeholder={t("搜索会话、Bot 或主机")} value={query} onChange={e => setQuery(e.target.value)}/>
    </div>
    <NewChatBots key={`new:${key}`} choices={newChats} showHost={hosts.length > 1} choose={start}
      selected={selected && newBot ? { hostId: selected.id, botId: newBot } : undefined}/>
    <div className="share-sort" role="group" aria-label={t("排序方式")}>
      <span className="chat-list-label">{t("已有对话")}</span>
      <button type="button" aria-pressed={!history} onClick={() => setSort("host")}>{t("按主机")}</button>
      <button type="button" aria-pressed={history} onClick={() => setSort("history")}>{t("按历史")}</button>
    </div>
    <div className="share-results" key={`${sort}:${key}`}>
      {!sections.length && <p role="status" className="muted">{t("没有匹配的会话")}</p>}
      {history ? ordered.map(({ key: rowKey, host, chat, bots, online }) => <Directory key={rowKey} host={host}>
        {option(host, chat, bots, online)}
      </Directory>) : sections.map(({ host, matches, bots, online }) => <Directory key={host.id} host={host}>
        {matches.map(chat => option(host, chat, bots, online))}
      </Directory>)}
      {(recipient || newBot) && !key && <button type="button" className="share-clear" onClick={() => choose(hosts[0]!, "")}>{t("清空选择")}</button>}
    </div>
  </div>;
}

function ShareDraft({ item, connection, hosts, refresh, native, picking, pick }: {
  picking: boolean; pick: (id?: string) => void; item: SharedItem; connection: HubConnection; hosts: ShareHost[]; refresh: () => Promise<void>; native: ShareBridge }) {
  const saved = useShareDraft(item.id, item.text, connection.cache, connection.identity, item.createdAt);
  const { text, mentions } = saved.draft;
  const pinned = item.delivery;
  const newChat = pinned ? undefined : saved.draft.newChat;
  const route = pinned ?? newChat ?? saved.draft.remote;
  const recipient = newChat ? "" : pinned?.conversationId ?? saved.draft.remote?.conversationId ?? saved.draft.recipient;
  const destination = route ? hosts.find(host => pairedHost(host, route)) : hosts[0];
  const conversations = destination?.conversations ?? [];
  const labels = botLabels(destination?.connection.state.bots ?? []);
  const [busy, setBusy] = useState(false); const [error, setError] = useState(""); const [progress, setProgress] = useState(0);
  const controller = useRef<AbortController | null>(null);
  const targetLabel = useId();
  const [recovering, setRecovering] = useState(false);
  const [sort, setSort] = useState<ShareSort>("host");
  const latest = useRef(hosts); latest.current = hosts;
  useEffect(() => () => controller.current?.abort(), []);
  // A pinned delivery is the idempotent request: show and resend exactly it, never the editable draft.
  const available = conversations.filter((c) => !archivedReason(conversations, c));
  const newBot = destination?.connection.state.bots.find(bot => bot.id === newChat?.botId && !bot.deletedAt);
  const target = newChat ? newBot && plannedChat({ bot: newBot, name: labels.get(newBot.id) ?? newBot.name })
    : pinned ? conversations.find((c) => c.id === pinned.conversationId) : available.find((c) => c.id === recipient);
  const blocked = pinned && target ? archivedReason(conversations, target) : undefined;
  const group = target?.type === "group" ? target : undefined;
  const chosen = pinned ? pinned.mentions ?? [] : group ? mentions : [];
  const unavailable = !pinned && !!recipient && !target;
  const newBotGone = !!newChat && !newBot;
  const unavailableBots = !!group && chosen.some(id => !group.botIds.includes(id));
  const shownText = pinned?.text ?? text;
  const foreign = !!pinned && !destination;
  const offline = !!destination && !!target && !blocked && !unavailableBots && !recipientOnline(destination, target, chosen);
  const onlineBots = destination ? liveBotIds(destination) : new Set<string>();
  const editable = saved.ready && !saved.retired && !busy && !pinned;
  const saveError = saved.error === "draft_changed_elsewhere" ? t("另一窗口已更新此草稿。当前内容仍在此页，请备份后重新打开客户端。")
    : saved.error === "draft_identity_changed" || saved.error === "draft_identity_revoked" ? t("设备授权已失效，新的草稿修改无法保存。请先备份当前内容，再重新配对。")
    : saved.error === "share_draft_retired" ? t("此分享已在另一窗口发送或丢弃，当前编辑不会再次发送。")
    : saved.error === "share_draft_expired" ? t("分享已过期，请重新分享；未发送任何内容。")
    : t("完整草稿未保存，请保持此页打开并重试。");
  async function send() {
    if (controller.current) return;
    const active = new AbortController(); controller.current = active; setBusy(true); setError("");
    try {
      const outgoing = destination?.connection;
      const hubKey = outgoing?.identity.hubPublicKey, deviceId = outgoing?.identity.deviceId;
      if (foreign || !target || !outgoing || !hubKey || !deviceId || offline) throw new Error(t("请选择可访问的会话"));
      if (!pinned) {
        if (!saved.ready || saved.retired) return;
        // The draft hook exposes localized recovery guidance below. Do not
        // duplicate its storage error code as a second user-facing alert.
        try { await saved.flush(); } catch { return; }
      }
      if (!pinned && group && !chosen.length) throw new Error(t("请先选择回复的 Bot。"));
      let created: Conversation | undefined;
      if (newBot) {
        // Nothing is created for a share that could not be sent anyway. A retry
        // repeats the action ID and gets this same conversation back.
        checkSharedItem(item, text, outgoing.state.maxFileBytes);
        created = await createNewChat(outgoing, newBot, `share_${item.id}_${newBot.id}`);
      }
      const delivery: ShareDelivery = pinned ?? { hubKey, deviceId, conversationId: (created ?? target).id, text, ...(chosen.length ? { mentions: chosen } : {}) };
      // Checked before pinning/upload and again before the outbox write: an archived target keeps the native item and never enqueues.
      const stillOpen = () => {
        if (active.signal.aborted) throw new Error(t("上传已取消，已完成的分块会保留。"));
        const host = latest.current.find(h => h.connection === outgoing && pairedHost(h, delivery));
        // A conversation created a moment ago may not have reached this list yet.
        const current = host?.conversations.find(c => c.id === delivery.conversationId) ?? created;
        if (!host || !current) throw new Error(t("请选择可访问的会话"));
        const reason = archivedReason(host.conversations, current);
        if (reason) throw new Error(reason);
        if (delivery.mentions?.some(id => !current.botIds.includes(id))) throw new Error(t("所选 Bot 已不可用，请检查分享目标。"));
        if (!recipientOnline(host, current, delivery.mentions ?? [])) throw new Error(t("接收主机或 Bot 已离线，请在恢复后重试。"));
      };
      stillOpen();
      await sendSharedItem(native, item, delivery, () => outgoing.state.maxFileBytes, (file, index) => {
        stillOpen();
        return uploadFile(outgoing, delivery.conversationId, file, fraction => setProgress((index + fraction) / item.files.length),
          { signal: active.signal, recovering: setRecovering });
      }, async frame => { stillOpen(); await outgoing.send(frame); await saved.retire(); });
    } catch (e) { setError(e instanceof Error ? e.message : t("操作失败")); }
    finally { controller.current = null; setBusy(false); setRecovering(false); await refresh(); }
  }
  if (picking) return <SharePicker hosts={hosts} selected={destination} recipient={recipient} newBot={newChat?.botId} sort={sort} setSort={setSort} start={({ host, bot }) => {
    const { hubPublicKey, deviceId } = host.connection.identity;
    if (!editable || !hubPublicKey) return;
    setError("");
    saved.change({ text: saved.draft.text, recipient: "", mentions: [], newChat: { hubKey: hubPublicKey, deviceId, botId: bot.id } });
    pick();
  }} choose={(host, id) => {
    if (!editable) return;
    if (newChat || id !== recipient || host !== destination) {
      const { hubPublicKey, deviceId } = host.connection.identity;
      if (!host.currentHost && !hubPublicKey) return;
      setError("");
      saved.change({ text: saved.draft.text, recipient: host.currentHost ? id : "", mentions: [],
        ...(!host.currentHost && hubPublicKey ? { remote: { hubKey: hubPublicKey, deviceId, conversationId: id } } : {}) });
    }
    pick();
  }}/>;
  return <article className="share-draft">
    {!!item.files.length && <ul className="share-files">{item.files.map((file, index) => <li key={index}>
      <FileTypeIcon name={file.name} mime={file.type} size={27}/>
      <span><b dir="auto">{file.name}</b><small>{formatFileLimit(file.size)}</small></span>
    </li>)}</ul>}
    <button type="button" className="share-target" aria-label={t("分享目标会话")} aria-describedby={targetLabel} disabled={!editable} value={target?.id ?? ""} onClick={() => pick(item.id)}>
      <span>{t("发送到")}</span>
      {destination && target && <Directory host={destination}><ConversationAvatar conversation={target} size={26}/></Directory>}
      <span className="share-destination" id={targetLabel}>
        <b>{target ? targetTitle(conversations, target) : t("选择会话")}</b>
        {destination && target && hosts.length > 1 && <small>{destination.name}</small>}
      </span>
      {editable && <ChevronRight size={16} aria-hidden="true"/>}
    </button>
    {group && <div className="reply-bots" role="group" aria-label={t("回复的 Bot")}><span>{t("让谁回复")}</span>{[...new Set([...group.botIds, ...chosen])].map((id) => <button key={id} type="button" role="checkbox" aria-checked={chosen.includes(id)} disabled={!editable || !onlineBots.has(id) && !chosen.includes(id)} onClick={() => saved.change({ ...saved.draft, mentions: mentions.includes(id) ? mentions.filter(b => b !== id) : [...mentions, id] })}>{chosen.includes(id) && <Check size={12}/>} {labels.get(id) ?? id}</button>)}</div>}
    {group && !pinned && !chosen.length && <p className="muted">{t("请先选择回复的 Bot。")}</p>}
    {group && pinned && !pinned.mentions && <p className="muted">{t("这条旧版分享未指定回复的 Bot。将按原样重试；如需 Bot 回复，请丢弃后重新分享。")}</p>}
    <textarea className="share-note" aria-label={t("分享内容")} placeholder={item.files.length ? t("添加说明…") : t("分享内容")} value={shownText}
      disabled={!editable} rows={item.files.length ? 2 : 4} onChange={event => saved.change({ ...saved.draft, text: event.target.value })}/>
    {!pinned && <p role="status" aria-label={t("草稿状态")}>{saved.error ? t("草稿未保存") : !saved.ready ? t("正在读取分享草稿…") : saved.saving ? t("正在保存草稿…") : saved.retired ? t("此分享已丢弃，请重试清理本机副本。") : t("草稿已保存")}</p>}
    {saved.error && !pinned && <p role="alert">{saveError}<button disabled={saved.saving} onClick={saved.retry}>{t("重试")}</button></p>}
    {offline && <p role="alert">{t("接收主机或 Bot 已离线，请在恢复后重试。")}</p>}
    {unavailable && <p role="alert">{t("原目标会话已不可用，请重新选择；草稿内容仍保留。")}</p>}
    {(unavailableBots || newBotGone) && <p role="alert">{t("所选 Bot 已不可用，请检查分享目标。")}</p>}
    {pinned && <p className="muted">{t("重试将继续发送到原会话。")}</p>}{foreign && <p role="alert">{t("这条分享属于另一设备身份，请丢弃后重新分享。")}</p>}{blocked && <p role="alert">{blocked}</p>}
    {(error || item.error) && (error || item.error) !== blocked && <p role="alert" className="error-text">{error || item.error}</p>}
    <div className="share-actions">{busy && <button onClick={() => controller.current?.abort()}>{t("取消上传")}</button>}<button disabled={busy} onClick={() => { setBusy(true); void saved.retire().then(() => native.remove({ id: item.id })).then(refresh).catch((e: unknown) => setError(String(e))).finally(() => setBusy(false)); }}>{t("丢弃分享")}</button>
      <button className="primary" disabled={busy || foreign || offline || !!item.error || !!blocked || unavailableBots || !target || (!pinned && (!saved.ready || saved.retired || !!saved.error || !!group && !chosen.length)) || (!shownText.trim() && !item.files.length)} onClick={() => { void send(); }}>{busy ? recovering ? t("连接中断，等待恢复…") : t("上传 {0}%", Math.round(progress * 100)) : t("发送分享")}</button></div>
  </article>;
}
type ShareInboxProps = { connection: HubConnection; conversations: Conversation[]; activity?: ForwardHostTarget["activity"]; active?: boolean; enabled?: boolean; destinations?: ForwardHostTarget[]; hosts?: { hubKey: string; deviceId: string; name: string; open: (conversationId: string) => void }[]; native?: ShareBridge };
/** Polling and review stay here; the caller places `entry` in an in-flow notice
 * slot (never a floating layer over headers, lists or the composer). */
export function useShareInbox({ connection, conversations, activity, active = true, enabled = true, hosts = [], destinations = [], native: bridge = supportsShareInbox() ? shareInbox : undefined }: ShareInboxProps): { entry: ReactNode; dialog: ReactNode } {
  const native = enabled ? bridge : undefined;
  useLocale(); const [items, setItems] = useState<SharedItem[]>([]); const [open, setOpen] = useState(false); const [error, setError] = useState("");
  const panel = useRef<HTMLElement>(null), trigger = useRef<HTMLButtonElement>(null);
  const visible = open && active && !!native && !!items.length;
  // Subscribe only while reviewing. A remote disconnect must take effect even
  // when the originating workspace has no new messages of its own.
  const [, updateDirectory] = useState(0);
  useEffect(() => {
    if (!visible) return;
    const stops = destinations.filter(host => !host.currentHost).map(({ connection: remote }) => {
      let previous = remote.state;
      return remote.subscribe(() => {
        const next = remote.state;
        if (previous.status !== next.status || previous.bots !== next.bots) updateDirectory(n => n + 1);
        previous = next;
      });
    });
    return () => { for (const stop of stops) stop(); };
  }, [visible, destinations]);
  const [pickerId, setPickerId] = useState<string>();
  const picking = visible && items.some(item => item.id === pickerId && !item.delivery);
  const pickerOpener = useRef<HTMLDivElement | null>(null);
  const pickerBack = useRef<HTMLButtonElement>(null);
  function pick(id?: string) {
    if (id) pickerOpener.current = panel.current?.querySelector<HTMLDivElement>(`[data-share-id="${CSS.escape(id)}"]`) ?? null;
    setPickerId(id);
  }
  useLayoutEffect(() => {
    if (picking) { pickerBack.current?.focus({ preventScroll: true }); return; }
    if (pickerId) setPickerId(undefined);
    if (visible && pickerOpener.current) {
      const row = pickerOpener.current;
      (row.querySelector<HTMLButtonElement>(".share-target") ?? panel.current)?.focus();
    }
    pickerOpener.current = null;
  }, [picking, visible, pickerId]);
  useLayoutEffect(() => {
    if (!visible) return;
    const node = panel.current; node?.focus({ preventScroll: true });
    const key = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || document.querySelector("dialog[open]")) return;
      if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); if (pickerBack.current) setPickerId(undefined); else setOpen(false); return; }
      if (event.key !== "Tab") return;
      const controls = [...(node?.querySelectorAll<HTMLElement>("button:not(:disabled),input:not(:disabled),select:not(:disabled),textarea:not(:disabled),[href]") ?? [])].filter(item => item.getClientRects().length);
      const first = controls[0], last = controls.at(-1), focused = document.activeElement;
      if (!node?.contains(focused) || focused === node) { event.preventDefault(); (event.shiftKey ? last : first)?.focus(); }
      else if (event.shiftKey && focused === first) { event.preventDefault(); last?.focus(); }
      else if (!event.shiftKey && focused === last) { event.preventDefault(); first?.focus(); }
    };
    const offKey = addGlobalListener(document, "keydown", key);
    return () => { offKey(); if (node?.contains(document.activeElement) || document.activeElement === document.body) trigger.current?.focus({ preventScroll: true }); };
  }, [visible]);
  useEffect(() => { if (!active) setOpen(false); }, [active]);
  // Nothing left to review: a later share must not reopen a stale dialog.
  useEffect(() => { if (!items.length) setOpen(false); }, [items.length]);
  // Polls, focus and post-send refreshes overlap. Apply results in request order so a slow older
  // list cannot resurrect a removed share; never wait for "the latest" request, or slow polls starve.
  const requested = useRef(0), applied = useRef(0), mounted = useRef(true);
  const previousItems = useRef<string[]>([]), listed = useRef(""), pruned = useRef(0);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useBackAction(panel, () => picking ? setPickerId(undefined) : setOpen(false));
  async function refresh() {
    if (!native) return; const request = ++requested.current;
    let next: SharedItem[] | undefined, present: string[] = [], failure = "";
    try { const listing = readSharedListing((await native.list()).items); next = listing.items; present = listing.ids; } catch (e) { failure = String(e); }
    if (!mounted.current || request < applied.current) return; applied.current = request;
    if (next) {
      // An item counts as finished only when the inbox no longer lists it at all, not when it merely cannot be read.
      const removed = previousItems.current.filter(id => !present.includes(id)); previousItems.current = next.map(item => item.id);
      // Expiry is coarse: prune at most once a minute (or when items finished),
      // not with a write transaction on every poll.
      if (removed.length || Date.now() - pruned.current > 60_000) { pruned.current = Date.now(); void connection.cache.pruneExpiredShareDrafts(connection.identity).catch(() => undefined); }
      const signature = JSON.stringify(next);
      if (signature !== listed.current) { listed.current = signature; setItems(next); }
      setError("");
      // Another host/window can finish the shared native item. Retire this
      // pairing's old editor too; a delayed save cannot restore its content.
      for (const id of removed) void connection.cache.retireShareDraft(id, connection.identity).catch(() => undefined);
    } else setError(failure);
  }
  useEffect(() => {
    // Only the visible host workspace polls; a hidden host reads again on activation.
    if (!native || !active) return;
    void refresh(); const focus = () => { void refresh(); };
    // iOS extensions write to the shared container while the main app is suspended.
    const interval = setInterval(() => { if (document.visibilityState === "visible") void refresh(); }, 2500);
    const stopFocus = addGlobalListener(window, "focus", focus);
    const stopVisibility = addGlobalListener(document, "visibilitychange", focus);
    return () => { clearInterval(interval); stopFocus(); stopVisibility(); };
  }, [connection, native, active]);
  // A read failure with nothing pending offers no action (the Share extension
  // reports its own storage failure while sharing): show no "(0)" entry. With
  // pending items the dialog still shows the error.
  if (!native || !items.length) return { entry: null, dialog: null };
  const currentHost = destinations.find(host => host.currentHost);
  const directory: ShareHost[] = [
    { id: currentHost?.id ?? "local", connection, conversations, activity: activity ?? currentHost?.activity, name: currentHost?.name ?? connection.identity.name, currentHost: true },
    ...destinations.filter(host => !host.currentHost && host.connection !== connection && !!host.connection.identity.hubPublicKey),
  ];
  const entry = <button ref={trigger} type="button" className="share-inbox-button" aria-haspopup="dialog" data-reviewing={open || undefined} onClick={() => setOpen(true)}><Inbox size={17} aria-hidden="true"/><span>{t("待发送分享 ({0})", items.length)}</span><ChevronRight size={16} aria-hidden="true"/></button>;
  return { entry, dialog: <div className="modal-scrim share-scrim" hidden={!open} style={open ? undefined : { display: "none" }}>
    <section ref={panel} tabIndex={-1} className="settings-panel share-review" role="dialog" aria-modal="true" aria-label={picking ? t("选择会话") : t("收到的分享")}>
      <header>
        {picking && <button ref={pickerBack} type="button" className="share-icon" aria-label={t("返回")} onClick={() => pick()}><ChevronLeft size={19}/></button>}
        <h2>{picking ? t("选择会话") : t("收到的分享")}</h2>
        {directory.length === 1 && <HostLocation/>}
        {!picking && <button type="button" className="share-icon" aria-label={t("关闭")} onClick={() => setOpen(false)}><X size={17}/></button>}
      </header>
      {error && <p role="alert">{error}</p>}
      <div className="share-entries">{items.map(item => {
        const owner = item.delivery && hosts.find(host => host.hubKey === item.delivery!.hubKey && host.deviceId === item.delivery!.deviceId);
        return <div data-share-id={item.id} key={JSON.stringify([connection.cache.databaseName, connection.identity.hubPublicKey, connection.identity.deviceId, connection.identity.publicKey, item.id])}
          hidden={picking && item.id !== pickerId}>
          {owner && !directory.some(h => pairedHost(h, item.delivery!)) && (owner.hubKey !== connection.identity.hubPublicKey || owner.deviceId !== connection.identity.deviceId)
            ? <article className="share-draft"><p>{t("这条分享已指定发送到 {0}。内容和附件仍然保留。", owner.name)}</p><button onClick={() => { setOpen(false); owner.open(item.delivery!.conversationId); }}>{t("切换到 {0}", owner.name)}</button></article>
            : <ShareDraft picking={picking && item.id === pickerId} pick={pick} item={item} connection={connection} hosts={directory} refresh={refresh} native={native}/>}
        </div>;
      })}</div>
      {!picking && <p className="share-retention">{t("本机副本保留 24 小时。")}</p>}
    </section>
  </div> };

}
export function ShareInbox(props: ShareInboxProps) { const { entry, dialog } = useShareInbox(props); return <>{entry}{dialog}</>; }
