import { useEffect, useId, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { Check, ChevronDown, Cpu, LoaderCircle, Zap } from "lucide-react";
import type { Conversation } from "../../src/client-protocol/index.js";
import type { ConversationSettingScope, EffortValue } from "../../src/client-protocol/effort.js";
import { deepSeekDefaultUnavailable, type ModelSettings } from "../../src/client-protocol/model.js";
import type { Bot, HubConnection } from "./connection.js";
import { DesktopMenu, DesktopMenuPortalContext } from "./DesktopMenu.js";
import { useModelPickerCatalog, type PreparedConversationCatalog } from "./use-model-picker-catalog.js";
import { modelSettingsErrorText } from "./ModelControl.js";
import { botEffortLabel, conversationModelChoice, modelEffortPreset, modelOptionLabel, modelOptions, selectedModelOption, selectedModelEffort, selectModel, selectModelEffort } from "./model-selection.js";
import {
  conversationEffortPicker,
  conversationEffortErrorText,
  conversationModelErrorText,
  effectiveConversationEffort,
  effectiveConversationModel,
  useConversationEffortState,
} from "./ConversationEffortDialog.js";
import { t, useLocale } from "./i18n.js";
import { BrandIcon } from "./BotName.js";
import { composerModelBrand } from "./model-brand.js";
import "./composer-model-controls.css";
import { PiModelCatalogNotice } from "./PiModelSelect.js";
import { DeepSeekModelCatalogNotice, deepSeekCatalogBlocked } from "./DeepSeekModelCatalog.js";
import { NEW_BOT_ENGINE_LABELS } from "./new-bot-hints.js";
import { ComposerEffortSlider, type LastManualEffort } from "./ComposerEffortSlider.js";
import { ComposerSpeedButton } from "./SpeedControl.js";

type Picker = "model" | "effort";
type ModelChoice = Pick<ModelSettings, "model" | "effort">;

function codexCatalogError(error: unknown): string | undefined {
  if (!(error instanceof Error)) return undefined;
  if (error.message === "codex_catalog_unsupported") return t("此主机或 Bot 尚不支持读取 Codex CLI 模型目录。");
  if (error.message === "model_catalog_unavailable") return t("未能完整读取主机的 Codex CLI 模型目录。请检查 Codex 配置后重试。");
  return undefined;
}

/** Quick model & reasoning effort controls in the composer (#343).
 * When `globalChanges` is OFF (default), edits apply strictly to the current conversation.
 * When `globalChanges` is ON, edits update the Bot default and clear overrides across all
 * conversations of that Bot independently per field, with no extra scope prompt. */
export function ComposerModelControls({
  connection,
  bot,
  conversation,
  conversationId,
  speedAvailable = false,
  speedRefreshKey,
  conversationModelAvailable = false,
  conversationEffortAvailable = false,
  globalChanges = false,
  online,
  owner,
}: {
  connection: HubConnection;
  bot: Bot;
  conversation?: Conversation;
  conversationId?: string;
  speedAvailable?: boolean;
  speedRefreshKey?: string | number;
  conversationModelAvailable?: boolean;
  conversationEffortAvailable?: boolean;
  globalChanges?: boolean;
  online: boolean;
  owner: boolean;
}) {
  useLocale();
  const [picker, setPicker] = useState<Picker>(), [notice, setNotice] = useState("");
  const [saving, setSaving] = useState(false);
  const [openedAt, setOpenedAt] = useState<number>();
  const modelTrigger = useRef<HTMLButtonElement>(null), effortTrigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const lastManual = useRef<LastManualEffort>(undefined);
  useEffect(() => {
    if (!owner) { setPicker(undefined); setOpenedAt(undefined); }
  }, [owner]);
  const perConversationModel = !!conversation && !conversation.archived && conversationModelAvailable;
  const perConversationEffort = !!conversation && !conversation.archived && conversationEffortAvailable;
  // Do not mix conversation and Bot-wide writes in one panel on legacy Hosts
  // that expose only one of the two conversation capabilities.
  const split = perConversationModel !== perConversationEffort;
  const { override: modelOverride, effective: effectiveModel } = effectiveConversationModel(perConversationModel ? conversation : undefined, bot);
  const { override: effortOverride, effective: effortLabel } = effectiveConversationEffort(perConversationEffort ? conversation : undefined, bot);
  const canReset = !globalChanges && ((perConversationModel && !!modelOverride) || (!split && perConversationEffort && !!effortOverride));
  const brand = composerModelBrand(bot.engine, effectiveModel);
  // Keep the concrete preset ID for selection and delivery. Only the combined
  // trigger already displays its matching effort in a separate span.
  const preset = !split && modelEffortPreset(bot.engine, effectiveModel);
  const displayedModel = preset && preset.effort === effortLabel ? preset.model : effectiveModel || t("引擎默认模型");

  const modelTitle = !owner
    ? t("仅拥有者可修改 Bot 设置")
    : !online && !canReset
      ? t("Bot 当前离线。连接恢复后再调整模型和思考强度。")
      : perConversationModel
        ? (globalChanges
          ? t("全局修改已开启：修改将更新此 Bot 默认模型并同步到该 Bot 的所有对话")
          : t("仅影响当前对话。任务进行中修改，下次任务生效。开启「Bot 全局修改」可同步到该 Bot 的所有对话。"))
        : bot.engine === "pi"
          ? t("修改 Bot 默认会用于后续任务；/model 只调整当前对话")
          : t("此 Bot 的所有对话、群聊和话题共用");

  const effortTitle = !owner
    ? t("仅拥有者可修改 Bot 设置")
    : perConversationEffort
      ? (globalChanges
        ? bot.engine === "antigravity" ? t("全局修改已开启：此 Bot 的所有对话都将使用所选强度，并保留各自的模型家族")
          : t("全局修改已开启：修改将更新此 Bot 默认思考强度并同步到该 Bot 的所有对话")
        : t("仅影响当前对话。任务进行中修改，下次任务生效。开启「Bot 全局修改」可同步到该 Bot 的所有对话。"))
      : modelTitle;

  function open(next: Picker) {
    if (!owner || saving) return;
    setNotice("");
    setOpenedAt(performance.now());
    setPicker(previous => previous === next ? undefined : next);
  }

  function renderConversationMenu(catalog?: PreparedConversationCatalog) {
    if (!owner || !conversation || !picker || !(picker === "model" ? perConversationModel : perConversationEffort)) return null;
    return <ConversationModelMenu
      key={`${conversation.id}:${bot.id}:${globalChanges}:${picker}`}
      lastManual={lastManual} field={split ? picker : "both"} catalog={catalog} id={id} connection={connection}
      conversation={conversation} bot={bot} online={online} globalChanges={globalChanges}
      trigger={picker === "model" ? modelTrigger : effortTrigger} close={() => setPicker(undefined)}
      onSaving={setSaving}
      saved={(kind, next) => {
        if (kind === "model") setNotice(globalChanges
          ? t("已全局将此 Bot 及全部对话模型设为 {0}", next || t("引擎默认模型"))
          : next ? t("此对话模型已设为 {0}", next) : t("此对话已恢复使用 Bot 默认模型"));
        else setNotice(globalChanges
          ? !next && bot.engine === "antigravity" ? t("已更新此 Bot 的默认预设")
            : t("已全局将此 Bot 及全部对话思考强度设为 {0}", next || t("跟随引擎默认"))
          : next ? t("此对话思考强度已设为 {0}", next)
            : bot.engine === "antigravity" && modelOverride ? t("已恢复使用当前模型预设") : t("此对话已恢复使用 Bot 默认思考强度"));
      }}/>;
  }

  return <div className="composer-model-controls" role="group" aria-label={t("Bot 设置")}>
    <button
      ref={modelTrigger}
      type="button"
      className="composer-model-trigger"
      data-model-brand={brand}
      data-conversation-override={modelOverride ? "true" : undefined}
      aria-label={(perConversationModel ? t("此对话模型：{0}", displayedModel) : t("模型设置：{0}", displayedModel)) + (split ? "" : " · " + t("思考强度：{0}", effortLabel))}
      aria-controls={picker === "model" ? id : undefined}
      aria-expanded={picker === "model"}
      title={modelTitle}
      disabled={!owner || (!online && !canReset) || saving}
      onClick={() => open("model")}
    >
      {brand ? <BrandIcon brand={brand}/> : <Cpu size={13} aria-hidden="true"/>}
      <span className="composer-model-name" data-conversation-override={modelOverride ? "true" : undefined}>{displayedModel}</span>
      {!split && <span className="composer-effort-value" data-conversation-override={effortOverride ? "true" : undefined}>{effortLabel}</span>}
      <ChevronDown size={12} aria-hidden="true"/>
    </button>
    {split && <button
      ref={effortTrigger}
      type="button"
      className="composer-effort-trigger"
      data-conversation-override={effortOverride ? "true" : undefined}
      aria-label={perConversationEffort ? t("此对话思考强度：{0}", effortLabel) : t("思考强度：{0}", effortLabel)}
      aria-controls={picker === "effort" ? id : undefined}
      aria-expanded={picker === "effort"}
      title={effortTitle}
      disabled={!owner || (!online && !(perConversationEffort && effortOverride && !globalChanges)) || saving}
      onClick={() => open("effort")}
    >
      <Zap size={13} aria-hidden="true"/><span>{effortLabel}</span><ChevronDown size={12} aria-hidden="true"/>
    </button>}
    <ComposerSpeedButton connection={connection} bot={bot} conversationId={conversationId} online={online} owner={owner} available={speedAvailable} refreshKey={speedRefreshKey}/>
    <span className="screen-reader-only" role="status">{notice}</span>

    {bot.engine !== "codex" && renderConversationMenu()}
    {owner && (bot.engine === "codex" || (picker && !(picker === "model" ? perConversationModel : perConversationEffort))) && (
      <ComposerModelMenu
        key={bot.engine === "codex" ? `codex:${connection.state.user?.id}:${bot.id}` : picker}
        id={id} split={split} picker={picker} openedAt={openedAt ?? 0} connection={connection} bot={bot} online={online}
        renderScoped={picker && (picker === "model" ? perConversationModel : perConversationEffort) ? renderConversationMenu : undefined}
        trigger={picker === "model" ? modelTrigger : effortTrigger} close={() => setPicker(undefined)} onSaving={setSaving}
        saved={data => {
          setNotice(t("已切换为 {0} · {1}", data.model || t("引擎默认模型"), botEffortLabel(data) || t("跟随默认")));
        }}/>
    )}
  </div>;
}

function ConversationModelMenu({ lastManual, field, id, connection, conversation, bot, online, globalChanges, trigger, close, onSaving, saved, catalog }: {
  lastManual: RefObject<LastManualEffort>;
  field: Picker | "both"; catalog?: PreparedConversationCatalog;
  id: string; connection: HubConnection; conversation: Conversation; bot: Bot; online: boolean; globalChanges: boolean;
  trigger: RefObject<HTMLButtonElement | null>; close: () => void; onSaving: (value: boolean) => void; saved: (kind: Picker, value: string) => void;
}) {
  const { settings, botModelOverrides, loading, saving, error, reading, load, saveModel, save } = useConversationEffortState({
    connection,
    conversation,
    bot,
    online,
    catalog,
  });
  const [search, setSearch] = useState("");
  useEffect(() => { onSaving(saving); return () => onSaving(false); }, [saving, onSaving]);
  useEffect(() => {
    if (!settings || loading || error !== undefined) return;
    const panel = document.getElementById(id);
    if (panel?.contains(document.activeElement) && document.activeElement?.matches("input")) return;
    (panel?.querySelector<HTMLButtonElement>('button[aria-pressed="true"]') ?? panel?.querySelector<HTMLButtonElement>("button:not(:disabled)"))?.focus({ preventScroll: true });
  }, [settings, loading, error, id]);

  const { override, botDefault, effective } = effectiveConversationModel(conversation, bot);
  const effort = conversationEffortPicker(conversation, bot, settings, globalChanges, botModelOverrides);
  const effortValue = effort.levels.find(effort.levelPressed) ?? effort.defaultDisplay;
  const effortKey = JSON.stringify([conversation.id, bot.id, globalChanges, effort.targetModelId]);
  const effortLabel = globalChanges ? t("思考强度（全局修改）") : t("此对话思考强度");
  const engine = settings?.engine ?? bot.engine;
  const catalogBlocked = deepSeekCatalogBlocked(engine, settings?.catalogStatus);
  const defaultUnavailable = deepSeekDefaultUnavailable(settings?.engine, settings?.catalogStatus, settings?.choices);
  const options = modelOptions(engine, settings?.choices ?? []).filter((item) => item.id !== "");
  const shownOptions = (engine === "pi" || engine === "omp" || engine === "opencode") && search.trim()
    ? options.filter((opt) => `${opt.label ?? ""} ${opt.id} ${opt.provider ?? ""}`.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase()))
    : options;
  const defaultDisplay = settings?.model || botDefault || t("引擎默认模型");
  const currentModel = globalChanges ? settings?.model ?? botDefault : effective;
  const selectedOption = selectedModelOption(options, globalChanges ? settings?.model ?? botDefault : override);
  const modelBrand = composerModelBrand(engine, currentModel);
  const showRefresh = error === undefined && (engine === "pi" || engine === "omp" || engine === "opencode" || engine === "deepseek" || engine === "antigravity") && settings !== undefined && settings.catalogStatus !== "ready";
  const busy = loading || saving;
  const scope: ConversationSettingScope = globalChanges ? "global" : "conversation";

  const [effortFailed, setEffortFailed] = useState(false);
  async function choose(modelId: string) {
    if (saving) return;
    if (!globalChanges && (modelId === override
      || engine === "antigravity" && !!modelId && !!override && modelId === currentModel)) {
      return;
    }
    setEffortFailed(false);
    const updated = await saveModel(modelId, scope);
    if (updated) {
      saved("model", modelId);
      if (globalChanges && !catalog) { setEffortFailed(false); await load(); }
    }
  }

  async function chooseEffort(level: EffortValue) {
    if (busy || (!globalChanges && level === effort.override)) return;
    setEffortFailed(true);
    const updated = await save(level, scope);
    if (updated) {
      saved("effort", level);
      if (globalChanges && !catalog) { setEffortFailed(false); await load(); }
    }
  }

  // Before the first read, an override alone can render a reset button and
  // the wrong default level. Keep dismissal active while the catalog loads.
  const readingCatalog = online && !settings && error === undefined && !saving;
  return <DesktopMenuPortalContext.Provider value={true}>
    <DesktopMenu id={id} label={field === "effort" ? effortLabel : globalChanges ? t("选择模型（全局修改）") : t("此对话模型")} open close={() => { if (!saving) close(); }} trigger={trigger} placement="up-end" className={readingCatalog ? "composer-settings-menu is-reading-catalog" : "composer-settings-menu"}>
      {!readingCatalog && <div className="composer-picker-heading">
        <strong>{modelBrand && <BrandIcon brand={modelBrand}/>}{settings ? NEW_BOT_ENGINE_LABELS[settings.engine] : bot.engine}</strong>
        <span>{globalChanges ? t("Bot 全局修改") : t("仅影响当前对话")}</span>
      </div>}
      {(engine === "pi" || engine === "omp" || engine === "opencode") && settings && (
        <>
          <input
            className="pi-model-search"
            type="search"
            aria-label={t("搜索提供商或模型")}
            placeholder={t("搜索提供商或模型")}
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            onKeyDown={(event) => { if (event.key !== "Escape" && event.key !== "Tab") event.stopPropagation(); }}
          />
          <PiModelCatalogNotice engine={engine} status={settings.catalogStatus}/>
        </>
      )}
      {engine === "deepseek" && settings && <DeepSeekModelCatalogNotice status={settings.catalogStatus} defaultUnavailable={defaultUnavailable}/>}
      {!readingCatalog && field !== "effort" && <div className="composer-model-list">
        {(settings || override) && (
          <button
            type="button"
            data-menu-keep=""
            aria-pressed={globalChanges ? (settings?.model ?? botDefault) === "" && !override : !override}
            disabled={saving || (online && (!!catalog && !settings || error !== undefined)) || (globalChanges ? (!online || defaultUnavailable) : (!online && !override))}
            onClick={() => void choose("")}
          >
            <span className="quick-setting-check">
              {(globalChanges ? (settings?.model ?? botDefault) === "" && !override : !override) && <Check size={14}/>}
            </span>
            <span className="desktop-menu-label">{globalChanges ? t("引擎默认模型") : t("使用 Bot 默认")}</span>
            <span className="desktop-menu-value">{globalChanges ? (defaultUnavailable ? t("未设置") : t("跟随默认")) : defaultDisplay}</span>
          </button>
        )}
        {settings && !catalogBlocked && shownOptions.map((option) => {
          const pressed = option === selectedOption && (!globalChanges || !override);
          return (
            <button
              key={option.id}
              type="button"
              data-menu-keep=""
              aria-pressed={pressed}
              disabled={busy || !online || error !== undefined}
              onClick={() => void choose(conversationModelChoice(options, option, currentModel))}
            >
              <span className="quick-setting-check">{pressed && <Check size={14}/>}</span>
              <span className="desktop-menu-label">{modelOptionLabel(option, t("引擎默认模型"))}</span>
            </button>
          );
        })}
        {settings && !shownOptions.length && !catalogBlocked && <p className="desktop-menu-note" role="status">{t("没有匹配的模型")}</p>}
      </div>}
      {(busy || readingCatalog) && <p className={saving ? "screen-reader-only" : "desktop-menu-note"} role="status">{(saving || !catalog) && <LoaderCircle size={14} className="spin"/>}{saving ? t("保存中…") : t("正在读取…")}</p>}
      {error !== undefined && (
        <>
          <p className="quick-setting-error" role="alert">{(catalog && codexCatalogError(error)) ?? (effortFailed ? conversationEffortErrorText(error, reading) : conversationModelErrorText(error, reading))}</p>
          <button type="button" data-menu-keep="" disabled={busy || !online} onClick={() => { setEffortFailed(false); void load(true); }}>{t("重新读取")}</button>
        </>
      )}
      {showRefresh && (
        <button type="button" data-menu-keep="" disabled={busy || !online} onClick={() => { setEffortFailed(false); void load(true); }}>{t("重新读取")}</button>
      )}
      {!online && <p className="desktop-menu-note" role="status">{t("连接恢复后即可操作")}</p>}
      {!readingCatalog && field !== "model" && (settings || effort.override) && !catalogBlocked && !(defaultUnavailable && !effort.targetModelId) && <>
        <ComposerEffortSlider key={effortKey} label={effortLabel} memory={lastManual} memoryKey={effortKey}
          levels={effort.levels} selected={effort.levelPressed} value={effortValue}
          disabled={busy || !online || error !== undefined} incompatible={effort.globalIncompatibleLevel}
          reset={{
            label: effort.defaultLabel, active: effort.defaultPressed, hint: effort.defaultDisplay,
            disabled: saving || (online && (!!catalog && !settings || error !== undefined)) || effort.botDefaultIncompatible
              || (globalChanges ? !online : (!online && !effort.override)),
          }}
          unavailable={settings && !loading && !effort.levels.length
            ? effort.agy && settings.catalogStatus === "unavailable" ? t("暂时无法读取模型目录，请稍后重试。") : t("当前模型不支持调节思考强度")
            : undefined}
          onChoose={level => void chooseEffort(level)}/>
        {effort.botDefaultIncompatible && <p className="desktop-menu-note" role="status">{t("当前对话模型不支持 Bot 默认思考强度（{0}），原有覆盖已保留。", effort.defaultDisplay)}</p>}
        {effort.levels.some(effort.globalIncompatibleLevel) && <p className="desktop-menu-note" role="status">{t("部分对话单独指定了其他模型，不支持的思考强度已禁用。")}</p>}
      </>}
    </DesktopMenu>
  </DesktopMenuPortalContext.Provider>;
}

function ComposerModelMenu({ id, split, picker, openedAt, connection, bot, online, trigger, close, onSaving, saved: announce, renderScoped }: {
  renderScoped?: (catalog: PreparedConversationCatalog) => React.ReactNode;
  id: string; split: boolean; picker?: Picker; openedAt: number; connection: HubConnection; bot: Bot; online: boolean;
  trigger: RefObject<HTMLButtonElement | null>; close: () => void; onSaving: (value: boolean) => void; saved: (data: ModelSettings) => void;
}) {
  const { catalog, settings, busy, saving, error, reload, save } = useModelPickerCatalog(
    connection, bot, online, !!picker, openedAt, data => { announce(data); });
  const attempt = useRef<ModelChoice>(undefined);
  useLayoutEffect(() => { onSaving(saving); return () => onSaving(false); }, [saving, onSaving]);
  if (!picker) return null;
  if (renderScoped && catalog) return renderScoped(catalog);
  return <ComposerModelChoices key={picker} {...{ id, split, picker, bot, online, trigger, close, attempt, saving, error }}
    data={settings} busy={busy} load={reload} save={save}/>;
}

function ComposerModelChoices({ id, split, picker, bot, online, trigger, close, data, busy, saving, error, load, save, attempt }: {
  id: string; split: boolean; picker: Picker; bot: Bot; online: boolean;
  trigger: RefObject<HTMLButtonElement | null>; close: () => void;
  data?: ModelSettings; busy: boolean; saving: boolean; error: unknown;
  load: () => Promise<void>; save: (patch: ModelChoice & { revision: string }) => Promise<void>;
  attempt: RefObject<ModelChoice | undefined>;
}) {
  const [search, setSearch] = useState("");
  const focused = useRef(false);
  useEffect(() => {
    if (!data || busy || error !== undefined) return;
    const panel = document.getElementById(id);
    const active = document.activeElement;
    if (focused.current && active?.matches("button:not(:disabled)") && panel?.contains(active)) return;
    const choice = panel?.querySelector<HTMLButtonElement>('button[aria-pressed="true"]:not(:disabled)')
      ?? panel?.querySelector<HTMLButtonElement>("button:not(:disabled)");
    choice?.focus({ preventScroll: true });
    focused.current = !!choice;
  }, [data, busy, error, id]);
  const options = modelOptions(data?.engine ?? bot.engine, data?.choices ?? []);
  const shownOptions = (data?.engine === "pi" || data?.engine === "omp" || data?.engine === "opencode") && search.trim()
    ? options.filter(option => `${option.label ?? ""} ${option.id} ${option.provider ?? ""}`.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase())) : options;
  const selected = data && selectedModelOption(options, data.model);
  const effort = data ? selectedModelEffort(selected, data) : "";
  const levels = selected?.efforts ?? data?.customEfforts ?? [];
  const defaultOnly = levels.length === 1 && levels[0] === "" && effort === "";
  const disabled = busy || !online || error !== undefined || deepSeekCatalogBlocked(data?.engine ?? bot.engine, data?.catalogStatus);
  const defaultUnavailable = deepSeekDefaultUnavailable(data?.engine, data?.catalogStatus, data?.choices);
  function choose(next: { model: string; effort: ModelSettings["effort"] } | undefined) {
    if (!data || disabled || !next) return;
    if (next.model === data.model && next.effort === data.effort) return;
    attempt.current = next;
    void save({ revision: data.revision, ...next });
  }
  return <DesktopMenuPortalContext.Provider value={true}>
    <DesktopMenu id={id} label={picker === "model" ? t("快捷选择模型") : t("快捷选择思考强度")} open close={() => { if (!saving) close(); }} trigger={trigger} placement="up-end" className="composer-settings-menu">
      <p className="desktop-menu-heading"><span>{picker === "model" ? t("选择模型") : (selected ? modelOptionLabel(selected, t("引擎默认模型")) : data?.model || bot.model || t("引擎默认模型"))}</span><span className="desktop-menu-value">{data?.engine ?? bot.engine}</span></p>
      {(data?.engine === "pi" || data?.engine === "omp" || data?.engine === "opencode") && picker === "model" && <><input className="pi-model-search" type="search" aria-label={t("搜索提供商或模型")} placeholder={t("搜索提供商或模型")} value={search} onChange={event => setSearch(event.target.value)} onKeyDown={event => { if (event.key !== "Escape" && event.key !== "Tab") event.stopPropagation(); }}/><PiModelCatalogNotice engine={data.engine} status={data.catalogStatus}/></>}
      {data?.engine === "deepseek" && <DeepSeekModelCatalogNotice status={data.catalogStatus} defaultUnavailable={defaultUnavailable}/>}
      {picker === "model" && <div className="composer-model-list">
        {data && shownOptions.map(option => {
          const next = selectModel(options, option.id, data, data.customEfforts);
          return <button key={option.id} type="button" data-menu-keep="" aria-pressed={selected?.id === option.id} disabled={disabled || defaultUnavailable && !option.id} onClick={() => choose(selected?.id === option.id ? { model: data.model, effort: data.effort } : next)}><span className="quick-setting-check">{selected?.id === option.id && <Check size={14}/>}</span><span className="desktop-menu-label">{defaultUnavailable && !option.id ? t("引擎默认模型（未设置）") : modelOptionLabel(option, t("引擎默认模型"))}</span><span className="desktop-menu-value">{(data.engine === "deepseek" || data.engine === "opencode") && next.effort === "off" ? t("关闭推理（off）") : next.effort || t("跟随默认")}</span></button>;
        })}
        {data && picker === "model" && !shownOptions.length && <p className="desktop-menu-note" role="status">{t("没有匹配的模型")}</p>}
      </div>}
      {data && (!split || picker === "effort") && <ComposerEffortSlider key={data.model}
        label={t("快捷选择思考强度")} value={effort} selected={level => effort === level}
        levels={levels.filter((level): level is Exclude<EffortValue, ""> => !!level)}
        disabled={disabled || defaultUnavailable && selected?.id === ""}
        reset={levels.includes("") && !defaultOnly ? { label: t("跟随默认"), active: !effort, disabled: disabled || defaultUnavailable && selected?.id === "" } : undefined}
        unavailable={defaultOnly ? t("由模型决定") : undefined}
        onChoose={level => choose(selectModelEffort(selected, data.model, level))}/>}
      {busy && <p className={saving ? "screen-reader-only" : "desktop-menu-note"} role="status">{(saving || bot.engine !== "codex") && <LoaderCircle size={14} className="spin"/>}{saving ? t("保存中…") : t("正在读取…")}</p>}
      {error !== undefined && <><p className="quick-setting-error" role="alert">{(bot.engine === "codex" ? codexCatalogError(error) : undefined) ??
        modelSettingsErrorText(error, data && attempt.current ? { engine: data.engine, ...attempt.current, choices: data.choices } : undefined)}</p><button type="button" data-menu-keep="" disabled={busy || !online} onClick={() => void load()}>{t("重新读取")}</button></>}
      {error === undefined && (data?.engine === "pi" || data?.engine === "omp" || data?.engine === "opencode" || data?.engine === "deepseek") && data.catalogStatus !== "ready" && <button type="button" data-menu-keep="" disabled={busy || !online} onClick={() => void load()}>{t("重新读取")}</button>}
      {!online && <p className="desktop-menu-note" role="status">{t("连接恢复后即可操作")}</p>}
      <p className="quick-setting-scope">{bot.engine === "pi" ? t("修改 Bot 默认会用于后续任务；/model 只调整当前对话") : t("{0} · 所有对话共用，下次任务生效", bot.name)}</p>
    </DesktopMenu>
  </DesktopMenuPortalContext.Provider>;
}
