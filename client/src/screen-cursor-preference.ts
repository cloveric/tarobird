import type { ScreenPointer } from "../../src/client-protocol/remote-screen.js";

/** Per-viewer-device setting: hide the target computer's own cursor in remote screen video.
 * Defaults to hidden (`true`). Stored in localStorage so it persists across sessions and Hosts. */
export const SCREEN_HIDE_TARGET_CURSOR_KEY = "tarobird.screen.hideTargetCursor";

export function readHideTargetCursorPreference(
  storage: Pick<Storage, "getItem"> | undefined = typeof localStorage !== "undefined" ? localStorage : undefined,
): boolean {
  try {
    const value = storage?.getItem(SCREEN_HIDE_TARGET_CURSOR_KEY);
    if (value === "0" || value === "false") return false;
    if (value === "1" || value === "true") return true;
  } catch { /* blocked storage falls back to default (hidden) */ }
  return true;
}

export function writeHideTargetCursorPreference(
  hide: boolean,
  storage: Pick<Storage, "setItem"> | undefined = typeof localStorage !== "undefined" ? localStorage : undefined,
): void {
  try {
    storage?.setItem(SCREEN_HIDE_TARGET_CURSOR_KEY, hide ? "1" : "0");
  } catch { /* keep in-memory preference when storage is blocked */ }
}

export type HideCursorUnavailableKind = "host_unsupported" | "capture_unsupported" | undefined;

export function resolveHideCursorUnavailable(args: {
  mobile: boolean;
  hostSupportsHideCursor: boolean;
  statusHideCursorAvailable?: boolean;
  connected: boolean;
  hideCursorNegotiated?: boolean;
  hideCursorSupported?: boolean;
}): HideCursorUnavailableKind {
  if (args.mobile) return undefined;
  if (!args.hostSupportsHideCursor) return "host_unsupported";
  if (args.connected) {
    if (args.hideCursorNegotiated === false) return "host_unsupported";
    if (args.hideCursorSupported === false) return "capture_unsupported";
    return undefined;
  }
  if (args.statusHideCursorAvailable === false) return "host_unsupported";
  return undefined;
}

export type DesktopCanvasPointer = ScreenPointer | "aim" | undefined;

/** Decides what cursor the desktop viewer renders over the canvas while controlling.
 * - When the target confirmed its cursor is excluded (`targetCursorHidden`), always show ONLY
 *   our small aim dot (`.screen-pointer-aim`), regardless of native cursor shape availability.
 * - When the user wants the target cursor hidden, the session negotiated hide-cursor, and the
 *   target capturer reported it cannot exclude the cursor (`hideCursorSupported === false`),
 *   hide the viewer cursor (`"none"`) rather than silently drawing two pointers.
 * - When the setting is off (or on an older Host without hide-cursor), keep existing behavior. */
export function resolveDesktopCanvasPointer(args: {
  mobile: boolean;
  controlling: boolean;
  fresh: boolean;
  hideTargetCursor: boolean;
  pointer?: ScreenPointer;
  hideCursorSupported?: boolean;
  targetCursorHidden?: boolean;
}): DesktopCanvasPointer {
  if (args.mobile || !args.controlling || !args.fresh) return undefined;
  if (args.targetCursorHidden === true) return "aim";
  if (args.hideTargetCursor && args.hideCursorSupported === false) return "none";
  return args.pointer ?? "none";
}
