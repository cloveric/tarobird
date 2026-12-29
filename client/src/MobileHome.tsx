import { AssistantTitleMark } from './assistant-brand.js';
import { pairingState, pairingStateLabel } from './pairing-state.js';
import { AgentAvatar } from "./AgentAvatar.js";
import { isDispatcher, useTicketConversationsVisible } from "./dispatcher.js";
import { pendingPinId, restorePinFocus } from "./conversation-pin-focus.js";
import { groupMobileBotRows } from './mobile-bot-groups.js';
import { MobileInboxRows } from "./MobileInboxRows.js";
import { GlobalPinSection } from "./GlobalPinSection.js";
import { ConversationBulkProvider, ConversationBulkToolbar, ConversationBulkActions, ConversationBulkCheck, useConversationBulk } from './ConversationBulkSelection.js';
import { useSceneMotion } from "./use-scene-motion.js";
import { DraftPreviewText, useDraftPreviewText } from "./DraftPreview.js";
import { FolderSections, UnfiledRenameProvider } from "./ConversationFolders.js";
import { resolveCrossHostFolderOrder, visibleCrossHostFolders } from "./cross-host-folder-order.js";
import { buildCrossHostFolderSources, buildHostArchivedOnlyFolders, buildHostFolderRowCounts, useCrossHostFolderOrder, useHostFolderUpdates } from "./use-cross-host-folder-order.js";
import { formatModelDisplayName } from "./workspace-visuals.js";
import { mergeAgentSignals, useTicketSignal } from "./dispatcher-signal.js";
import { emptyInboxFilterMessage } from "./SidebarLayoutSwitch.js";
import { isWorkingConversation } from './conversation-unread.js';
import { botAgentSignal, buildConversationRows as buildMobileRows, buildRecentRows, folderSectionHosts, navigationItems, retainsOfflineNavigation, unreadFor, formatRowTime, type InboxHost as MobileHost, type InboxRow as MobileConversationRow } from './conversation-inbox.js';
export { buildConversationRows as buildMobileRows, unreadFor, formatRowTime, type InboxHost as MobileHost, type InboxRow as MobileConversationRow } from './conversation-inbox.js';
import { MobileListOptions } from "./MobileListOptions.js";
import { HostPlatformIcon, HostSourceBadge } from "./HostSourceBadge.js";
import { BotName } from "./BotName.js";
import {
  createContext, lazy, Suspense,
  memo,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
  type RefObject,
  useId,
} from 'react';
import { Bot as BotViewIcon, MessageSquare, BarChart3, CalendarClock, Archive as ArchiveIcon, ArrowLeft, ChevronDown, Cpu, Globe, History, LayoutGrid, Settings, Bell, ShieldCheck, WifiOff, RefreshCw, Puzzle, Check, ListChecks } from 'lucide-react';
import type { Conversation } from '../../src/client-protocol/index.js';
import { Avatar, AvatarProvider, ConversationAvatar } from './Avatar.js';
import { BotReferences, ReferencePreview } from './BotReferences.js';
import { OverviewPhone, type OverviewSelection } from './ConversationOverview.js';
import type { Bot, HubConnection } from './connection.js';
import { useAnyHostResourcesAvailable } from './ResourcesPanel.js';
import { t, useLocale } from './i18n.js';
import { routeDiagnosisMessage } from './route-diagnostics.js';
import { useLocalDay } from './local-day.js';
import { useBackAction } from './back-navigation.js';
import { useConversationHold } from './useConversationHold.js';
import { MobileFilterSwipeViewport } from './MobileFilterSwipeViewport.js';
import { MOBILE_INBOX_FILTERS, type MobileInboxFilter } from './mobile-filter-swipe.js';
import type { BotScope, MobileInboxState, MobileInboxStore } from './mobile-inbox-store.js';
import { MobileConversationActions } from './MobileConversationActions.js';
import { mobileListAvatarSizes, type LayoutDensity } from './layout-density.js';
import { DEVICE_PLUGIN_SCOPE, getPluginRegistry } from './plugin-registry.js';
import { nativePlatform } from './native.js';
import { officialApns } from './official-push.js';
import { MobileTeamworkList, useMobileTeamworks, type MobileTeamworkListProps } from './teamwork/MobileTeamworkList.js';
import { TeamworkFlowGlyph } from './teamwork/TeamworkEntryIcon.js';
import { MobileRailPins, type RailPin } from './MobileRailPins.js';
import { useDesktopConversationShortcuts } from './desktop-conversation-shortcuts.js';
import { MobileNavRail, MobileRailToggle, type MobileNavBadge, type MobilePlace } from './MobileNavRail.js';
import { normalizeRailKept, type RailPlace } from './mobile-rail-kept.js';
import './sidebar-layout.css';

import { GithubIcon } from './GithubIcon.js';
const MobileProjects = lazy(() => import('./MobileProjects.js'));
const ListAvatarSize = createContext(48);

// Phone inbox, shown alongside the conversation in an expanded landscape window.

export type MobileTab = 'messages' | 'bots' | 'teamwork' | 'me';
export type MobileFilter = MobileInboxFilter;
type InboxView = 'projects' | 'chats' | 'byBot' | 'recent' | 'overview';
type MobileScrollKey = 'project' | MobileTab | Exclude<InboxView, 'chats'>;
export type MobileScrollPositions = Record<MobileScrollKey, number> & { messageListConditions?: string };
export type MobileCreateKind = 'bot' | 'group' | 'direct' | 'schedule' | 'temporary';
export type MobileOpenTarget = 'settings' | 'devices' | 'notifications' | 'files' | 'capabilities' | 'operations' | 'usage' | 'resources' | 'schedules' | 'hosts' | 'archives' | 'plugins';
type Locale = ReturnType<typeof useLocale>;

export type MobileHomeProps = {
  density?: LayoutDensity;
  groupByHost?: boolean;
  showDisconnectedBots?: boolean;
  changeShowDisconnectedBots?: (value: boolean) => void;
  changeGroupByHost?: (value: boolean) => void;
  notice?: ReactNode;
  hosts: MobileHost[];
  /** Total registered non-blocked hosts (keeps combined cross-host mode stable while another host transitions). */
  registeredHostCount?: number;
  /** Session Host filter ID for the Messages tab ("" = all hosts). */
  hostFilter?: string;
  openScreen?: (hostId?: string) => void;
  /** Non-blocked Host choices offered in the Messages header Host switcher. */
  hostFilterOptions?: Array<{ id: string; name: string }>;
  /** Changes the Messages tab Host filter ("" = all hosts). */
  changeHostFilter?: (hostId: string) => void;
  activeHostId: string;
  activeConversation?: OverviewSelection;
  tab: MobileTab;
  setTab: (value: MobileTab) => void;
  /** The icon rail is open unless this device collapsed it; collapsed, a bottom bar takes over. */
  railCollapsed?: boolean;
  changeRailCollapsed?: (value: boolean) => void;
  /** The open rail shows only the pages this device keeps. */
  railReduced?: boolean;
  railKept?: readonly RailPlace[];
  changeRailReduced?: (value: boolean) => void;
  expanded?: {
    collapsed: boolean;
    railVisible: boolean;
    openList: () => void;
    adhd?: { open: () => void; disabled?: boolean; reason?: string };
  };
  teamwork?: MobileTeamworkListProps;
  archived?: (hostId: string, ids: string[]) => void;
  select: (hostId: string, conversationId: string, messageId?: string) => void;
  newChat: (hostId: string, botId: string) => void;
  settingsBot: (hostId: string, botId: string) => void;
  temporaryTasksAvailable?: boolean;
  create: (kind: MobileCreateKind, options?: { ignoreFilter?: boolean; hostId?: string }) => void;
  selectHost: (hostId: string) => void;
  open: (kind: MobileOpenTarget) => void;
  usageOverviewAvailable?: boolean;
  openPluginContribution?: (pluginId: string, contributionId: string, kind: "workbench-item" | "side-panel", title: string) => void;
  searchHistory: (query: string, hostId?: string) => void;
  inboxStore: MobileInboxStore;
  scrollPositions?: RefObject<MobileScrollPositions>;
  visible?: boolean;
};

export type HostTone = 'ok' | 'pending' | 'bad' | 'unknown';

export function isHostConnected(status: string): boolean {
  return status === 'online';
}

export function hostStatus(status: string): { label: string; tone: HostTone } {
  switch (status) {
    case 'online':
      return { label: t('已连接'), tone: 'ok' };
    case 'connecting':
    case 'reconnecting':
      return { label: t('连接中'), tone: 'pending' };
    case 'offline':
    case 'revoked':
    case 'disconnected':
    case 'closed':
      return { label: t('未连接'), tone: 'bad' };
    case 'error':
    case 'failed':
      return { label: t('连接异常'), tone: 'bad' };
    default:
      return { label: status, tone: 'unknown' };
  }
}

export function matchesRow(row: MobileConversationRow, needle: string): boolean {
  if (!needle) return true;
  return [row.conversation.title, row.parentTitle ?? "", ...row.botNames, ...row.topicTitles]
    .some((value) => value.toLocaleLowerCase().includes(needle));
}

function passesFilter(row: MobileConversationRow, filter: MobileFilter): boolean {
  if (filter === 'unread') return row.unread > 0;
  if (filter === 'attention') return row.attention.length > 0;
  return true;
}

function matchingBots(hosts: MobileHost[], needle: string, showDisconnectedBots: boolean): Array<{ host: MobileHost; bot: Bot }> {
  return hosts.flatMap((host) => navigationItems(host, showDisconnectedBots).bots
    .filter((bot) => bot.name.toLocaleLowerCase().includes(needle))
    .map((bot) => ({ host, bot })));
}

// Both identifiers are required: different hosts can use the same Bot ID.
function botScopeKey(hostId: string, botId: string): string {
  return JSON.stringify([hostId, botId]);
}

function badgeText(count: number): string {
  return count > 99 ? '99+' : String(count);
}

function titleOf(conversation: Conversation): string {
  return conversation.title.trim() || t('未命名会话');
}

const ignoreInboxUpdates = () => () => {};

// Keep local search/menu state while the chat covers the inbox, but do not
// reconcile every conversation for each composer keystroke or stream update.
// The visible transition always renders with the latest host data and callbacks.
export const MobileHome = memo(function MobileHome(props: MobileHomeProps) {
  const visible = props.visible !== false;
  const { getSnapshot, subscribe } = props.inboxStore;
  const inbox = useSyncExternalStore(visible || props.expanded?.railVisible ? subscribe : ignoreInboxUpdates, getSnapshot);
  const hostFilterOptions = (props.hostFilterOptions?.length ?? 0) > 1 ? props.hostFilterOptions! : [];
  const activeHostFilter = props.hostFilter && hostFilterOptions.some(option => option.id === props.hostFilter) ? props.hostFilter : '';
  const { botScope } = inbox;
  const bulkHosts = botScope
    ? props.hosts.filter(host => host.id === botScope.hostId)
    : activeHostFilter
      ? props.hosts.filter(host => host.id === activeHostFilter)
      : props.hosts;
  return <ConversationBulkProvider hosts={bulkHosts} visible={visible && props.tab === 'messages' && !inbox.overview && !inbox.projects} scopeKey={`${props.tab}:${activeHostFilter}:${botScope?.hostId ?? ''}:${botScope?.botId ?? ''}:${!!inbox.recent}:${!!inbox.byBot}`} archived={(host, ids) => props.archived?.(host.id, ids)}><MobileHomeContent {...props} inbox={inbox}/></ConversationBulkProvider>;
}, (previous, next) => !previous.expanded && !next.expanded && previous.visible === false && next.visible === false);

const MobileHomeContent = memo(function MobileHome(props: MobileHomeProps & { inbox: MobileInboxState }) {
  const { hosts, registeredHostCount, activeHostId, tab, setTab, create, changeHostFilter, inbox, inboxStore } = props;
  const totalHosts = Math.max(hosts.length, registeredHostCount ?? 0);
  const hostFilterOptions = (props.hostFilterOptions?.length ?? 0) > 1 ? props.hostFilterOptions! : [];
  const activeHostFilter = props.hostFilter && hostFilterOptions.some(option => option.id === props.hostFilter) ? props.hostFilter : '';
  const selectedFilterOption = activeHostFilter ? hostFilterOptions.find(option => option.id === activeHostFilter) : undefined;
  const selectedFilterHost = activeHostFilter ? hosts.find(host => host.id === activeHostFilter) : undefined;
  const messageHosts = activeHostFilter ? (selectedFilterHost ? [selectedFilterHost] : []) : hosts;
  const locale = useLocale();
  const { filter, botScope } = inbox;
  const preferByBot = inbox.byBot ?? !!props.expanded;
  const projectHosts = hosts.flatMap(host => {
    const publicKey = host.connection.identity.hubPublicKey;
    return publicKey && host.connection.state.user?.role === 'owner' && !host.viewingHistory ? [{ ...host, publicKey }] : [];
  });
  const offerProjects = projectHosts.length > 0;
  const projectView = tab === 'messages' && offerProjects ? inbox.projects : undefined;
  const overview = tab === 'messages' && !!inbox.overview;
  const recent = tab === 'messages' && !overview && !!inbox.recent;
  const byBot = tab === 'messages' && !overview && !recent && !projectView && !botScope && preferByBot;
  const browseConversations = tab === 'messages' || tab === 'bots';
  const scrollKey: MobileScrollKey = projectView ? projectView.id ? 'project' : 'projects' : overview ? 'overview' : recent ? 'recent' : byBot ? 'byBot' : tab;
  const messageListConditions = JSON.stringify([inbox.query, filter, activeHostFilter]);
  const query = tab === 'bots' ? inbox.botQuery ?? '' : inbox.query;
  const localScroll = useRef<MobileScrollPositions>({ messages: 0, bots: 0, teamwork: 0, me: 0, overview: 0, recent: 0, byBot: 0, projects: 0, project: 0 });
  const positions = props.scrollPositions ?? localScroll;
  const body = useRef<HTMLDivElement>(null);
  const restoringScroll = useRef(false);
  const visible = props.visible ?? true;
  const workflows = useMobileTeamworks(props.teamwork?.sources, visible, tab === 'teamwork');
  useSceneMotion(body, scrollKey, visible, 0);
  const bulk = useConversationBulk();
  const actionTrigger = useRef<HTMLElement | null>(null);
  const [actionTarget, setActionTarget] = useState<{ hostId: string; conversationId: string }>();
  const actionHost = hosts.find(host => host.id === actionTarget?.hostId);
  useLayoutEffect(() => {
    if (actionTarget || !visible || tab !== "messages") return;
    for (const host of hosts) {
      const owner = host.connection.identity.hubPublicKey ? JSON.stringify([host.connection.identity.hubPublicKey, host.connection.identity.publicKey]) : undefined;
      restorePinFocus(owner, host.pins, host.globalPins ?? [], (id, scopes) => {
        const chat = host.conversations.find(chat => chat.id === id);
        if (byBot && chat?.type === 'direct') {
          return scopes.find(node => node.dataset.botId === chat.botIds[0])?.querySelector<HTMLElement>('.mh-bot-toggle') ?? undefined;
        }
        const folder = host.connection.state.conversationFolders?.assignments.find(item => item.conversationId === (chat?.parentId ?? id))?.folderId ?? "";
        return scopes.flatMap(node => [...node.querySelectorAll<HTMLElement>(".folder-heading")])
          .find(node => node.dataset.renameFolderId === folder && node.getClientRects().length);
      });
    }
  }, [hosts, actionTarget, visible, tab, byBot]);

  const railOpen = !!props.expanded || !props.railCollapsed;
  const railVisible = props.expanded?.railVisible ?? (visible && railOpen);
  // The same pins as in the desktop rail, which stay on this device.
  const railShortcuts = useDesktopConversationShortcuts(railVisible, hosts.map(host => ({ ...host, open: (id: string) => props.select(host.id, id) })));
  const railPins = railShortcuts.shortcuts.filter((item): item is RailPin => item.kind === 'conversation');
  const railPinList = useRef<HTMLUListElement>(null);
  const actionPinned = railOpen && actionHost && actionTarget ? railShortcuts.pinState(actionHost.connection, actionTarget.conversationId) : undefined;
  const openActions = (row: HTMLElement) => {
    if (bulk?.active) return;
    const hostId = row.dataset.hostId, conversationId = row.dataset.conversationId;
    if (!hostId || !conversationId) return;
    actionTrigger.current = row;
    setActionTarget({ hostId, conversationId });
  };
  useConversationHold(body, `${tab}\0${scrollKey}\0${query}\0${filter}\0${botScope?.hostId}\0${botScope?.botId}\0${activeHostFilter}\0${props.groupByHost}\0${props.showDisconnectedBots}`, visible && tab === 'messages' && !overview && !bulk?.active, openActions);
  useConversationHold(railPinList, scrollKey, railVisible && railPins.length > 0 && !bulk?.active, openActions, '.mh-rail-pin');
  useEffect(() => { setActionTarget(undefined); }, [visible, railVisible, scrollKey, query, filter, botScope?.hostId, botScope?.botId, activeHostFilter, props.groupByHost, props.showDisconnectedBots]);
  useEffect(() => { if (actionTarget && !actionHost) setActionTarget(undefined); }, [actionTarget, actionHost]);
  const [searchTab, setSearchTab] = useState<MobileTab>();
  const searchTrigger = useRef<HTMLButtonElement>(null);
  const searchInput = useRef<HTMLInputElement>(null);
  const searching = browseConversations && !projectView && !overview && (searchTab === tab || !!query);
  const focusSearch = useRef(false);
  useLayoutEffect(() => { setSearchTab(undefined); }, [tab]);
  const setQuery = (query: string) => {
    setSearchTab(tab);
    if (tab === 'bots') positions.current.bots = 0;
    inboxStore.update(current => tab === 'bots' ? { ...current, botQuery: query } : { ...current, query });
  };
  const setFilter = (nextFilter: MobileFilter) => {
    if (nextFilter === inboxStore.getSnapshot().filter) {
      positions.current[scrollKey] = 0;
      if (body.current) body.current.scrollTop = 0;
      return;
    }
    inboxStore.update(current => ({ ...current, filter: nextFilter }));
  };
  const closeSearch = () => {
    setQuery(''); setSearchTab(undefined);
    searchTrigger.current?.focus({ preventScroll: true });
  };
  useLayoutEffect(() => {
    if (searching && focusSearch.current) { focusSearch.current = false; searchInput.current?.focus(); }
  }, [searching]);
  const setScope = (botScope?: BotScope) => { positions.current.messages = 0; inboxStore.update(current => ({ ...current, botScope })); };
  const view: InboxView = projectView ? 'projects' : overview ? 'overview' : recent ? 'recent' : byBot ? 'byBot' : 'chats';
  const changeView = (next: InboxView) => {
    if (next === 'overview' || next === 'projects') setSearchTab(undefined);
    if (next === 'projects') positions.current.projects = 0;
    // History and overview open over the current list. Back restores its mode.
    inboxStore.update(current => ({
      ...current, botScope: undefined, overview: next === 'overview', recent: next === 'recent',
      projects: next === 'projects' ? { query: '' } : undefined,
      byBot: next === 'chats' || next === 'byBot' ? next === 'byBot' : current.byBot,
    }));
  };
  const updateProject = (next: NonNullable<MobileInboxState['projects']>) => {
    if (projectView?.query !== next.query) positions.current.projects = 0;
    if (projectView?.id !== next.id || projectView?.section !== next.section) positions.current.project = 0;
    inboxStore.update(current => current.projects ? { ...current, projects: next } : current);
  };
  const returnToList = () => changeView(preferByBot ? 'byBot' : 'chats');
  // The open rail has one Bot page: conversations by Bot, with each Bot's state and settings.
  useLayoutEffect(() => {
    if (!visible || !railOpen || tab !== 'bots') return;
    inboxStore.update(current => ({ ...current, botScope: undefined, overview: false, recent: false, projects: undefined, byBot: true }));
    setTab('messages');
  }, [visible, railOpen, tab, inboxStore, setTab]);
  const browseBot = (hostId: string, botId: string) => {
    setSearchTab(undefined);
    positions.current.messages = 0;
    inboxStore.update(current => ({ ...current, overview: false, recent: false, projects: undefined, query: '', filter: 'all', botScope: { hostId, botId } }));
    setTab('messages');
  };
  useBackAction(body, () => {
    if (visible && bulk?.active) { bulk.cancel(); return; }
    if (visible && searching) { closeSearch(); return; }
    if (visible && projectView?.id) { updateProject({ query: projectView.query }); return; }
    if (visible && projectView?.query) { updateProject({ query: '' }); return; }
    if (visible && (overview || recent || projectView)) { returnToList(); return; }
    if (!visible || tab !== 'messages' || !botScope) return false;
    setScope(undefined);
  });
  useLayoutEffect(() => {
    const scrollport = body.current;
    if (!visible || !scrollport) return;
    const saved = positions.current;
    // The inbox views keep separate offsets for the same list conditions,
    // including when another Host workspace shows the inbox next.
    if (saved.messageListConditions !== messageListConditions) {
      saved.messageListConditions = messageListConditions;
      saved.messages = 0;
      saved.recent = 0;
      saved.byBot = 0;
    }
    const offset = saved[scrollKey];
    scrollport.scrollTop = offset;
    if (scrollport.scrollTop >= offset - 1) return;

    // A newly mounted windowed section starts with estimated spacer heights.
    // Let its layout measurement commit before retrying a clamped restoration.
    restoringScroll.current = true;
    const frame = requestAnimationFrame(() => {
      scrollport.scrollTop = offset;
      restoringScroll.current = false;
    });
    return () => {
      cancelAnimationFrame(frame);
      restoringScroll.current = false;
    };
  }, [visible, scrollKey, query, projectView?.section, projectView?.query, messageListConditions, botScope?.hostId, botScope?.botId, positions]);
  const showTickets = useTicketConversationsVisible();
  const rows = useMemo(() => buildMobileRows(hosts), [hosts, showTickets, locale]);
  const messageRows = useMemo(() => recent ? buildRecentRows(hosts) : rows, [recent, hosts, rows]);
  const buildWorkingRows = recent ? buildRecentRows : buildMobileRows;
  const workingRows = useMemo(() => buildWorkingRows(hosts, isWorkingConversation), [buildWorkingRows, hosts, showTickets, locale]);
  const botCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const row of rows) for (const id of row.conversation.botIds) {
      const key = botScopeKey(row.hostId, id);
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    return counts;
  }, [rows]);
  const scopeHost = hosts.find(host => host.id === botScope?.hostId);
  const scopeBot = scopeHost?.bots.find(bot => bot.id === botScope?.botId);
  const visibleKeys = new Set(hosts.flatMap(host => navigationItems(host, props.showDisconnectedBots).conversations.map(chat => botScopeKey(host.id, chat.id))));
  const inMessageScope = (row: MobileConversationRow) => botScope
    ? row.hostId === botScope.hostId && row.conversation.botIds.includes(botScope.botId)
    : !activeHostFilter || row.hostId === activeHostFilter;
  const isVisible = (row: MobileConversationRow) => visibleKeys.has(botScopeKey(row.hostId, row.conversation.id));
  const scopedAllRows = messageRows.filter(inMessageScope);
  const scopedRows = scopedAllRows.filter(isVisible);
  const scopedWorkingRows = workingRows.filter(row => inMessageScope(row) && isVisible(row));
  const activeHost = hosts.find((host) => host.id === activeHostId);
  const searchHost = !botScope && activeHostFilter ? selectedFilterHost : activeHost;
  const needle = query.trim().toLocaleLowerCase();
  const totalUnread = rows.reduce((sum, row) => sum + row.unread, 0);
  // Pins stay available outside the list. A bulk operation needs its row
  // in the current list, including the Host, search and filter scope.
  const allowBulk = visible && !!actionTarget && tab === 'messages' && !overview &&
    (filter === 'working' ? scopedWorkingRows : scopedRows).some(row =>
      row.hostId === actionTarget.hostId && row.conversation.id === actionTarget.conversationId &&
      matchesRow(row, needle) && passesFilter(row, filter));
  const scoped = tab === 'messages' && !overview && !!botScope;
  const filterUnread = scoped
    ? scopedRows.reduce((sum, row) => sum + row.unread, 0)
    : activeHostFilter
      ? scopedAllRows.reduce((sum, row) => sum + row.unread, 0)
      : totalUnread;
  const totalAttention = scopedRows.reduce((sum, row) => sum + row.attention.length, 0);
  const place: MobilePlace = tab !== 'messages' ? tab : scoped ? 'byBot' : view === 'chats' ? 'chats' : view;
  const placeNames: Record<MobilePlace, string> = {
    projects: t('按项目'), chats: t('按对话'), byBot: t('按 Bot'), recent: t('最近'), overview: t('全览'), bots: t('Bot'), teamwork: 'TeamWork', me: t('我的'),
  };
  const go = (next: MobilePlace) => {
    props.expanded?.openList();
    if (next === 'bots' || next === 'teamwork' || next === 'me') { setTab(next); return; }
    // 最近 is a switch: pressed again it returns to the list it opened over.
    if (next === 'recent' && place === 'recent') { returnToList(); return; }
    changeView(next);
    if (tab !== 'messages') setTab('messages');
  };
  // Collapsed, the top-left corner is itself a key: every way to list the
  // conversations, and the page that has no icon in the bottom bar.
  const workflowHint = props.teamwork && workflowBadge(workflows.counts);
  const keyPlaces = [
    // The compact Japanese synonym leaves a narrow phone room for the Host's name.
    { id: 'chats', name: locale === 'ja' ? t('对话') : placeNames.chats, icon: MessageSquare },
    { id: 'byBot', name: placeNames.byBot, icon: BotViewIcon },
    ...(offerProjects ? [{ id: 'projects', name: placeNames.projects, icon: GithubIcon } as const] : []),
    { id: 'recent', name: placeNames.recent, icon: History },
    ...(props.teamwork ? [{ id: 'teamwork', name: placeNames.teamwork, icon: TeamworkFlowGlyph, badge: workflowHint } as const] : []),
  ] as const;
  const keyPlace = place === 'projects' || place === 'chats' || place === 'byBot' || place === 'recent' || place === 'teamwork' ? place : undefined;
  const keyRest = inbox.byBot ? 'byBot' : 'chats';
  const scopeTitle = scopeBot ? t('{0} 的对话', scopeBot.name) : t('Bot 已不可用');
  const hostSwitch = tab !== 'me' && !scoped && hostFilterOptions.length > 1 && changeHostFilter;
  const filteredCreateHost = browseConversations && selectedFilterHost?.connection.state.status === 'online' ? selectedFilterHost : undefined;
  const singleCreateHost = totalHosts === 1 && activeHost?.connection.state.status === 'online' && activeHost.connection.state.user?.role === 'owner' ? activeHost.name : undefined;
  const noticeHost = scopeHost ?? (tab !== 'me' && activeHostFilter ? selectedFilterHost : undefined) ?? activeHost;
  const episode = noticeHost && !noticeHost.viewingHistory ? offlineEpisode(noticeHost.connection) : undefined;
  const noticeHidden = useSyncExternalStore(subscribeNoticeDismissals,
    () => !!noticeHost && episode !== undefined && dismissedNotices.get(noticeHost.connection)?.episode === episode,
    () => false);
  const pane: PaneProps = { ...props, railCollapsed: !railOpen, recent, byBot, collapsedBots: inbox.collapsedBots, rows: scopedRows, workingRows: scopedWorkingRows, hiddenConversations: scopedRows.length < scopedAllRows.length, activeHost, searchHost, needle, query, filter, locale, botScope, hostFilterName: selectedFilterOption?.name, clearHostFilter: activeHostFilter && changeHostFilter ? () => changeHostFilter('') : undefined, browseBot, botCounts, openActions };

  const hostMenu = (title = false) => <InboxMenu kind="host" title={title} value={activeHostFilter} label={t('筛选运行主机')}
    options={[{ id: '', name: t('全部主机') }, ...hostFilterOptions.map(option => ({
      ...option, platform: hosts.find(host => host.id === option.id)?.connection.state.hostPlatform,
    }))]} disabled={!!bulk?.active} visible={visible} onChange={changeHostFilter!}/>;
  // With the rail open 我的 has nothing left to say up here; its page starts with the profile.
  const header = (<>
      {railOpen && tab === 'me' ? <header className="mh-header" data-bare><h1 className="mh-sr-only">{placeNames.me}</h1></header> : <header className="mh-header">
        <ConversationBulkToolbar mobile/>
        <div className="mh-titlebar" data-scoped={scoped || undefined} data-inbox={!scoped || undefined}>
          {scoped && <button type="button" className="mh-icon-button" aria-label={t('显示全部 Bot 的对话')} onClick={() => setScope(undefined)}><ArrowLeft size={22}/></button>}
          <div className="mh-heading">
            {scoped ? <h1 className="mh-title" title={scopeTitle}>{scopeTitle}</h1>
              : railOpen ? <h1 className="mh-title mh-view-title" aria-label={placeNames[place]}>
                {hostSwitch ? hostMenu(true) : <span className="mh-host-name">{totalHosts === 1 ? activeHost?.name : undefined}</span>}
              </h1>
              : keyPlace ? <h1 className="mh-title mh-view-title" aria-label={placeNames[place]}>
                <InboxMenu kind="view" options={keyPlaces} value={keyPlace} label={t('切换视图')}
                  mark={keyPlace !== 'teamwork' && workflowHint?.kind !== 'completed' ? workflowHint : undefined}
                  disabled={!!bulk?.active} visible={visible} onChange={go}/>
              </h1>
              : <>
                <h1 className="mh-sr-only">{placeNames[place]}</h1>
                <button type="button" className="mh-key" onClick={() => go(keyRest)}>
                  <span className="mh-key-name">{keyPlaces.find(item => item.id === keyRest)!.name}</span>
                  {totalUnread > 0 && <><span className="mh-inline-unread" aria-hidden="true">{badgeText(totalUnread)}</span><span className="mh-sr-only">{t('{0} 条未读', String(totalUnread))}</span></>}
                </button>
              </>}
            {noticeHidden && browseConversations && noticeHost && <button type="button" className="mh-offline-dot" aria-label={t('「{0}」未连接，显示连接提示', noticeHost.name)} title={t('「{0}」未连接，显示连接提示', noticeHost.name)} onClick={() => setNoticeDismissal(noticeHost.connection)}><i aria-hidden="true"/></button>}
            {scoped && hosts.length > 1 && scopeHost && <span className="mh-scope-host">{scopeHost.name}</span>}
          </div>
          {!railOpen && hostSwitch && hostMenu()}
          <div className="mh-title-actions">
            {tab === 'bots' && props.changeShowDisconnectedBots && <MobileListOptions
              botsOnly hosts={hosts} visible={visible} disabled={false} groupByHost
              showDisconnectedBots={props.showDisconnectedBots ?? false} changeShowDisconnectedBots={props.changeShowDisconnectedBots}
            />}
            {browseConversations && !projectView && !overview && <button ref={searchTrigger} type="button" className="mh-icon-button" aria-label={searching ? t('关闭搜索') : t('搜索会话或 Bot')} aria-expanded={searching} onClick={() => {
              if (searching) closeSearch();
              else { focusSearch.current = true; setSearchTab(tab); }
            }}>{searching ? <CloseIcon size={22}/> : <SearchIcon size={22}/>}</button>}
            {tab === 'messages' && !overview && scopeHost && scopeBot ? (
              <button type="button" className="mh-icon-button" aria-label={t('与 {0} 新建对话', scopeBot.name)} onClick={() => props.newChat(scopeHost.id, scopeBot.id)}><PlusIcon size={22}/></button>
            ) : browseConversations && !projectView && (
              <CreateMenu
                temporaryTasksAvailable={props.temporaryTasksAvailable}
                hostName={singleCreateHost}
                targets={filteredCreateHost && {
                  direct: filteredCreateHost.name,
                  group: filteredCreateHost.name,
                  schedule: filteredCreateHost.connection.state.user?.role === 'owner' ? filteredCreateHost.name : undefined,
                }}
                disabled={hosts.length === 0}
                onCreate={(kind) => create(kind)}
              />
            )}
          </div>
        </div>
        {searching && <SearchField key={tab} inputRef={searchInput} value={query} onChange={setQuery} close={closeSearch} scoped={tab === 'messages' && !!botScope} />}
        {tab === 'messages' && !projectView && !overview && <div className="mh-filter-toolbar"><FilterBar value={filter} onChange={setFilter} unread={filterUnread} attention={totalAttention} working={scopedWorkingRows.length}/><MobileListOptions
          hosts={hosts} registeredHostCount={totalHosts} activeHostId={activeHostId} scopedHostId={botScope?.hostId ?? (activeHostFilter || undefined)} visible={visible} disabled={!!bulk?.active}
          groupByHost={props.groupByHost ?? false} changeGroupByHost={props.changeGroupByHost}
          showDisconnectedBots={props.showDisconnectedBots ?? false} changeShowDisconnectedBots={props.changeShowDisconnectedBots}
          adhd={props.expanded?.adhd}
        /></div>}
      </header>}
      {props.notice}
      {browseConversations && !noticeHidden && noticeHost && episode !== undefined && <HomeConnectionNotice key={noticeHost.id + ':' + episode} host={noticeHost} manage={() => props.open('hosts')} dismiss={() => setNoticeDismissal(noticeHost.connection, episode)}/>}
  </>);
  return (
    <ListAvatarSize.Provider value={mobileListAvatarSizes[props.density ?? 'standard']}><div className="mobile-home" data-tab={tab} data-overview={overview || undefined} data-recent={recent || undefined} data-bulk={bulk?.active || undefined} data-rail={props.expanded ? 'right' : railOpen ? 'open' : 'collapsed'} data-duo-collapsed={props.expanded?.collapsed || undefined}>
      {(props.expanded ? railVisible : railOpen) && <MobileNavRail projects={offerProjects} place={place} go={go} disabled={!!bulk?.active} unread={totalUnread > 0 ? { content: badgeText(totalUnread), label: t('{0} 条未读', String(totalUnread)) } : undefined} teamwork={props.teamwork && { badge: workflowHint }}
        reduce={props.expanded || !props.changeRailReduced ? undefined : { on: !!props.railReduced, kept: normalizeRailKept(props.railKept), change: props.changeRailReduced }}
        screen={props.openScreen && (() => props.openScreen?.(scoped ? botScope.hostId : tab === 'me' ? undefined : activeHostFilter || undefined))}
        pins={railPins.length > 0 && <MobileRailPins pins={railPins} list={railPinList} showHostName={totalHosts > 1} disabled={!!bulk?.active} openActions={openActions}/>}/>}
      {!props.expanded && props.changeRailCollapsed && !bulk?.active && <MobileRailToggle collapsed={!railOpen} aside={!props.railReduced} change={props.changeRailCollapsed}/>}
      {tab !== 'me' && header}
      <div className="mh-body" key={scrollKey} ref={body} onScroll={(event) => { if (visible && !restoringScroll.current) positions.current[scrollKey] = event.currentTarget.scrollTop; }}>
        {tab === 'messages' && (projectView
          ? visible && <Suspense fallback={null}><MobileProjects hosts={projectHosts} filter={activeHostFilter} state={projectView} change={updateProject}
              select={props.select} workflows={workflows.rows} openWorkflow={props.teamwork?.open}/></Suspense>
          : overview
          ? <OverviewPhone hosts={messageHosts} showDisconnectedBots={props.showDisconnectedBots ?? false} current={props.activeConversation} open={(hostId, conversationId) => props.select(hostId, conversationId)} />
          : <MobileFilterSwipeViewport
            filter={filter}
            visible={visible}
            disabled={!!actionTarget}
            resetKey={`${byBot}\0${searching}\0${query}\0${!!bulk?.active}\0${botScope?.hostId}\0${botScope?.botId}\0${activeHostFilter}\0${props.groupByHost}\0${props.showDisconnectedBots}`}
            bodyRef={body}
            onSelectFilter={setFilter}
            renderPane={(paneFilter, active) => (
              <UnfiledRenameProvider hosts={botScope ? hosts : messageHosts} visible={visible && active} scope={`${paneFilter}:${scrollKey}:${activeHostFilter}:${props.groupByHost}`}>
                <MessagesPane {...pane} hosts={botScope ? hosts : messageHosts} registeredHostCount={!botScope && activeHostFilter ? 1 : totalHosts} filter={paneFilter} visible={visible && active} preview={!active} />
              </UnfiledRenameProvider>
            )}
          />
        )}
        {tab === 'bots' && <BotsPane {...pane} hosts={messageHosts} />}
        {tab === 'teamwork' && props.teamwork && <MobileTeamworkList data={workflows} hostId={activeHostFilter || undefined} open={props.teamwork.open}/>}
        {tab === 'me' && <>{header}<MePane {...pane} /></>}
      </div>
      {bulk?.active ? <ConversationBulkActions/> : !railOpen && <TabBar place={place} go={go}/>}
      {(visible || railVisible) && actionTarget && actionHost && <MobileConversationActions key={`${actionTarget.hostId}\0${actionTarget.conversationId}`} host={actionHost} conversationId={actionTarget.conversationId} returnFocus={actionTrigger}
        allowBulk={allowBulk}
        rail={actionPinned === undefined ? undefined : { pinned: actionPinned, change: pinned => railShortcuts.setPinned(actionHost.connection, actionTarget.conversationId, pinned) }} close={() => setActionTarget(undefined)}/>}
    </div></ListAvatarSize.Provider>
  );
}, (previous, next) => !previous.expanded && !next.expanded && previous.visible === false && next.visible === false);

/** The desktop connection pill is hidden on phones. Keep recovery visible even
 * when filtering disconnected Bots leaves a nonempty list of groups.
 * One line (owner, 2026-11-29): the title, retry and close; tapping the line shows why. */
function isStaleBlockedConnection(connection: HubConnection): boolean {
  return connection.isReadOnly
    || connection.isClosed
    || connection.isAuthRejected
    || connection.state.routeDiagnosis?.code === 'identity-mismatch';
}

function offlineEpisode(connection: HubConnection): string | undefined {
  if (connection.state.status === 'online') return undefined;
  return `${connection.sessionEpoch}:${isStaleBlockedConnection(connection) ? 'blocked' : 'retrying'}`;
}

// Each Host workspace renders its own phone home. A dismissal follows the
// connection across those views and expires even while another Host is shown.
const dismissedNotices = new WeakMap<HubConnection, { episode: string; unsubscribe: () => void }>();
const noticeListeners = new Set<() => void>();
function subscribeNoticeDismissals(listener: () => void) {
  noticeListeners.add(listener);
  return () => { noticeListeners.delete(listener); };
}
function setNoticeDismissal(connection: HubConnection, episode?: string) {
  const previous = dismissedNotices.get(connection);
  if (previous?.episode === episode) return;
  previous?.unsubscribe();
  if (episode === undefined) {
    dismissedNotices.delete(connection);
  } else {
    const unsubscribe = connection.subscribe(() => {
      if (offlineEpisode(connection) !== episode) setNoticeDismissal(connection);
    });
    dismissedNotices.set(connection, { episode, unsubscribe });
  }
  for (const listener of noticeListeners) listener();
}

function HomeConnectionNotice({ host, manage, dismiss }: { host?: MobileHost; manage: () => void; dismiss: () => void }) {
  useLocale();
  const [open, setOpen] = useState(false);
  const detailId = useId();
  if (!host || host.viewingHistory || host.connection.state.status === 'online') return null;
  const connection = host.connection, blocked = isStaleBlockedConnection(connection);
  const diagnosisMessage = routeDiagnosisMessage(connection.state.routeDiagnosis, host.name);
  const reason = blocked
    ? (connection.state.routeDiagnosis?.actionRequired ? diagnosisMessage : connection.state.error)
    : diagnosisMessage ?? (connection.state.error && connection.state.error !== t('暂时无法连接「{0}」，正在自动重试。', host.name) ? connection.state.error : undefined);
  return <section className={`mh-connection-notice${open ? ' is-open' : ''}`} role="status" aria-label={t('主机连接状态')}>
    <button type="button" className="mh-connection-summary" aria-expanded={open} aria-controls={detailId} title={open ? t('收起连接详情') : t('查看连接详情')} onClick={() => setOpen(value => !value)}>
      <WifiOff size={17} aria-hidden="true"/><strong>{blocked ? t('未连接到「{0}」', host.name) : t('正在连接「{0}」…', host.name)}</strong>
    </button>
    {blocked ? <button type="button" className="mh-connection-action" onClick={manage}>{t('设备与网络')}</button> : <button type="button" className="mh-connection-action" aria-label={t('重试连接')} disabled={connection.state.status === 'connecting'} onClick={() => connection.resume(true)}><RefreshCw size={15} aria-hidden="true"/>{t('重试')}</button>}
    <button type="button" className="mh-connection-close" aria-label={t('关闭连接提示')} title={t('关闭连接提示')} onClick={dismiss}><CloseIcon size={16}/></button>
    <div id={detailId} className="mh-connection-detail" hidden={!open}><p>{blocked ? t('连接暂不可用，已缓存的记录仍保留。') : retainsOfflineNavigation(connection) ? t('正在自动重连，断线 5 分钟内保留对话列表。') : t('正在自动重连，对话记录仍保留。')}</p>{reason && <p className="mh-connection-reason">{reason}</p>}</div>
  </section>;
}

/** A host that can take its first Bot from this device. `bots` is the whole
 * directory, so Bots that are only hidden as disconnected do not count as none. */
const canCreateFirstBot = (host: MobileHost) => !host.bots.length && !host.viewingHistory
  && host.connection.state.status === 'online' && host.connection.state.user?.role === 'owner';

type PaneProps = MobileHomeProps & {
  byBot: boolean;
  collapsedBots?: ReadonlySet<string>;
  recent?: boolean;
  rows: MobileConversationRow[];
  workingRows: MobileConversationRow[];
  hiddenConversations: boolean;
  activeHost: MobileHost | undefined;
  searchHost: MobileHost | undefined;
  needle: string;
  query: string;
  filter: MobileFilter;
  locale: Locale;
  botScope?: BotScope;
  hostFilterName?: string;
  clearHostFilter?: () => void;
  botCounts: Map<string, number>;
  browseBot: (hostId: string, botId: string) => void;
  openActions: (row: HTMLElement) => void;
  preview?: boolean;
};

function MessagesPane({
  hosts, registeredHostCount, expanded, activeConversation, railCollapsed, recent = false, byBot, collapsedBots, inboxStore, rows, workingRows, hiddenConversations, searchHost, needle, query, filter, locale, select, newChat, settingsBot, create, open, searchHistory, botScope, hostFilterName, clearHostFilter, botCounts, browseBot, openActions, groupByHost = false, showDisconnectedBots = false, visible: paneVisible = true, preview = false,
}: PaneProps) {
  useHostFolderUpdates(hosts);
  const crossHostOrder = useCrossHostFolderOrder();
  if (hosts.length === 0) {
    if (hostFilterName && clearHostFilter) {
      return <EmptyState text={t('正在连接「{0}」…', hostFilterName)} action={{ label: t('全部主机'), onClick: clearHostFilter }} preview={preview} />;
    }
    return <EmptyState text={t('还没有可用的主机')} action={{ label: t('设备与网络'), onClick: () => open('hosts') }} preview={preview} />;
  }
  const multiHost = Math.max(hosts.length, registeredHostCount ?? 0) > 1;
  const grouped = multiHost && groupByHost && !botScope;
  const connectedBotAvailable = hosts.some(host => (!botScope || host.id === botScope.hostId)
    && host.connection.state.status === 'online' && host.bots.some(bot => bot.online && (!botScope || bot.id === botScope.botId)));
  const hostById = new Map(hosts.map((host) => [host.id, host] as const));
  const visible = (filter === 'working' ? workingRows : rows).filter((row) => matchesRow(row, needle) && passesFilter(row, filter));
  const globalRows = visible.filter(row => row.globallyPinned);
  const ordinary = visible.filter(row => !row.globallyPinned);
  const bots = !botScope && needle && filter === 'all' ? matchingBots(hosts, needle, showDisconnectedBots) : [];
  const scopeAvailable = !botScope || hosts.some(host => host.id === botScope.hostId && host.bots.some(bot => bot.id === botScope.botId));
  const scopedHosts = hosts.filter(host => !botScope || host.id === botScope.hostId);
  const folderHosts = folderSectionHosts(scopedHosts, rows);
  const folderHostIds = new Set(folderHosts.map(host => host.id));
  const sectionHosts = grouped ? scopedHosts : folderHosts;
  const filtered = !!needle || filter !== 'all' || !!botScope;
  const archivedOnlyByHost = buildHostArchivedOnlyFolders(sectionHosts);
  const combinedMultiHostFolders = !byBot && multiHost && !grouped && !botScope && folderHosts.length > 0;
  const allFolderSources = combinedMultiHostFolders ? buildCrossHostFolderSources(scopedHosts) : [];
  const crossHostFolders = combinedMultiHostFolders
    ? visibleCrossHostFolders(
      resolveCrossHostFolderOrder(buildCrossHostFolderSources(folderHosts), crossHostOrder),
      buildHostFolderRowCounts(folderHosts, ordinary),
      filtered,
      archivedOnlyByHost,
    )
    : [];
  const crossHostVisibleKeys = crossHostFolders.map(item => item.key);
  const crossHostHasPinned = crossHostFolders.some(item => item.pinned);
  const hasVisibleRows = (host: MobileHost) => ordinary.some(row => row.hostId === host.id)
    || !filtered && host.connection.state.conversationFolders?.folders.some(folder => !archivedOnlyByHost.get(host.id)?.has(folder.id));
  const renderRow = (row: MobileConversationRow, showHost: boolean, nested = false) => {
    const host = hostById.get(row.hostId); if (!host) return null;
    const dispatcherBotIds = row.conversation.botIds.filter(id => isDispatcher(host.bots.find(bot => bot.id === id)));
    const current = !!expanded && activeConversation?.hostId === row.hostId && activeConversation.conversationId === row.conversation.id;
    return <AvatarProvider connection={host.connection} conversations={host.conversations} directory={host.bots}><BotReferences bots={host.bots}><ConversationRow nested={nested} row={row} connection={host.connection} conversations={host.conversations} dispatcher={row.conversation.type === 'direct' && !row.conversation.parentId && dispatcherBotIds.length > 0} dispatcherBotIds={dispatcherBotIds} multiHost={showHost} locale={locale} attentionOnly={filter === 'attention'} recent={recent} current={current} preview={preview} onSelect={select} onActions={openActions}/></BotReferences></AvatarProvider>;
  };
  const pinTargets = new Map<string, string>();
  if (!preview) for (const host of hosts) {
    const { hubPublicKey, publicKey } = host.connection.identity;
    const id = hubPublicKey && pendingPinId(JSON.stringify([hubPublicKey, publicKey]));
    if (id) pinTargets.set(host.id, id);
  }
  const renderRows = (items: MobileConversationRow[], show: (row: MobileConversationRow) => ReactNode, list = false) => (
    <MobileInboxRows rows={items} renderRow={show} list={list} pinTargets={pinTargets}/>
  );
  const renderFolders = (host: MobileHost, showHostBadge: boolean) => <FolderSections renderRows={renderRows} connection={host.connection} hostId={host.id} conversations={host.conversations} hostName={host.name} showHostBadge={showHostBadge} visible={paneVisible} holdActions={!preview} rows={ordinary.filter(row => row.hostId === host.id)} filtered={!!needle || filter !== 'all' || !!botScope} renderRow={row => renderRow(row, false)}/>;
  const renderList = (items: MobileConversationRow[], showHost: boolean) => renderRows(items, row => renderRow(row, showHost), true);
  // With the rail open this list is also where Bots are looked after, so one
  // without a conversation belongs in it. Searches and filters show matches only.
  const everyBot = byBot && !railCollapsed && !filtered ? (host: MobileHost) => navigationItems(host, showDisconnectedBots).bots : undefined;
  const botsListed = !!everyBot && scopedHosts.some(host => everyBot(host).length > 0);
  const renderBotList = (sources: MobileHost[], items: MobileConversationRow[], showHost: boolean) => {
    const { groups, standalone } = groupMobileBotRows(sources, items, everyBot);
    return <>
      {standalone.length > 0 && renderList(standalone, showHost)}
      {groups.map(({ host, bot, key, rows: children, unread, attention }) => {
        // A search or filter must reveal matches without overwriting manual folds.
        const collapsed = !filtered && !!collapsedBots?.has(key);
        const toggle = () => inboxStore.update(current => {
          const next = new Set(current.collapsedBots);
          if (collapsed) next.delete(key); else next.add(key);
          return { ...current, collapsedBots: next };
        });
        const summary = [collapsed ? t('展开「{0}」的对话', bot.name) : t('收起「{0}」的对话', bot.name),
          showHost && host.name, t('{0} 个对话', children.length), unread && t('{0} 条未读', unread),
          attention && t('{0} 项待处理', attention)].filter(Boolean).join(' · ');
        return <section className="mh-bot-group" key={key} data-host-id={host.id} data-bot-id={bot.id}
          data-pin-scope={!preview && host.connection.identity.hubPublicKey ? JSON.stringify([host.connection.identity.hubPublicKey, host.connection.identity.publicKey]) : undefined}>
          <div className="mh-bot-head"><button type="button" className="mh-bot-toggle" aria-label={summary} aria-expanded={!collapsed}
            disabled={preview || filtered} onClick={toggle}>
            <ChevronDown className="mh-bot-caret" size={15} aria-hidden="true"/>
            <AvatarProvider connection={host.connection} conversations={host.conversations} directory={host.bots}>
              <Avatar kind="bot" id={bot.id} name={bot.name} size={30}/>
            </AvatarProvider>
            <span className="mh-bot-copy">
              <span className="mh-bot-line">
                <BotName id={bot.id} name={bot.name} bot={bot}/>
                <span className="mh-bot-count">{children.length}</span>
                {collapsed && unread > 0 && <span className="mh-inline-unread">{badgeText(unread)}</span>}
                {collapsed && attention > 0 && <span className="mh-attention-badge">{t('{0} 条待处理', attention)}</span>}
                <BotActivity host={host} bot={bot} quiet={collapsed && attention > 0}/>
              </span>
              {showHost && <HostSourceBadge name={host.name} platform={host.connection.state.hostPlatform}/>}
            </span>
          </button>{preview ? <span className="mh-bot-settings"><Settings size={18}/></span> : <button type="button" className="mh-bot-settings" data-bot-settings={bot.id} data-settings-host={host.id}
            aria-label={t('{0} 的 Bot 设置', bot.name)} title={t('Bot 设置')} onClick={event => { event.currentTarget.focus(); settingsBot(host.id, bot.id); }}><Settings size={18}/></button>}</div>
          {!collapsed && renderRows(children, row => renderRow(row, false, true), true)}
        </section>;
      })}
    </>;
  };
  // Without any Bot a conversation cannot start; the first Bot comes before it.
  const firstBotHost = !botScope && rows.length === 0 && hosts.every(host => !host.bots.length) ? hosts.find(canCreateFirstBot) : undefined;
  const emptyText = firstBotHost ? t('还没有 Bot。先创建一个，就能开始对话。') : rows.length === 0
    ? hiddenConversations ? t('未连接的 Bot 已隐藏，勾选「显示未连接 Bot」即可查看。') : !scopeAvailable ? t('此 Bot 已不可用，请选择其他 Bot') : botScope ? t('还没有与此 Bot 的会话') : t('还没有会话')
    : needle
      ? t('没有匹配的会话')
      : filter === 'unread'
        ? t('没有未读会话')
        : filter === 'attention'
          ? t('暂无待处理请求')
          : filter === 'working'
            ? emptyInboxFilterMessage('working')
            : t('还没有会话');

  return (
    <>
      {botScope && <p className="mh-scope-help">{t('含参与的群组 · 不含已归档对话')}</p>}
      {filter === 'attention' && <p className="mh-attention-help">{t('待回答、待审批或待主机确认的请求；仅显示已同步到本机的消息。')}</p>}
      {needle && !botScope && (preview ? (
        <div className="mh-history">
          <span className="mh-history-icon" aria-hidden="true"><SearchIcon size={18} /></span>
          <span className="mh-history-text">
            <span className="mh-history-label">{t('搜索历史消息')}</span>
            <span className="mh-history-scope">
              {searchHost ? t('仅当前主机：{0}', searchHost.name) : t('未选择主机')}
            </span>
          </span>
          <span className="mh-cell-chevron" aria-hidden="true"><ChevronIcon size={18} /></span>
        </div>
      ) : (
        <button
          type="button"
          className="mh-history"
          aria-label={t('搜索历史消息')}
          disabled={!searchHost}
          onClick={() => searchHistory(query.trim(), searchHost?.id)}
        >
          <span className="mh-history-icon" aria-hidden="true"><SearchIcon size={18} /></span>
          <span className="mh-history-text">
            <span className="mh-history-label">{t('搜索历史消息')}</span>
            <span className="mh-history-scope">
              {searchHost ? t('仅当前主机：{0}', searchHost.name) : t('未选择主机')}
            </span>
          </span>
          <span className="mh-cell-chevron" aria-hidden="true"><ChevronIcon size={18} /></span>
        </button>
      ))}
      {bots.length > 0 && (
        <section>
          <SectionHead title={t('Bot')} />
          <ul className="mh-list">
            {bots.map(({ host, bot }) => (
              <li key={`${host.id}\u0000${bot.id}`}>
                <AvatarProvider connection={host.connection} conversations={host.conversations} directory={host.bots}>
                  <BotRow host={host} bot={bot} count={botCounts.get(botScopeKey(host.id, bot.id)) ?? 0} showHost={multiHost} preview={preview} onBrowse={browseBot} onNew={newChat} onSettings={settingsBot} />
                </AvatarProvider>
              </li>
            ))}
          </ul>
        </section>
      )}
      {bots.length > 0 && visible.length > 0 && <SectionHead title={t('会话')}/>}
      {/* 最近 (#862) mirrors the desktop RecentSidebar: one list, newest activity first,
          with no pinned block, folders or Host sections. */}
      {recent ? visible.length > 0 && <section className="mh-recent-list" aria-label={t('最近对话')}>
        {renderList(visible, multiHost && !botScope)}
      </section> : <>
      {globalRows.length > 0 && <GlobalPinSection>{renderList(globalRows, multiHost && !botScope)}</GlobalPinSection>}
      {/* Folders keep their owning host, just like the desktop combined list.
          Combined multi-host view interleaves only display order across hosts;
          grouped and single-host views keep per-host sections and Hub order. */}
      {byBot ? (grouped ? scopedHosts.map(host => {
        const items = ordinary.filter(row => row.hostId === host.id);
        return (items.length > 0 || !!everyBot?.(host).length) && <section key={host.id}>
          <h3 className="mh-folder-host-title">{host.name}</h3>
          {renderBotList([host], items, false)}
        </section>;
      }) : renderBotList(scopedHosts, ordinary, multiHost)) : combinedMultiHostFolders ? crossHostFolders.map(item => {
        const host = hostById.get(item.hostId);
        if (!host) return null;
        return <section key={item.key} className="mh-folder-host" data-folder-host={preview ? undefined : host.id} data-pin-scope={!preview && host.connection.identity.hubPublicKey ? JSON.stringify([host.connection.identity.hubPublicKey, host.connection.identity.publicKey]) : undefined}>
          <FolderSections
            renderRows={renderRows}
            connection={host.connection}
            hostId={host.id}
            hostName={host.name}
            showHostBadge
            visible={paneVisible}
            holdActions={!preview}
            folderFilter={item.folderId}
            crossHost={{ sources: allFolderSources, visibleKeys: crossHostVisibleKeys, itemKey: item.key, hasAnyPinned: crossHostHasPinned }}
            rows={ordinary.filter(row => row.hostId === host.id)}
            filtered={filtered}
            renderRow={row => renderRow(row, false)}
          />
        </section>;
      }) : sectionHosts.map(host => <section key={host.id} className="mh-folder-host" data-folder-host={preview ? undefined : host.id} data-pin-scope={!preview && host.connection.identity.hubPublicKey ? JSON.stringify([host.connection.identity.hubPublicKey, host.connection.identity.publicKey]) : undefined} hidden={!hasVisibleRows(host)}>
        {grouped && <h3 className="mh-folder-host-title">{host.name}</h3>}
        {folderHostIds.has(host.id) ? renderFolders(host, multiHost && !grouped && !botScope) : renderList(ordinary.filter(row => row.hostId === host.id), false)}
      </section>)}
      {!byBot && !grouped && ordinary.some(row => !folderHostIds.has(row.hostId)) && <section>
        {renderList(ordinary.filter(row => !folderHostIds.has(row.hostId)), multiHost && !botScope)}
      </section>}
      </>}
      {visible.length === 0 && bots.length === 0 && !botsListed && (
        <EmptyState
          text={emptyText}
          preview={preview}
          action={firstBotHost ? { label: t('创建第一个 Bot'), onClick: () => create('bot', { hostId: firstBotHost.id }) } : rows.length === 0 && scopeAvailable && (!hiddenConversations || connectedBotAvailable) ? { label: t('新建对话'), onClick: () => botScope ? newChat(botScope.hostId, botScope.botId) : create('direct') } : undefined}
        />
      )}
    </>
  );
}

function ConversationRow({ nested, row, connection, conversations, dispatcher, dispatcherBotIds, multiHost, locale, attentionOnly, recent, current, preview: isPreview = false, onSelect, onActions }: {
  nested: boolean;
  row: MobileConversationRow;
  connection: HubConnection;
  conversations: Conversation[];
  dispatcher: boolean;
  dispatcherBotIds: readonly string[];
  multiHost: boolean;
  locale: Locale;
  attentionOnly: boolean;
  recent: boolean;
  current: boolean;
  preview?: boolean;
  onActions: (row: HTMLElement) => void;
  onSelect: (hostId: string, conversationId: string, messageId?: string) => void;
}) {
  const avatarSize = useContext(ListAvatarSize);
  const bulk = useConversationBulk();
  // The row time is worded relative to today; render it again when the local day changes.
  useLocalDay();
  const { conversation } = row;
  const draftPreview = useDraftPreviewText(connection.cache, conversation, conversations, !recent);
  const isGroup = conversation.type === 'group' && !conversation.parentId;
  const title = titleOf(conversation);
  const botId = conversation.botIds[0];
  const tag = conversation.parentId ? conversations.find(parent => parent.id === conversation.parentId)?.title ?? t('独立话题') : isGroup ? t('群组') : row.botNames.join(locale === 'en' ? ', ' : '、');
  const target = attentionOnly ? row.attention[0] : undefined;
  const attentionLabel = target?.kind === 'approval' ? t('审批请求') : t('回答请求');
  const preview = target
    ? target.topicTitle ? t('{0}：{1}', target.topicTitle, attentionLabel) : attentionLabel
    : !row.preview
    ? t('暂无消息')
    : row.previewTopic
      ? t('{0}：{1}', row.previewTopic, row.preview)
      : row.preview;

  const content = (
    <>
      {(!nested || bulk?.active) && <AgentAvatar signal={row.agent} size={avatarSize} className="mh-avatar" dispatcher={dispatcher} tickets={dispatcherBotIds.length ? { connection, botIds: dispatcherBotIds, conversationIds: isGroup ? [conversation.id, ...conversations.filter(child => child.parentId === conversation.id && !child.archived).map(child => child.id)] : [conversation.id] } : undefined}>
        <ConversationAvatar conversation={conversation} size={avatarSize}/>
        {row.unread > 0 && <span className="mh-badge"><span aria-hidden="true">{badgeText(row.unread)}</span></span>}
        {bulk?.active && <ConversationBulkCheck checked={bulk.checked(connection, conversation)}/>}
      </AgentAvatar>}
      <span className="mh-row-main">
        <span className="mh-row-top">
          <span className="mh-row-title">{title}</span><AssistantTitleMark assistant={conversation.assistant}/>
          {nested && row.agent.state === 'working' && <span className="mh-bot-working" role="img" aria-label={t('工作中')}>•••</span>}
          {!nested && tag && <span className="mh-row-tag">{isGroup || conversation.parentId ? tag : <BotName id={botId ?? ""} name={tag} compact/>}</span>}
          {(row.pinned || row.globallyPinned) && (
            <span className="mh-pin" role="img" aria-label={row.globallyPinned ? t('已全局置顶') : t('已分组置顶')}><PinIcon size={13} /></span>
          )}
          <span className="mh-row-time">{formatRowTime(target?.at ?? row.activityAt, locale)}</span>
        </span>
        <span className="mh-row-bottom">
          <span className="mh-row-preview">{!target && draftPreview ? <DraftPreviewText text={draftPreview}/> : <ReferencePreview text={preview}/>}</span>
          {multiHost && <HostSourceBadge name={row.hostName} platform={connection.state.hostPlatform} showIcon={!recent}/>}
          {row.attention.length > 0 && <span className="mh-attention-badge">{t('{0} 条待处理', String(row.attention.length))}</span>}
          {nested && !bulk?.active && row.unread > 0 && <span className="mh-inline-unread" aria-hidden="true">{badgeText(row.unread)}</span>}
          {row.unread > 0 && <span className="mh-sr-only">{t('{0} 条未读', String(row.unread))}</span>}
        </span>
      </span>
    </>
  );

  if (isPreview) {
    return (
      <div
        className={`mh-preview-row ${bulk?.active ? 'conversation-bulk-row' : ''}`}
        data-unread={row.unread > 0 || undefined}
        data-bulk-checked={bulk?.active && bulk.checked(connection, conversation) || undefined}
        data-bulk-disabled={bulk?.active && !!bulk.reason(connection, conversation) || undefined}
      >
        {content}
      </div>
    );
  }

  return (
    <button
      type="button"
      className={`mh-row ${bulk?.active ? 'conversation-bulk-row' : ''}`}
      role={bulk?.active ? 'checkbox' : undefined}
      aria-checked={bulk?.active ? bulk.checked(connection, conversation) : undefined}
      aria-current={current && !bulk?.active ? true : undefined}
      aria-label={bulk?.active ? t('选择对话：{0}', title) : undefined}
      disabled={bulk?.active && !!bulk.reason(connection, conversation)}
      title={bulk?.active ? bulk.reason(connection, conversation) : undefined}
      data-host-id={row.hostId}
      data-pin-scope={connection.identity.hubPublicKey ? JSON.stringify([connection.identity.hubPublicKey, connection.identity.publicKey]) : undefined}
      data-conversation-id={conversation.id}
      data-unread={row.unread > 0 || undefined}
      data-attention={row.attention.length || undefined}
      aria-haspopup={bulk?.active ? undefined : "dialog"}
      onContextMenu={event => { event.preventDefault(); onActions(event.currentTarget); }}
      onKeyDown={event => { if (event.key === 'ContextMenu' || event.key === 'F10' && event.shiftKey) { event.preventDefault(); onActions(event.currentTarget); } }}
      onClick={() => bulk?.active ? bulk.toggle(connection, conversation) : onSelect(row.hostId, target?.conversationId ?? row.unreadTarget, target?.messageId)}
    >
      {content}
    </button>
  );
}

/** What a Bot is doing right now, for the Bot page and the lists grouped by Bot. */
function useBotActivity(host: MobileHost, bot: Bot) {
  const online = isHostConnected(host.connection.state.status) && bot.online > 0;
  const dispatcher = isDispatcher(bot);
  const tickets = useTicketSignal(dispatcher ? host.connection : undefined, dispatcher ? bot.id : undefined);
  const signal = mergeAgentSignals(botAgentSignal(host, bot.id), tickets);
  const activity = !online ? t('离线') : signal.state === 'ask' ? t('待处理') : signal.state === 'working' ? t('工作中') : undefined;
  return { online, dispatcher, signal, activity };
}

function BotActivity({ host, bot, quiet }: { host: MobileHost; bot: Bot; quiet?: boolean }) {
  const { online, signal, activity } = useBotActivity(host, bot);
  return activity && !quiet ? <span className="mh-bot-state" data-state={online ? signal.state : 'offline'}>{activity}</span> : null;
}

function BotRow({ host, bot, count, showHost, directory = false, preview = false, onBrowse, onNew, onSettings }: {
  host: MobileHost;
  bot: Bot;
  count: number;
  showHost: boolean;
  directory?: boolean;
  preview?: boolean;
  onBrowse: (hostId: string, botId: string) => void;
  onNew: (hostId: string, botId: string) => void;
  onSettings: (hostId: string, botId: string) => void;
}) {
  const avatarSize = useContext(ListAvatarSize);
  const { online, dispatcher, signal, activity } = useBotActivity(host, bot);
  const model = formatModelDisplayName(bot.model, bot.engine);
  const body = (
    <>
      <AgentAvatar signal={signal} size={avatarSize} className="mh-avatar" dispatcher={dispatcher}>
        <Avatar kind="bot" id={bot.id} name={bot.name} size={avatarSize} />
        {online && !directory && <span className="mh-presence" role="img" aria-label={t('在线')} />}
      </AgentAvatar>
      <span className="mh-row-main">
        <span className="mh-row-top">
          <span className="mh-row-title"><BotName id={bot.id} name={bot.name} bot={bot}/></span>
          {directory ? activity && <span className="mh-bot-state" data-state={online ? signal.state : 'offline'}>{activity}</span>
            : bot.engine && <span className="mh-row-tag">{bot.engine}</span>}
        </span>
        <span className="mh-row-bottom">
          {directory ? <span className="mh-bot-meta">
            {model && <span title={bot.model || model}>{model}</span>}
            <span>{t('{0} 个会话', count)}</span>
          </span> : <span className="mh-row-preview">{t('{0} 个会话 · 查看全部', String(count))}</span>}
          {showHost && <HostSourceBadge name={host.name} platform={host.connection.state.hostPlatform}/>}
        </span>
      </span>
    </>
  );

  if (preview) {
    return (
      <div className="mh-bot-row">
        <div className="mh-bot-main">{body}</div>
        <span className="mh-new-chat">
          <PlusIcon size={16} />
          <span>{t('新对话')}</span>
        </span>
        <span className="mh-bot-settings"><Settings size={20} /></span>
      </div>
    );
  }

  return (
    <div className="mh-bot-row">
      <button type="button" className="mh-bot-main" aria-label={t('查看 {0} 的全部对话', bot.name)} onClick={() => onBrowse(host.id, bot.id)}>{body}</button>
      <button
        type="button"
        className="mh-new-chat"
        aria-label={t('与 {0} 新建对话', bot.name)}
        onClick={() => onNew(host.id, bot.id)}
      >
        <PlusIcon size={16} />
        <span>{t('新对话')}</span>
      </button>
      <button type="button" className="mh-bot-settings" data-bot-settings={bot.id} data-settings-host={host.id} aria-label={t('{0} 的 Bot 设置', bot.name)} title={t('Bot 设置')} onClick={event => { event.currentTarget.focus(); onSettings(host.id, bot.id); }}><Settings size={20} /></button>
    </div>
  );
}

function BotsPane({ hosts, needle, browseBot, botCounts, newChat, settingsBot, create, open, showDisconnectedBots = false }: PaneProps) {
  if (hosts.length === 0) {
    return <EmptyState text={t('还没有可用的主机')} action={{ label: t('设备与网络'), onClick: () => open('hosts') }} />;
  }
  const sections = hosts
    .map((host) => ({
      host,
      bots: navigationItems(host, showDisconnectedBots).bots.filter((bot) => !needle || bot.name.toLocaleLowerCase().includes(needle)),
    }))
    .filter(({ host, bots }) => bots.length > 0 || !needle && !host.bots.length);
  const noBots = hosts.every(host => !host.bots.length);
  const hiddenBots = hosts.some(host => navigationItems(host, showDisconnectedBots).bots.length < host.bots.length);

  return (
    <>
      {sections.length === 0 && <EmptyState text={hiddenBots && !needle ? t("未连接的 Bot 已隐藏，勾选「显示未连接 Bot」即可查看。") : t("没有匹配的 Bot")}/>}
      {sections.map(({ host, bots }) => {
        const status = hostStatus(host.connection.state.status);
        return (
          <section key={host.id}>
            <SectionHead title={host.name}>
              <span className="mh-status" data-tone={status.tone}>{status.label}</span>
            </SectionHead>
            {bots.length > 0 ? (
              <ul className="mh-list">
                {bots.map((bot) => (
                  <li key={bot.id}>
                    <AvatarProvider connection={host.connection} conversations={host.conversations} directory={host.bots}>
                      <BotRow directory host={host} bot={bot} count={botCounts.get(botScopeKey(host.id, bot.id)) ?? 0} showHost={false} onBrowse={browseBot} onNew={newChat} onSettings={settingsBot} />
                    </AvatarProvider>
                  </li>
                ))}
              </ul>
            ) : noBots && canCreateFirstBot(host) ? (
              <EmptyState text={t('还没有 Bot。先创建一个，就能开始对话。')} action={{ label: t('创建第一个 Bot'), onClick: () => create('bot', { ignoreFilter: true, hostId: host.id }) }} />
            ) : (
              <p className="mh-section-empty">{t('此主机暂无 Bot')}</p>
            )}
          </section>
        );
      })}
    </>
  );
}

function platformPushConfigured(notifications: NonNullable<HubConnection['state']['notifications']>, platform = nativePlatform()): boolean {
  switch (platform) {
    case 'ios': return notifications.providers.apns || !!officialApns(notifications);
    case 'android': return notifications.providers.fcm || notifications.providers.unifiedpush;
    case 'macos':
    case 'windows':
    case 'linux': return true;
    case 'web': return notifications.providers.webpush && !!notifications.vapidPublicKey;
  }
}

export function notificationSummary(host: MobileHost | undefined, platform = nativePlatform()): string {
  const state = host?.connection.state;
  if (!state || state.status !== 'online') return t('连接主机后可设置');
  if (!state.notifications) return t('查看通知权限与接收状态');
  if (!platformPushConfigured(state.notifications, platform)) return platform === 'ios' ? t('主机还不能发送提醒 · 点此查看') : t('后台推送尚未配置');
  return state.notifications.preferences.enabled ? t('已请求提醒 · 点此检查接收状态') : t('未开启 · 点此设置');
}

function MePane({ hosts, activeHost, selectHost, open, usageOverviewAvailable = true, openPluginContribution, locale }: PaneProps) {
  const resourcesAvailable = useAnyHostResourcesAvailable(hosts);
  const userId = activeHost?.connection.state.user?.id;
  // Plugins follow this device; they open in the selected Host's workspace.
  const pluginRegistry = getPluginRegistry(DEVICE_PLUGIN_SCOPE);
  useSyncExternalStore(pluginRegistry.subscribe, pluginRegistry.getSnapshot);
  const phoneSidePlugins = activeHost ? pluginRegistry.enabledContributions('phone', 'side-panel') : [];
  const computerNames = hosts.map((host) => {
    const state = host.connection.state;
    // Shared names identify the computer; older pairings may only have the
    // generic local alias. The shell already resolves the newest acknowledged
    // name; strip only the registry's own disambiguation suffix.
    const suffix = ` · ${host.id.slice(4, 12)}`;
    const savedName = host.name.endsWith(suffix) ? host.name.slice(0, -suffix.length) : host.name;
    // A host that has not approved this device is identified by its key, never as a paired computer.
    if (pairingState(host.connection.identity) && ['我的主机', 'My host'].includes(savedName)) return t('公钥尾号 {0}', (host.connection.identity.hubPublicKey ?? '').slice(-8));
    return ['我的主机', 'My host'].includes(savedName)
      ? state.hostProfile?.name ?? state.network?.host.name ?? t('已配对电脑') : savedName;
  });
  const nameCounts = new Map<string, number>();
  for (const name of computerNames) nameCounts.set(name, (nameCounts.get(name) ?? 0) + 1);
  const computerLabels = computerNames.map((name, index) => nameCounts.get(name)! > 1 ? `${name} · ${hosts[index]!.id.slice(4, 12)}` : name);
  return (
    <div className="mh-me">
      <button type="button" className="mh-me-card" data-settings-entry="profile" aria-label={t("个人头像")} onClick={(event) => { event.currentTarget.focus(); open("settings"); }}>
        <span className="mh-avatar">
          {activeHost && userId ? (
            <AvatarProvider connection={activeHost.connection} conversations={activeHost.conversations} directory={activeHost.bots}>
              <Avatar kind="user" id={userId} name={t('我')} size={56} />
            </AvatarProvider>
          ) : (
            <span className="mh-avatar-fallback" aria-hidden="true"><UserIcon size={26} /></span>
          )}
        </span>
        <span className="mh-me-text">
          <span className="mh-me-name">{t('我')}</span>
          <span className="mh-me-sub">
            {t('语言、外观与个人头像')}
          </span>
        </span>
        <span className="mh-cell-chevron" aria-hidden="true"><ChevronIcon size={18} /></span>
      </button>

      {hosts.length > 0 && (
        <section>
          <h2 className="mh-group-title">{t('运行 Bot 的电脑')}</h2>
          <p className="mh-group-description">{t('选择一台电脑，查看它的文件、能力与运行状态。')}</p>
          <ul className="mh-group">
            {hosts.map((host, index) => {
              const current = host.id === activeHost?.id;
              const pairing = pairingState(host.connection.identity);
              const status = pairing ? { label: pairingStateLabel(pairing), tone: pairing === 'waiting' ? 'pending' as const : 'unknown' as const } : hostStatus(host.connection.state.status);
              const label = computerLabels[index]!;
              return (
                <li key={host.id}>
                  <button
                    type="button"
                    className="mh-cell"
                    aria-pressed={current}
                    onClick={() => selectHost(host.id)}
                  >
                    <span className="mh-cell-icon" aria-hidden="true"><MonitorIcon /></span>
                    <span className="mh-cell-label">{label}</span>
                    <span className="mh-status" data-tone={status.tone}>{status.label}</span>
                    <span className="mh-cell-check" aria-hidden="true">{current && <CheckIcon size={18} />}</span>
                  </button>
                </li>
              );
            })}
          </ul>
        </section>
      )}

      <section><ul className="mh-group">
          {usageOverviewAvailable && <Cell icon={<BarChart3 size={20}/>} labelOnly label={t('用量汇总')} description={t('按已选 Bot 汇总各主机 token 用量')} disabled={hosts.length === 0} onClick={() => open('usage')} />}
          <Cell icon={<MonitorIcon />} labelOnly label={t('设备与网络')} description={t('添加手机或电脑 · 显示二维码')} onClick={() => open('hosts')} />
      </ul></section>

      <section>
        <h2 className="mh-group-title">
          {t('所选电脑的工具')}
        </h2>
        <ul className="mh-group">
          <Cell icon={<FolderIcon />} label={t('文件中心')} disabled={!activeHost} onClick={() => open('files')} />
          <Cell settingsEntry="capabilities" icon={<PlugIcon />} label={t('Skills 与 MCP')} disabled={!activeHost} onClick={() => open('capabilities')} />
          <Cell icon={<CalendarClock />} label={t('定时任务')} disabled={!activeHost} onClick={() => open('schedules')} />
          <Cell settingsEntry="operations" icon={<ActivityIcon />} label={t('Bot 运行状态')} disabled={!activeHost} onClick={() => open('operations')} />
          {resourcesAvailable && <Cell labelOnly icon={<Cpu size={20}/>} label={t('资源管理')} description={t('CPU 与内存（只读）')} disabled={!activeHost} onClick={() => open('resources')} />}
          <Cell icon={<ShieldCheck size={20}/>} label={t('安全')} description={t('远程终端与应用锁')} disabled={!activeHost} onClick={() => open('devices')} />
          <Cell icon={<ArchiveIcon />} label={t('已归档对话')} disabled={!activeHost} onClick={() => open('archives')} />
        </ul>
      </section>

      <section>
        <ul className="mh-group">
          <Cell icon={<Bell size={20}/>} label={t('消息通知')} description={notificationSummary(activeHost)} disabled={!activeHost} onClick={() => open('notifications')} />
          <Cell icon={<Puzzle size={20}/>} label={t('插件市场')} description={t('探索、安装与管理扩展插件')} onClick={() => open('plugins')} />
          {openPluginContribution && phoneSidePlugins.map(({ plugin, contribution }) => {
            const label = locale === 'zh' ? contribution.titleZh ?? contribution.title : contribution.title;
            const name = locale === 'zh' ? plugin.manifest.nameZh ?? plugin.manifest.name : plugin.manifest.name;
            return (
              <Cell
                key={`${plugin.manifest.id}:${contribution.id}`}
                icon={<Puzzle size={20}/>}
                label={label}
                description={name !== label ? name : t('已安装插件')}
                onClick={() => openPluginContribution(plugin.manifest.id, contribution.id, contribution.kind, label)}
              />
            );
          })}
          <Cell settingsEntry="settings" icon={<SlidersIcon />} label={t('设置')} onClick={() => open('settings')} />
        </ul>
      </section>
    </div>
  );
}

function Cell({ icon, label, description, disabled, onClick, settingsEntry, labelOnly }: {
  description?: string;
  labelOnly?: boolean;
  settingsEntry?: "settings" | "capabilities" | "operations";
  icon: ReactNode;
  label: string;
  disabled?: boolean;
  onClick: () => void;
}) {
  return (
    <li>
      <button type="button" className="mh-cell" aria-label={labelOnly ? label : undefined} data-settings-entry={settingsEntry} disabled={disabled} onClick={(event) => { event.currentTarget.focus(); onClick(); }}>
        <span className="mh-cell-icon" aria-hidden="true">{icon}</span>
        <span className="mh-cell-label">{label}{description && <small className="mh-cell-description">{description}</small>}</span>
        <span className="mh-cell-chevron" aria-hidden="true"><ChevronIcon size={18} /></span>
      </button>
    </li>
  );
}

function SectionHead({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="mh-section-head">
      <h2 className="mh-section-title">{title}</h2>
      {children}
    </div>
  );
}

function EmptyState({ text, action, preview = false }: { text: string; action?: { label: string; onClick: () => void }; preview?: boolean }) {
  return (
    <div className="mh-empty">
      <p>{text}</p>
      {action && (preview ? (
        <span className="mh-empty-action">{action.label}</span>
      ) : (
        <button type="button" className="mh-empty-action" onClick={action.onClick}>{action.label}</button>
      ))}
    </div>
  );
}

function SearchField({ value, onChange, scoped, close, inputRef }: { value: string; onChange: (value: string) => void; scoped?: boolean; close: () => void; inputRef: RefObject<HTMLInputElement | null> }) {
  const label = scoped ? t('查找此 Bot 的会话') : t('查找会话或 Bot');
  const [text, setText] = useState(value), composing = useRef(false);
  useEffect(() => { if (!composing.current) setText(value); }, [value]);
  return (
    <div className="mh-search">
      <span className="mh-search-icon" aria-hidden="true"><SearchIcon size={18} /></span>
      <input
        ref={inputRef}
        type="search"
        value={text}
        aria-label={label}
        placeholder={label}
        autoComplete="off"
        spellCheck={false}
        enterKeyHint="search"
        onCompositionStart={() => { composing.current = true; }}
        onCompositionEnd={(event) => { composing.current = false; setText(event.currentTarget.value); onChange(event.currentTarget.value); }}
        onChange={(event) => { setText(event.target.value); if (!composing.current) onChange(event.target.value); }}
        onKeyDown={(event) => {
          if (composing.current || event.nativeEvent.isComposing) return;
          // Enter only dismisses the keyboard; history search stays an explicit button.
          if (event.key === 'Enter') event.currentTarget.blur();
          if (event.key === 'Escape') {
            event.preventDefault();
            close();
          }
        }}
      />
      {text && (
        <button
          type="button"
          className="mh-search-clear"
          aria-label={t('清除搜索')}
          onClick={() => {
            composing.current = false; setText(''); onChange('');
            inputRef.current?.focus();
          }}
        >
          <CloseIcon size={16} />
        </button>
      )}
    </div>
  );
}

function FilterBar({ value, onChange, unread, attention, working }: { value: MobileFilter; onChange: (value: MobileFilter) => void; unread: number; attention: number; working: number }) {
  const labels: Record<MobileFilter, string> = {
    all: t('全部'),
    unread: t('未读'),
    attention: t('待处理'),
    working: t('工作中'),
  };
  const descriptionId = useId();
  const badges: Partial<Record<MobileFilter, { count: number; className: string }>> = {
    unread: { count: unread, className: 'sidebar-unread-total' },
    attention: { count: attention, className: 'sidebar-pending-total' },
    working: { count: working, className: 'sidebar-working-total' },
  };
  // Counts are accessible descriptions so the buttons keep their plain names.
  return (
    <div className="mh-filters" data-tauri-drag-region="false" role="group" aria-label={t('筛选会话')}>
      {MOBILE_INBOX_FILTERS.map(id => {
        const badge = badges[id];
        const showBadge = badge && badge.count > 0;
        return (
          <button key={id} type="button" className="mh-chip" aria-pressed={value === id} aria-describedby={showBadge ? `${descriptionId}-${id}` : undefined} onClick={() => onChange(id)}>
            <span className="mh-chip-label">
              {labels[id]}
              {showBadge && <span className={badge.className} aria-hidden="true">{badgeText(badge.count)}</span>}
            </span>
          </button>
        );
      })}
      {unread > 0 && <span id={`${descriptionId}-unread`} className="mh-sr-only">{t('{0} 条未读', String(unread))}</span>}
      {attention > 0 && <span id={`${descriptionId}-attention`} className="mh-sr-only">{t('{0} 项待你处理', String(attention))}</span>}
      {working > 0 && <span id={`${descriptionId}-working`} className="mh-sr-only">{t('{0} 个对话工作中', working)}</span>}
    </div>
  );
}

const CREATE_MENU_ID = 'mh-create-menu';

type InboxOption<K extends string> = {
  id: K;
  name: string;
  icon?: typeof GithubIcon | typeof MessageSquare | typeof TeamworkFlowGlyph;
  platform?: HubConnection['state']['hostPlatform'];
  divider?: boolean;
  badge?: MobileNavBadge;
};

function InboxMenu<K extends string>({ kind, title = false, mark, label, options, value, disabled, visible, onChange }: {
  kind: 'view' | 'host';
  /** The Host choice is the page title: always named, no icon. */
  title?: boolean;
  /** Something inside the menu needs attention. */
  mark?: MobileNavBadge;
  label: string;
  options: readonly InboxOption<K>[];
  value: K;
  disabled: boolean;
  visible: boolean;
  onChange: (id: K) => void;
}) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLSpanElement>(null);
  const menuId = useId();
  const descriptionId = useId();
  const selected = options.find(option => option.id === value) ?? options[0]!;
  const isHost = kind === 'host';
  const hostIcon = (item: InboxOption<K>, size: number) => item.id
    ? <HostPlatformIcon platform={item.platform} size={size}/>
    : <Globe size={size} aria-hidden="true" strokeWidth={1.9}/>;
  useBackAction(menuRef, () => { setOpen(false); triggerRef.current?.focus(); }, 110);

  useEffect(() => {
    if (!visible || disabled || options.length <= 1) setOpen(false);
  }, [visible, disabled, options.length]);

  useEffect(() => {
    if (!open) return;
    const activeItem = menuRef.current?.querySelector<HTMLButtonElement>('[role="menuitemradio"][aria-checked="true"]')
      ?? menuRef.current?.querySelector<HTMLButtonElement>('[role="menuitemradio"]');
    activeItem?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.preventDefault();
      setOpen(false);
      triggerRef.current?.focus();
    };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [open]);

  const onMenuKeyDown = (event: ReactKeyboardEvent<HTMLSpanElement>) => {
    if (event.key === 'Tab') {
      setOpen(false);
      return;
    }
    const items = Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]') ?? []);
    if (items.length === 0) return;
    const current = items.indexOf(document.activeElement as HTMLButtonElement);
    const last = items.length - 1;
    let next: number;
    if (event.key === 'ArrowDown') next = current < 0 || current === last ? 0 : current + 1;
    else if (event.key === 'ArrowUp') next = current <= 0 ? last : current - 1;
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = last;
    else return;
    event.preventDefault();
    items[next]?.focus();
  };

  const choose = (next: K) => {
    setOpen(false);
    if (next !== value) onChange(next);
    requestAnimationFrame(() => {
      const target = triggerRef.current?.isConnected && triggerRef.current.getClientRects().length
        ? triggerRef.current
        : document.querySelector<HTMLButtonElement>(`.host-workspace:not([hidden]) .mh-${kind}-trigger`);
      target?.focus({ preventScroll: true });
    });
  };

  return (
    <span className={`mh-${kind}-switch`} data-title={title || undefined}>
      <button ref={triggerRef} type="button" className={`mh-${kind}-trigger`}
        aria-label={selected.name} title={selected.name} aria-describedby={descriptionId}
        aria-haspopup="menu" aria-expanded={open} aria-controls={open ? menuId : undefined}
        disabled={disabled} onClick={() => setOpen(current => !current)}>
        {isHost && !title && hostIcon(selected, selected.id ? 15 : 19)}
        {(!isHost || title || selected.id) && <>
          <span className={`mh-${kind}-trigger-name`}>{selected.name}</span>
          {mark && <><i className="mh-key-mark" data-state={mark.kind} aria-hidden="true"/><span className="mh-sr-only">{mark.label}</span></>}
          <ChevronDown size={isHost && !title ? 13 : 15} className="mh-trigger-caret" aria-hidden="true"/>
        </>}
      </button>
      <span id={descriptionId} className="mh-sr-only">{label}</span>
      {open && <>
        <span className="mh-create-scrim" aria-hidden="true" onClick={() => setOpen(false)}/>
        <span ref={menuRef} id={menuId} className={`mh-create-menu mh-${kind}-menu`}
          role="menu" aria-label={label} onKeyDown={onMenuKeyDown}>
          {options.map((item, index) => (
            <span key={item.id} role="none">
              {(item.divider || isHost && index === 1) && <span className="mh-menu-divider" role="separator"/>}
              <button type="button" role="menuitemradio" aria-checked={item.id === value}
                className={`mh-menu-item mh-${kind}-option`} onClick={() => choose(item.id)}>
                {item.icon ? <item.icon size={17} strokeWidth={1.85} aria-hidden="true"/> : hostIcon(item, 17)}
                <span className="mh-option-label">{item.name}</span>
                {item.badge && <><span className="mh-workflow-badge" data-state={item.badge.kind} aria-hidden="true">{item.badge.content}</span><span className="mh-sr-only">{item.badge.label}</span></>}
                {item.id === value && <CheckIcon size={16}/>}
              </button>
            </span>
          ))}
        </span>
      </>}
    </span>
  );
}

function CreateMenu({ hostName, targets, disabled, onCreate, temporaryTasksAvailable }: {
  hostName?: string;
  temporaryTasksAvailable?: boolean;
  targets?: Partial<Record<MobileCreateKind, string>>;
  disabled: boolean;
  onCreate: (kind: MobileCreateKind) => void;
}) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const itemId = useId();
  useBackAction(menuRef, () => { setOpen(false); triggerRef.current?.focus(); });

  useEffect(() => {
    if (!open) return;
    menuRef.current?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      event.preventDefault();
      setOpen(false);
      triggerRef.current?.focus();
    };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [open]);

  const onMenuKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'Tab') {
      setOpen(false);
      return;
    }
    const items = Array.from(menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? []);
    if (items.length === 0) return;
    const current = items.indexOf(document.activeElement as HTMLButtonElement);
    const last = items.length - 1;
    let next: number;
    if (event.key === 'ArrowDown') next = current < 0 || current === last ? 0 : current + 1;
    else if (event.key === 'ArrowUp') next = current <= 0 ? last : current - 1;
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = last;
    else return;
    event.preventDefault();
    items[next]?.focus();
  };

  const choose = (kind: MobileCreateKind) => {
    setOpen(false);
    onCreate(kind);
  };

  const items: Array<{ kind: MobileCreateKind; label: string; icon: ReactNode }> = [
    { kind: 'direct', label: t('新建对话'), icon: <MessageIcon size={18} /> },
    ...(temporaryTasksAvailable ? [{ kind: 'temporary' as const, label: t('临时任务'), icon: <ListChecks size={18}/> }] : []),
    { kind: 'group', label: t('新建群组'), icon: <UsersIcon size={18} /> },
    { kind: 'bot', label: t('新建 Bot'), icon: <BotIcon size={18} /> },
    { kind: 'schedule', label: t('新建定时任务'), icon: <CalendarClock size={18} /> },
  ];
  const scope = hostName ? t('在 {0} 上新建', hostName) : '';

  return (
    <div className="mh-create">
      <button
        ref={triggerRef}
        type="button"
        className="mh-icon-button"
        aria-label={t('新建')}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? CREATE_MENU_ID : undefined}
        disabled={disabled}
        onClick={() => setOpen((value) => !value)}
      >
        <PlusIcon size={22} />
      </button>
      {open && (
        <>
          <div className="mh-create-scrim" aria-hidden="true" onClick={() => setOpen(false)} />
          <div
            ref={menuRef}
            id={CREATE_MENU_ID}
            className="mh-create-menu"
            role="menu"
            aria-label={scope || t('新建')}
            onKeyDown={onMenuKeyDown}
          >
            {scope && <div className="mh-create-scope" aria-hidden="true">{scope}</div>}
            {items.map((item) => {
              const target = targets?.[item.kind];
              const labelId = `${itemId}-${item.kind}`;
              const targetId = target ? `${labelId}-target` : undefined;
              return (
                <button key={item.kind} type="button" role="menuitem" className="mh-menu-item" aria-labelledby={labelId} aria-describedby={targetId} onClick={() => choose(item.kind)}>
                  {item.icon}
                  <span className="mh-create-label">
                    <span id={labelId}>{item.label}</span>
                    {target && <small id={targetId}>{t('在 {0} 上新建', target)}</small>}
                  </span>
                </button>
              );
            })}
          </div>
        </>
      )}
    </div>
  );
}

type WorkflowCounts = ReturnType<typeof useMobileTeamworks>['counts'];

function workflowBadge(counts: WorkflowCounts): MobileNavBadge | undefined {
  if (counts.pending) return { kind: 'pending', content: badgeText(counts.pending), label: t('{0} 项待处理', counts.pending) };
  if (counts.failed) return { kind: 'failed', content: badgeText(counts.failed), label: t('{0} 个工作流失败', counts.failed) };
  if (counts.running) return { kind: 'running', content: null, label: t('{0} 个工作流正在运行', counts.running) };
  if (counts.completed) return { kind: 'completed', content: <Check size={11} strokeWidth={3}/>, label: t('{0} 个工作流已完成', counts.completed) };
}

/** The bottom bar of the collapsed rail. 按对话, 按 Bot and Teamwork live in the top-left key instead. */
function TabBar({ place, go }: { place: MobilePlace; go: (place: MobilePlace) => void }) {
  useLocale();
  const items: Array<{ id: MobilePlace; label: string; icon: ReactNode }> = [
    { id: 'recent', label: t('最近'), icon: <History size={22} strokeWidth={1.8}/> },
    { id: 'bots', label: t('Bot'), icon: <BotIcon size={22} /> },
    { id: 'overview', label: t('全览'), icon: <LayoutGrid size={22} strokeWidth={1.8}/> },
    { id: 'me', label: t('我的'), icon: <UserIcon size={22} /> },
  ];
  return (
    <nav className="mh-tabbar" aria-label={t('主导航')}>
      {items.map((item) => <button
        key={item.id}
        type="button"
        className="mh-tab"
        data-place={item.id}
        aria-current={place === item.id ? 'page' : undefined}
        onClick={() => go(item.id)}
      >
        <span className="mh-tab-icon" aria-hidden="true">{item.icon}</span>
        <span className="mh-tab-label">{item.label}</span>
      </button>)}
    </nav>
  );
}

type IconProps = { size?: number };

// `name` lets an opt-in skin (Pixel) redraw the glyph; other styles ignore it.
function Icon({ size = 20, name, children }: IconProps & { name?: string; children: ReactNode }) {
  return (
    <svg
      data-icon={name}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.8}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      {children}
    </svg>
  );
}

function SearchIcon(props: IconProps) {
  return <Icon {...props} name="search"><circle cx="11" cy="11" r="7" /><path d="m20 20-3.5-3.5" /></Icon>;
}

function PlusIcon(props: IconProps) {
  return <Icon {...props} name="plus"><path d="M12 5v14M5 12h14" /></Icon>;
}

function CloseIcon(props: IconProps) {
  return <Icon {...props} name="close"><path d="M18 6 6 18M6 6l12 12" /></Icon>;
}

function ChevronIcon(props: IconProps) {
  return <Icon {...props} name="chevron"><path d="m9 6 6 6-6 6" /></Icon>;
}

function CheckIcon(props: IconProps) {
  return <Icon {...props} name="check"><path d="M5 12.5 10 17 19 7" /></Icon>;
}

function MessageIcon(props: IconProps) {
  return <Icon {...props} name="message"><path d="M7.9 20A9 9 0 1 0 4 16.1L2 22Z" /></Icon>;
}

function MessageTabIcon(props: IconProps) {
  return <Icon {...props} name="message"><path d="M7.7 18.95A9.5 8.3 0 1 0 3.55 15.38L2 21.4Z" /></Icon>;
}

function BotIcon(props: IconProps) {
  return (
    <Icon {...props} name="bot">
      <path d="M12 8V4H8" />
      <rect x="4" y="8" width="16" height="12" rx="2" />
      <path d="M2 14h2M20 14h2M15 13v2M9 13v2" />
    </Icon>
  );
}

function UserIcon(props: IconProps) {
  return <Icon {...props} name="user"><circle cx="12" cy="8" r="4" /><path d="M4 21a8 8 0 0 1 16 0" /></Icon>;
}

function UsersIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <circle cx="9" cy="8" r="3.5" />
      <path d="M2.5 20a6.5 6.5 0 0 1 13 0" />
      <path d="M16 4.6a3.5 3.5 0 0 1 0 6.8M18 14.2a6.5 6.5 0 0 1 3.5 5.8" />
    </Icon>
  );
}

function PinIcon(props: IconProps) {
  return (
    <Icon {...props}>
      <path d="M12 17v5" />
      <path d="M9 10.8a2 2 0 0 1-1.1 1.8l-1.8.9A2 2 0 0 0 5 15.2V17h14v-1.8a2 2 0 0 0-1.1-1.8l-1.8-.9a2 2 0 0 1-1.1-1.8V6h1a2 2 0 0 0 0-4H8a2 2 0 0 0 0 4h1z" />
    </Icon>
  );
}

function FolderIcon(props: IconProps) {
  return <Icon {...props}><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z" /></Icon>;
}

function PlugIcon(props: IconProps) {
  return <Icon {...props}><path d="M12 22v-5M9 8V2M15 8V2M18 8v5a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V8z" /></Icon>;
}

function ActivityIcon(props: IconProps) {
  return <Icon {...props}><path d="M22 12h-4l-3 9L9 3l-3 9H2" /></Icon>;
}

function SlidersIcon(props: IconProps) {
  return <Icon {...props}><path d="M21 4h-7M10 4H3M21 12h-9M8 12H3M21 20h-5M12 20H3M14 2v4M8 10v4M16 18v4" /></Icon>;
}

function MonitorIcon(props: IconProps) {
  return <Icon {...props}><rect x="2" y="4" width="20" height="13" rx="2" /><path d="M8 21h8M12 17v4" /></Icon>;
}
