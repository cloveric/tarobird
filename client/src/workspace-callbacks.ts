import type { InstalledPluginRecord, PluginRegistry } from "./plugin-registry.js";
import type { Dispatch, RefObject, SetStateAction } from "react";
import type { Virtualizer } from "@tanstack/react-virtual";
import type { HubConnection } from "./connection.js";
import type { ClientCache } from "./storage.js";
import type { WorkbenchController } from "./workbench-controller.js";
import type { WorkbenchFile } from "./workbench-file.js";
import type { createReadingScroll } from "./reading-scroll.js";
import type { NativeInputCapability } from "../../src/client-protocol/native-input.js";
import type { PiSessionCommand } from "../../src/client-protocol/pi-commands.js";
import type { WorkbenchSource } from "../../src/client-protocol/workbench.js";
import { blocksText, type Message } from "../../src/client-protocol/index.js";
import { botMessageHostId } from "./bot-message-hosts.js";
import { t, type Locale } from "./i18n.js";
import { resolveRailScrollAnchor, type MessageRailItem } from "./message-rail.js";
import { messageRowKey } from "./pending-messages.js";
import { workbenchDraftStatus, type WorkbenchDraftStatus } from "./workbench-draft.js";
import { workbenchErrorText } from "./workbench-error.js";

// Memoized Workspace functions live here, outside the component.
//
// Functions written inside a component share one scope per render, holding every
// value that any of them uses: message lists, rows and each other. When two
// memoized functions are replaced at different times, a new scope can hold an
// older function, which holds its own older scope, and so on. Nothing in that
// chain can be collected, so memory grows for as long as the component stays
// mounted.
//
// A function created here holds its explicit arguments and no render scope.
// Its arguments can still lead back to one, so pass values, refs, state setters
// and functions that are themselves created this way; never a function written
// in the component body. A function nobody compares or subscribes to needs no
// factory: leave it plain.
// client/tests/workspace-callbacks.test.ts keeps App.tsx on this pattern.

export type RightMode = "side" | "workbench" | "files" | "screen" | "workspace" | "terminal" | "plugin" | "closed";
export type CoveredMode = Exclude<RightMode, "workspace" | "closed">;
export type WorkspaceTool = "profile" | "settings" | "files" | "capabilities" | "schedules" | "operations" | "resources" | "archives" | "usage";
type Setter<T> = Dispatch<SetStateAction<T>>;
type Navigation = RefObject<{ selected: string; visible: boolean; connection: HubConnection }>;
type OpenWorkbench = (home?: boolean) => Promise<WorkbenchController>;
type ReadingScroll = ReturnType<typeof createReadingScroll>;
type Rows = Virtualizer<HTMLDivElement, HTMLElement>;

/** What the Host last said about this device and its terminal. Only the Host's own desktop App may switch it on. */
export type TerminalAccess = { connection: HubConnection; allowed: boolean; canManage?: boolean };
export const createTerminalAccessUpdate = (connection: HubConnection, setAccess: Setter<TerminalAccess>, allowed: boolean) =>
  () => setAccess(allowed ? { connection, allowed, canManage: true } : { connection, allowed });

export const createRowAnchor = (steers: ReadonlyMap<string, string>, groups: ReadonlyMap<string, string>) =>
  (id: string) => steers.get(id) ?? groups.get(id) ?? id;

export const createRowKey = (groups: ReadonlyMap<string, { key: string }>) =>
  (message: Message) => groups.get(message.id)?.key ?? messageRowKey(message);

export const createMessageKey = (messages: readonly Message[], rowKey: (message: Message) => string) =>
  (index: number) => rowKey(messages[index]!);

export const createPiCommandReceiver = (connection: HubConnection, setPiCommands: Setter<{ scope: string; values: PiSessionCommand[] }>) =>
  (conversationId: string, botId: string, values: PiSessionCommand[]) => {
    setPiCommands(previous => {
      const scope = `${connection.identity.hubPublicKey}:${conversationId}:${botId}`;
      if (!values.length && previous.scope !== scope) return previous;
      if (previous.scope === scope && JSON.stringify(previous.values) === JSON.stringify(values)) return previous;
      return { scope, values };
    });
  };

export const createPanelScope = (hubPublicKey: string | undefined, deviceId: string, userId: string | undefined) =>
  (conversationId: string) => JSON.stringify([hubPublicKey, deviceId, userId, conversationId]);

export const createRightModeSetter = (scope: string, setRightModes: Setter<ReadonlyMap<string, RightMode>>) =>
  (mode: RightMode) => {
    setRightModes(previous => {
      if ((previous.get(scope) ?? "side") === mode) return previous;
      const next = new Map(previous);
      if (mode === "side") next.delete(scope); else next.set(scope, mode);
      return next;
    });
  };

export const createPanelAvailable = (canRetainPanel: boolean, panelScope: (conversationId: string) => string,
  conversationIds: ReadonlySet<string>, installed: Readonly<Record<string, { enabled?: boolean } | undefined>>) =>
  (scope: string, panel: { pluginId: string; conversationId: string }) =>
    canRetainPanel && scope === panelScope(panel.conversationId) && (!panel.conversationId || conversationIds.has(panel.conversationId))
    && !!installed[panel.pluginId]?.enabled;

export function createWorkspacePanelAvailable(
  canRetainPanel: boolean, panelScope: (conversationId: string) => string, conversationIds: ReadonlySet<string>,
  installed: Readonly<Record<string, InstalledPluginRecord>>, registry: Pick<PluginRegistry, "isCommunityActive">,
  visible: boolean,
) {
  const available = createPanelAvailable(canRetainPanel, panelScope, conversationIds, installed);
  return (scope: string, panel: { pluginId: string; conversationId: string; community?: InstalledPluginRecord }) =>
    available(scope, panel) && (panel.community ? visible && registry.isCommunityActive(panel.community)
      : !!installed[panel.pluginId]?.manifest.official);
}

export const createOpenWorkbench = ({ expandPane, setSidebar, setDetails, closeSearch, setRightMode, ensure }: {
  expandPane?: () => void; setSidebar: Setter<boolean>; setDetails: Setter<boolean>; closeSearch: () => void;
  setRightMode: (mode: RightMode) => void; ensure: OpenWorkbench;
}): OpenWorkbench => async (home = false) => {
  expandPane?.();
  // A portrait launch can leave the mobile inbox selected behind the wide chat.
  setSidebar(false); setDetails(false); closeSearch(); setRightMode("workbench");
  return ensure(home);
};

export const createWorkbenchErrorReporter = ({ navigation, connection, selected, userId, locale, setError }: {
  navigation: Navigation; connection: HubConnection; selected: string; userId: string | undefined; locale: Locale; setError: Setter<string>;
}) => (cause: unknown) => {
  const current = navigation.current;
  // Opening can finish after navigation. Its error belongs to the originating
  // Host/user/conversation, never the interface the user switched to.
  if (current.connection === connection && current.selected === selected && connection.state.user?.id === userId)
    setError(workbenchErrorText(cause instanceof Error ? cause.message : "workbench_unavailable", locale));
};

export const createFilePreviewOpener = ({ navigation, connection, selected, userId, openWorkbench, reportError }: {
  navigation: Navigation; connection: HubConnection; selected: string; userId: string | undefined;
  openWorkbench: OpenWorkbench; reportError: (cause: unknown) => void;
}) => (file: WorkbenchFile) => {
  const check = () => {
    const current = navigation.current;
    if (current.connection !== connection || current.selected !== selected || !current.visible || connection.state.user?.id !== userId)
      throw new Error("workbench_cancelled");
  };
  void (async () => {
    check();
    const controller = await openWorkbench();
    await controller.openFilePreview(file, check);
  })().catch(cause => {
    if (cause instanceof Error && cause.message === "workbench_cancelled") return;
    reportError(cause);
  });
};

export const createWorkbenchEntry = (openWorkbench: OpenWorkbench) => ({
  openChart: async (source: WorkbenchSource) => { const controller = await openWorkbench(); await controller.openChart(source); },
  openBrowser: async (url: string) => { const controller = await openWorkbench(); await controller.openBrowser(url); },
  openImage: async (file: File, attachmentId?: string) => {
    const controller = await openWorkbench();
    try {
      await controller.openImage(file, { attachmentId });
    } catch (cause) {
      const code = cause instanceof Error ? cause.message : "workbench_unavailable";
      controller.setError(code);
      throw cause;
    }
  },
});

export const createCloseWorkspace = ({ setOpen, covers, scope, rightMode, screenOpened, filesEligible, terminalEligible, pluginEnabled, setRightMode }: {
  setOpen: (open: boolean) => void; covers: RefObject<Map<string, CoveredMode>>; scope: string; rightMode: RightMode;
  screenOpened: boolean; filesEligible: boolean; terminalEligible: boolean; pluginEnabled: boolean; setRightMode: (mode: RightMode) => void;
}) => () => {
  setOpen(false);
  // Whatever the rail was in front of shows again.
  const covered = covers.current.get(scope); covers.current.delete(scope);
  const unavailable = covered === "screen" && !screenOpened || covered === "files" && !filesEligible
    || covered === "terminal" && !terminalEligible || covered === "plugin" && !pluginEnabled;
  if (rightMode === "workspace") setRightMode(unavailable ? "side" : covered ?? "side");
};

export const createToggleWorkspace = ({ workspaceVisible, closeWorkspace, details, setDetails, workbenchVisible, revokeDesign, filesVisible, sideVisible,
  screenVisible, terminalVisible, pluginSideVisible, covers, scope, setRightMode, takesFocus, setOpen }: {
  workspaceVisible: boolean; closeWorkspace: () => void; details: boolean; setDetails: Setter<boolean>; workbenchVisible: boolean; revokeDesign: () => void;
  filesVisible: boolean; sideVisible: boolean; screenVisible: boolean; terminalVisible: boolean; pluginSideVisible: boolean;
  covers: RefObject<Map<string, CoveredMode>>; scope: string; setRightMode: (mode: RightMode) => void; takesFocus: RefObject<boolean>; setOpen: (open: boolean) => void;
}) => () => {
  if (workspaceVisible) { closeWorkspace(); return; }
  if (details) setDetails(false);
  // Another panel is showing: the rail goes in front of it and closes nothing. A side conversation keeps its
  // session, draft and attachments, and the remote screen and terminal stay connected.
  if (workbenchVisible) revokeDesign();
  if (workbenchVisible || filesVisible || sideVisible || screenVisible || terminalVisible || pluginSideVisible) {
    covers.current.set(
      scope,
      workbenchVisible ? "workbench" : filesVisible ? "files" : screenVisible ? "screen" : terminalVisible ? "terminal" : pluginSideVisible ? "plugin" : "side",
    );
    setRightMode("workspace");
  }
  takesFocus.current = true;
  setOpen(true);
};

export const createToggleSide = ({ sideVisible, close, open, sideTrigger, workbenchTrigger, setRightMode, setDetails, closeSearch }: {
  sideVisible: boolean; close: () => unknown; open: () => unknown; sideTrigger: RefObject<HTMLElement | null>; workbenchTrigger: RefObject<HTMLElement | null>;
  setRightMode: (mode: RightMode) => void; setDetails: Setter<boolean>; closeSearch: () => void;
}) => () => {
  if (sideVisible) { void close(); (sideTrigger.current ?? workbenchTrigger.current)?.focus(); }
  else { setRightMode("side"); setDetails(false); closeSearch(); void open(); }
};

export const createReplyWidthMeasure = (virtualizer: Rows) => ({ measure: (row: Element | null | undefined) => {
  if (!(row instanceof HTMLElement) || !row.isConnected) return;
  const index = virtualizer.indexFromElement(row);
  if (index >= 0) virtualizer.resizeItem(index, row.offsetHeight);
} });

export const createTailMeasure = (virtualizer: Rows, setTailElement: Setter<HTMLElement | null>) =>
  (node: HTMLElement | null) => {
    virtualizer.measureElement(node);
    setTailElement(node);
  };

const noSubscription = () => {};
export const createControllerSubscriber = (controller: WorkbenchController | undefined) =>
  (listener: () => void) => controller?.subscribe(listener) ?? noSubscription;

export const createDraftStatusReader = ({ draft, controller, deviceId, selected, workbenchVisible }: {
  draft: Parameters<typeof workbenchDraftStatus>[0] | undefined; controller: WorkbenchController | undefined;
  deviceId: string; selected: string; workbenchVisible: boolean;
}) => (): WorkbenchDraftStatus | undefined => {
  if (!draft) return undefined;
  const snapshot = controller?.getSnapshot();
  return workbenchDraftStatus(
    draft,
    deviceId,
    selected,
    snapshot ? {
      visible: workbenchVisible && !!controller?.isVisible,
      ready: snapshot.ready,
      conversationId: controller?.conversationId,
      tabs: snapshot.layout.tabs,
      closed: snapshot.layout.closed,
    } : undefined,
  );
};

type NativeRestoreState = { restoreRichNative?: (messages: Message[]) => void; draft: string; ready: boolean; archived: boolean; change: (text: string) => void };
type ClearedSend = { cleared?: boolean; conversationId: string; version: number; text: string };
/** The direct send whose text has already left the composer, unless its draft changed again. */
export function clearedDirectSend<T extends ClearedSend>(sent: T | undefined, versions: ReadonlyMap<string, number>, conversationId: string): T | undefined {
  return sent?.cleared && sent.conversationId === conversationId && sent.version === (versions.get(conversationId) ?? 0) ? sent : undefined;
}
export const createNativeContext = ({ capability, editable, connection, currentSelection, state, directSend, draftVersions, sendBusy, deferred, composer }: {
  capability: NativeInputCapability | undefined; editable: boolean; connection: HubConnection; currentSelection: RefObject<string>;
  state: RefObject<NativeRestoreState>; directSend: RefObject<ClearedSend | undefined>; draftVersions: RefObject<ReadonlyMap<string, number>>;
  sendBusy: RefObject<unknown>; deferred: RefObject<Map<string, Message>>; composer: RefObject<HTMLTextAreaElement | null>;
}) => ({
  capability, editable,
  draftText: (conversationId: string) => currentSelection.current === conversationId && state.current.ready
    ? clearedDirectSend(directSend.current, draftVersions.current, conversationId)?.text ?? state.current.draft : undefined,
  restore: (message: Message) => {
    if (sendBusy.current) { deferred.current.set(message.id, message); return; }
    const latest = state.current;
    if (currentSelection.current !== message.conversationId || !latest.ready || connection.isReadOnly || latest.archived) return;
    if (message.blocks.some(block => "attachmentId" in block)) return latest.restoreRichNative?.([message]);
    latest.change(`${blocksText(message.blocks)}${latest.draft ? `\n\n${latest.draft}` : ""}`);
    composer.current?.focus({ preventScroll: true });
  },
});

type SelectOnHost = (hostId: string, target: { kind: "select"; conversationId: string }) => void;
export const createGroupRemoteSessionOpener = (select: SelectOnHost | undefined) =>
  (hostId: string, conversationId: string) => select?.(hostId, { kind: "select", conversationId });

export const createMessageLocator = ({ cache, hosts, openTarget: openTargetRef, setError, followLatest, setShowLatest, setFocusTarget }: {
  cache: ClientCache; hosts: RefObject<readonly { id: string; connection: HubConnection }[] | undefined>;
  openTarget: RefObject<((hostId: string, conversationId: string, messageId?: string) => void) | undefined>; setError: Setter<string>;
  followLatest: RefObject<boolean>; setShowLatest: Setter<boolean>; setFocusTarget: (target: { conversationId: string; messageId: string }) => void;
}) => (conversationId: string, messageId: string, sourceHostId?: string) => {
  if (sourceHostId) {
    const target = hosts.current?.find((entry) => entry.connection.identity.hubPublicKey && botMessageHostId(entry.connection.identity.hubPublicKey) === sourceHostId);
    const openTarget = openTargetRef.current;
    if (!target || !openTarget) { setError(t("原消息位于其他主机")); return; }
    void target.connection.cache.messageStatus(conversationId, messageId).then((status) => {
      if (!status || status === "deleted") { setError(t("原消息已删除或当前不可访问")); return; }
      openTarget(target.id, conversationId, messageId);
    }).catch((error) => setError(error instanceof Error ? error.message : String(error)));
    return;
  }
  void cache.messageStatus(conversationId, messageId).then(status => {
    if (!status || status === "deleted") { setError(t("原消息已删除或当前不可访问")); return; }
    followLatest.current = false; setShowLatest(true); setFocusTarget({ conversationId, messageId });
  }).catch(error => setError(error instanceof Error ? error.message : String(error)));
};

export const createElementReader = <T extends Element>(element: RefObject<T | null>) => () => element.current;

type RailPosition = { index: number; atBottom: boolean };
export const createRailPositionSync = ({ enabled, railCount, messageCount, scroll, historyRows, readingScroll, virtualizer, setRailPosition }: {
  enabled: boolean; railCount: number; messageCount: number; scroll: RefObject<HTMLDivElement | null>; historyRows: RefObject<HTMLDivElement | null>;
  readingScroll: ReadingScroll; virtualizer: Rows; setRailPosition: Setter<RailPosition>;
}) => () => {
  if (!enabled || railCount < 2) return;
  const node = scroll.current;
  if (!node || !messageCount) return;
  const history = historyRows.current;
  const origin = history
    ? history.getBoundingClientRect().top - node.getBoundingClientRect().top + node.scrollTop - node.clientTop + readingScroll.shift
    : 0;
  const next = resolveRailScrollAnchor({
    scrollTop: node.scrollTop,
    scrollHeight: node.scrollHeight,
    clientHeight: node.clientHeight,
    shift: readingScroll.shift,
    origin,
    messageCount,
    virtualItems: virtualizer.getVirtualItems(),
  });
  setRailPosition((prev) => prev.index === next.index && prev.atBottom === next.atBottom ? prev : next);
};

export const createRailJump = ({ selected, messageCount, scroll, finishTouch, followLatest, scrollingTowardLatest, setFocusTarget, setShowLatest, setRailPosition }: {
  selected: string; messageCount: number; scroll: RefObject<HTMLDivElement | null>; finishTouch: () => void; followLatest: RefObject<boolean>;
  scrollingTowardLatest: RefObject<boolean>; setFocusTarget: (target: { conversationId: string; messageId: string } | undefined) => void;
  setShowLatest: Setter<boolean>; setRailPosition: Setter<RailPosition>;
}) => (item: MessageRailItem) => {
  if (!selected) return;
  const node = scroll.current;
  const canScroll = !!node && node.scrollHeight > node.clientHeight + 2;
  const atBottom = item.index >= messageCount - 1;
  if (!canScroll) {
    setFocusTarget(undefined);
    finishTouch();
    followLatest.current = true;
    scrollingTowardLatest.current = false;
    setShowLatest(false);
    setRailPosition({ index: item.index, atBottom });
    return;
  }
  if (atBottom) {
    setFocusTarget(undefined);
    finishTouch();
    followLatest.current = true;
    scrollingTowardLatest.current = false;
    setShowLatest(false);
    setRailPosition({ index: item.index, atBottom: true });
    node.scrollTop = node.scrollHeight;
    return;
  }
  followLatest.current = false;
  scrollingTowardLatest.current = false;
  setShowLatest(true);
  setRailPosition({ index: item.index, atBottom: false });
  setFocusTarget({ conversationId: selected, messageId: item.id });
};

export const createQuoteImage = (latest: RefObject<(file: File) => string | undefined>) => (file: File) => latest.current(file);

export const createUsageOverviewCloser = (close: (() => void) | undefined, setLocal: Setter<boolean>) => () => {
  if (close) close();
  else setLocal(false);
};

export const createWorkspaceToolOpener = ({ setSettingsFromMenu, setSettingsSection, setSettings, setFileCenter, setDetailBot, setCapabilities, setScheduledTasks, setOperations,
  resourcesReturnFocus, workspaceTrigger, setResourcesOpen, setArchives, openUsageOverview }: {
  setSettingsFromMenu: Setter<boolean>; setSettingsSection: (section: "general") => void; setSettings: Setter<boolean>; setFileCenter: Setter<boolean>; setDetailBot: Setter<string | undefined>; setCapabilities: Setter<boolean>;
  setScheduledTasks: Setter<"create" | "list" | undefined>; setOperations: Setter<boolean>; resourcesReturnFocus: RefObject<HTMLElement | null>;
  workspaceTrigger: RefObject<HTMLButtonElement | null>; setResourcesOpen: Setter<boolean>; setArchives: Setter<boolean>; openUsageOverview?: () => void;
}) => (tool: WorkspaceTool) => {
  if (tool === "profile" || tool === "settings") { setSettingsFromMenu(false); setSettingsSection("general"); setSettings(true); }
  else if (tool === "files") setFileCenter(true);
  else if (tool === "capabilities") { setDetailBot(undefined); setCapabilities(true); }
  else if (tool === "schedules") setScheduledTasks("list");
  else if (tool === "operations") setOperations(true);
  else if (tool === "resources") { resourcesReturnFocus.current = workspaceTrigger.current; setResourcesOpen(true); }
  else if (tool === "archives") setArchives(true);
  else if (tool === "usage") openUsageOverview?.();
};
