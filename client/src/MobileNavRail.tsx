import { useId, useRef, useState, type MouseEvent as ReactMouseEvent, type ReactNode } from "react";
import { Bot, ChevronDown, ChevronLeft, ChevronRight, ChevronUp, History, LayoutGrid, MessageSquare, User } from "lucide-react";
import { t, useLocale } from "./i18n.js";
import { GithubIcon } from "./GithubIcon.js";
import { TeamworkFlowGlyph } from "./teamwork/TeamworkEntryIcon.js";
import { RemoteScreenIcon } from "./RemoteScreenIcon.js";
import type { RailPlace } from "./mobile-rail-kept.js";
import "./mobile-nav-rail.css";

/** Every page of the phone home. `bots` is the Bot status page; `byBot` lists
 * conversations grouped by Bot. */
export type MobilePlace = "chats" | "byBot" | "projects" | "recent" | "overview" | "bots" | "teamwork" | "me";
export type MobileNavBadge = { kind: string; content: ReactNode; label: string };

const RAIL_ICON = 24;
const HOLD_MS = 420;

/** The name and icon of a rail page, shared with the setting that keeps some of them. */
export function railPage(id: RailPlace, size = RAIL_ICON): { label: string; icon: ReactNode } {
  const drawn = { size, strokeWidth: 1.75 };
  switch (id) {
    case "chats": return { label: t("按对话"), icon: <MessageSquare {...drawn}/> };
    case "byBot": return { label: t("按 Bot"), icon: <Bot {...drawn}/> };
    case "projects": return { label: t("按项目"), icon: <GithubIcon size={size}/> };
    case "recent": return { label: t("最近"), icon: <History {...drawn}/> };
    case "overview": return { label: t("全览"), icon: <LayoutGrid {...drawn}/> };
    case "teamwork": return { label: "TeamWork", icon: <TeamworkFlowGlyph size={size}/> };
    case "screen": return { label: t("屏幕控制"), icon: <RemoteScreenIcon size={size}/> };
    case "me": return { label: t("我的"), icon: <User {...drawn}/> };
  }
}

/** Icon-only navigation of the phone home. The icons already name the page, so
 * the title beside them belongs to the Host filter. Holding one shows its name. */
export function MobileNavRail({ place, go, projects, disabled, unread, teamwork, pins, screen, reduce }: {
  place: MobilePlace;
  go: (place: MobilePlace) => void;
  projects?: boolean;
  disabled?: boolean;
  screen?: () => void;
  unread?: { content: ReactNode; label: string };
  /** Undefined hides the page; `badge` is its most urgent state. */
  teamwork?: { badge?: MobileNavBadge };
  /** Conversations kept in the rail, above its pages. */
  pins?: ReactNode;
  /** Reduced, only the kept pages and the open one show. Undefined always shows every page. */
  reduce?: { on: boolean; kept: readonly RailPlace[]; change: (on: boolean) => void };
}) {
  useLocale();
  const id = useId();
  const [named, setNamed] = useState<RailPlace>();
  const hold = useRef<number>(undefined);
  const held = useRef(false);
  const release = () => { window.clearTimeout(hold.current); setNamed(undefined); };
  const groups: RailPlace[][] = [
    ["chats", "byBot", ...(projects ? ["projects" as const] : []), "recent"],
    ["overview", ...(teamwork ? ["teamwork" as const] : []), ...(screen ? ["screen" as const] : [])],
    ["me"],
  ];
  const noteOf = (page: RailPlace) => page === "chats" ? unread?.label : page === "teamwork" ? teamwork?.badge?.label : undefined;
  // The open page stays visible, so the rail always says where you are.
  const away = (page: RailPlace) => !!reduce?.on && page !== place && !reduce.kept.includes(page);
  const reducible = !!reduce && groups.flat().some(page => !reduce.kept.includes(page));
  // What a hidden icon would have said moves to the arrow.
  const missed = groups.flat().filter(page => away(page) && noteOf(page) && !(page === "teamwork" && teamwork?.badge?.kind === "completed"));
  const missedState = missed.includes("chats") ? "failed" : missed.length ? teamwork?.badge?.kind : undefined;
  const reduceLabel = reduce?.on ? t("展开全部图标") : t("缩小图标");
  return <nav className="mh-rail" aria-label={t("主导航")}>
    {pins}
    <div className="mh-rail-pages" data-reduced={reducible && reduce.on || undefined}>
    {reducible && <button type="button" className="mh-rail-reduce" aria-label={reduceLabel} title={reduceLabel} aria-expanded={!reduce.on} disabled={disabled}
      aria-describedby={missed.length ? `${id}-missed` : undefined} onClick={() => reduce.change(!reduce.on)}>
      <span aria-hidden="true">{reduce.on ? <ChevronUp size={17} strokeWidth={2}/> : <ChevronDown size={17} strokeWidth={2}/>}{missedState && <i data-state={missedState}/>}</span>
      {missed.length > 0 && <span className="mh-sr-only" id={`${id}-missed`}>{missed.map(noteOf).join(" · ")}</span>}
    </button>}
    {groups.map((items, index) => <div className="mh-rail-group" key={index}>
      {items.map(page => {
        const { label, icon } = railPage(page);
        const badge = page === "teamwork" ? teamwork?.badge : undefined;
        const note = noteOf(page);
        return <button key={page} type="button" className="mh-rail-item" data-place={page} data-away={away(page) || undefined} aria-label={label} disabled={disabled}
          aria-current={place === page ? "page" : undefined} aria-describedby={note && `${id}-${page}`}
          onPointerDown={() => {
            held.current = false;
            window.clearTimeout(hold.current);
            hold.current = window.setTimeout(() => { held.current = true; setNamed(page); }, HOLD_MS);
          }}
          onPointerUp={release} onPointerLeave={release} onPointerCancel={release}
          onContextMenu={(event: ReactMouseEvent) => event.preventDefault()}
          // Reading a name is not a visit: the click after a hold is ignored.
          onClick={() => { if (held.current) { held.current = false; return; } if (page === "screen") screen?.(); else go(page); }}>
          <span className="mh-rail-icon" aria-hidden="true">
            {icon}
            {page === "chats" && unread && <span className="mh-tab-badge">{unread.content}</span>}
            {badge && <span className="mh-workflow-badge" data-state={badge.kind}>{badge.content}</span>}
          </span>
          {note && <span className="mh-sr-only" id={`${id}-${page}`}>{note}</span>}
          {named === page && <span className="mh-rail-name" aria-hidden="true">{label}</span>}
        </button>;
      })}
    </div>)}</div>
  </nav>;
}

/** The small handle halfway down the rail's edge, the same one the desktop has.
 * `aside` moves it off the edge, out of the way of the icons beside it. */
export function MobileRailToggle({ collapsed, aside, change }: { collapsed: boolean; aside?: boolean; change: (collapsed: boolean) => void }) {
  useLocale();
  const label = collapsed ? t("展开左侧导航栏") : t("收起左侧导航栏");
  return <button type="button" className="mh-rail-toggle" data-aside={!collapsed && aside || undefined} aria-label={label} title={label} aria-expanded={!collapsed} onClick={() => change(!collapsed)}>
    {collapsed ? <ChevronRight size={10} strokeWidth={2.3} aria-hidden="true"/> : <ChevronLeft size={10} strokeWidth={2.3} aria-hidden="true"/>}
  </button>;
}
