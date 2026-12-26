import { PanelLeftClose, PanelLeftOpen, Pencil } from "lucide-react";
import { useContext } from "react";
import type { Conversation } from "../../src/client-protocol/index.js";
import type { ConnectionState, HubConnection } from "./connection.js";
import { DesktopConversationShortcutsContext } from "./desktop-conversation-shortcuts.js";
import { t } from "./i18n.js";

export function canEditConversation(state: Pick<ConnectionState, "status" | "user">, conversation: Conversation) {
  return state.status === "online" && state.user?.id === conversation.ownerId;
}

export function ConversationRailItem({ connection, id, disabled, report }: { connection: HubConnection; id: string; disabled?: boolean; report: (message: string) => void }) {
  const shortcuts = useContext(DesktopConversationShortcutsContext);
  const pinned = shortcuts?.pinState(connection, id);
  if (!shortcuts || pinned === undefined) return null;
  return <button type="button" role="menuitem" disabled={disabled} onClick={() => {
    report("");
    void shortcuts.setPinned(connection, id, !pinned).catch(() => report(t("无法保存固定对话，请重试。")));
  }}>{pinned ? <PanelLeftClose size={16}/> : <PanelLeftOpen size={16}/>}<span>{pinned ? t("取消固定") : t("固定到侧边栏")}</span></button>;
}

export function ConversationRenameItem({ conversation, editable, rename }: { conversation: Conversation; editable: boolean; rename: () => void }) {
  return <button type="button" role="menuitem" disabled={!editable} onClick={rename}><Pencil size={16} aria-hidden="true"/>{conversation.type === "group" && !conversation.parentId ? t("重命名群组") : t("重命名")}<kbd>F2</kbd></button>;
}
