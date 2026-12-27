import { useLayoutEffect, useRef, useState, type RefObject } from "react";
import { ArrowUpRight, BookOpen, ChevronDown, ChevronRight, CircleHelp, Copy, Link, MonitorPlay, Server, SquarePen } from "lucide-react";
import type { Conversation } from "../../src/client-protocol/index.js";
import type { HubConnection } from "./connection.js";
import { Avatar } from "./Avatar.js";
import { GithubIcon } from "./GithubIcon.js";
import { formatEngineDisplayName } from "./workspace-visuals.js";
import { writeClipboardText } from "./clipboard-write.js";
import { openDesktopUrl } from "./desktop-bridge.js";
import { isDispatcher } from "./dispatcher.js";
import { t, useLocale } from "./i18n.js";
import { relayLinks, relaySetupPrompt } from "./relay-setup.js";
import bird from "./assets/bot-mascots/pastel-phoenix.webp";
import fox from "./assets/bot-mascots/pastel-fox.webp";
import "./relay-project.css";

function RelayDiagram() {
  return <div className="relay-art" aria-hidden="true">
    <svg viewBox="0 0 246 102" width="246" height="102" fill="none" strokeLinecap="round" strokeLinejoin="round">
    <g stroke="#d7d4ca" strokeWidth="1.3"><path d="M16 16v6m-3-3h6M207 13v8m-4-4h8M155 80v6m-3-3h6M71 88h-5"/><circle cx="164" cy="14" r="1.5"/><circle cx="68" cy="10" r="1.5"/></g>
    <g stroke="#dc9954" strokeWidth="1.65" strokeDasharray="2.2 4"><path d="M53 50Q65 29 96 32M146 32Q164 30 178 49"/></g>
    <g stroke="#9d978f" strokeWidth="1.45" fill="#fff"><rect x="20" y="30" width="36" height="60" rx="7"/><path d="M34 35h8M35 85h6"/><rect x="167" y="39" width="65" height="45" rx="5"/><path d="M162 83h75l-3 5h-69z"/><path d="M193 83h13" strokeWidth="2.6"/>
    <path d="M111 52H96a13 13 0 0 1-1-26 20 20 0 0 1 38-3 15 15 0 1 1 6 29h-28z" fill="#fff8eb" stroke="#d2a26b"/></g>
    <g fill="white" stroke="#b87938" strokeWidth="1.5"><rect x="101" y="32" width="34" height="12" rx="3.2"/><rect x="101" y="47" width="34" height="12" rx="3.2"/><path d="M107 38h5M107 53h5"/><circle cx="128" cy="38" r="1" fill="#c38544"/><circle cx="128" cy="53" r="1" fill="#c38544"/></g>
    <path d="M27 94h21m129 0h45" stroke="#e6e0d8" strokeWidth="2"/></svg>
    <img src={bird} width="29" height="29" alt=""/>
    <img src={fox} width="33" height="33" alt=""/>
  </div>;
}

function availableBots(connection: HubConnection) {
  const { state } = connection;
  if (connection.isReadOnly || state.status !== "online" || state.user?.role !== "owner" || !state.networkAvailable) return [];
  return (state.bots ?? []).filter(bot => !isDispatcher(bot) && !bot.deletedAt && bot.online);
}

export type RelayDraftAttempt = {
  action: string; botId: string; hostKey: string | undefined; deviceId: string;
  conversation?: Conversation; saved?: boolean;
};

export function RelayProject({ connection, initialBot, existing, enterAddress, openDraft, busyChange, attempt }: {
  attempt: RefObject<RelayDraftAttempt | undefined>;
  connection: HubConnection; initialBot?: string; existing: boolean; enterAddress: () => void;
  openDraft?: (id: string) => void; busyChange: (busy: boolean) => void;
}) {
  const locale = useLocale(), links = relayLinks(locale);
  const bots = openDraft ? availableBots(connection) : [];
  const [choice, setChoice] = useState(() => attempt.current?.botId ?? initialBot ?? (bots.length === 1 ? bots[0].id : ""));
  const bot = bots.find(value => value.id === choice);
  const [expanded, setExpanded] = useState(false);
  const [busy, setBusy] = useState(false), [error, setError] = useState(""), [copied, setCopied] = useState(false);
  const submitting = useRef(false), mounted = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; busyChange(false); };
  }, [connection, busyChange]);

  async function prepare() {
    if (submitting.current || !openDraft || !bot || !availableBots(connection).some(value => value.id === bot.id)) return;
    submitting.current = true; setBusy(true); busyChange(true); setError("");
    const text = relaySetupPrompt();
    const { hubPublicKey: hostKey, deviceId } = connection.identity;
    try {
      if (!attempt.current || attempt.current.botId !== bot.id || attempt.current.hostKey !== hostKey || attempt.current.deviceId !== deviceId) {
        attempt.current = { action: `relay_${crypto.randomUUID()}`, botId: bot.id, hostKey, deviceId };
      }
      const receipt = attempt.current;
      // Retry the same creation if its receipt was lost. Only the confirmed
      // conversation gets a local draft. There is no send or queue operation.
      receipt.conversation ??= await connection.createConversation({
        v: 1, type: "conversation.create", conversationType: "direct", botIds: [receipt.botId],
        title: t("搭建中转 · {0}", bot.name).slice(0, 256), titleFromFirstPrompt: true, clientActionId: receipt.action,
      });
      if (!mounted.current || attempt.current !== receipt || !availableBots(connection).some(value => value.id === receipt.botId)) return;
      const chat = receipt.conversation;
      if (chat.archived || chat.botIds.length !== 1 || chat.botIds[0] !== receipt.botId || chat.titleFromFirstPrompt !== true
        || (!receipt.saved && !await connection.cache.seedDraft(chat.id, text, connection.identity))) {
        if (attempt.current === receipt) attempt.current = undefined;
        setError(t("新对话已有内容或已归档。未改动原内容，请重新生成。"));
        return;
      }
      // The settings discard prompt may be cancelled. Reopen the saved draft
      // without reseeding it, even if the user has since edited its contents.
      receipt.saved = true;
      if (mounted.current && attempt.current === receipt) openDraft(chat.id);
    } catch {
      setError(attempt.current?.conversation ? t("对话已创建，草稿未能保存。请重试。") : t("未能确认对话已创建，请重试。"));
    } finally {
      submitting.current = false;
      if (mounted.current) { setBusy(false); busyChange(false); }
    }
  }

  async function external(url: string) {
    setError("");
    try { await openDesktopUrl(url); } catch { setError(t("无法打开项目页面，请重试。")); }
  }
  async function copy() {
    setError(""); setCopied(false);
    try { await writeClipboardText(relaySetupPrompt()); setCopied(true); }
    catch { setError(t("复制失败，请重试。")); }
  }
  return <div className="relay-project">
    {existing && <button className="relay-choice" type="button" aria-expanded={expanded} disabled={busy} onClick={() => setExpanded(!expanded)}>
      <BookOpen size={19}/><span><strong>{t("部署与升级")}</strong><small>{t("查看 TaroBird Relay 项目，或让 Bot 协助配置。")}</small></span><ChevronRight size={16}/>
    </button>}
    {(!existing || expanded) && <>
      <div className="relay-heading"><strong>{t("让 Bot 帮你搭建")}</strong>
        <button type="button" className="relay-link" onClick={() => void external(links.guide)}>{t("手动部署指南")}<ArrowUpRight size={14}/></button>
      </div>
      <div className="relay-card">
        <div className="relay-banner">
          <div><strong>TaroBird Relay</strong>
            <p>{t("开源中转服务，部署在你自己的 Linux 服务器上。")}</p>
            <button type="button" className="relay-link" onClick={() => void external(links.project)}><GithubIcon size={16}/>cloveric/tarobird-relay<ArrowUpRight size={14}/></button>
          </div>
          <RelayDiagram/>
        </div>
        <div className="relay-tools">
          <div className="relay-row">
            {bots.length > 0 && <label className="relay-picker">
              {bot ? <Avatar kind="bot" id={bot.id} name={bot.name} size={32}/> : <Server size={19}/>}
              <span><strong>{bot?.name ?? t("选择 Bot")}</strong>
                <small>{bot && `${formatEngineDisplayName(bot.engine) ?? bot.engine} · `}{connection.state.network?.host.name ?? connection.identity.name}</small>
              </span><ChevronDown size={15}/>
              <select aria-label={t("选择 Bot")} value={bot?.id ?? ""} disabled={busy} onChange={event => {
                attempt.current = undefined; setChoice(event.target.value); setError("");
              }}>
                <option value="" disabled>{t("选择 Bot")}</option>
                {bots.map(value => <option key={value.id} value={value.id}>{value.name} · {formatEngineDisplayName(value.engine) ?? value.engine}</option>)}
              </select>
            </label>}
            <div className="relay-actions">
              <button type="button" className="secondary" onClick={() => void copy()}><Copy size={15}/>{copied ? t("已复制") : t("复制说明")}</button>
              {bots.length > 0 && <button type="button" className="primary" disabled={!bot || busy} onClick={() => void prepare()}>
                <SquarePen size={15}/>{busy ? t("正在生成草稿…") : t("生成部署草稿")}
              </button>}
            </div>
          </div>
          <p role="status">{bots.length ? t("生成后由你确认发送。请勿在聊天中粘贴密码或私钥。") : t("复制说明后，粘贴到你选择的 Bot 对话中。请勿粘贴密码或私钥。")}</p>
          {error && <p role="alert" className="error-text">{error}</p>}
        </div>
      </div>
    </>}
    {!existing && <button className="relay-choice" type="button" aria-label={t("添加 VPS 中转")} disabled={busy} onClick={enterAddress}>
      <Link size={18}/><span><strong>{t("已有中转地址？")}</strong><small>{t("填写这台电脑的 HTTPS 中转地址，验证后保存。")}</small></span>
      <b>{t("直接填写")}</b><ChevronRight size={16}/>
    </button>}
    <details><summary><CircleHelp size={16}/>{t("什么时候不需要中转？")}<ChevronDown size={15}/></summary>
      <p>{t("如果运行 Bot 的电脑已有公网可访问的 HTTPS 地址，可以使用主机直连。同一 Wi-Fi 下也可直接连接。")}</p>
    </details>
    <details><summary><MonitorPlay size={16}/>{t("远程屏幕与 UDP 加速")}<ChevronDown size={15}/></summary>
      <p>{t("默认使用 TCP 即可查看屏幕。部署时可选择实验性的屏幕 UDP 加速，手机仍使用同一个 HTTPS 地址。")}</p>
    </details>
  </div>;
}
