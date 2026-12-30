import { useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import { FileText, Folder, PanelRight, Presentation, SquarePen, Terminal } from "lucide-react";
import { DesktopMenu } from "./DesktopMenu.js";
import { t } from "./i18n.js";
import { desktopRailStorage } from "./use-desktop-rail-order.js";
import type { WorkbenchController } from "./workbench-controller.js";

export type WorkbenchCreation = "slides" | "board" | "note";

export function createWorkbenchShortcut(controller: WorkbenchController, kind: WorkbenchCreation) {
  switch (kind) {
    case "slides": return controller.createDesign(t("演示文稿"), undefined, undefined, undefined, "slides");
    case "board": return controller.createBoard(t("白板"));
    case "note": return controller.createMarkdown(t("笔记.md"));
  }
}

export type DesktopToolShortcut = { id: string; label: string; icon: ReactNode; run?: () => void };

export function builtInToolShortcuts(actions: Partial<Record<"files" | "side" | "terminal" | WorkbenchCreation, () => void>>): DesktopToolShortcut[] {
  const glyphs = { files: Folder, side: PanelRight, slides: Presentation, board: SquarePen, note: FileText, terminal: Terminal };
  const labels = { files: t("文件"), side: t("侧边对话"), slides: t("演示文稿"), board: t("白板"), note: t("笔记"), terminal: t("终端") };
  return (Object.keys(glyphs) as Array<keyof typeof glyphs>).map(id => {
    const Glyph = glyphs[id];
    return { id, label: labels[id], icon: <Glyph size={18} strokeWidth={1.85} aria-hidden="true"/>, run: actions[id] };
  });
}

const pins = desktopRailStorage("tarobird.desktopRailToolPins");
export const toolPluginKey = (key: string) => `plugin:${key}`;
export type ToolPinBindings = ReturnType<typeof useDesktopToolPins>["bindings"];

export function useDesktopToolPins(enabled: boolean) {
  const order = pins.useOrder();
  const menuId = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const [menu, setMenu] = useState<{ id: string; point: { x: number; y: number } }>();
  useLayoutEffect(() => { if (!enabled) setMenu(undefined); }, [enabled]);
  const setPinned = (id: string, pinned: boolean) => pins.update(previous =>
    pinned ? previous.includes(id) ? previous : [...previous, id] : previous.filter(key => key !== id));
  const open = (id: string, element: HTMLButtonElement, point?: { x: number; y: number }) => {
    const bounds = element.getBoundingClientRect();
    trigger.current = element;
    setMenu({ id, point: point ?? { x: bounds.right, y: bounds.top } });
  };
  const bindings = enabled ? (id: string) => ({
    "aria-haspopup": "menu" as const,
    "aria-expanded": menu?.id === id,
    "aria-controls": menu?.id === id ? menuId : undefined,
    onContextMenu: (event: MouseEvent<HTMLButtonElement>) => {
      event.preventDefault(); event.stopPropagation();
      open(id, event.currentTarget, event.clientX || event.clientY ? { x: event.clientX, y: event.clientY } : undefined);
    },
    onKeyDown: (event: KeyboardEvent<HTMLButtonElement>) => {
      if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
      event.preventDefault(); event.stopPropagation();
      open(id, event.currentTarget);
    },
  }) : undefined;
  return {
    order, setPinned, bindings,
    menu: enabled && menu && <DesktopMenu id={menuId} label={t("快捷方式操作")} open point={menu.point} placement="down-start"
      trigger={trigger} close={() => setMenu(undefined)} portalTarget={trigger.current?.closest(".host-workspace")}>
      <button type="button" role="menuitem" onClick={() => setPinned(menu.id, !order.includes(menu.id))}>
        {order.includes(menu.id) ? t("取消固定") : t("固定到左侧栏")}
      </button>
    </DesktopMenu>,
  };
}
