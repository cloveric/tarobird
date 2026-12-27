import { useOpenCodeEfforts } from "./useOpenCodeEfforts.js";
import { PiModelSelect, PiModelCatalogNotice } from "./PiModelSelect.js";
import { DeepSeekModelCatalogNotice, deepSeekCatalogBlocked, deepSeekCreationCatalogUnavailableText, deepSeekCreationErrorText, deepSeekDesktopSourceUnavailableText } from "./DeepSeekModelCatalog.js";
import { ENGINE_SETTINGS_REPAIR_HINT } from "../../src/client-protocol/engine-settings.js";
import { deepSeekDefaultUnavailable } from "../../src/client-protocol/model.js";
import { DeepSeekSourceSelect } from "./DeepSeekSourceControl.js";
import type { DeepSeekConfigSource } from "../../src/state/deepseek-config-source.js";
import { EngineSettings } from "./EngineSettings.js";
import { CustomAgentCapabilityBadges, CustomAgentRegistrationDialog } from "./CustomAgentsSettings.js";
import { PermissionSelect } from "./PermissionSelect.js";
import { permissionOptions, type PermissionChoice } from "../../src/state/permission-options.js";
import { useCallback, useEffect, useId, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import { AlertTriangle, Bot as BotIcon, Check, Folder, FolderOpen, Plus, SquareTerminal } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import { BOT_CATALOG_DEFER_DEEPSEEK_QUERY, BOT_CATALOG_FAILURE_REASON_QUERY, BOT_CATALOG_WORKSPACE_METADATA_QUERY, type BotCatalog, type CreateBotInput } from "../../src/client-protocol/bots.js";
import { HostFolderBrowser, savedWorkspaceAddError, useSavedWorkspaces, useWorkspaceFolderPicker } from "./WorkspacePicker.js";
import { collectNewBotWorkspaceChoices, normalizeWorkspaceKey, otherBotsUsingWorkspace, privateWorkspaceOwners } from "./new-bot-workspace.js";
import type { Bot, HubConnection } from "./connection.js";
import { Avatar } from "./Avatar.js";
import { CreationWorkspace } from "./CreationWorkspace.js";
import { PhoneBotRole } from "./PhoneBotRole.js";
import { PhoneEnginePicker } from "./PhoneEnginePicker.js";
import { workspaceDisplayName } from "../../src/client-protocol/saved-workspaces.js";
import { NewBotEnginePicker } from "./NewBotEnginePicker.js";
import { CreationDialog } from "./CreationDialog.js";
import { HubHttpError } from "./http-error.js";
import { formatList, t, useLocale } from "./i18n.js";
import { IntegrationRecommendations, type IntegrationFeature } from "./IntegrationRecommendations.js";
import { modelOptionLabel, modelOptions, selectedModelOption, selectedModelEffort, selectModel, selectModelEffort } from "./model-selection.js";
import { effortValueSchema } from "../../src/client-protocol/effort.js";
import { defaultDispatcherSettings, type DispatcherSettings } from "../../src/client-protocol/dispatch.js";
import { DispatcherSettingsFields, installedEngines, normalizedDispatcherSettings } from "./DispatcherSettings.js";
import { DispatcherRoutingHelp } from "./DispatcherRoutingHelp.js";
import { formatUnavailableEngineList, unavailableEngines, newBotDetectedHint } from "./new-bot-hints.js";
import { firstRunArt } from "./bot-avatar-images.js";
import "./conversation-creation.css";
import "./new-bot.css";

export function NewBot({ hostName, localHost = false, soleHost = false, desktopPicker = false, hostRail, nameDraft, connection, close, chat, chatBusy = false, chatError, setup }: {
  hostName?: string;
  localHost?: boolean;
  soleHost?: boolean;
  desktopPicker?: boolean;
  hostRail?: ReactNode;
  nameDraft?: { value: string; change: (value: string) => void };
  connection: HubConnection;
  close: () => void;
  /** firstRun: this is the first Bot on the only, local host. */
  chat: (bot: Bot, firstRun: boolean) => void | Promise<void>;
  chatBusy?: boolean;
  chatError?: string;
  setup?: (bot: Bot, features: IntegrationFeature[]) => void;
}) {
  useLocale(); const state = useSyncExternalStore((f) => connection.subscribe(f), () => connection.state);
  // A reconnecting Host briefly reports no Bots. Decide once it is online, then
  // keep the answer: creating the Bot must not switch the form that created it.
  const emptyHost = state.status === "online" ? !state.bots.length && !state.deletedBots?.length : undefined;
  const [first, setFirst] = useState(() => ({ bot: emptyHost, run: emptyHost && localHost && soleHost }));
  if (first.bot === undefined && emptyHost !== undefined) setFirst({ bot: emptyHost, run: emptyHost && localHost && soleHost });
  const firstBot = !!first.bot, firstRun = !!first.run;
  // The first Bot starts from a short card: only workspace, Superagent, CLI
  // paths and advanced settings wait behind a one-way switch to the full form.
  const [fullForm, setFullForm] = useState(false);
  const shortForm = firstRun && !fullForm;
  const nameField = useRef<HTMLInputElement>(null);
  const recommend = localHost && firstBot && !!setup;
  const cliHelp = useId();
  const [catalog, setCatalog] = useState<BotCatalog>(), [catalogLoading, setCatalogLoading] = useState(true);
  const [localName, setLocalName] = useState("");
  const name = nameDraft?.value ?? localName;
  const setName = nameDraft?.change ?? setLocalName;
  const [engine, setEngine] = useState<CreateBotInput["engine"]>("codex"), [customAgentId, setCustomAgentId] = useState<string>(""), [model, setModel] = useState(""), [effort, setEffort] = useState<CreateBotInput["effort"]>(""); const [workspace, setWorkspace] = useState("");
  const [saveAsWorkspace, setSaveAsWorkspace] = useState(false);
  const [deepseekSource, setDeepseekSource] = useState<DeepSeekConfigSource>("web");
  const [permission, setPermission] = useState<PermissionChoice>("bypass");
  const [slowStart, setSlowStart] = useState(false);
  const [effortAdjusted, setEffortAdjusted] = useState(false);
  // Chosen only here; the Host fixes the role at creation.
  const [dispatcher, setDispatcher] = useState(false), [dispatch, setDispatch] = useState<DispatcherSettings>(defaultDispatcherSettings);
  const targets = installedEngines(catalog);
  const dispatcherAvailable = !!state.dispatchAvailable && engine !== "pi" && engine !== "omp" && engine !== "custom-acp";
  const [busy, setBusy] = useState(false), [error, setError] = useState(""); const [created, setCreated] = useState<Bot>();
  const pending = useRef<CreateBotInput>(undefined);
  const creating = useRef(false);
  const phoneActions = !!hostRail && !desktopPicker;
  const openAfterCreate = useRef(false);
  const [workspaceSaveFailure, setWorkspaceSaveFailure] = useState<{ path: string; message: string }>();
  const selectionOnRefresh = useRef<{ connection: HubConnection; engine: CreateBotInput["engine"]; customAgentId?: string }>(undefined);
  // Set only by "Refresh models": the Hub then reads that engine again instead of serving its last unanswered read.
  const refreshEngine = useRef<CreateBotInput["engine"]>(undefined);
  // Set by "Re-check engines" to bypass the Hub's short Windows registry PATH cache.
  const redetectEngines = useRef(false);
  const loadedCatalog = useRef<{ connection: HubConnection; attempt: number; source: DeepSeekConfigSource }>(undefined);
  const pathsReason = useId();
  const sourcePending = engine === "deepseek" && (catalog?.deepseekConfigSource ?? "web") !== deepseekSource;
  const customAgents = catalog?.customAgents ?? [];
  const selectedCustomAgent = engine === "custom-acp" ? customAgents.find((agent) => agent.id === customAgentId) : undefined;
  const builtIn = catalog?.engines.find(e => e.id === engine);
  const deepseekCatalogPending = engine === "deepseek" && builtIn?.catalogDeferred === true;
  const options = engine === "custom-acp"
    ? selectedCustomAgent
      ? {
          id: "custom-acp" as const,
          available: selectedCustomAgent.available,
          models: [
            { id: "", efforts: [""] },
            ...(selectedCustomAgent.capabilities?.models ?? []).map((m) => ({ id: m.id, ...(m.label ? { label: m.label } : {}), efforts: [""] })),
          ],
          defaultModel: "",
          defaultEffort: "",
          catalogStatus: undefined,
          catalogFailureReason: undefined,
          deepseekSourceUnavailable: false,
          permissions: { defaultChoice: "normal" as PermissionChoice, choices: permissionOptions("custom-acp") },
        }
      : undefined
    : sourcePending || deepseekCatalogPending ? undefined : builtIn;
  const baseAvailability = unavailableEngines(catalog);
  const availability = {
    ...baseAvailability,
    allUnavailable: baseAvailability.allUnavailable && !customAgents.some((agent) => agent.available),
  };
  // The catalog describes the runtime a new ordinary Bot gets; an Antigravity dispatcher always runs print.
  const permissions = options?.permissions && engine === "antigravity" && dispatcher && dispatcherAvailable
    ? { ...options.permissions, choices: permissionOptions("antigravity") } : options?.permissions;
  const selectedEntry = engine === "opencode" && !catalogLoading && state.status === "online"
    ? builtIn?.models.find(item => item.id === model) : undefined;
  const extra = useOpenCodeEfforts(connection, selectedEntry, undefined, workspace.trim());
  const models = modelOptions(engine, options?.models ?? []), selectedModel = selectedModelOption(models, model);
  if (selectedModel && extra) selectedModel.efforts = extra;
  const displayedEffort = selectedModelEffort(selectedModel, { model, effort }), levels = selectedModel?.efforts ?? [""];
  // Following a DSH default that does not exist is known to be refused; keep the choice, ask for a model.
  const defaultUnavailable = deepSeekDefaultUnavailable(engine, options?.catalogStatus, options?.models), followsUnavailableDefault = defaultUnavailable && selectedModel?.id === "";
  const engineDetected = engine === "custom-acp" ? !!selectedCustomAgent?.available : !!options?.available;
  const validSelection = engine === "custom-acp"
    ? Boolean(selectedCustomAgent?.available)
    : !!selectedModel && levels.includes(displayedEffort) && !followsUnavailableDefault;
  const changeEngine = (id: CreateBotInput["engine"], source = catalog, nextCustomAgentId = "") => {
    if (id === "custom-acp") {
      setEngine("custom-acp");
      setCustomAgentId(nextCustomAgentId);
      setDispatcher(false);
      setModel("");
      setEffort("");
      setEffortAdjusted(false);
      setPermission("normal");
      return;
    }
    const next = source?.engines.find((e) => e.id === id);
    setEngine(id);
    setCustomAgentId("");
    if (id === "pi" || id === "omp") setDispatcher(false);
    setModel(next?.defaultModel ?? "");
    setEffort(effortValueSchema.safeParse(next?.defaultEffort ?? "").data ?? "");
    setEffortAdjusted(false);
    setPermission(next?.permissions?.defaultChoice ?? "bypass");
  };
  // A failed catalog read says why: only a missing endpoint means "update the
  // Hub". A dropped connection retries by itself once online; other failures
  // offer an explicit retry instead of requiring the dialog to be reopened.
  const [catalogError, setCatalogError] = useState<"offline" | "failed" | "forbidden" | "unsupported" | "settingsUnavailable">();
  const [catalogAttempt, setCatalogAttempt] = useState(0), [pathsOpen, setPathsOpen] = useState(false), [pathsBusy, setPathsBusy] = useState(false), [pathsDirty, setPathsDirty] = useState(false), online = state.status === "online";
  const [pathsReading, setPathsReading] = useState(false);
  const [registrationHost, setRegistrationHost] = useState<HubConnection>();
  const canRegister = state.user?.role === "owner" && state.customAgentsAvailable === true;
  const closeRegistration = () => setRegistrationHost(undefined);
  useEffect(() => {
    if (registrationHost && (registrationHost !== connection || !canRegister)) setRegistrationHost(undefined);
  }, [canRegister, connection, registrationHost]);
  const canBrowseWorkspaces = online && !!state.savedWorkspacesAvailable && state.user?.role === "owner";
  const savedWorkspaces = useSavedWorkspaces(connection, canBrowseWorkspaces);
  const hostWorkspaceRoot = catalog?.workspacePathRoot;
  const ownersByPath = useMemo(() => {
    if (!catalog?.managedPrivateWorkspaces) return undefined;
    const botsById = new Map(state.bots.map((bot) => [bot.id, bot]));
    const owners = new Map<string, Bot>();
    for (const entry of catalog.managedPrivateWorkspaces) {
      const owner = botsById.get(entry.botId);
      const key = normalizeWorkspaceKey(entry.path, hostWorkspaceRoot);
      if (owner && key) owners.set(key, owner);
    }
    return owners;
  }, [catalog?.managedPrivateWorkspaces, hostWorkspaceRoot, state.bots]);
  const privateOwner = ownersByPath && privateWorkspaceOwners(workspace, ownersByPath, hostWorkspaceRoot);
  const workspaceChoices = useMemo(
    () => collectNewBotWorkspaceChoices(state.bots, savedWorkspaces.items, hostWorkspaceRoot, ownersByPath),
    [state.bots, savedWorkspaces.items, hostWorkspaceRoot, ownersByPath],
  );
  const selectedWorkspaceKey = normalizeWorkspaceKey(workspace, hostWorkspaceRoot);
  const sharingBots = useMemo(
    () => otherBotsUsingWorkspace(state.bots, workspace, hostWorkspaceRoot).filter((bot) => bot.id !== privateOwner?.id),
    [state.bots, workspace, hostWorkspaceRoot, privateOwner?.id],
  );
  const alreadySavedWorkspace = !!selectedWorkspaceKey
    && savedWorkspaces.items.some((item) => item.exists !== false && normalizeWorkspaceKey(item.path, hostWorkspaceRoot) === selectedWorkspaceKey);
  const privateWorkspaceWarning = useCallback((folderPath: string) => {
    const owner = ownersByPath && privateWorkspaceOwners(folderPath, ownersByPath, hostWorkspaceRoot);
    return owner ? t("这是 {0} 的私有工作区，含该 Bot 的指令文件。", owner.name) : undefined;
  }, [ownersByPath, hostWorkspaceRoot]);
  const workspaceUsersForPath = useCallback(
    (folderPath: string) => otherBotsUsingWorkspace(state.bots, folderPath, hostWorkspaceRoot).map((item) => item.name),
    [state.bots, hostWorkspaceRoot],
  );
  useEffect(() => {
    if (!deepseekCatalogPending && catalog && loadedCatalog.current?.connection === connection && loadedCatalog.current.attempt === catalogAttempt && loadedCatalog.current.source === deepseekSource) {
      // Switching away from a deferred DeepSeek read can reuse the catalog on screen.
      setCatalogError(undefined);
      setCatalogLoading(false);
      return;
    }
    if (!online) {
      setCatalogError("offline");
      setCatalogLoading(false);
      return;
    }
    const request = new AbortController();
    setCatalogError(undefined); setCatalogLoading(true);
    const refresh = refreshEngine.current; refreshEngine.current = undefined;
    const redetect = redetectEngines.current; redetectEngines.current = false;
    const query = new URLSearchParams({ includePi: "1", includeOmp: "1", includeOpenCode: "1", includeCustomAgents: "1", [BOT_CATALOG_FAILURE_REASON_QUERY]: "1", [BOT_CATALOG_WORKSPACE_METADATA_QUERY]: "1" });
    if (engine !== "deepseek" && refresh !== "deepseek") query.set(BOT_CATALOG_DEFER_DEEPSEEK_QUERY, "1");
    if (deepseekSource === "desktop") query.set("deepseekConfigSource", "desktop");
    if (workspace.trim()) query.set("workspace", workspace.trim());
    if (refresh) query.set("refresh", refresh);
    if (redetect) query.set("redetect", "1");
    void connection.http<BotCatalog>(`/api/bots/catalog?${query}`, { signal: request.signal }).then((value) => { if (!request.signal.aborted) {
      if (deepseekSource === "desktop" && value.deepseekConfigSource !== "desktop") throw new HubHttpError(404, "deepseek_source_unsupported");
      setCatalog(value);
      const keep = selectionOnRefresh.current ?? (catalog && loadedCatalog.current?.connection === connection ? { connection, engine, customAgentId } : undefined);
      loadedCatalog.current = { connection, attempt: catalogAttempt, source: deepseekSource };
      const keptBuiltIn = keep?.connection === connection && keep.engine !== "custom-acp" && value.engines.some(e => e.id === keep.engine && e.available);
      const keptCustom = keep?.connection === connection && keep.engine === "custom-acp" && Boolean(keep.customAgentId) && (value.customAgents ?? []).some(a => a.id === keep.customAgentId && a.available);
      if (!keptBuiltIn && !keptCustom) {
        const firstBuiltIn = value.engines.find((e) => e.available);
        const firstCustom = (value.customAgents ?? []).find((a) => a.available);
        if (firstBuiltIn) changeEngine(firstBuiltIn.id, value);
        else if (firstCustom) changeEngine("custom-acp", value, firstCustom.id);
        else changeEngine("codex", value);
      }
      selectionOnRefresh.current = undefined;
    } }).catch((e: unknown) => {
      if (request.signal.aborted) return;
      const offline = e instanceof HubHttpError ? e.status === 0 : e instanceof TypeError;
      // A Hub that never had Bot creation (404) or runs without a Bot manager
      // will not recover by retrying; other failures are transient.
      const unsupported = e instanceof HubHttpError && (e.status === 404 || e.code === "bot_creation_unavailable");
      setCatalogError(e instanceof HubHttpError && e.code === "engine_settings_unavailable" ? "settingsUnavailable" : e instanceof HubHttpError && e.status === 403 ? "forbidden" : unsupported ? "unsupported" : offline ? "offline" : "failed");
    }).finally(() => { if (!request.signal.aborted) setCatalogLoading(false); });
    return () => request.abort();
  }, [connection, catalogAttempt, online, deepseekSource, deepseekCatalogPending]);
  const catalogMessage = catalogError === "settingsUnavailable" ? t(ENGINE_SETTINGS_REPAIR_HINT) : catalogError === "forbidden" ? t("只有管理员可以创建 Bot。") : catalogError === "unsupported" ? t("此 Hub 暂未启用 Bot 创建，请更新 Hub 后重试。") : catalogError === "offline" ? t("连接中断，恢复后会自动重新读取可用引擎。") : catalogError === "failed" ? t("暂时无法读取可用引擎，请重试。") : "";
  const creationBlocked = busy || pathsBusy || pathsReading || pathsDirty || catalogLoading || deepseekCatalogPending || !!catalogError || deepSeekCatalogBlocked(engine, options?.catalogStatus) || !name.trim() || !options?.available || !validSelection || !online;
  // Path reads finish asynchronously; decide from the catalog and choice shown now.
  const shown = useRef({ catalog, catalogError, engine, customAgentId }); shown.current = { catalog, catalogError, engine, customAgentId };
  const reloadCatalog = () => {
    // Only a choice made against a loaded catalog is kept. The placeholder shown
    // before the first successful read must still receive the engine's defaults.
    selectionOnRefresh.current = shown.current.catalog ? { connection, engine: shown.current.engine, customAgentId: shown.current.customAgentId } : undefined;
    setCatalogAttempt(value => value + 1);
  };
  const selectWorkspace = (picked: string) => {
    setWorkspace(picked);
    if ((engine === "pi" || engine === "omp" || engine === "opencode" || engine === "deepseek") && !pending.current) reloadCatalog();
  };
  const picker = useWorkspaceFolderPicker(connection, !canBrowseWorkspaces || busy || pathsBusy || !!pending.current, workspace, selectWorkspace);
  const selectRegisteredAgent = (agentId: string) => {
    changeEngine("custom-acp", undefined, agentId);
    selectionOnRefresh.current = { connection, engine: "custom-acp", customAgentId: agentId };
    setCatalogLoading(true);
    setCatalogAttempt(value => value + 1);
    closeRegistration();
  };
  const redetectCatalog = () => {
    redetectEngines.current = true;
    reloadCatalog();
  };
  const pathsDetected = (available: readonly string[]) => {
    // An uncertain creation keeps its frozen request; do not move the form under it.
    if (pending.current) return;
    const { catalog: current, catalogError: failure } = shown.current;
    if (current ? current.engines.some(item => item.available !== available.includes(item.id)) : failure === "failed" || failure === "settingsUnavailable") reloadCatalog();
  };
  const saveWorkspace = async (folderPath: string) => {
    try {
      await savedWorkspaces.add(folderPath);
      setWorkspaceSaveFailure(undefined);
      return true;
    } catch (error) {
      setWorkspaceSaveFailure({ path: folderPath, message: savedWorkspaceAddError(error) });
      return false;
    }
  };
  const retryWorkspaceSave = async () => {
    if (!workspaceSaveFailure || busy || !canBrowseWorkspaces) return;
    setBusy(true);
    try {
      if (await saveWorkspace(workspaceSaveFailure.path) && openAfterCreate.current && created) await chat(created, firstRun);
    }
    finally { setBusy(false); }
  };
  const submit = async (openChat: boolean) => {
    if (creating.current || creationBlocked || created) return;
    creating.current = true;
    if (!pending.current) openAfterCreate.current = openChat;
    setBusy(true); setError("");
    const selection = engine === "custom-acp"
      ? { model: selectedCustomAgent?.capabilities?.modelSelection ? model : "", effort: "" as CreateBotInput["effort"] }
      : selectModelEffort(selectedModel, model, displayedEffort)!;
    pending.current ??= {
      requestId: `bot_${crypto.randomUUID()}`,
      name: name.trim(),
      engine,
      ...(engine === "custom-acp" ? { customAgentId } : {}),
      ...selection,
      workspace: workspace.trim(), ...(engine === "deepseek" && deepseekSource === "desktop" ? { deepseekConfigSource: deepseekSource } : {}),
      ...(options?.permissions ? { permission } : {}),
      ...(dispatcher && dispatcherAvailable ? { role: "dispatcher" as const, dispatcher: normalizedDispatcherSettings(dispatch, targets) } : {}),
    };
    try {
      const request = pending.current;
      const nextBot = await connection.createBot(request);
      // A successful Bot create is final. Never re-submit it to recover a
      // failed optional workspace save or a failed first conversation.
      const workspaceSaved = !saveAsWorkspace || !request.workspace || alreadySavedWorkspace
        || await saveWorkspace(nextBot.workspacePath || request.workspace);
      // Wait for the first chat before showing the standalone success view.
      // The parent surfaces chat errors here, with a chat-only retry.
      if (workspaceSaved && openAfterCreate.current) await chat(nextBot, firstRun);
      setCreated(nextBot);
    }
    catch (e) {
      if (e instanceof HubHttpError && e.status >= 400 && e.status < 500) pending.current = undefined;
      const code = e instanceof Error ? e.message : "";
      setError(deepSeekCreationErrorText(e) ?? (code === "engine_settings_unavailable" ? t(ENGINE_SETTINGS_REPAIR_HINT) : code === "bot_engine_unsupported" ? t("当前主机系统暂不支持所选引擎。") : code === "bot_engine_unavailable" ? t("运行主机未检测到所选引擎的 CLI。请在该主机安装并完成登录或 API 密钥配置后重试。") : code === "bot_workspace_unavailable" ? t("工作区不存在，请填写运行 Bot 的主机上的文件夹路径。") : code === "permissions_incompatible" ? t("当前引擎不支持此权限模式，请重新读取可用选项。") : code === "bot_effort_incompatible" ? t("所选模型不支持这个 effort，请重新选择。") : t("暂未收到创建结果，请重试。重试会继续同一次创建。")));
    } finally { creating.current = false; setBusy(false); }
  };
  const bot = state.bots.find((b) => b.id === created?.id) ?? created;
  useEffect(() => { if (!bot || bot.online) { setSlowStart(false); return; } const timer = setTimeout(() => setSlowStart(true), 15_000); return () => clearTimeout(timer); }, [bot?.id, bot?.online]);
  const modelControls = <>
    {engine === "pi" || engine === "omp" || engine === "opencode" ? <PiModelSelect engine={engine} models={models} value={model} disabled={busy || catalogLoading} change={value => { const next = selectModel(models, value, { model, effort }); setModel(next.model); setEffort(next.effort); setEffortAdjusted(!!displayedEffort && next.effort !== displayedEffort); }}/> : <label>{t("模型")}<select aria-label={t("模型")} disabled={catalogLoading} value={selectedModel?.id ?? model} onChange={(e) => { const next = selectModel(models, e.target.value, { model, effort }); setModel(next.model); setEffort(next.effort); setEffortAdjusted(!!displayedEffort && next.effort !== displayedEffort); }}>{options?.available && !selectedModel && <option value={model} disabled>{model || t("引擎默认")}</option>}{models.map((m) => <option key={m.id} value={m.id} disabled={defaultUnavailable && !m.id}>{defaultUnavailable && !m.id ? t("跟随引擎默认模型（未设置）") : modelOptionLabel(m, phoneActions ? t("跟随引擎") : t("跟随引擎默认模型"))}</option>)}</select></label>}
    <label>{phoneActions ? t("思考强度") : t("推理强度（effort）")}<select aria-label={t("推理强度（effort）")} disabled={catalogLoading} value={displayedEffort} onChange={(e) => { const next = selectModelEffort(selectedModel, model, e.target.value as CreateBotInput["effort"]); if (next) { setModel(next.model); setEffort(next.effort); setEffortAdjusted(false); } }}>{!levels.includes(displayedEffort) && <option value={displayedEffort} disabled>{displayedEffort} · {t("当前模型不支持")}</option>}{levels.map((value) => <option key={value} value={value}>{(engine === "deepseek" || engine === "opencode") && value === "off" ? t("关闭推理（off）") : value || (phoneActions ? t("跟随模型") : t("跟随引擎默认强度"))}</option>)}</select></label>
  </>;
  const fieldsLocked = busy || pathsBusy || !!pending.current;
  const [dispatcherIntro, dispatcherEnd] = desktopPicker
    ? t("拆分任务并调用本机 CLI。仅创建时可选，{0}", "{0}").split("{0}")
    : [];
  const workspaceLabel = [...workspaceChoices.saved, ...workspaceChoices.fromBots].find(item => item.key === selectedWorkspaceKey)?.name
    || (workspace.trim() ? workspaceDisplayName(workspace.trim()) : t("Bot 自带工作区"));
  const workspacePathField = <details><summary>{t("高级设置")}</summary><label>{t("工作区（可选）")}<input value={workspace} placeholder={t("留空，自动创建独立工作区")} onChange={(e) => { setWorkspace(e.target.value); if (!e.target.value.trim()) setSaveAsWorkspace(false); }} onBlur={() => { if ((engine === "pi" || engine === "omp" || engine === "opencode" || engine === "deepseek") && !pending.current) reloadCatalog(); }}/></label><p className="new-bot-hint">{t("填写运行 Bot 的主机上的文件夹路径；主机在 VPS 时，请填写 VPS 路径。")}</p></details>;
  const enginePaths = state.engineSettingsAvailable && <fieldset className="engine-path-gate" disabled={busy || !!pending.current}><details className="new-bot-engine-settings" onToggle={event => setPathsOpen(event.currentTarget.open)}><summary onClick={event => { if (phoneActions && (pathsBusy || pathsDirty)) event.preventDefault(); }}>
        {phoneActions ? t("检查 CLI 路径") : t("找不到引擎？检查 CLI 路径")}</summary><EngineSettings key={connection.identity.hubPublicKey} connection={connection} active={pathsOpen} allowBackgroundReads onBusy={setPathsBusy} onReading={setPathsReading} onDirty={setPathsDirty} onSaved={reloadCatalog} onDetected={pathsDetected}/></details></fieldset>;
  const dispatcherDetails = dispatcher && <div className="new-bot-role-details"><p className="new-bot-hint">{t("不需要另外建 Bot；过程不占对话列表，只在需要你决定或验收时提醒你。")}</p><p className="new-bot-hint">{t("上面的引擎、模型和推理强度是它自己思考用的；派出去的每张工单可以各自选择。")}</p><details><summary>{t("幕僚长设置")}</summary><DispatcherSettingsFields value={dispatch} change={setDispatch} engines={targets} loading={!catalog}/></details></div>;
  const permissionField = permissions && <PermissionSelect phone={phoneActions} brief={shortForm} value={permission} choices={permissions.choices} defaultChoice={permissions.defaultChoice} change={setPermission}/>;
  const roleFields = (dispatcherAvailable || options?.permissions) && <div className="new-bot-block" role="group" aria-labelledby={`${cliHelp}-role`}>
      <h3 id={`${cliHelp}-role`} className="new-bot-heading">{dispatcherAvailable && options?.permissions ? t("角色与权限") : dispatcherAvailable ? t("角色") : t("权限")}</h3>
      {dispatcherAvailable && (phoneActions ? (
        <PhoneBotRole checked={dispatcher} change={setDispatcher}>{dispatcherDetails}</PhoneBotRole>
      ) : <div className="new-bot-role" data-checked={dispatcher || undefined}>
        <div className="dispatcher-role-row"><label className="collaboration-check"><input type="checkbox" aria-describedby={`${cliHelp}-dispatcher`} checked={dispatcher} onChange={(e) => setDispatcher(e.target.checked)}/>{t("作为幕僚长")}</label><span className="dispatcher-role-meta"><span className="new-bot-experimental-badge">{t("实验功能")}</span><DispatcherRoutingHelp/></span></div>
        <p id={`${cliHelp}-dispatcher`} className="new-bot-hint">{desktopPicker ? <>
          {dispatcherIntro}<strong className="new-bot-role-advice new-bot-role-advice-inline">{t("首次使用建议不勾选。")}</strong>{dispatcherEnd}
        </> : <>{t("superagent：你只说目标，它拆分任务，调用本机已装的 CLI 去做。只能在创建时选择。")}<strong className="new-bot-role-advice">{t("刚开始建议先建普通 Bot，这里不勾选。")}</strong></>}</p>
        {dispatcherDetails}
      </div>)}
      {permissionField}
    </div>;
  return <CreationDialog className={`bot-setup${bot ? "" : " conversation-creation"}${!bot && desktopPicker && !hostRail ? " single-host-creation" : ""}${!bot && shortForm ? " first-bot-card" : ""}`} title={shortForm && !bot ? t("创建你的第一个 Bot") : t("新建 Bot")} subtitle={shortForm && !bot ? t("设置一次，开对话、开群和开话题都能直接选用。") : undefined} titleArt={firstRunArt} showHost={!shortForm} initialFocus={nameField} close={close} busy={busy || pathsBusy || chatBusy} hostRail={bot ? undefined : hostRail} inlineHost={!desktopPicker && !!hostRail} hostLocked={fieldsLocked || pathsDirty || !!registrationHost}>{bot ? <div className="bot-created"><Avatar kind="bot" id={bot.id} name={bot.name} size={64}/><h3>{t("{0} 已创建", bot.name)}</h3><p>{bot.engine} · {bot.model || t("引擎默认")} · {bot.effort || t("引擎默认")}</p><p role="status">{bot.online ? t("Bot 已上线，可以开始对话。") : slowStart ? t("Bot 已创建但尚未上线，可在运行状态中查看详情并重试启动。") : t("Bot 正在启动，进入对话后可以先写消息。")}</p>
    {workspaceSaveFailure && <div className="new-bot-alert is-warning">
      <p role="alert">{t("Bot 已创建，目录尚未收藏。{0}", workspaceSaveFailure.message)}</p>
      <button type="button" disabled={busy || chatBusy || !canBrowseWorkspaces} onClick={() => { void retryWorkspaceSave(); }}>{t("重试收藏工作区")}</button>
    </div>}
    {chatError && <p className="error-text" role="alert">{chatError}</p>}
    {recommend && <IntegrationRecommendations onboarding connection={connection} disabled={chatBusy || state.status !== "online"} prepare={features => setup!(bot, features)}/>}<button className={recommend ? "full" : "primary full"} disabled={busy || chatBusy} onClick={() => void chat(bot, firstRun)}>{chatError ? t("重试打开对话") : recommend ? t("跳过，开始对话") : t("开始对话")}</button></div> : <form className="new-bot-form" aria-busy={busy || undefined} onSubmit={(e) => {
      e.preventDefault();
      void submit((e.nativeEvent as SubmitEvent).submitter?.getAttribute("value") === "chat");
    }}>
    {!shortForm && <p className="new-bot-lead">{t("设置一次，开对话、开群和开话题都能直接选用。")}</p>}
    {/* Engine catalog problems lead the form, outside the disabled fieldset, so their cause and retry are seen first. */}
    {catalogError && <div role="alert" className="error-text new-bot-alert new-bot-catalog"><p>{catalogMessage}</p>{catalogError !== "forbidden" && catalogError !== "unsupported" && <button type="button" disabled={!online} onClick={() => setCatalogAttempt(value => value + 1)}>{t("重新读取")}</button>}</div>}
    {availability.allUnavailable && <div role="alert" className="new-bot-alert new-bot-catalog is-warning"><p>{shortForm && state.engineSettingsAvailable
      ? t("此主机尚未检测到支持的 AI CLI。若已安装，请切换到完整设置检查 CLI 路径；否则请先在主机上安装，再重新检测。")
      : phoneActions && state.engineSettingsAvailable
      ? t("此主机尚未检测到支持的 AI CLI。已安装？点「引擎」检查 CLI 路径。安装后可重新检测。")
      : t(state.engineSettingsAvailable ? "此主机尚未检测到支持的 AI CLI。若已安装，请在下方检查 CLI 路径；否则请先在主机上安装，再重新检测。" : "此主机尚未检测到支持的 AI CLI。请先在主机上安装至少一种引擎，再重新打开此页面。")}</p><button type="button" disabled={busy || catalogLoading || !online || !!pending.current} onClick={redetectCatalog}>{t("重新检测引擎")}</button></div>}
    {!phoneActions && !shortForm && enginePaths}
    <fieldset disabled={fieldsLocked} className="bot-fields">
    <div className="new-bot-block">
      <label>{t("Bot 名称")}<input ref={firstRun ? nameField : undefined} autoFocus={!phoneActions} required maxLength={100} value={name} placeholder={t("例如：研究助手、代码助手")} onChange={(e) => setName(e.target.value)}/></label>
      {!phoneActions && <p className="new-bot-hint bot-avatar-hint">{t("创建后会自动分配一个精灵头像，可在 Bot 设置中更换。")}</p>}
    </div>
    <div className="new-bot-block new-bot-model" role="group" aria-labelledby={`${cliHelp}-model`}>
      <h3 id={`${cliHelp}-model`} className="new-bot-heading">{t("模型配置")}</h3>
      {phoneActions ? <PhoneEnginePicker catalog={catalog} engine={engine} customAgentId={customAgentId}
        hostRail={hostRail} disabled={fieldsLocked} selectionDisabled={catalogLoading && !deepseekCatalogPending}
        select={(id, agentId) => changeEngine(id, catalog, agentId)}
        registration={canRegister ? { disabled: !online, open: () => setRegistrationHost(connection) } : undefined}
        loading={catalogLoading} retry={redetectCatalog} retryDisabled={!online || catalogError === "forbidden" || catalogError === "unsupported"}
        error={catalogMessage} paths={enginePaths} pathsBusy={pathsBusy} pathsDirty={pathsDirty} onClose={() => setPathsOpen(false)}/>
      : desktopPicker ? <div className="new-bot-desktop-model-row">
        <NewBotEnginePicker catalog={catalog} engine={engine} customAgentId={customAgentId} describedBy={cliHelp}
          disabled={fieldsLocked} selectionDisabled={catalogLoading && !deepseekCatalogPending}
          select={(id, agentId) => changeEngine(id, catalog, agentId)}
          registration={canRegister ? { disabled: !online, open: () => setRegistrationHost(connection) } : undefined}/>
        {modelControls}
      </div> : <><label>{t("引擎")}<select aria-label={t("引擎")} aria-describedby={cliHelp} value={engine === "custom-acp" && customAgentId ? `custom-acp:${customAgentId}` : engine} disabled={catalogLoading && !deepseekCatalogPending} onChange={(e) => {
        const raw = e.target.value;
        if (raw.startsWith("custom-acp:")) changeEngine("custom-acp", catalog, raw.slice("custom-acp:".length));
        else changeEngine(raw as CreateBotInput["engine"]);
      }}>{catalog?.engines.map((e) => <option key={e.id} value={e.id} disabled={!e.available || !!e.platformUnsupported}>{e.id}{e.platformUnsupported ? t("（当前系统暂不支持）") : !e.available ? t("（未检测到 CLI）") : ""}</option>)}{customAgents.length > 0 && <optgroup label={t("本机自定义 ACP Agent")}>{customAgents.map((agent) => <option key={agent.id} value={`custom-acp:${agent.id}`} disabled={!agent.available}>{agent.name} (ACP){!agent.available ? t("（未检测到 CLI）") : ""}</option>)}</optgroup>}</select></label>
      {canRegister && <button type="button" className="secondary new-bot-add-cli" aria-haspopup="dialog" disabled={!online} onClick={() => setRegistrationHost(connection)}><Plus size={15} aria-hidden="true"/>{t("添加其他 CLI（ACP）…")}</button>}</>}
      {selectedCustomAgent && <CustomAgentCapabilityBadges capabilities={selectedCustomAgent.capabilities}/>}
      {/* Detection only proves the executable exists; sign-in is still the owner's step. */}
      {!phoneActions && <>
      <p id={cliHelp} className="new-bot-hint new-bot-cli"><SquareTerminal size={14} aria-hidden="true"/><span>{shortForm && !catalog && catalogLoading ? "\u00a0"
        : shortForm && engineDetected ? newBotDetectedHint(engine, selectedCustomAgent?.name)
        : hostName ? t("需先在「{0}」安装此引擎的 CLI，并完成登录或 API 密钥配置。", hostName) : t("需先在运行主机上安装此引擎的 CLI，并完成登录或 API 密钥配置。")}</span></p>
      {availability.partialUnavailable && !shortForm && <div className="new-bot-unavailable"><p className="new-bot-hint">{t(state.engineSettingsAvailable ? "未检测到 {0}。若刚安装 CLI，可点击重新检测或在「找不到引擎？检查 CLI 路径」中指定路径；如仍找不到，请重启主机。" : "未检测到 {0}。若刚安装 CLI，可点击重新检测或在「设置 → 引擎程序路径」中配置；如仍找不到，请重启主机。", formatUnavailableEngineList(availability.unavailableLabels, t("、")))}</p><button type="button" className="secondary new-bot-redetect" disabled={busy || catalogLoading || !online || !!pending.current} onClick={redetectCatalog}>{t("重新检测引擎")}</button></div>}
      {availability.unsupportedLabels.length > 0 && <p className="new-bot-hint" role="status">{t("当前主机系统暂不支持 {0}。", formatUnavailableEngineList(availability.unsupportedLabels, t("、")))}</p>}
      </>}
      {engine === "deepseek" && catalog?.deepseekConfigSource && <DeepSeekSourceSelect source={deepseekSource} disabled={catalogLoading} change={source => {
        selectionOnRefresh.current = { connection, engine };
        setDeepseekSource(source); setCatalogLoading(true); setModel(""); setEffort(""); setEffortAdjusted(false); setError("");
      }}/>}
      {!desktopPicker && <div className="new-bot-pair">{modelControls}</div>}
      {(engine === "pi" || engine === "omp" || engine === "opencode" || engine === "deepseek") && options?.available && <>{engine === "pi" || engine === "omp" || engine === "opencode" ? <PiModelCatalogNotice engine={engine} status={options.catalogStatus}/> : options.deepseekSourceUnavailable
        ? <p role="status" className="dashboard-notice">{deepSeekDesktopSourceUnavailableText()}</p>
        : <DeepSeekModelCatalogNotice status={options.catalogStatus} defaultUnavailable={defaultUnavailable} unavailableText={deepSeekCreationCatalogUnavailableText(options.catalogFailureReason)}/>}<button type="button" disabled={busy || catalogLoading || !online || !!pending.current} onClick={() => { refreshEngine.current = engine; if (engine === "deepseek") setError(""); reloadCatalog(); }}>{t("重新读取模型")}</button></>}
      {options?.available && !validSelection && !followsUnavailableDefault && !deepSeekCatalogBlocked(engine, options.catalogStatus) && <p role="alert" className="dashboard-notice">{t("此前选择的模型或推理强度已不可用，请重新选择。")}</p>}
      {effortAdjusted && <p className="dashboard-notice">{t("已调整为此模型支持的思考强度，请确认。")}</p>}
      {engine === "antigravity" && !model && <p className="new-bot-hint">{t("跟随默认模型时也跟随默认强度；选择具体模型后可调整其支持的档位。")}</p>}
    </div>
    {/* Permissions stay in sight on the short card, with the engine's own default. */}
    {shortForm ? permissionField && <div className="new-bot-block">{permissionField}</div> : !phoneActions && roleFields}
    {!shortForm && <div className="new-bot-block new-bot-directory" role="group" aria-labelledby={`${cliHelp}-workspace`}>
      <h3 id={`${cliHelp}-workspace`} className="new-bot-heading">{t("工作区")}</h3>
      <CreationWorkspace phone={phoneActions} value={workspaceLabel}>
      <div className="workspace-quick-chips" role="group" aria-label={t("选择工作区")}>
        <button
          type="button"
          className={`workspace-chip${!selectedWorkspaceKey ? " is-selected" : ""}`}
          aria-pressed={!selectedWorkspaceKey}
          onClick={() => {
            setSaveAsWorkspace(false);
            picker.close();
            selectWorkspace("");
          }}
        >
          <Folder size={13} aria-hidden="true"/>
          <span>{t("Bot 自带工作区")}</span>
          {phoneActions && !selectedWorkspaceKey && <Check size={17} aria-hidden="true"/>}
        </button>
        {workspaceChoices.saved.map((item) => {
          const active = selectedWorkspaceKey === item.key;
          const botLabel = item.bots.length ? formatList(item.bots.map((itemBot) => itemBot.name)) : "";
          return (
            <button
              key={item.id}
              type="button"
              className={`workspace-chip${active ? " is-selected" : ""}`}
              aria-pressed={active}
              title={item.path}
              onClick={() => {
                setSaveAsWorkspace(false);
                picker.close();
                selectWorkspace(item.path);
              }}
            >
              <Folder size={13} aria-hidden="true"/>
              <span>{item.name}</span>
              {phoneActions && active && <Check size={17} aria-hidden="true"/>}
              {botLabel && <small className="workspace-chip-bots">{botLabel}</small>}
            </button>
          );
        })}
        {workspaceChoices.fromBots.map((item) => {
          const active = selectedWorkspaceKey === item.key;
          const botLabel = formatList(item.bots.map((itemBot) => itemBot.name));
          return (
            <button
              key={item.key}
              type="button"
              className={`workspace-chip${active ? " is-selected" : ""}`}
              aria-pressed={active}
              title={item.path}
              onClick={() => {
                picker.close();
                selectWorkspace(item.path);
              }}
            >
              <Folder size={13} aria-hidden="true"/>
              <span>{item.name}</span>
              {phoneActions && active && <Check size={17} aria-hidden="true"/>}
              <small className="workspace-chip-bots">{botLabel}</small>
            </button>
          );
        })}
        {canBrowseWorkspaces && (
          <button
            type="button"
            className={`workspace-chip workspace-chip-browse${picker.browse ? " is-selected" : ""}`}
            disabled={picker.choosing}
            {...picker.buttonProps}
          >
            <FolderOpen size={13} aria-hidden="true"/>
            <span>{picker.browse ? t("收起目录") : t("浏览文件夹…")}</span>
          </button>
        )}
      </div>
      {picker.browse && canBrowseWorkspaces && (
        <HostFolderBrowser
          connection={connection}
          initialPath={picker.browse.path}
          disabled={busy || pathsBusy || !!pending.current}
          actionLabel={t("选择")}
          useCurrentLabel={t("选择此目录")}
          usedByPath={workspaceUsersForPath}
          warningForPath={privateWorkspaceWarning}
          onPick={picked => { picker.close(); selectWorkspace(picked); }}
        />
      )}
      {workspace.trim() ? (
        <div className="new-bot-workspace-selected">
          <p className="workspace-chip-hint" title={workspace.trim()}>{workspace.trim()}</p>
          {canBrowseWorkspaces && !alreadySavedWorkspace && (
            <label className="new-bot-save-workspace">
              <input
                type="checkbox"
                checked={saveAsWorkspace}
                onChange={(e) => setSaveAsWorkspace(e.target.checked)}
              />
              <span>{t("保存为常用工作区")}</span>
            </label>
          )}
        </div>
      ) : (
        <p className="new-bot-hint">{t("留空时自动为这个 Bot 创建独立工作区，也可以选择主机上的项目目录或与其他 Bot 共享同一目录。")}</p>
      )}
      {phoneActions && workspacePathField}
      </CreationWorkspace>
      {privateOwner && <div role="status" className="new-bot-shared-workspace"><AlertTriangle size={15} aria-hidden="true"/><span>{privateWorkspaceWarning(workspace)}</span></div>}
      {sharingBots.length > 0 && (
        <p role="status" className="new-bot-shared-workspace">
          <AlertTriangle size={14} aria-hidden="true"/>
          <span>{t("{0} 也在使用这个工作区；同时改同一批文件可能互相覆盖。", formatList(sharingBots.map((itemBot) => itemBot.name)))}</span>
        </p>
      )}
    </div>}
    {phoneActions ? roleFields : !shortForm && workspacePathField}
    </fieldset>
    <div className="new-bot-footer">
      {catalogLoading && <p role="status" className="new-bot-status"><BusyMark size={14}/>{t("正在读取可用引擎…")}</p>}
      {error && <p role="alert" className="error-text new-bot-alert">{error}</p>}
      {pathsDirty && <p role="status" id={pathsReason} className="new-bot-status">{t("CLI 路径有未保存的修改。请先在「找不到引擎？检查 CLI 路径」中保存或取消，再创建 Bot。")}</p>}
      {phoneActions && !pending.current ? <div className="phone-create-actions">
        <button type="submit" value="only" disabled={creationBlocked} aria-describedby={pathsDirty ? pathsReason : undefined}>{t("仅创建")}</button>
        <button type="submit" value="chat" className="primary" disabled={creationBlocked} aria-describedby={pathsDirty ? pathsReason : undefined}>{t("创建并对话")}</button>
      </div> : <div className={shortForm ? "first-bot-actions" : firstRun || pending.current ? undefined : "new-bot-actions"}>
        {shortForm && <button type="button" className="first-bot-full" disabled={fieldsLocked} onClick={() => setFullForm(true)}>{t("切换到完整设置（工作区 / 幕僚长 / 高级）")}</button>}
        {!firstRun && !pending.current && <button type="button" disabled={creationBlocked} aria-describedby={pathsDirty ? pathsReason : undefined}
          onClick={event => { if (event.currentTarget.form?.reportValidity()) void submit(true); }}>{t("创建并对话")}</button>}
        <button type="submit" value={firstRun ? "chat" : "only"} className="primary full new-bot-submit" disabled={creationBlocked} aria-describedby={pathsDirty ? pathsReason : undefined}>{busy ? <BusyMark size={17}/> : <BotIcon size={17}/>} {chatBusy ? t("正在打开…") : busy ? t("正在创建 Bot…") : pending.current ? t("重试创建") : firstRun ? t("创建并开始对话") : t("创建 Bot")}</button>
      </div>}
    </div>
  </form>}
  {canRegister && registrationHost === connection && <CustomAgentRegistrationDialog connection={connection} close={closeRegistration} onSaved={selectRegisteredAgent}/>}
  </CreationDialog>;
}
