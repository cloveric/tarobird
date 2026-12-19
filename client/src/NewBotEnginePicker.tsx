import { Check, ChevronDown, Plus, SquareTerminal } from "lucide-react";
import { useId, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import type { BotCatalog, CreateBotInput } from "../../src/client-protocol/bots.js";
import { useBackAction } from "./back-navigation.js";
import { BrandIcon } from "./BotName.js";
import { t } from "./i18n.js";
import { resolveModelBrand } from "./model-brand.js";
import { NEW_BOT_ENGINE_LABELS } from "./new-bot-hints.js";
import "./new-bot-engine-picker.css";

type Engine = CreateBotInput["engine"];
const engineOrder = Object.keys(NEW_BOT_ENGINE_LABELS);

function EngineMark({ engine }: { engine: Engine }) {
  const brand = resolveModelBrand({ engine })?.brand;
  return brand
    ? <span className="new-bot-engine-mark" data-model-brand={brand}><BrandIcon brand={brand}/></span>
    : <SquareTerminal size={16} aria-hidden="true"/>;
}

export function NewBotEnginePicker({ catalog, engine, customAgentId, describedBy, disabled, selectionDisabled, select, registration }: {
  catalog: BotCatalog | undefined;
  engine: Engine;
  customAgentId: string;
  describedBy: string;
  disabled: boolean;
  selectionDisabled: boolean;
  select: (engine: Engine, agentId?: string) => void;
  registration?: { disabled: boolean; open: () => void };
}) {
  const id = useId();
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const [expanded, setExpanded] = useState(false);
  const builtIn = catalog?.engines.slice().sort((left, right) => engineOrder.indexOf(left.id) - engineOrder.indexOf(right.id));
  const customAgents = catalog?.customAgents ?? [];
  const selectedAgent = engine === "custom-acp" ? customAgents.find(agent => agent.id === customAgentId) : undefined;
  const label = selectedAgent ? `${selectedAgent.name} (ACP)` : NEW_BOT_ENGINE_LABELS[engine];
  const triggerDisabled = disabled || selectionDisabled && (!registration || registration.disabled);
  const open = expanded && !triggerDisabled;

  const close = (restoreFocus = false) => {
    if (restoreFocus) trigger.current?.focus({ preventScroll: true });
    setExpanded(false);
  };
  useBackAction(menu, () => { close(true); });

  useLayoutEffect(() => {
    if (triggerDisabled) setExpanded(false);
    const popup = menu.current, anchor = trigger.current;
    if (!open || !popup || !anchor) return;
    // Put the menu above the dialog's scrolling form, keeping it in the modal's focus tree.
    const floating = typeof popup.showPopover === "function";
    const place = () => {
      if (!floating) return;
      const bounds = anchor.getBoundingClientRect();
      const width = Math.min(Math.max(bounds.width, 232), window.innerWidth - 16);
      const top = bounds.bottom + 4;
      const below = window.innerHeight - top - 8;
      const above = bounds.top - 12;
      const upward = below < popup.scrollHeight && above > below;
      popup.style.width = `${width}px`;
      popup.style.left = `${Math.max(8, Math.min(bounds.left, window.innerWidth - width - 8))}px`;
      popup.style.top = upward ? "auto" : `${top}px`;
      popup.style.bottom = upward ? `${window.innerHeight - bounds.top + 4}px` : "auto";
      popup.style.maxHeight = `${Math.max(0, upward ? above : below)}px`;
    };
    if (floating) {
      popup.dataset.floating = "true";
      popup.showPopover();
      place();
    }
    const selected = popup.querySelector<HTMLButtonElement>("[aria-checked=true]");
    const active = selected ?? popup.querySelector<HTMLButtonElement>("button") ?? popup;
    active.focus({ preventScroll: true });
    const activeBottom = active.offsetTop + active.offsetHeight;
    if (activeBottom > popup.clientHeight) popup.scrollTop = activeBottom - popup.clientHeight;
    const outside = (event: PointerEvent) => {
      if (event.target instanceof Node && !root.current?.contains(event.target)) setExpanded(false);
    };
    // A focus or keyboard scroll can finish just after opening. Follow the
    // trigger, without closing a menu the user is about to click.
    const moved = (event: Event) => {
      if (event.target instanceof Node && !event.target.contains(anchor)) return;
      const bounds = anchor.getBoundingClientRect();
      const viewport = anchor.closest(".creation-content, .single-host-creation > form")?.getBoundingClientRect();
      if (viewport && (bounds.top >= viewport.bottom || bounds.bottom <= viewport.top)) close(true);
      else place();
    };
    const form = anchor.closest("form");
    const resize = new ResizeObserver(place);
    if (form) resize.observe(form);
    document.addEventListener("pointerdown", outside, true);
    window.addEventListener("resize", moved);
    window.addEventListener("scroll", moved, true);
    return () => {
      resize.disconnect();
      document.removeEventListener("pointerdown", outside, true);
      window.removeEventListener("resize", moved);
      window.removeEventListener("scroll", moved, true);
    };
  }, [open, triggerDisabled]);

  const navigate = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return;
    if (event.key === "Escape" || event.key === "Tab") {
      close(true);
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
      }
      return;
    }
    const keys = ["ArrowDown", "ArrowUp", "Home", "End"];
    if (!keys.includes(event.key)) return;
    event.preventDefault();
    const items = [...event.currentTarget.querySelectorAll<HTMLButtonElement>("button")];
    if (!items.length) return;
    const index = items.indexOf(document.activeElement as HTMLButtonElement);
    const step = event.key === "ArrowDown" ? 1 : -1;
    const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1
      : index < 0 ? (step > 0 ? 0 : items.length - 1) : (index + step + items.length) % items.length;
    items[next]?.focus();
  };

  const row = (id: Engine, name: string, unavailable?: string, agentId?: string) => {
    const selected = engine === id && (id !== "custom-acp" || customAgentId === agentId);
    const blocked = selectionDisabled || !!unavailable;
    return <button key={agentId ?? id} type="button" value={agentId ? `custom-acp:${agentId}` : id} role="menuitemradio" aria-checked={selected} aria-disabled={blocked || undefined} tabIndex={-1}
      onClick={() => {
        if (blocked) return;
        close(true);
        if (!selected) select(id, agentId);
      }}>
      <EngineMark engine={id}/><span className="new-bot-engine-row-label">{name}{unavailable && <small>{unavailable}</small>}</span>
      {selected && <Check size={15} aria-hidden="true"/>}
    </button>;
  };

  return <div ref={root} className="new-bot-engine-picker" onBlur={event => {
    if (!event.currentTarget.contains(event.relatedTarget)) close();
  }}>
    <span id={`${id}-label`}>{t("引擎")}</span>
    <button ref={trigger} type="button" className="new-bot-engine-trigger" value={engine === "custom-acp" && customAgentId ? `custom-acp:${customAgentId}` : engine} disabled={triggerDisabled}
      aria-labelledby={`${id}-label ${id}-value`} aria-describedby={describedBy} aria-haspopup="menu" aria-expanded={open} aria-controls={open ? id : undefined}
      onClick={() => setExpanded(value => !value)} onKeyDown={event => {
        if (event.key === "ArrowDown" || event.key === "ArrowUp") { event.preventDefault(); setExpanded(true); }
      }}>
      <EngineMark engine={engine}/><span id={`${id}-value`} className="new-bot-engine-value" title={label}>{label}</span><ChevronDown size={15} aria-hidden="true"/>
    </button>
    {open && <div ref={menu} id={id} className="new-bot-engine-popup" role="menu" aria-labelledby={`${id}-label`} popover="manual" tabIndex={-1} onKeyDown={navigate}>
      {builtIn?.map(item => row(item.id, NEW_BOT_ENGINE_LABELS[item.id], item.platformUnsupported ? t("当前系统暂不支持") : item.available ? undefined : t("未检测到 CLI")))}
      {customAgents.length > 0 && <div role="group" aria-label={t("本机自定义 ACP Agent")}>
        {customAgents.map(agent => row("custom-acp", `${agent.name} (ACP)`, agent.available ? undefined : t("未检测到 CLI"), agent.id))}
      </div>}
      {registration && <><div className="new-bot-engine-divider" role="separator"/><button type="button" role="menuitem" aria-haspopup="dialog" aria-disabled={registration.disabled || undefined} tabIndex={-1}
        onClick={() => { if (!registration.disabled) { close(true); registration.open(); } }}>
        <Plus size={16} aria-hidden="true"/><span className="new-bot-engine-row-label">{t("添加其他 CLI")}</span><small>ACP</small>
      </button></>}
    </div>}
  </div>;
}
