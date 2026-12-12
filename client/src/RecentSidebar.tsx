import { Fragment, type ReactNode } from "react";
import { emptyInboxFilterMessage } from "./SidebarLayoutSwitch.js";
import { buildConversationRows, navigationItems, type InboxHost } from "./conversation-inbox.js";
import { filterUnreadHostItems, hasHiddenInboxFilterMatches, type InboxFilter, type UnreadHostMatch } from "./conversation-unread.js";
import type { SidebarSlice } from "./ConversationList.js";
import { t } from "./i18n.js";

/** 最近 (#744): every conversation of the listed Hosts in one list, newest
 * activity first. No folders, no Host sections and no pinned block; with
 * several Hosts each row names its Host under the time. The filters
 * (未读 / 待处理 / 工作中) and the search box still narrow it. */
export function RecentSidebar({ hosts, showDisconnectedBots = false, inboxFilter, retainedOpen, render }: {
  hosts: InboxHost[];
  showDisconnectedBots?: boolean;
  inboxFilter?: InboxFilter;
  retainedOpen?: { hostId: string; conversationId: string };
  render: (hostId: string, slice: SidebarSlice) => ReactNode;
}) {
  const matchByHost = new Map<string, UnreadHostMatch>();
  const listed = hosts.map(host => {
    const match = inboxFilter
      ? filterUnreadHostItems(host.conversations, host.activity, host.globalPins, retainedOpen?.hostId === host.id ? retainedOpen.conversationId : undefined, inboxFilter)
      : undefined;
    if (match) matchByHost.set(host.id, match);
    return { ...host, conversations: navigationItems(match ? { ...host, conversations: match.conversations } : host, showDisconnectedBots).conversations };
  });
  const rows = buildConversationRows(listed)
    .filter(row => {
      const match = matchByHost.get(row.hostId);
      return !match || match.matchingIds.has(row.conversation.id) || match.groupIds.has(row.conversation.id);
    })
    .sort((a, b) => b.sortAt - a.sortAt || a.key.localeCompare(b.key));
  const hostUnderTime = hosts.length > 1;
  const hidden = buildConversationRows(hosts).length > rows.length;
  const emptyText = inboxFilter
    ? emptyInboxFilterMessage(inboxFilter, hosts.some(host => hasHiddenInboxFilterMatches(inboxFilter, matchByHost.get(host.id), host.conversations, host.activity)))
    : hidden ? t("未连接的 Bot 已隐藏，勾选「显示未连接 Bot」即可查看。") : t("还没有对话");
  return <nav className="conversation-list conversation-inbox combined-sidebar recent-sidebar" aria-label={t("最近对话")}>
    {rows.map(row => <Fragment key={row.key}>{render(row.hostId, { kind: "conversation", id: row.conversation.id, inbox: row, hostUnderTime })}</Fragment>)}
    {!rows.length && <p className="empty-sidebar">{emptyText}</p>}
  </nav>;
}
