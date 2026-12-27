import { useEffect, useReducer, useRef, useState, type FormEvent } from "react";
import { ListChecks } from "lucide-react";
import { messageAnswerExcerpt } from "../../src/client-protocol/notification-content.js";
import type { CardElement } from "../../src/client-protocol/index.js";
import type { TemporaryReceipt } from "../../src/client-protocol/temporary-tasks.js";
import { AttachmentFile } from "./Content.js";
import { attachmentSaveLabel } from "./attachment-export.js";
import { AttachmentImage } from "./AttachmentImage.js";
import { PromptQueue } from "./PromptQueue.js";
import { anySignal, timeoutSignal } from "./abort-signals.js";
import { useConversationMessages } from "./conversation-messages.js";
import type { HubConnection } from "./connection.js";
import { t, useLocale } from "./i18n.js";
import {
  readTemporaryReceipt, rememberTemporaryTask, retireTemporaryTaskRecord, subscribeTemporaryTasks, temporaryHostLeft, temporaryNetworkHosts, temporaryOwner,
  temporaryRecoveryHost, temporaryTaskRecords,
  type TemporaryHost, type TemporaryTaskRecord,
} from "./temporary-tasks.js";

function hasPendingQuestion(elements: readonly CardElement[]): boolean {
  return elements.some(item => item.type === "form" && !item.disabled && item.children?.some(child => child.name === "askq_submit" && !child.disabled)
    || item.children?.length && hasPendingQuestion(item.children));
}

export function TemporaryTaskCards({ origin, hosts, conversationId, open, phone }: {
  phone: boolean; origin: TemporaryHost; hosts: readonly TemporaryHost[]; conversationId: string; open: (host: TemporaryHost, conversationId: string, messageId?: string) => void;
}) {
  const [records, setRecords] = useState(() => temporaryTaskRecords(origin.connection, conversationId));
  const ownerId = origin.connection.state.user?.id;
  const [, update] = useReducer(value => value + 1, 0);
  const hostsRef = useRef(hosts); hostsRef.current = hosts;
  useEffect(() => {
    setRecords(temporaryTaskRecords(origin.connection, conversationId));
    return subscribeTemporaryTasks(origin.connection, conversationId, setRecords);
  }, [origin.connection, conversationId, ownerId]);
  const visibleHosts = temporaryNetworkHosts(origin, hostsRef.current, false);
  const hostKey = visibleHosts.map(host => host.id).join(";");
  useEffect(() => {
    const subscriptions = temporaryNetworkHosts(origin, hostsRef.current, false).map(host => host.connection.subscribe(update));
    return () => subscriptions.forEach(unsubscribe => unsubscribe());
  }, [origin.connection, hostKey]);
  if (!records.length || !temporaryOwner(origin.connection, false)) return null;
  return <section className="temporary-task-cards" aria-label={t("指派的临时任务")}>{records.map(record => {
    const target = temporaryRecoveryHost(origin, visibleHosts, record);
    return <TemporaryTaskCard key={record.requestId} record={record} origin={origin.connection} originId={conversationId} target={target} open={open} phone={phone}/>;
  })}</section>;
}

function TemporaryTaskCard({ record, target, open, phone, origin, originId }: {
  phone: boolean; origin: HubConnection; originId: string; record: TemporaryTaskRecord; target?: TemporaryHost; open: (host: TemporaryHost, conversationId: string, messageId?: string) => void;
}) {
  const [receipt, setReceipt] = useState<TemporaryReceipt>();
  const connection = target?.connection;
  const online = !!connection && temporaryOwner(connection);
  const [checking, setChecking] = useState(false), [retry, setRetry] = useState(0);
  useEffect(() => {
    if (!connection || !online) return;
    const stop = new AbortController();
    const ownerId = origin.state.user?.id;
    setChecking(true);
    void readTemporaryReceipt(connection, record.requestId, anySignal([stop.signal, timeoutSignal(5_000)]))
      .then(value => {
        if (stop.signal.aborted || value?.botId !== record.botId || origin.state.user?.id !== ownerId) return;
        setReceipt(value);
        if (value.messageId && !record.confirmed) rememberTemporaryTask(origin, originId, { ...record, conversationId: value.conversationId, confirmed: true });
      }, () => undefined)
      .finally(() => { if (!stop.signal.aborted) setChecking(false); });
    return () => stop.abort();
  }, [connection, online, record.requestId, record.conversationId, record.botId, record.confirmed, origin, originId, retry]);
  // An unconfirmed task keeps its record: it is what prevents assigning the same task twice.
  const remove = record.confirmed ? () => retireTemporaryTaskRecord(origin, originId, record.requestId) : undefined;
  const left = !target && temporaryHostLeft(origin, record);
  if (!target || !online || !receipt?.messageId) return <article className="temporary-task-card">
    <div className="temporary-task-card-title"><ListChecks size={16}/><strong>{t("临时任务")}</strong></div>
    <p>{left ? t("接单主机已不在当前网络中") : !online ? t("等待原接单主机恢复连接") : checking ? t("正在核对任务…") : t("任务尚未确认")}</p>
    {online && <button type="button" className="secondary" disabled={checking} onClick={() => setRetry(value => value + 1)}>{t("核对任务")}</button>}
    {left && remove && <button type="button" className="secondary" onClick={remove}>{t("移除")}</button>}
  </article>;
  return <ConfirmedTemporaryTask key={receipt.conversationId} target={target} receipt={receipt} open={open} phone={phone} remove={remove}/>;
}

function ConfirmedTemporaryTask({ target, receipt, open, phone, remove }: {
  phone: boolean; remove?: () => void; target: TemporaryHost; receipt: TemporaryReceipt; open: (host: TemporaryHost, conversationId: string, messageId?: string) => void;
}) {
  const { connection } = target;
  const access = connection.hasLiveConversation(receipt.conversationId);
  const { messages, readRevision } = useConversationMessages(connection, receipt.conversationId, access, true);
  const reply = messages.filter(message => message.authorType === "bot" && message.authorId === receipt.botId).at(-1);
  const question = reply?.blocks.some(block => block.type === "card" && hasPendingQuestion(block.elements));
  const bot = connection.state.bots.find(item => item.id === receipt.botId);
  const [followup, setFollowup] = useState(false), [text, setText] = useState(""), [error, setError] = useState(""), [busy, setBusy] = useState(false);
  const pending = useRef<{ id: string; text: string } | undefined>(undefined), sending = useRef(false);

  const [cancelled, setCancelled] = useState(false);
  useEffect(() => {
    if (!access || !receipt.messageId || reply) return;
    let stopped = false;
    void connection.cache.messageStatus(receipt.conversationId, receipt.messageId).then(value => {
      if (!stopped) setCancelled(value === "deleted");
    }, () => undefined);
    return () => { stopped = true; };
  }, [connection, receipt.conversationId, receipt.messageId, access, reply, readRevision]);
  const status = question ? t("待你回答") : reply?.status === "complete" ? t("已完成") : reply?.status === "error" ? t("执行失败")
    : reply?.status === "pending" || reply?.status === "streaming" ? t("进行中") : cancelled ? t("已取消") : t("等待执行");
  const finished = !question && (reply ? reply.status === "complete" || reply.status === "error" : cancelled);
  const locale = useLocale();
  const summary = reply && (reply.status === "complete" || reply.status === "error" || question)
    ? messageAnswerExcerpt(reply, locale)
    : "";
  const take = async (event: FormEvent) => {
    event.preventDefault();
    if (!connection.hasLiveConversation(receipt.conversationId) || !temporaryOwner(connection) || !text.trim() || sending.current) return;
    const payload = pending.current ?? { id: `task_followup_${crypto.randomUUID()}`, text: text.trim() };
    pending.current = payload; sending.current = true; setBusy(true); setError("");
    try {
      await connection.send({ v: 1, type: "message.send", conversationId: receipt.conversationId, clientMsgId: payload.id, text: payload.text, attachments: [] });
      pending.current = undefined; setText(""); setFollowup(false);
    } catch { setError(t("补充消息尚未确认，请在原执行对话核对。")); }
    finally { sending.current = false; setBusy(false); }
  };
  return <article className="temporary-task-card">
    <div className="temporary-task-card-title"><ListChecks size={16}/><strong>{receipt.title}</strong><span className="muted">{status}</span></div>
    <p>{target.name} / {bot?.name ?? receipt.botId} · {receipt.model} · {receipt.effort || t("默认")}</p>
    {reply && (reply.status === "complete" || reply.status === "error" || question) && <div className="temporary-task-result">
      {summary && <p>{summary.length > 400 ? summary.slice(0, 400) + "…" : summary}</p>}
      {reply.blocks.flatMap((block, index) => {
        if (block.type === "file") return [<AttachmentFile key={`${block.attachmentId}:${index}`} block={block} connection={connection}/>];
        if (block.type === "image") return [<AttachmentImage saveLabel={attachmentSaveLabel()} key={`${block.attachmentId}:${index}`} id={block.attachmentId} title={block.title} connection={connection}/>];
        return [];
      })}
    </div>}
    <div className="temporary-task-card-actions">
      <button type="button" className="secondary" onClick={() => open(target, receipt.conversationId, question ? reply?.id : undefined)}>{question ? t("前往回答") : t("查看执行对话")}</button>
      <button type="button" className="text-button" disabled={!access || cancelled} onClick={() => setFollowup(value => !value)}>{t("补充要求")}</button>
      {finished && remove && <button type="button" className="text-button" title={t("只从这里移除，执行对话会保留")} onClick={remove}>{t("移除")}</button>}
    </div>
    {!reply && !cancelled && access && connection.state.promptQueueAvailable && <PromptQueue connection={connection} conversationId={receipt.conversationId} botId={receipt.botId}
      phone={phone} active online available cacheRevision={connection.conversationRevision(receipt.conversationId)} messageCount={messages.length}
      locate={(id, messageId) => open(target, id, messageId)}/>}
    {followup && <form className="temporary-task-followup" onSubmit={event => void take(event)}>
      <label>{t("补充要求")}<textarea value={text} onChange={event => setText(event.target.value)} readOnly={busy || !!pending.current} rows={2} required/></label>
      <button type="submit" className="primary" disabled={!access || busy || !text.trim()}>{t("发送补充")}</button>
      {error && <small role="alert">{error}</small>}
    </form>}
  </article>;
}
