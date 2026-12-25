import { useId, useRef, useState, type MouseEvent as ReactMouseEvent, type ReactNode } from "react";
import { Bot, ChevronLeft, ChevronRight, History, LayoutGrid, MessageSquare, User } from "lucide-react";
import { t, useLocale } from "./i18n.js";
import { GithubIcon } from "./GithubIcon.js";
import { TeamworkFlowGlyph } from "./teamwork/TeamworkEntryIcon.js";
import { RemoteScreenIcon } from "./RemoteScreenIcon.js";
import "./mobile-nav-rail.css";

/** Every page of the phone home. `bots` is the Bot status page; `byBot` lists
 * conversations grouped by Bot. */
export type MobilePlace = "chats" | "byBot" | "projects" | "recent" | "overview" | "bots" | "teamwork" | "me";
export type MobileNavBadge = { kind: string; content: ReactNode; label: string };

type Item = { id: MobilePlace | "screen"; label: string; icon: ReactNode };
const RAIL_ICON = 24;
const HOLD_MS = 420;

/** Icon-only navigation of the phone home. The icons already name the page, so
 * the title beside them belongs to the Host filter. Holding one shows its name. */
export function MobileNavRail({ place, go, projects, disabled, unread, teamwork, pins, screen }: {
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
}) {
  useLocale();
  const id = useId();
  const [named, setNamed] = useState<Item["id"]>();
  const hold = useRef<number>(undefined);
  const held = useRef(false);
  const release = () => { window.clearTimeout(hold.current); setNamed(undefined); };
  const groups: Item[][] = [
    [
      { id: "chats", label: t("按对话"), icon: <MessageSquare size={RAIL_ICON} strokeWidth={1.75}/> },
      { id: "byBot", label: t("按 Bot"), icon: <Bot size={RAIL_ICON} strokeWidth={1.75}/> },
      ...(projects ? [{ id: "projects", label: t("按项目"), icon: <GithubIcon size={RAIL_ICON}/> } as const] : []),
      { id: "recent", label: t("最近"), icon: <History size={RAIL_ICON} strokeWidth={1.75}/> },
    ],
    [
      { id: "overview", label: t("全览"), icon: <LayoutGrid size={RAIL_ICON} strokeWidth={1.75}/> },
      ...(teamwork ? [{ id: "teamwork", label: "TeamWork", icon: <TeamworkFlowGlyph size={RAIL_ICON}/> } as const] : []),
      ...(screen ? [{ id: "screen", label: t("屏幕控制"), icon: <RemoteScreenIcon size={RAIL_ICON}/> } as const] : []),
    ],
    [{ id: "me", label: t("我的"), icon: <User size={RAIL_ICON} strokeWidth={1.75}/> }],
  ];
  return <nav className="mh-rail" aria-label={t("主导航")}>
    {pins}
    <div className="mh-rail-pages">{groups.map((items, index) => <div className="mh-rail-group" key={index}>
      {items.map(item => {
        const badge = item.id === "teamwork" ? teamwork?.badge : undefined;
        const note = item.id === "chats" ? unread?.label : badge?.label;
        return <button key={item.id} type="button" className="mh-rail-item" data-place={item.id} aria-label={item.label} disabled={disabled}
          aria-current={place === item.id ? "page" : undefined} aria-describedby={note && `${id}-${item.id}`}
          onPointerDown={() => {
            held.current = false;
            window.clearTimeout(hold.current);
            hold.current = window.setTimeout(() => { held.current = true; setNamed(item.id); }, HOLD_MS);
          }}
          onPointerUp={release} onPointerLeave={release} onPointerCancel={release}
          onContextMenu={(event: ReactMouseEvent) => event.preventDefault()}
          // Reading a name is not a visit: the click after a hold is ignored.
          onClick={() => { if (held.current) { held.current = false; return; } if (item.id === "screen") screen?.(); else go(item.id); }}>
          <span className="mh-rail-icon" aria-hidden="true">
            {item.icon}
            {item.id === "chats" && unread && <span className="mh-tab-badge">{unread.content}</span>}
            {badge && <span className="mh-workflow-badge" data-state={badge.kind}>{badge.content}</span>}
          </span>
          {note && <span className="mh-sr-only" id={`${id}-${item.id}`}>{note}</span>}
          {named === item.id && <span className="mh-rail-name" aria-hidden="true">{item.label}</span>}
        </button>;
      })}
    </div>)}</div>
  </nav>;
}

/** The small handle halfway down the rail's edge, the same one the desktop has. */
export function MobileRailToggle({ collapsed, change }: { collapsed: boolean; change: (collapsed: boolean) => void }) {
  useLocale();
  const label = collapsed ? t("展开左侧导航栏") : t("收起左侧导航栏");
  return <button type="button" className="mh-rail-toggle" aria-label={label} title={label} aria-expanded={!collapsed} onClick={() => change(!collapsed)}>
    {collapsed ? <ChevronRight size={10} strokeWidth={2.3} aria-hidden="true"/> : <ChevronLeft size={10} strokeWidth={2.3} aria-hidden="true"/>}
  </button>;
}
