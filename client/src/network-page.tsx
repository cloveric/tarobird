import { createContext, useCallback, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { ChevronLeft } from "lucide-react";
import { CreationDialog } from "./CreationDialog.js";
import type { NetworkNavigationGuard } from "./network-navigation.js";
import { t } from "./i18n.js";

/** The child page shown instead of the list. Phones put both in their header. */
export type NetworkPageView = { title: string; /** Where back leads when it is not the list. */ backLabel?: string; back: () => void };
/** 「设备与网络」 as a settings page: settings owns the frame, the navigation and
 * the devices of its host; the network manager fills in computers and networks. */
export type NetworkPage = {
  /** The host these settings belong to: its network is the first one shown. */
  hostKey?: string;
  phone: boolean;
  /** A child page of settings itself (one device) covers the list. */
  covered: boolean;
  /** Opens one computer's details: from the start, or asked for later. */
  request?: { hostKey: string; serial: number; relayBot?: string };
  addButton: RefObject<HTMLButtonElement | null>;
  /** True when settings itself runs the pairing flow for this host. */
  addDevice: (hostKey: string, mode: "invite" | "computer" | "approve") => boolean;
  devices: ReactNode;
  balancing?: { on: boolean; content: ReactNode };
  /** Leaves settings, asking about unsaved changes first. */
  leave: NetworkNavigationGuard;
  /** Closes settings, for a phone page that was opened without its list. */
  exit: () => void;
  refreshing: boolean;
  refresh: () => void;
  viewChange: (view: NetworkPageView | undefined) => void;
  stateChange: (state: { dirty: boolean; busy: boolean }) => void;
};
export const NetworkPageContext = createContext<((page: NetworkPage) => ReactNode) | undefined>(undefined);

/** One or two levels below 「设备与网络」, in the same pane: a back link and a title on
 * desktop, only the content on phones, whose header already shows both. */
export function NetworkSubpage({ title, parent, backLabel, named, badge, edit, aside, phone, hidden, busy, back, className = "", children }: { title: string; /** The computer this page belongs to; without it the page belongs to the list. */ parent?: string; backLabel?: string; /** Phones repeat the title above the content when their header only names the kind of page. */ named?: boolean; badge?: ReactNode; edit?: ReactNode; aside?: ReactNode; phone: boolean; hidden?: boolean; busy?: boolean; back: () => void; className?: string; children: ReactNode }) {
  const root = useRef<HTMLElement>(null);
  // Opening replaces the focused row, so focus moves to the page's own title;
  // the list takes it back to that row when this page closes.
  useLayoutEffect(() => { if (!hidden) root.current?.focus({ preventScroll: true }); }, [hidden]);
  return <section ref={root} tabIndex={-1} hidden={hidden} className={`network-page-view ${className}`} aria-label={title}>
    {!phone && <button type="button" className="network-page-back" aria-label={backLabel ?? (parent ? t("返回主机详情") : t("返回设备与网络"))} disabled={busy} onClick={back}><ChevronLeft size={16} aria-hidden="true"/>{parent ?? t("设备与网络")}</button>}
    {(!phone || named) && <div className="network-page-title"><h3>{title}</h3>{badge}{edit}{aside}</div>}
    {children}
  </section>;
}

/** The same page without settings around it, for a device none of whose saved
 * computers can be opened: settings always belong to one of them. */
export function NetworkPageDialog({ computer, page, close }: { computer?: string; page: (page: NetworkPage) => ReactNode; close: () => void }) {
  const [view, setView] = useState<NetworkPageView>(), [state, setState] = useState({ dirty: false, busy: false }), addButton = useRef<HTMLButtonElement>(null);
  const refresh = useCallback(() => undefined, []);
  return <CreationDialog mobilePage back={!!view} title={view?.title ?? t("设备与网络")} close={view ? view.back : close} closeLabel={view ? view.backLabel ?? t("返回设备与网络") : t("关闭设备与网络")} busy={state.busy} showHost={false} className="network-page-dialog">
    <div className="settings-content"><div className="network-settings">{page({ request: computer ? { hostKey: computer, serial: 0 } : undefined, phone: true, covered: false, addButton, addDevice: () => false, devices: null, leave: navigate => { close(); navigate(); }, exit: close, refreshing: false, refresh, viewChange: setView, stateChange: setState })}</div></div>
  </CreationDialog>;
}
