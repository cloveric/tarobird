import { useContext, useId, useLayoutEffect, useRef, useState, useSyncExternalStore, type KeyboardEvent, type MouseEvent } from "react";
import { createPortal } from "react-dom";
import type { HubConnection } from "./connection.js";
import { conversationIndex } from "./conversation-list-changes.js";
import { canEditConversation, ConversationRailItem, ConversationRenameItem } from "./ConversationMenuItems.js";
import { DesktopMenu } from "./DesktopMenu.js";
import { isShortcutConversation } from "./desktop-conversation-shortcut-model.js";
import { t } from "./i18n.js";
import type { ProjectEntry, ProjectHost, WorkOwner } from "./project-model.js";
import { RenameConversation } from "./RenameConversation.js";
import { RuntimeHostActiveContext, RuntimeHostContext } from "./RuntimeHost.js";

type Target = { connection: HubConnection; id: string };
type Point = { x: number; y: number };
export type ProjectConversationBindings = ReturnType<typeof useProjectConversationMenu>["bind"];

/** Keep actions outside the moving project rows. A link to a topic uses its own
 * id, even though its picture belongs to the parent group. */
export function useProjectConversationMenu(hosts: readonly ProjectHost[]) {
  const active = useContext(RuntimeHostActiveContext);
  const trigger = useRef<HTMLElement>(null), menuId = useId();
  const [menu, setMenu] = useState<Target & { point: Point }>();
  const [rename, setRename] = useState<Target>();
  const [error, report] = useState("");
  const target = rename ?? menu;
  const host = target && hosts.find(item => item.connection === target.connection);
  const index = host && conversationIndex(host.conversations);
  const chat = target && index?.get(target.id);
  const live = active && isShortcutConversation(chat, chat?.parentId ? index?.get(chat.parentId) : undefined);
  const access = useSyncExternalStore(
    notify => host?.connection.subscribe(notify) ?? (() => {}),
    () => {
      if (!live || !host || !chat) return;
      const { connection } = host;
      if (connection.isClosed || connection.isReadOnly) return;
      if (connection.state.status !== "online") return "offline";
      if (!connection.hasLiveConversation(chat.id) || (chat.parentId && !connection.hasLiveConversation(chat.parentId))) return;
      return canEditConversation(connection.state, chat) ? "edit" : "view";
    },
    () => undefined,
  );
  const editable = access === "edit";
  useLayoutEffect(() => {
    if (menu && (!access || !trigger.current?.isConnected)) setMenu(undefined);
    if (rename && !editable) setRename(undefined);
  });

  const bind = (entry: ProjectEntry | WorkOwner, leavePicker?: () => HTMLElement | null) => {
    if ("kind" in entry && !entry.row) return;
    const open = (event: MouseEvent<HTMLElement> | KeyboardEvent<HTMLElement>, edit: boolean, point?: Point) => {
      const host = "kind" in entry ? hosts.find(item => item.id === entry.hostId && item.publicKey === entry.item.host) : entry.host;
      if (!host) return;
      const target = { connection: host.connection, id: "kind" in entry ? entry.item.id : entry.id };
      event.preventDefault();
      event.stopPropagation();
      const node = event.currentTarget;
      // Assignment closes its picker. The add-to-project label focuses its checkbox.
      trigger.current = leavePicker?.() ?? node.querySelector("input") ?? node;
      report("");
      if (edit) { setMenu(undefined); setRename(target); }
      else {
        const rect = node.getBoundingClientRect();
        setMenu({ ...target, point: point ?? { x: rect.left + 20, y: rect.bottom } });
      }
    };
    return {
      "aria-haspopup": "menu" as const,
      onContextMenu: (event: MouseEvent<HTMLElement>) => {
        if ("pointerType" in event.nativeEvent && event.nativeEvent.pointerType === "touch") return;
        open(event, false, event.clientX || event.clientY ? { x: event.clientX, y: event.clientY } : undefined);
      },
      onKeyDown: (event: KeyboardEvent<HTMLElement>) => {
        if (event.key === "F2" || event.key === "ContextMenu" || event.key === "F10" && event.shiftKey) open(event, event.key === "F2");
      },
    };
  };
  const overlay = <>
    {error && <p className="error-text" role="alert">{error}</p>}
    {access && host && chat && menu && <DesktopMenu id={menuId} label={chat.type === "group" && !chat.parentId ? t("群组操作") : t("对话操作")}
      open point={menu.point} placement="down-start" trigger={trigger} portalTarget={trigger.current?.closest("dialog")} close={() => setMenu(undefined)}>
      <ConversationRailItem connection={host.connection} id={chat.id} report={report} disabled={access === "offline"}/>
      <ConversationRenameItem conversation={chat} editable={editable} rename={() => setRename(menu)}/>
      {access === "offline" && <p className="desktop-menu-note">{t("连接恢复后即可操作")}</p>}
    </DesktopMenu>}
    {host && chat && rename && editable && createPortal(<RuntimeHostContext.Provider value={host.name}>
      <RenameConversation connection={host.connection} conversation={chat} returnFocus={trigger} close={() => setRename(undefined)}/>
    </RuntimeHostContext.Provider>, document.body)}
  </>;
  return { bind, overlay };
}
