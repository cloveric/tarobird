import { CreationWorkspace } from "./CreationWorkspace.js";
import { Avatar } from "./Avatar.js";
import { useBotLabels } from "./BotReferences.js";
import { useCallback, useEffect, useId, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { Bot as BotIcon, Check, Folder, FolderPlus, Plus, X } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import type { ClientFrame, Conversation } from "../../src/client-protocol/index.js";
import { groupMembersStateSchema, type GroupMemberSession } from "../../src/client-protocol/group-members.js";
import { groupWorkspaceErrorDetailSchema, GROUP_WORKSPACES_LIMIT, supportsGroupWorkspaces, workspaceLabels, type WorkspaceProblem } from "../../src/client-protocol/group-workspaces.js";
import { workspaceDisplayName } from "../../src/client-protocol/saved-workspaces.js";
import { anySignal, timeoutSignal } from "./abort-signals.js";
import type { Bot, HubConnection } from "./connection.js";
import { groupRecipientOptions } from "./group-recipient-options.js";
import { HubHttpError } from "./http-error.js";
import { abandonPendingGroupRoom, createGroupRoom, pendingGroupRoom, roomRetryAvailable, type GroupRoomAttempt } from "./group-room-creation.js";
import { CreationDialog } from "./CreationDialog.js";
import { botPickerSearch, conversationBotOptions, ConversationBotPicker } from "./ConversationBotPicker.js";
import { formatList, t, useLocale } from "./i18n.js";
import { useSavedWorkspaces, WorkspaceAddForm } from "./WorkspacePicker.js";
import "./conversation-creation.css";
import "./workspace-picker.css";

const workspaceProblemText = (reason: WorkspaceProblem) => reason === "not_found" ? t("主机上找不到此文件夹") : reason === "not_directory" ? t("这不是文件夹")
  : reason === "no_access" ? t("主机没有读取权限") : t("需要绝对路径");
const unsupportedFoldersText = (names: string[]) => t("{0} 的引擎不能使用多个项目文件夹。请取消选择，或只保留一个文件夹。", formatList(names));
export function conversationCreationError(error: HubHttpError) {
  const detail = groupWorkspaceErrorDetailSchema.safeParse(error.detail).data;
  if (error.message === "workspace_unavailable" && detail?.path && detail.reason) return t("无法使用文件夹「{0}」：{1}。请移除或重新选择。", detail.path, workspaceProblemText(detail.reason));
  if (error.message === "group_workspaces_engine_unsupported" && detail?.bots) return unsupportedFoldersText(detail.bots.map(bot => bot.name));
  if (error.message === "group_workspaces_worker_outdated" && detail?.bots) return t("{0} 的运行程序版本过旧，不能使用多个项目文件夹。请更新后重试。", formatList(detail.bots.map(bot => bot.name)));
  return error.status === 403 ? t("当前账号没有创建此对话的权限。") : error.message === "conversation_archived" ? t("这个群组已归档，请先恢复群组。") : error.message === "dispatcher_single_conversation" ? t("此主机版本尚不支持为幕僚长新建对话，请更新主机后重试。") : error.message === "dispatcher_group_forbidden" ? t("此主机版本尚不支持将幕僚长加入群组，请更新主机后重试。") : error.message === "workspace_unavailable" ? t("所选工作区在主机上不存在，请选择其他目录。") : t("无法创建，请检查选择的 Bot 和名称。");
}

export type ConversationCreation = { kind: "direct" | "group"; botId?: string } | { kind: "topic"; group: Conversation };
type TopicMember = Pick<GroupMemberSession, "kind" | "memberKey" | "botId" | "hostName" | "nameSnapshot">;
export function NewConversation({ hostName, connection, bots, request, created, close, newBot, inlineHost = false, hostRail, titleDraft }: {
  hostName?: string;
  connection: HubConnection;
  bots: Bot[];
  request: ConversationCreation;
  created: (conversation: Conversation) => void;
  close: () => void;
  newBot: () => void;
  inlineHost?: boolean;
  hostRail?: ReactNode;
  titleDraft?: { value: string; change: (value: string) => void };
}) {
  useLocale(); const labels = useBotLabels();
  const state = useSyncExternalStore(notify => connection.subscribe(notify), () => connection.state);
  const useBotPicker = !!hostRail && request.kind === "direct";
  const [localTitle, setLocalTitle] = useState("");
  const title = useBotPicker && titleDraft ? titleDraft.value : localTitle;
  const setTitle = useBotPicker && titleDraft ? titleDraft.change : setLocalTitle;
  const [isolated, setIsolated] = useState(false);
  const [roomReceipt, setRoomReceipt] = useState<"checking" | "unreadable" | GroupRoomAttempt | undefined>("checking");
  const abandonHintId = useId();
  const showRoomAttempt = useCallback((pending: GroupRoomAttempt | undefined) => {
    setRoomReceipt(pending);
    if (pending) { setIsolated(true); setTitle(pending.input.title ?? ""); }
  }, [setTitle]);
  const topicGroup = request.kind === "topic" ? request.group : undefined;
  const topicGroupId = topicGroup?.id;
  const readerId = state.user?.id;
  const supportsTopicRoster = !!state.crossHostGroupsAvailable;
  const readTopicRoster = !!topicGroupId && supportsTopicRoster && state.status === "online" && !!readerId;
  const [topicRoster, setTopicRoster] = useState<{
    connection: HubConnection; groupId: string; readerId: string; members: TopicMember[] | null;
  }>();
  useEffect(() => {
    if (!readTopicRoster || !topicGroupId || !readerId) return;
    const controller = new AbortController();
    const scope = { connection, groupId: topicGroupId, readerId };
    setTopicRoster(undefined);
    // Both creation modes take their participants from the root group. The
    // current topic can have its own roster, and the avatar collage is capped.
    void connection.http(`/api/groups/${topicGroupId}/members?directory=0`, {
      signal: anySignal([controller.signal, timeoutSignal(8_000)]),
    }).then(raw => {
      const roster = groupMembersStateSchema.parse(raw);
      if (roster.groupId !== topicGroupId) throw new Error("group_roster_scope_mismatch");
      const members = roster.members.filter(member => member.active).map(({ kind, memberKey, botId, hostName, nameSnapshot }) =>
        ({ kind, memberKey, botId, hostName, nameSnapshot }));
      if (!controller.signal.aborted) setTopicRoster({ ...scope, members });
    }).catch(() => {
      if (!controller.signal.aborted) setTopicRoster({ ...scope, members: null });
    });
    return () => controller.abort();
  }, [connection, topicGroupId, readerId, readTopicRoster]);
  const currentRoster = readTopicRoster && topicRoster?.connection === connection
    && topicRoster.groupId === topicGroupId && topicRoster.readerId === readerId ? topicRoster.members : undefined;
  const localTopicMembers = currentRoster?.filter(member => member.kind === "local");
  const topicMembers = topicGroup && groupRecipientOptions(
    localTopicMembers?.map(member => member.botId) ?? bots.filter(bot => topicGroup.botIds.includes(bot.id)).map(bot => bot.id),
    bots, new Map([...(localTopicMembers?.map(member => [member.botId, member.nameSnapshot] as const) ?? []), ...labels]),
    localTopicMembers?.[0]?.hostName ?? hostName ?? t("我的主机"),
    currentRoster?.filter(member => member.kind === "remote").map(member => ({
      memberKey: member.memberKey, name: member.nameSnapshot, hostName: member.hostName,
    })),
  );
  const mayCreateIsolated = !!topicGroup && !topicGroup.archived && !!state.user
    && state.user.id === topicGroup.ownerId && !connection.isReadOnly;
  const offerIsolated = mayCreateIsolated && roomRetryAvailable(connection);
  useEffect(() => {
    if (!mayCreateIsolated || !topicGroup) return;
    let cancelled = false;
    void pendingGroupRoom(connection, topicGroup.id).then(pending => {
      if (!cancelled) showRoomAttempt(pending);
    }, () => { if (!cancelled) setRoomReceipt("unreadable"); });
    return () => { cancelled = true; };
  }, [connection, topicGroup?.id, mayCreateIsolated, showRoomAttempt]);
  const [chosen, setChosen] = useState(request.kind === "topic" ? request.group.botIds : request.botId ? [request.botId] : []);
  const [botQuery, setBotQuery] = useState("");
  /** Selected folders, main one first. Only a new group can hold more than one. */
  const [folders, setFolders] = useState<string[]>([]);
  const [addingWorkspace, setAddingWorkspace] = useState(false);
  const [operation, setOperation] = useState<"creating" | "abandoning">(), [error, setError] = useState("");
  const busy = operation !== undefined;
  const submitted = useRef<Extract<ClientFrame, { type: "conversation.create" | "topic.create" }>>(undefined);
  const showWorkspacePicker = request.kind !== "topic" && state.user?.role === "owner" && !!state.savedWorkspacesAvailable;
  const multiFolder = request.kind === "group" && !!state.groupWorkspacesAvailable;
  const folderLabels = workspaceLabels(folders);
  const foldersFull = multiFolder && folders.length >= GROUP_WORKSPACES_LIMIT;
  const chooseFolder = (path: string) => setFolders(old => !multiFolder ? [path] : old.includes(path) ? old.filter(item => item !== path) : old.length < GROUP_WORKSPACES_LIMIT ? [...old, path] : old);
  const unsupportedBots = folders.length > 1 ? bots.filter(bot => chosen.includes(bot.id) && !supportsGroupWorkspaces(bot.engine)) : [];
  const savedWorkspaces = useSavedWorkspaces(connection, showWorkspacePicker && state.status === "online");
  const primaryBot = chosen.length === 1 ? bots.find(b => b.id === chosen[0]) : undefined;
  const botSearch = useBotPicker ? botPickerSearch(botQuery) : undefined;
  const botOptions = useBotPicker ? conversationBotOptions(bots, labels, botSearch) : [];
  const selectedVisible = botOptions.some(({ bot }) => bot.id === primaryBot?.id);
  const defaultWorkspacePath = primaryBot?.workspacePath;
  const defaultWorkspaceLabel = defaultWorkspacePath ? workspaceDisplayName(defaultWorkspacePath) : t("Bot 默认目录");
  const heading = request.kind === "topic" ? t("新建话题") : request.kind === "group" ? t("新建群组") : t("新建对话");
  const pendingRoom = typeof roomReceipt === "object" ? roomReceipt : undefined;
  const checkingRoom = mayCreateIsolated && roomReceipt === "checking";
  const canSubmit = !busy && !!chosen.length && !unsupportedBots.length && state.status === "online" && !checkingRoom && (!isolated || (offerIsolated && roomReceipt !== "unreadable"))
    && (!useBotPicker || selectedVisible || !!submitted.current);
  const submit = async () => {
    if (!canSubmit) return;
    setOperation("creating"); setError("");
    const name = title.trim();
    if (isolated && topicGroup) {
      const roomTitle = name || t("新话题");
      if (!pendingRoom) setTitle(roomTitle);
      try {
        created(await createGroupRoom(connection, topicGroup.id, { title: roomTitle }, pendingRoom?.requestId));
      } catch (failure) {
        try {
          const pending = await pendingGroupRoom(connection, topicGroup.id);
          showRoomAttempt(pending);
          if (failure instanceof HubHttpError && ["group_member_changed", "idempotency_conflict"].includes(failure.code)) {
            setError(t("群组成员或创建记录已经变化，请核对后重新创建。"));
          } else if ((failure instanceof Error && failure.message === "group_room_attempt_changed")
            || (pendingRoom && pendingRoom.requestId !== pending?.requestId)) {
            setError(t("本地话题创建记录已变化，请核对后继续。"));
          } else if (roomRetryAvailable(connection)) {
            setError(pending ? t("暂未收到创建结果，请重试。重试会继续同一次创建。")
              : t("无法保存独立话题的本地创建记录。"));
          }
        } catch {
          setRoomReceipt("unreadable");
          setIsolated(false);
        }
      } finally { setOperation(undefined); }
      return;
    }
    submitted.current ??= request.kind === "topic" ? { v: 1, type: "topic.create", groupId: request.group.id, title: name || t("新话题"), clientActionId: `create_${crypto.randomUUID()}` }
      : {
        v: 1, type: "conversation.create", conversationType: request.kind, botIds: chosen,
        title: name || (request.kind === "group" ? t("新群组") : t("与 {0} 的新对话", labels.get(chosen[0] ?? "") ?? primaryBot?.name ?? "Bot").slice(0, 256)),
        ...(!name && request.kind === "direct" ? { titleFromFirstPrompt: true } : {}),
        ...(folders[0] ? { workspacePath: folders[0] } : {}), ...(folders.length > 1 ? { extraWorkspacePaths: folders.slice(1) } : {}), clientActionId: `create_${crypto.randomUUID()}`,
      };
    try { created(await connection.createConversation(submitted.current)); }
    catch (error) {
      if (error instanceof HubHttpError && error.status >= 400 && error.status < 500) {
        submitted.current = undefined; setError(conversationCreationError(error));
      } else setError(t("暂未收到创建结果，请重试。重试会继续同一次创建。"));
    }
    finally { setOperation(undefined); }
  };
  const abandonRoom = async () => {
    if (busy || !topicGroup || !pendingRoom) return;
    setOperation("abandoning"); setError("");
    try {
      if (await abandonPendingGroupRoom(connection, topicGroup.id, pendingRoom.requestId)) {
        setRoomReceipt(undefined);
        setIsolated(false);
        setTitle("");
      } else {
        showRoomAttempt(await pendingGroupRoom(connection, topicGroup.id));
        setError(t("本地话题创建记录已变化，请核对后继续。"));
      }
    } catch {
      setError(t("无法清除本地重试记录，请重试。"));
    } finally { setOperation(undefined); }
  };
  const phone = useBotPicker && inlineHost;
  const addWorkspace = <button type="button" className="workspace-add-trigger" disabled={busy || !!submitted.current || state.status !== "online"} onClick={() => setAddingWorkspace(value => !value)}>
          <FolderPlus size={14} aria-hidden="true"/>
          <span>{addingWorkspace ? t("收起") : t("添加文件夹")}</span>
        </button>;
  const workspaceLabel = folders.length > 1 ? t("{0} 个文件夹", folders.length) : folders[0]
    ? savedWorkspaces.items.find(item => item.path === folders[0])?.name || workspaceDisplayName(folders[0])
    : t("跟随 Bot 默认");
  const titleField = <label>{request.kind === "topic" ? t("话题名称（可选）") : request.kind === "group" ? t("群组名称（可选）") : t("对话名称（可选）")}<input autoFocus={!useBotPicker} maxLength={256} placeholder={t("为这段对话起个名字")} disabled={busy || !!submitted.current || !!pendingRoom || checkingRoom} value={title} onChange={(e) => setTitle(e.target.value)}/></label>;
  return <CreationDialog className="conversation-creation" title={heading} close={close} busy={busy} movable={!inlineHost} inlineHost={inlineHost} hostRail={useBotPicker ? hostRail : undefined} hostLocked={busy || !!submitted.current || addingWorkspace}><form className={useBotPicker ? "conversation-desktop-picker" : undefined} onSubmit={(e) => { e.preventDefault(); void submit(); }}>
    {useBotPicker ? <>
      {!!bots.length && <ConversationBotPicker options={botOptions} query={botQuery} search={botSearch} selected={primaryBot?.id}
        selectionHidden={!!botSearch && !!primaryBot && !selectedVisible} disabled={busy || !!submitted.current} onQuery={setBotQuery}
        onSelect={(id, checked) => setChosen(checked ? [id] : [])}/>}
      {titleField}
    </> : <>
      <p className="creation-help">{request.kind === "topic" ? t("在「{0}」里开始独立话题，沿用群组的 Bot。", request.group.title) : request.kind === "group" ? t("选择已有 Bot 即可开群，一个 Bot 也可以。模型和 effort 沿用 Bot 设置。") : t("为已有 Bot 开一个新的独立对话。旧对话和记录仍然保留。")}</p>
      {titleField}
    </>}
    {(offerIsolated || !!pendingRoom) && <fieldset className="topic-session-options" disabled={busy || !!submitted.current || !!pendingRoom || checkingRoom || roomReceipt === "unreadable"}>
      <legend>{t("Bot 会话")}</legend>
      <label><input type="radio" name="topic-session" checked={!isolated} onChange={() => setIsolated(false)}/><span>{t("沿用群组会话")}</span></label>
      <label><input type="radio" name="topic-session" checked={isolated} onChange={() => setIsolated(true)}/><span>{t("为每位 Bot 新建会话")}</span></label>
    </fieldset>}
    {mayCreateIsolated && roomReceipt === "unreadable" && <p className="error-text" role="alert">{t("上次独立话题的创建记录无法读取。")}</p>}
    {isolated && !offerIsolated && <p className="error-text" role="alert">{t("此主机暂时无法确认独立话题的创建结果。")}</p>}
    {!useBotPicker && request.kind !== "topic" && <fieldset disabled={busy || !!submitted.current}><legend>{request.kind === "group" ? t("选择群组 Bot") : t("选择 Bot")}</legend>{bots.map((bot) => <label className="bot-option" key={bot.id}><input type="checkbox" checked={chosen.includes(bot.id)} onChange={(e) => setChosen((old) => e.target.checked ? request.kind === "direct" ? [bot.id] : [...old, bot.id] : old.filter((id) => id !== bot.id))}/><Avatar kind="bot" id={bot.id} name={labels.get(bot.id) ?? bot.name} size={32}/><span className="bot-option-copy"><strong>{labels.get(bot.id) ?? bot.name}</strong><small>{[bot.engine, bot.model, bot.effort].filter(Boolean).join(" · ")}</small></span><span className={`bot-option-status ${bot.online ? "online-label" : "muted"}`}>{bot.online ? t("在线") : t("离线")}</span></label>)}</fieldset>}
    {showWorkspacePicker && <div className="new-chat-workspace" role="group" aria-label={t("对话工作区")}>
      <CreationWorkspace phone={phone} value={workspaceLabel}>
      {!phone && <div className="new-chat-workspace-head">
        <span>{t("本次对话工作区")}</span>
        {addWorkspace}
      </div>}
      <div className="workspace-quick-chips">
        <button type="button" className={`workspace-chip${!folders.length ? " is-selected" : ""}`} aria-pressed={!folders.length} disabled={busy || !!submitted.current} title={defaultWorkspacePath || t("跟随 Bot 默认工作区")} onClick={() => setFolders([])}>
          <Folder size={13} aria-hidden="true"/>
          <span>{primaryBot && !phone ? t("跟随 Bot 默认（{0}）", defaultWorkspaceLabel) : t("跟随 Bot 默认")}</span>
          {phone && !folders.length && <Check size={17} aria-hidden="true"/>}
        </button>
        {savedWorkspaces.items.filter(item => item.exists !== false).map(item => (
          <button key={item.id} type="button" className={`workspace-chip${folders.includes(item.path) ? " is-selected" : ""}`} aria-pressed={folders.includes(item.path)} disabled={busy || !!submitted.current || (foldersFull && !folders.includes(item.path))} title={item.path} onClick={() => chooseFolder(item.path)}>
            <Folder size={13} aria-hidden="true"/>
            <span>{item.name || workspaceDisplayName(item.path)}</span>
            {phone && folders.includes(item.path) && <Check size={17} aria-hidden="true"/>}
          </button>
        ))}
        {phone && addWorkspace}
      </div>
      {multiFolder && folders.length > 0 ? <>
        <ul className="group-folder-list" aria-label={t("已选文件夹")}>{folders.map((path, index) => <li key={path}>
          <Folder size={15} aria-hidden="true"/>
          <span><strong>{folderLabels[index]}{index === 0 && folders.length > 1 && <em>{t("主文件夹")}</em>}</strong><small title={path}>{path}</small></span>
          <button type="button" aria-label={t("移除 {0}", folderLabels[index]!)} title={t("移除 {0}", folderLabels[index]!)} disabled={busy || !!submitted.current} onClick={() => setFolders(old => old.filter(item => item !== path))}><X size={15} aria-hidden="true"/></button>
        </li>)}</ul>
        <p className="group-folder-hint">{folders.length > 1 ? t("群里的 Bot 可同时使用以上文件夹，主文件夹是默认工作目录。移除只取消选择，不会删除文件。") : t("可继续选择其他文件夹，让群里的 Bot 同时使用。")}</p>
        {!!unsupportedBots.length && <p role="alert" className="error-text">{unsupportedFoldersText(unsupportedBots.map(bot => labels.get(bot.id) ?? bot.name))}</p>}
      </> : (folders[0] || defaultWorkspacePath) && <p className="workspace-chip-hint" title={folders[0] || defaultWorkspacePath}>{folders[0] || defaultWorkspacePath}</p>}
      {addingWorkspace && <WorkspaceAddForm connection={connection} disabled={busy || !!submitted.current || state.status !== "online"} onAdded={async workspace => { setAddingWorkspace(false); await savedWorkspaces.reload(); setFolders(old => !multiFolder ? [workspace.path] : old.includes(workspace.path) || old.length >= GROUP_WORKSPACES_LIMIT ? old : [...old, workspace.path]); }} onCancel={() => setAddingWorkspace(false)}/>}
      </CreationWorkspace>
      {savedWorkspaces.error && <p role="alert" className="error-text">{savedWorkspaces.error}</p>}
    </div>}
    {topicMembers && (supportsTopicRoster && !currentRoster
      ? <p className="muted" role="status">{readTopicRoster && currentRoster === undefined ? t("正在加载…") : t("暂时无法读取群组成员。")}</p>
      : <div className="inherited-bots" role="group" aria-label={t("群组成员")}>{topicMembers.map(member =>
        <span key={member.id}><BotIcon size={15} aria-hidden="true"/>{member.label}</span>)}</div>)}
    {!bots.length && <div className="creation-empty">{state.status === "online"
      ? <><p>{t("先创建一个 Bot，之后就能快速开对话和群组。")}</p><button type="button" onClick={newBot}>{t("新建 Bot")}</button></>
      : <p role="status">{state.status === "connecting" ? t("正在连接主机…") : t("主机未连接")}</p>}
    </div>}
    {chosen.some((id) => !bots.find((b) => b.id === id)?.online) && <p className="muted">{t("离线 Bot 会在上线后处理消息。")}</p>}
    {error && <p role="alert" className="error-text">{error}</p>}
    <button className="primary full" disabled={!canSubmit}>{operation === "creating" ? <BusyMark size={17}/> : !phone && <Plus size={17}/>} {operation === "creating" ? t("正在创建…") : pendingRoom || (!isolated && error) ? t("重试创建") : request.kind === "group" ? t("创建群组") : request.kind === "topic" ? t("创建话题") : t("创建对话")}</button>
    {pendingRoom && <div className="quick-actions topic-retry-abandon">
      <p className="creation-help" id={abandonHintId}>{t("主机可能已创建此话题。放弃仅清除本设备的重试记录。")}</p>
      <button type="button" disabled={busy} aria-describedby={abandonHintId} onClick={() => void abandonRoom()}>{t("放弃本地重试")}</button>
    </div>}
  </form></CreationDialog>;
}
