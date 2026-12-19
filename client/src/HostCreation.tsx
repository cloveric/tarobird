import { useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { ChevronDown, Monitor } from "lucide-react";
import type { ClientFrame, Conversation } from "../../src/client-protocol/index.js";
import type { LoadBalancingPreferences } from "../../src/client-protocol/host-balancer.js";
import { AvatarProvider } from "./Avatar.js";
import { BotReferences } from "./BotReferences.js";
import { HostPlatformIcon } from "./HostSourceBadge.js";
import { RuntimeHostContext } from "./RuntimeHost.js";
import { CreationDialog } from "./CreationDialog.js";
import { NewBot } from "./NewBot.js";
import { HubHttpError } from "./http-error.js";
import { NewConversation, conversationCreationError } from "./NewConversation.js";
import { AutoHostDialog } from "./AutoHostDialog.js";
import type { IntegrationFeature } from "./IntegrationRecommendations.js";
import { isDesktop } from "./desktop-bridge.js";
import { rememberFirstChat } from "./first-chat.js";
import type { ConnectedHost } from "./host-connections.js";
import type { Bot, HubConnection } from "./connection.js";
import { t, useLocale } from "./i18n.js";
import "./desktop-creation.css";

export type CreationTarget = { kind: "bot" | "direct"; registration?: string; botId?: string; auto?: boolean; phone?: boolean };
type CreationProps = {
  initial: CreationTarget;
  hosts: ConnectedHost[];
  /** True while this device knows exactly one host, including paused ones. */
  soleHost?: boolean;
  localHostKey?: string;
  loadBalancing?: LoadBalancingPreferences;
  recentAssignments: readonly string[];
  onAssigned: (id: string) => void;
  close: () => void;
  onCreated: (hostId: string, conversation: Conversation) => void;
  onSetup: (hostId: string, bot: Bot, features: IntegrationFeature[]) => void;
};

function canChoose(entry: ConnectedHost, kind: CreationTarget["kind"]) {
  const { host, connection } = entry;
  return host.state === "ready" && connection && !connection.isClosed && !connection.isReadOnly
    && connection.state.status === "online" && (kind !== "bot" || connection.state.user?.role === "owner");
}

type PhoneAttempt = {
  entry: ConnectedHost;
  owner: string;
  request: Extract<ClientFrame, { type: "conversation.create" }>;
};

/** Only the explicit Bot row action starts a write. Never replay it on render,
 * reconnect, or when another host happens to expose the same Bot ID. */
export function usePhoneQuickChat(hosts: ConnectedHost[], open: (id: string, conversation: Conversation) => void) {
  const live = useRef({ hosts, open });
  live.current = { hosts, open };
  const active = useRef<PhoneAttempt | undefined>(undefined);
  const [pending, setPending] = useState<PhoneAttempt>();
  const [failure, setFailure] = useState("");
  const current = ({ entry, owner }: PhoneAttempt) => live.current.hosts.find(next =>
    next.host.registrationId === entry.host.registrationId && next.connection === entry.connection &&
    next.connection?.state.user?.id === owner);
  const run = async (attempt: PhoneAttempt) => {
    if (active.current) return;
    const target = current(attempt);
    const connection = target?.connection;
    setPending(attempt);
    if (!target || !connection || !canChoose(target, "direct") || !connection.state.bots.some(bot => bot.id === attempt.request.botIds[0])) {
      setFailure(t("连接状态已变化，请核对后重试。"));
      return;
    }
    active.current = attempt;
    setFailure("");
    try {
      const conversation = await connection.createConversation(attempt.request);
      if (current(attempt) && !connection.isClosed && !connection.isReadOnly) {
        setPending(undefined);
        live.current.open(target.host.id, conversation);
      } else setFailure(t("连接状态已变化，请核对后重试。"));
    } catch (error) {
      setFailure(error instanceof HubHttpError && error.status >= 400 && error.status < 500
        ? conversationCreationError(error) : t("暂未收到创建结果，请重试。重试会继续同一次创建。"));
    } finally { active.current = undefined; }
  };
  const start = (entry: ConnectedHost, botId: string) => {
    const bot = entry.connection?.state.bots.find(item => item.id === botId);
    if (pending || active.current) return;
    void run({ entry, owner: entry.connection?.state.user?.id ?? "", request: {
      v: 1, type: "conversation.create", conversationType: "direct", botIds: [botId],
      title: t("与 {0} 的新对话", bot?.name ?? "Bot").slice(0, 256),
      titleFromFirstPrompt: true, clientActionId: `create_${crypto.randomUUID()}`,
    } });
  };
  return { start, dialog: pending && <CreationDialog title={pending.request.title}
    className={failure ? "" : "phone-quick-pending"} busy={!failure}
    close={() => { if (!active.current) { setPending(undefined); setFailure(""); } }}>
    <p className="runtime-host-label">{t("运行于 {0}", pending.entry.host.name)}</p>
    {failure ? <><p role="alert" className="error-text">{failure}</p>
      <button type="button" className="primary full" onClick={() => void run(pending)}>{t("重试")}</button></>
      : <p role="status">{t("正在创建…")}</p>}
  </CreationDialog> };
}

function HostChoice({ entry, kind, pressed, select, phone }: {
  phone?: boolean;
  entry: ConnectedHost; kind: CreationTarget["kind"]; pressed: boolean; select: () => void;
}) {
  const { host, connection } = entry;
  const state = useSyncExternalStore(notify => connection?.subscribe(notify) ?? (() => {}), () => connection?.state);
  const available = canChoose(entry, kind);
  const hint = available ? t("{0} 个 Bot", state!.bots.length)
    : state?.status === "online" && kind === "bot" && state.user?.role !== "owner" ? t("需要管理员权限") : t("离线");
  if (phone) return <option value={host.registrationId} disabled={!available}>
    {available ? host.name : `${host.name} · ${hint}`}
  </option>;
  return <button type="button" aria-pressed={pressed} disabled={!available} onClick={select} title={host.name}>
    <HostPlatformIcon platform={state?.hostPlatform} size={20}/>
    <span><strong>{host.name}</strong><small>{hint}</small></span>
  </button>;
}

/** Opens the first conversation of a Bot that was just created. The Bot already
 * exists by then, so a failure stays in the dialog and repeats only this step. */
function useCreatedBotChat(connection: HubConnection | undefined, opened: (conversation: Conversation) => void) {
  const [opening, setOpening] = useState(false);
  const [error, setError] = useState("");
  const starting = useRef(false);
  const live = useRef(connection);
  useLayoutEffect(() => {
    live.current = connection;
    return () => { live.current = undefined; };
  }, [connection]);
  const start = async (bot: Bot, target: HubConnection, firstRun: boolean) => {
    const owner = target.state.user?.id;
    if (starting.current || target !== live.current) return;
    if (target.isReadOnly || target.isClosed || target.state.status !== "online") {
      setError(t("连接状态已变化，请核对后重试。"));
      return;
    }
    starting.current = true;
    setOpening(true); setError("");
    try {
      const conversation = await target.createConversation({ v: 1, type: "conversation.create", conversationType: "direct", botIds: [bot.id],
        title: t("与 {0} 的新对话", bot.name).slice(0, 256), titleFromFirstPrompt: true, clientActionId: `first_${bot.id}` });
      if (live.current !== target || target.state.user?.id !== owner || target.isClosed || target.isReadOnly) return;
      // Before opening it, so its empty page already knows it is the first chat.
      if (firstRun) rememberFirstChat(target.identity.hubPublicKey, conversation.id);
      opened(conversation);
    } catch {
      setError(t("暂未收到创建结果，请重试。重试会继续同一次创建。"));
    } finally { starting.current = false; setOpening(false); }
  };
  return { start, opening, error };
}

/** New Bot inside one workspace, for a desktop window too narrow for the host
 * list. It follows the same creation and first-chat rules as HostCreation. */
export function WorkspaceNewBot({ connection, opened, ...props }: {
  connection: HubConnection; opened: (conversation: Conversation) => void;
  hostName?: string; localHost?: boolean; soleHost?: boolean; close: () => void; setup: (bot: Bot, features: IntegrationFeature[]) => void;
}) {
  const chat = useCreatedBotChat(connection, opened);
  return <NewBot {...props} desktopPicker={isDesktop()} connection={connection} chat={(bot, firstRun) => chat.start(bot, connection, firstRun)} chatBusy={chat.opening} chatError={chat.error}/>;
}

/** Keep the text draft across hosts, but never carry a Bot ID, workspace, CLI,
 * permission, or mutation receipt across registration boundaries. */
export function HostCreation({ initial, hosts, soleHost = false, localHostKey, loadBalancing, recentAssignments, onAssigned, close, onCreated, onSetup }: CreationProps) {
  useLocale();
  const [kind, setKind] = useState(initial.kind);
  const [auto, setAuto] = useState(!!initial.auto);
  const [registration, setRegistration] = useState(() => {
    const preferred = hosts.find(item => item.host.registrationId === initial.registration);
    if (initial.botId || (preferred && canChoose(preferred, initial.kind))) return initial.registration;
    return hosts.find(item => canChoose(item, initial.kind))?.host.registrationId ?? initial.registration;
  });
  const [title, setTitle] = useState("");
  const [name, setName] = useState("");
  const entry = hosts.find(item => item.host.registrationId === registration);
  const connection = entry?.connection;
  const firstChat = useCreatedBotChat(connection, conversation => { if (entry) onCreated(entry.host.id, conversation); });
  const live = useRef(connection);
  useLayoutEffect(() => {
    live.current = connection;
    return () => { live.current = undefined; };
  }, [connection]);
  const state = useSyncExternalStore(notify => connection?.subscribe(notify) ?? (() => {}), () => connection?.state);
  const draft = { value: title, change: setTitle };
  const phone = !!initial.phone;
  // One host leaves nothing to choose. Decide on open: adding or dropping the
  // column later would rebuild the form around a half-written draft.
  const [botRail] = useState(phone || !soleHost);
  const choices = hosts.map(item => <HostChoice key={item.host.registrationId} entry={item} kind={kind}
    phone={phone} pressed={!auto && item === entry} select={() => { setRegistration(item.host.registrationId); setAuto(false); }}/>);
  const allowAuto = kind === "direct" && (hosts.length > 1 || auto);
  const rail = phone ? <label className="phone-creation-control">
    <HostPlatformIcon platform={auto ? undefined : state?.hostPlatform} size={17}/>
    <span aria-hidden="true">{auto ? t("自动选择主机") : entry?.host.name ?? t("离线")}</span>
    <ChevronDown size={15} aria-hidden="true"/>
    <select className="phone-creation-host" aria-label={t("运行主机")} value={auto ? "auto" : registration ?? ""} onChange={event => {
      const value = event.target.value;
      if (value === "auto") { setAuto(true); return; }
      const next = hosts.find(item => item.host.registrationId === value);
      if (!next || !canChoose(next, kind)) return;
      setRegistration(value);
      setAuto(false);
    }}>
      {!entry && !auto && <option value={registration ?? ""} disabled>{t("离线")}</option>}
      {choices}
      {allowAuto && <option value="auto">{t("自动选择主机")}</option>}
    </select>
  </label> : <><legend>{t("运行主机")}</legend>
    <div className="creation-host-list">
      {choices}
    </div>
    {allowAuto && <div className="creation-auto-host">
      <button type="button" aria-pressed={auto} onClick={() => setAuto(true)}><Monitor size={18} aria-hidden="true"/>{t("自动选择主机")}</button>
    </div>}
  </>;
  if (auto) return <AutoHostDialog hosts={hosts} loadBalancing={loadBalancing} recentAssignments={recentAssignments}
    onAssigned={onAssigned} onCreated={onCreated} close={close} onManualHost={() => setAuto(false)}
    picker={{ rail, phone, title, setTitle, manual: () => setAuto(false) }}/>;
  if (!entry || !connection || !state || entry.host.state !== "ready" || connection.isReadOnly
    || (kind === "bot" && state.status === "online" && state.user?.role !== "owner")) {
    return <CreationDialog title={kind === "bot" ? t("新建 Bot") : t("新建对话")} close={close} hostRail={rail} inlineHost={phone}>
      <p className="creation-help">{state?.status === "online" ? t("需要管理员权限") : t("所选主机当前不在线，请重新选择或改为手动选择。")}</p>
    </CreationDialog>;
  }
  const { host } = entry;
  const created = (conversation: Conversation) => {
    if (live.current === connection && connection.state.user?.id === state.user?.id && !connection.isClosed && !connection.isReadOnly) onCreated(host.id, conversation);
  };
  return <RuntimeHostContext.Provider value={host.name} key={host.registrationId}>
    <AvatarProvider connection={connection} conversations={[]} directory={state.bots}>
      <BotReferences bots={state.bots}>
        {kind === "direct"
          ? <NewConversation inlineHost={phone} hostRail={rail} titleDraft={draft} hostName={host.name} connection={connection} bots={state.bots}
            request={{ kind: "direct", botId: initial.registration === registration ? initial.botId : undefined }}
            close={close} newBot={() => setKind("bot")} created={created}/>
          : <NewBot desktopPicker={!phone} soleHost={soleHost} hostRail={botRail ? rail : undefined} nameDraft={{ value: name, change: setName }} hostName={host.name}
            localHost={!!localHostKey && host.publicKey === localHostKey} connection={connection} close={close}
            chat={(bot, firstRun) => firstChat.start(bot, connection, firstRun)} chatBusy={firstChat.opening} chatError={firstChat.error}
            setup={(bot, features) => onSetup(host.id, bot, features)}/>}
      </BotReferences>
    </AvatarProvider>
  </RuntimeHostContext.Provider>;
}
