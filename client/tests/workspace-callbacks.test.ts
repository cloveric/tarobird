import { readFileSync } from "node:fs";
import { describe, expect, it, vi } from "vitest";
import type { HubConnection } from "../src/connection.js";
import { retainedScopes } from "./retained-scopes.js";
import { createFocusWaitingNode, createNodeStatus, createUnsavedGuard, createWaitingNodeOpener } from "../src/teamwork/canvas-callbacks.js";
import { createCloseWorkspace, createDraftStatusReader, createFilePreviewOpener, createNativeContext, createOpenWorkbench, createPanelAvailable, createPanelScope, createWorkspacePanelAvailable,
  createPiCommandReceiver, createRailJump, createRightModeSetter, createRowAnchor, createToggleWorkspace, createWorkbenchErrorReporter, createWorkspaceToolOpener,
  type CoveredMode, type RightMode } from "../src/workspace-callbacks.js";

/** Replaced only when the chat, Bot or connection changes. */
const FILES_PANEL = [
  "WorkspaceFilesPanel.fetchDir [botId, connection, conversationId, pruneDeletedDir]",
  "WorkspaceFilesPanel.fetchPreview [botId, connection, conversationId]",
  "WorkspaceFilesPanel.pruneDeletedDir [updateExpanded]",
  "WorkspaceFilesPanel.refreshExpanded [fetchDir]",
  "WorkspaceFilesPanel.triggerManualRefresh [refreshExpanded]",
];
/** Of the edge functions, whatever replaces one also replaces those listed after
 * it here: unavailableInBrowser, edgeLabel, effectiveEdgeStatus, edgeLabelWidth.
 * The one exception is a changed browser route, which is rare. The others follow
 * the target, its connection or the phone view. The browser test covers the
 * pairs measured so far; this list does not prove that no other pair exists. */
const TEAMWORK = [
  "TeamworkWorkspace.addNodeToCanvas [updateConfig]",
  "TeamworkWorkspace.answerWaitingTextQuestion [target, phoneView, phoneReady]",
  "TeamworkWorkspace.connectNodes [updateConfig]",
  "TeamworkWorkspace.edgeLabel [nodeById, unavailableInBrowser, config.edges, activeRun?.status, phoneView]",
  "TeamworkWorkspace.edgeLabelWidth [config.edges, effectiveEdgeStatus, edgeLabel, activeRun]",
  "TeamworkWorkspace.effectiveEdgeStatus [nodeById, effectiveNodeStatus, edgePermissionByEdgeId, activeRun]",
  "TeamworkWorkspace.fitNodesToView [phoneView]",
  "TeamworkWorkspace.handleReplaceNodeAgent [updateConfig]",
  "TeamworkWorkspace.loadWorkflows [fitNodesToView, target, resetAssistant, phoneView]",
  "TeamworkWorkspace.resetToBlankWorkflow [resetAssistant]",
  "TeamworkWorkspace.selectAssistantEditor [clearAssistantThread]",
  "TeamworkWorkspace.syncCommandBarLayout [phoneView]",
  "TeamworkWorkspace.unavailableInBrowser [hosts, browserUnavailablePeers]",
  "TeamworkWorkspace.updateConfig [phoneView]",
];
const component = (body: string) => retainedScopes(`function View() { ${body} }`);

describe("render scope retention", () => {
  it.each([
    ["a callback", "const a = useCallback(() => x, [x]);"],
    ["a namespaced hook", "const a = React.useCallback(() => x, [x]);"],
    ["a wrapped function", "const a = useCallback((() => x) as Open, [x]);"],
    ["a function named first", "const f = () => x; const a = useCallback(f, [x]);"],
    ["a function declaration", "function f() { return x; } const a = useCallback(f, [x]);"],
    ["a memoized function", "const a = useMemo(() => () => x, [x]);"],
    ["a function on a memoized object", "const a = useMemo(() => x ? { open: () => x } : undefined, [x]);"],
    ["a method on a memoized object", "const a = useMemo(() => ({ open() { return x; } }), [x]);"],
    ["an object passed through a call", "const a = useMemo(() => Object.freeze({ open: () => x }), [x]);"],
    ["functions made in a loop", "const a = useMemo(() => xs.map(x => () => x + y), [xs, y]);"],
    ["a function handed to a constructor function", "const a = useMemo(() => createReadingScroll(() => rows.current), [connection]);"],
    ["a returned local function", "const a = useMemo(() => { const f = () => x; return f; }, [x]);"],
    ["a component function returned from a memo", "const f = () => x; const a = useMemo(() => f, [x]);"],
    ["a component function handed to a factory", "const f = () => x; const a = useMemo(() => createReader({ f }), [x]);"],
    ["a factory call given to useCallback", "const a = useCallback(createReader(() => x), [x]);"],
    ["a function that starts a reduction", "const a = useMemo(() => xs.reduce(add, { read: () => x }), [xs, x]);"],
    ["a function kept by another builder option", "const a = useMemo(() => buildMessageRailItems(rows, { open: () => x }), [rows, x]);"],
    ["missing dependencies", "const a = useCallback(() => x);"],
  ])("recognizes %s that keeps a render alive", (_name, body) => { expect(component(body)).toHaveLength(1); });
  it("follows a renamed hook", () => {
    expect(retainedScopes(`import { useCallback as keep } from "react"; function View() { const a = keep(() => x, [x]); }`)).toEqual(["View.a [x]"]);
  });
  it.each([
    ["a callback that is never replaced", "const a = useCallback(() => setX(1), []);"],
    ["plain data", "const a = useMemo(() => new Map(x.map(y => [y.id, y])), [x]);"],
    ["options of a synchronous builder", "const a = useMemo(() => buildMessageRailItems(rows, { botName: id => names.get(id) }), [rows, names]);"],
    ["a sorted copy", "const a = useMemo(() => [...x].sort((a, b) => a - b), [x]);"],
    ["a helper used only while computing", "const a = useMemo(() => { const f = () => x; return f(); }, [x]);"],
    ["a parenthesized call of a helper", "const a = useMemo(() => { const f = () => x; return (f)(); }, [x]);"],
    ["a component function called while computing", "const f = () => x; const a = useMemo(() => f() + 1, [x]);"],
    ["constant empty dependencies", "const a = useCallback(() => setX(1), [] as const);"],
    ["a module-level factory", "const a = useMemo(() => createThing({ x }), [x]);"],
    ["a plain function", "const a = () => x;"],
  ])("accepts %s", (_name, body) => { expect(component(body)).toEqual([]); });

  const scopes = (path: string) => retainedScopes(readFileSync(new URL(`../src/${path}`, import.meta.url), "utf8")).sort();
  it("keeps App.tsx free of them; create the function in workspace-callbacks.ts instead", () => {
    expect(scopes("App.tsx")).toEqual([]);
  });
  // These two still memoize functions in the component. Old renders chain up when
  // two such functions can each be replaced without the other, so an entry names
  // its exact dependencies. Before adding or widening one, prefer a plain
  // function, or a module-level factory when something compares its identity.
  it("lists what the files panel may memoize: it changes with the chat or connection", () => {
    expect(scopes("WorkspaceFilesPanel.tsx")).toEqual(FILES_PANEL);
  });
  it("lists what the Team work canvas may memoize", () => {
    expect(scopes("teamwork/TeamworkWorkspace.tsx")).toEqual(TEAMWORK);
  });
});

const ref = <T,>(current: T) => ({ current });
const host = (userId = "owner") => ({ state: { user: { id: userId } }, isReadOnly: false }) as unknown as HubConnection;

describe("workspace functions", () => {
  it("prefers the steered reply over a background group for a row", () => {
    const anchor = createRowAnchor(new Map([["a", "steer"]]), new Map([["a", "group"], ["b", "group"]]));
    expect([anchor("a"), anchor("b"), anchor("c")]).toEqual(["steer", "group", "c"]);
  });
  it("writes the panel choice only to its own conversation", () => {
    let modes: ReadonlyMap<string, RightMode> = new Map([["other", "files"]]);
    const set = createRightModeSetter("mine", next => { modes = typeof next === "function" ? next(modes) : next; });
    set("workbench"); expect([...modes]).toEqual([["other", "files"], ["mine", "workbench"]]);
    const same = modes; set("workbench"); expect(modes).toBe(same);
    set("side"); expect([...modes]).toEqual([["other", "files"]]);
  });
  it("keeps a late workbench error in the conversation that asked for it", () => {
    const connection = host(), navigation = ref({ selected: "first", visible: true, connection }), setError = vi.fn();
    const report = createWorkbenchErrorReporter({ navigation, connection, selected: "first", userId: "owner", locale: "zh", setError });
    navigation.current = { selected: "second", visible: true, connection };
    report(new Error("workbench_unavailable")); expect(setError).not.toHaveBeenCalled();
    navigation.current = { selected: "first", visible: true, connection };
    report(new Error("workbench_unavailable")); expect(setError).toHaveBeenCalledOnce();
  });
  it("cancels a file preview when the user has moved to another conversation", async () => {
    const connection = host(), navigation = ref({ selected: "first", visible: true, connection }), reportError = vi.fn(), preview = vi.fn();
    const openWorkbench = vi.fn(async () => ({ openFilePreview: async (_file: unknown, check: () => void) => { check(); preview(); } }) as never);
    const open = createFilePreviewOpener({ navigation, connection, selected: "first", userId: "owner", openWorkbench, reportError });
    open({} as never); await vi.waitFor(() => expect(preview).toHaveBeenCalledOnce());
    navigation.current = { selected: "second", visible: true, connection };
    open({} as never); await new Promise(resolve => setTimeout(resolve, 0));
    expect(openWorkbench).toHaveBeenCalledOnce(); expect(preview).toHaveBeenCalledOnce(); expect(reportError).not.toHaveBeenCalled();
  });
  it("opens the workbench for the conversation it was created for", async () => {
    const calls: string[] = [], log = (name: string) => (value?: unknown) => { calls.push(value === undefined ? name : `${name}:${String(value)}`); };
    await createOpenWorkbench({ expandPane: log("expand"), setSidebar: log("sidebar"), setDetails: log("details"), closeSearch: log("search"),
      setRightMode: log("mode"), ensure: async home => { calls.push(`ensure:${String(home)}`); return {} as never; } })();
    expect(calls).toEqual(["expand", "sidebar:false", "details:false", "search", "mode:workbench", "ensure:false"]);
  });
  it("puts the rail in front of the open panel and shows that panel again", () => {
    const covers = ref(new Map<string, CoveredMode>()), setRightMode = vi.fn(), setOpen = vi.fn(), revokeDesign = vi.fn(), takesFocus = ref(false);
    const panels = { workbenchVisible: false, filesVisible: false, sideVisible: false, screenVisible: true, terminalVisible: false, pluginSideVisible: false };
    const close = (screenOpened: boolean) => createCloseWorkspace({ setOpen, covers, scope: "chat", rightMode: "workspace", screenOpened, filesEligible: true, terminalEligible: true, pluginEnabled: false, setRightMode });
    const toggle = createToggleWorkspace({ ...panels, workspaceVisible: false, closeWorkspace: close(true), details: false, setDetails: vi.fn(), revokeDesign, covers, scope: "chat", setRightMode, takesFocus, setOpen });
    toggle(); expect(covers.current.get("chat")).toBe("screen"); expect(setRightMode).toHaveBeenLastCalledWith("workspace");
    expect(takesFocus.current).toBe(true); expect(setOpen).toHaveBeenLastCalledWith(true); expect(revokeDesign).not.toHaveBeenCalled();
    close(true)(); expect(setRightMode).toHaveBeenLastCalledWith("screen"); expect(covers.current.size).toBe(0);
    toggle(); close(false)(); expect(setRightMode).toHaveBeenLastCalledWith("side");
  });
  it("offers the draft for native input until its send has cleared the composer", () => {
    const sent = { cleared: true, conversationId: "chat", version: 2, text: "sent" }, versions = new Map([["chat", 2]]), change = vi.fn();
    const deferred = ref(new Map()), sendBusy = ref(false), selected = ref("chat");
    const context = createNativeContext({ capability: undefined, editable: true, connection: host(), currentSelection: selected,
      state: ref({ draft: "typed", ready: true, archived: false, change }), directSend: ref(sent), draftVersions: ref(versions), sendBusy, deferred, composer: ref(null) });
    expect(context.draftText("chat")).toBe("sent"); versions.set("chat", 3); expect(context.draftText("chat")).toBe("typed"); expect(context.draftText("other")).toBeUndefined();
    const message = { id: "m", conversationId: "chat", blocks: [{ type: "text", text: "back" }] } as never;
    context.restore(message); expect(change).toHaveBeenCalledWith("back\n\ntyped");
    sendBusy.current = true; context.restore(message); expect(deferred.current.size).toBe(1); expect(change).toHaveBeenCalledOnce();
  });
  it("opens each workspace tool", () => {
    const calls: string[] = [], log = (name: string) => (value?: unknown) => { calls.push(`${name}:${String(value)}`); };
    const trigger = {} as HTMLButtonElement, resourcesReturnFocus = ref<HTMLElement | null>(null);
    const open = createWorkspaceToolOpener({ setSettingsFromMenu: log("menu"), setSettingsSection: log("section"), setSettings: log("settings"), setFileCenter: log("files"),
      setDetailBot: log("bot"), setCapabilities: log("capabilities"), setScheduledTasks: log("schedules"), setOperations: log("operations"), resourcesReturnFocus,
      workspaceTrigger: ref(trigger), setResourcesOpen: log("resources"), setArchives: log("archives"), openUsageOverview: () => calls.push("usage") });
    for (const tool of ["settings", "files", "capabilities", "schedules", "operations", "resources", "archives", "usage"] as const) open(tool);
    expect(calls).toEqual(["menu:false", "section:general", "settings:true", "files:true", "bot:undefined", "capabilities:true", "schedules:list", "operations:true", "resources:true", "archives:true", "usage"]);
    expect(resourcesReturnFocus.current).toBe(trigger);
  });
  it("separates panel state by Host, device, user and conversation", () => {
    const scopes = [["hub", "device", "user"], ["other", "device", "user"], ["hub", "other", "user"], ["hub", "device", "other"]].map(([hub, device, user]) => createPanelScope(hub, device!, user)("chat"));
    expect(new Set([...scopes, createPanelScope("hub", "device", "user")("second")]).size).toBe(5);
    expect(createPanelScope("hub", "device", "user")("chat")).toBe(scopes[0]);
  });
  it("shows a plugin panel only for an enabled plugin in its own, still present conversation", () => {
    const scope = createPanelScope("hub", "device", "user"), panel = { pluginId: "notes", conversationId: "chat" }, chats = new Set(["chat"]), on = { notes: { enabled: true } };
    expect(createPanelAvailable(true, scope, chats, on)(scope("chat"), panel)).toBe(true);
    expect(createPanelAvailable(true, scope, chats, on)(scope("second"), panel)).toBe(false);
    expect(createPanelAvailable(false, scope, chats, on)(scope("chat"), panel)).toBe(false);
    expect(createPanelAvailable(true, scope, new Set(), on)(scope("chat"), panel)).toBe(false);
    expect(createPanelAvailable(true, scope, chats, { notes: { enabled: false } })(scope("chat"), panel)).toBe(false);
    expect(createPanelAvailable(true, scope, new Set(), on)(scope(""), { ...panel, conversationId: "" })).toBe(true);
  });
  it("retains official panels but checks visibility and active approval for community panels", () => {
    const scope = createPanelScope("hub", "device", "user"), chat = scope("chat");
    const panel = { pluginId: "notes", conversationId: "chat" };
    type Entry = Parameters<typeof createWorkspacePanelAvailable>[3][string];
    const official = { enabled: true, manifest: { official: true } } as Entry;
    const community = { enabled: true, manifest: { official: false } } as Entry;
    const registry = { isCommunityActive: (entry: Entry) => entry === community };
    const available = (entry: Entry, visible: boolean) =>
      createWorkspacePanelAvailable(true, scope, new Set(["chat"]), { notes: entry }, registry, visible);
    expect(available(official, false)(chat, panel)).toBe(true);
    expect(available(community, true)(chat, panel)).toBe(false);
    expect(available(community, false)(chat, { ...panel, community })).toBe(false);
    expect(available(community, true)(chat, { ...panel, community })).toBe(true);
    expect(available(community, true)(chat, { ...panel, community: { ...community } })).toBe(false);
    expect(available(community, true)(scope("other"), { ...panel, community })).toBe(false);
  });
  it("keeps session commands with their own Host, chat and Bot", () => {
    type Commands = Parameters<Parameters<typeof createPiCommandReceiver>[1]>[0];
    let state: Exclude<Commands, (...args: never[]) => unknown> = { scope: "", values: [] };
    const receive = createPiCommandReceiver({ identity: { hubPublicKey: "hub" } } as unknown as HubConnection, next => { state = typeof next === "function" ? next(state) : next; });
    const commands = [{ name: "plan" }] as never;
    receive("chat", "bot", commands); expect(state).toEqual({ scope: "hub:chat:bot", values: commands });
    const same = state; receive("chat", "bot", [{ name: "plan" }] as never); expect(state).toBe(same);
    receive("second", "bot", []); expect(state).toBe(same);
    receive("chat", "bot", []); expect(state).toEqual({ scope: "hub:chat:bot", values: [] });
  });
  it("reads a workbench draft's status from the live panel", () => {
    const draft = { context: { kind: "file", target: { deviceId: "device", tabId: "tab", windowId: "window" } } } as never;
    const controller = { isVisible: true, conversationId: "chat", getSnapshot: () => ({ ready: true, layout: { tabs: [], closed: [] } }) } as never;
    const read = (over: object) => createDraftStatusReader({ draft, controller, deviceId: "device", selected: "chat", workbenchVisible: true, ...over })();
    expect(read({ draft: undefined })).toBeUndefined(); expect(read({ deviceId: "other" })).toBe("foreign-device");
    expect(read({ controller: undefined })).toBe("panel-closed"); expect(read({ selected: "second" })).toBe("panel-closed"); expect(read({})).toBe("missing");
  });
  it("jumps from the message rail to a row, or back to following the end", () => {
    const setFocusTarget = vi.fn(), setShowLatest = vi.fn(), setRailPosition = vi.fn(), finishTouch = vi.fn(), followLatest = ref(true), scrollingTowardLatest = ref(true);
    const node = { scrollHeight: 900, clientHeight: 300, scrollTop: 0 } as HTMLDivElement;
    const jump = (over: object = {}) => createRailJump({ selected: "chat", messageCount: 10, scroll: ref(node), finishTouch, followLatest, scrollingTowardLatest, setFocusTarget, setShowLatest, setRailPosition, ...over });
    jump()({ id: "third", index: 2 } as never);
    expect(setFocusTarget).toHaveBeenLastCalledWith({ conversationId: "chat", messageId: "third" }); expect(followLatest.current).toBe(false); expect(setShowLatest).toHaveBeenLastCalledWith(true);
    jump()({ id: "last", index: 9 } as never);
    expect(setFocusTarget).toHaveBeenLastCalledWith(undefined); expect(followLatest.current).toBe(true); expect(node.scrollTop).toBe(900); expect(setRailPosition).toHaveBeenLastCalledWith({ index: 9, atBottom: true });
    setFocusTarget.mockClear(); jump({ selected: "" })({ id: "third", index: 2 } as never); expect(setFocusTarget).not.toHaveBeenCalled();
  });
  it("asks before leaving a canvas with unsaved changes", () => {
    const ask = vi.fn(), leave = vi.fn();
    createUnsavedGuard(false, ask)(leave); expect(leave).toHaveBeenCalledOnce(); expect(ask).not.toHaveBeenCalled();
    createUnsavedGuard(true, ask)(leave); expect(leave).toHaveBeenCalledOnce(); expect(ask).toHaveBeenCalledWith({ run: leave });
  });
  it("brings a waiting node into view, or hands it to the phone view", () => {
    const setViewport = vi.fn(), focusPhoneNode = vi.fn(), box = (width: number, height: number) => ref({ getBoundingClientRect: () => ({ width, height }) } as HTMLElement);
    const nodes = Array.from({ length: 8 }, (_, i) => ({ id: `n${i}`, x: i * 400, y: 100 }));
    const focus = (over: object = {}) => createFocusWaitingNode({ phoneView: false, focusPhoneNode, configRef: ref({ nodes } as never), stageRef: box(1200, 800), focusCardWrapRef: ref(null), commandBarRef: ref(null), setViewport, zoom: 0.8, ...over });
    focus()("n3"); expect(setViewport).toHaveBeenLastCalledWith(expect.objectContaining({ zoom: 0.8, x: Math.round(600 - (1200 + 128) * 0.8) }));
    setViewport.mockClear(); focus()("missing"); focus({ stageRef: box(100, 100) })("n3"); expect(setViewport).not.toHaveBeenCalled();
    focus({ phoneView: true })("n3"); expect(focusPhoneNode).toHaveBeenCalledWith("n3"); expect(setViewport).not.toHaveBeenCalled();
  });
  it("shows a node's run, connection or missing permission", () => {
    const node = { id: "n", hostId: "h", hostPublicKey: "key" } as never, edges = [{ id: "e", fromNodeId: "m", toNodeId: "n" }] as never;
    const online = [{ host: { id: "h", publicKey: "key" }, connection: { state: { status: "online" } } }] as never;
    const run = (status: string, state: object) => ({ status, nodeStates: { n: state } }) as never;
    const status = (over: object = {}) => createNodeStatus({ hosts: online, activeRun: undefined, edges, permissions: new Map(), ...over })(node);
    expect(status()).toBe("idle"); expect(status({ hosts: [] })).toBe("disconnected");
    expect(status({ permissions: new Map([["e", { status: "missing" }]]) })).toBe("blocked"); expect(status({ permissions: new Map([["e", { status: "allowed" }]]) })).toBe("idle");
    expect(status({ hosts: [], activeRun: run("running", { status: "completed" }) })).toBe("completed"); expect(status({ hosts: [], activeRun: run("running", { status: "running" }) })).toBe("disconnected");
    expect(status({ activeRun: run("running", { status: "running" }) })).toBe("running"); expect(status({ activeRun: run("stopped", { status: "idle" }) })).toBe("not_started");
  });
  it("opens the asked waiting node, or the next one, and frames it after the card mounts", () => {
    const frames: (() => void)[] = []; vi.stubGlobal("window", { innerWidth: 700, requestAnimationFrame: (run: () => void) => frames.push(run) });
    try {
      const focusNode = vi.fn(), setFocusedNodeId = vi.fn(), setPanelOpen = vi.fn(), setPaletteOpen = vi.fn(), other = vi.fn();
      const waiting = ["a", "b"].map(id => ({ key: id, node: { id } })) as never[];
      const open = createWaitingNodeOpener({ waitingNodes: waiting, cardStates: {}, focusedNodeId: undefined, focusNode, setSelectedEdgeId: other, setSelectedNodeId: other, setTransitionNotice: other,
        setFrozenFocusSession: other, setCollapsedByUser: other, setPanelOpen, setPaletteOpen, setFocusedNodeId });
      open("b"); expect(setFocusedNodeId).toHaveBeenLastCalledWith("b"); expect(setPanelOpen).toHaveBeenCalledWith(true); expect(setPaletteOpen).toHaveBeenCalledWith(false);
      expect(focusNode).not.toHaveBeenCalled(); frames.shift()!(); frames.shift()!(); expect(focusNode.mock.calls).toEqual([["b"], ["b"]]);
      open(); expect(setFocusedNodeId).toHaveBeenLastCalledWith("a");
    } finally { vi.unstubAllGlobals(); }
  });
});
