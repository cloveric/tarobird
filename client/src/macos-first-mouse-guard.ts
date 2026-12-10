/** On macOS Electron we enable `acceptFirstMouse: true` so clicking an inactive
 * window while remote screen control is paused (`controlling && inputPaused`)
 * delivers the activating click to `<canvas>`, "停止控制", or a local focus
 * target (such as the chat composer) instead of AppKit swallowing it.
 *
 * This narrow darwin-only guard restores standard macOS safety against
 * accidental click-through on normal buttons/links (Send, Delete, Stop, etc.)
 * whenever no remote screen viewer is in paused control, and prevents
 * `window`/`canvas` `focus` from silently resuming remote control before an
 * activating click reaches its actual target. */

export const MAC_FIRST_MOUSE_ACTIVATION_WINDOW_MS = 120;

export type RemoteScreenFirstMouseTarget = {
  isPausedControlling(): boolean;
  canvas(): HTMLCanvasElement | null;
  isStopControlTarget(target: Element): boolean;
  releaseControl(blurCanvas?: boolean): void;
  resumeIfStillFocused(): void;
};

type GuardController = {
  deferResumeOnFocus(): boolean;
  dispose(): void;
};

const EDITABLE_INPUT_EXCLUDED_TYPES = new Set([
  "button",
  "submit",
  "reset",
  "checkbox",
  "radio",
  "file",
  "image",
  "range",
  "color",
  "hidden",
]);

const COMPOSER_INTERACTIVE_SELECTOR =
  "button, a, input, textarea, select, audio, video, label, summary, [role='button'], [role='menuitem'], [role='option'], [role='radio'], [role='switch'], [role='checkbox']";

const remoteScreenTargets = new Set<RemoteScreenFirstMouseTarget>();
let activeGuard: GuardController | null = null;

function nowMs(): number {
  return typeof performance !== "undefined" && typeof performance.now === "function"
    ? performance.now()
    : Date.now();
}

function isMacElectron(): boolean {
  return (
    typeof window !== "undefined" &&
    window.tarobotDesktop?.engine === "electron" &&
    window.tarobotDesktop?.platform === "darwin"
  );
}

function targetElement(target: EventTarget | null): Element | null {
  if (!target) return null;
  if (typeof Element !== "undefined" && target instanceof Element) return target;
  if (typeof Node !== "undefined" && target instanceof Node) return target.parentElement;
  return null;
}

function isEditableInput(element: Element): boolean {
  if (element.tagName.toLowerCase() !== "input") return false;
  const input = element as HTMLInputElement;
  if (input.disabled) return false;
  const type = (input.getAttribute("type") ?? input.type ?? "text").toLowerCase();
  return !EDITABLE_INPUT_EXCLUDED_TYPES.has(type);
}

/** True for local text/editing focus targets (chat composer textarea, editable
 * inputs, contenteditable regions, and non-interactive `.composer` padding). */
export function isLocalFocusTarget(element: Element): boolean {
  const textarea = element.closest("textarea");
  if (textarea && !(textarea as HTMLTextAreaElement).disabled) return true;
  const input = element.closest("input");
  if (input && isEditableInput(input)) return true;
  const editable = element.closest("[contenteditable]");
  if (editable && editable.getAttribute("contenteditable")?.toLowerCase() !== "false") return true;
  if (element.closest(".composer") && !element.closest(COMPOSER_INTERACTIVE_SELECTOR)) return true;
  return false;
}

export function registerRemoteScreenFirstMouseTarget(target: RemoteScreenFirstMouseTarget): () => void {
  remoteScreenTargets.add(target);
  return () => {
    remoteScreenTargets.delete(target);
  };
}

/** Returns true when `RemoteScreenPanel` should let the macOS first-mouse guard
 * finish checking whether this window activation came from a click before
 * resuming paused remote input. */
export function deferMacFirstMouseResume(): boolean {
  return activeGuard?.deferResumeOnFocus() ?? false;
}

export function installMacFirstMouseGuard(options?: { force?: boolean; windowMs?: number }): () => void {
  const enabled = options?.force === true || isMacElectron();
  if (!enabled || typeof window === "undefined") return () => undefined;

  activeGuard?.dispose();

  const windowMs = options?.windowMs ?? MAC_FIRST_MOUSE_ACTIVATION_WINDOW_MS;
  let windowInactive =
    typeof document !== "undefined" && typeof document.hasFocus === "function"
      ? !document.hasFocus()
      : false;

  type Activation = {
    startedAt: number;
    pausedViewers: RemoteScreenFirstMouseTarget[];
    timer: ReturnType<typeof setTimeout>;
  };
  type SuppressedPress = {
    phase: "down" | "up";
    sawMouseDown: boolean;
    button: number;
    pointerId?: number;
    upTimer?: ReturnType<typeof setTimeout>;
  };

  let activation: Activation | null = null;
  let skipFocusResumeUntil = -Infinity;
  let suppressed: SuppressedPress | null = null;

  const getPausedViewers = () => [...remoteScreenTargets].filter(target => target.isPausedControlling());

  const clearActivation = () => {
    if (!activation) return;
    clearTimeout(activation.timer);
    activation = null;
  };

  const clearSuppressed = () => {
    if (!suppressed) return;
    if (suppressed.upTimer !== undefined) clearTimeout(suppressed.upTimer);
    suppressed = null;
  };

  const suppressEvent = (event: Event) => {
    event.preventDefault();
    event.stopPropagation();
    event.stopImmediatePropagation();
  };

  const flushActivationToResume = () => {
    const current = activation;
    if (!current) return;
    clearActivation();
    for (const viewer of current.pausedViewers) {
      if (viewer.isPausedControlling()) viewer.resumeIfStillFocused();
    }
  };

  const beginActivationOnWindowFocus = () => {
    if (!windowInactive) return;
    windowInactive = false;
    const now = nowMs();
    if (now <= skipFocusResumeUntil) return;
    clearActivation();
    const pausedViewers = getPausedViewers();
    const timer = setTimeout(() => {
      flushActivationToResume();
    }, windowMs);
    activation = { startedAt: now, pausedViewers, timer };
  };

  const isSameWindowIframeBlur = () =>
    typeof document !== "undefined" &&
    typeof document.hasFocus === "function" &&
    document.hasFocus() &&
    document.activeElement?.tagName === "IFRAME";

  const onWindowBlur = () => {
    if (isSameWindowIframeBlur()) return;
    clearActivation();
    clearSuppressed();
    skipFocusResumeUntil = -Infinity;
    windowInactive = true;
  };

  const onWindowFocus = () => {
    beginActivationOnWindowFocus();
  };

  const onKeyDown = () => {
    if (suppressed?.phase === "up") clearSuppressed();
    if (activation) flushActivationToResume();
  };

  const matchesCanvas = (viewers: RemoteScreenFirstMouseTarget[], target: Element | null) =>
    !!target && viewers.some(viewer => {
      const canvas = viewer.canvas();
      return canvas === target || !!canvas?.contains(target);
    });

  const onPressDown = (event: Event) => {
    const isPointer = event.type === "pointerdown";
    const pointerEvent = event as PointerEvent;
    const mouseEvent = event as MouseEvent;
    if (isPointer && pointerEvent.pointerType === "touch") return;
    const button = typeof mouseEvent.button === "number" ? mouseEvent.button : 0;

    if (suppressed) {
      if (!isPointer && suppressed.phase === "down" && !suppressed.sawMouseDown && button === suppressed.button) {
        suppressed.sawMouseDown = true;
        suppressEvent(event);
        return;
      }
      clearSuppressed();
    }

    const now = nowMs();
    const target = targetElement(event.target);
    let activePaused: RemoteScreenFirstMouseTarget[] | null = null;
    let wasPreFocus = false;

    if (activation) {
      if (now - activation.startedAt > windowMs) {
        flushActivationToResume();
        return;
      }
      if (button !== 0 && button !== 1) {
        const pausedNow = activation.pausedViewers.filter(viewer => viewer.isPausedControlling());
        if (matchesCanvas(pausedNow, target)) {
          clearActivation();
          skipFocusResumeUntil = -Infinity;
        } else if (pausedNow.length > 0) {
          clearActivation();
          skipFocusResumeUntil = now + windowMs;
          for (const viewer of pausedNow) viewer.releaseControl(true);
        }
        return;
      }
      activePaused = activation.pausedViewers.filter(viewer => viewer.isPausedControlling());
      clearActivation();
    } else if (windowInactive) {
      // Only a left-click activates an inactive macOS window; never block background right-click.
      if (button !== 0) return;
      windowInactive = false;
      wasPreFocus = true;
      activePaused = getPausedViewers();
    } else {
      if (matchesCanvas([...remoteScreenTargets], target)) skipFocusResumeUntil = -Infinity;
      return;
    }

    if (activePaused.length === 0) {
      if (wasPreFocus) skipFocusResumeUntil = now + windowMs;
      suppressed = {
        phase: "down",
        sawMouseDown: !isPointer,
        button,
        ...(isPointer && typeof pointerEvent.pointerId === "number" ? { pointerId: pointerEvent.pointerId } : {}),
      };
      suppressEvent(event);
      return;
    }

    // 1. Activating click on the paused remote screen canvas: pass through so
    //    control resumes on the same lease and the first click lands on target.
    if (matchesCanvas(activePaused, target)) {
      skipFocusResumeUntil = -Infinity;
      return;
    }

    // 2. Activating click on "停止控制": cancel deferred resume and let click stop control.
    if (target && activePaused.some(viewer => viewer.isStopControlTarget(target))) {
      skipFocusResumeUntil = now + windowMs;
      return;
    }

    // 3. Activating click on a local focus target (e.g. chat composer): cancel
    //    deferred resume, release control immediately, and let local focus land.
    if (target && isLocalFocusTarget(target)) {
      skipFocusResumeUntil = now + windowMs;
      for (const viewer of activePaused) viewer.releaseControl(false);
      return;
    }

    // 4. Activating click on any other button/area while paused-controlling:
    //    release remote control (so it never silently resumes) AND block accidental click-through.
    skipFocusResumeUntil = now + windowMs;
    for (const viewer of activePaused) viewer.releaseControl(true);
    suppressed = {
      phase: "down",
      sawMouseDown: !isPointer,
      button,
      ...(isPointer && typeof pointerEvent.pointerId === "number" ? { pointerId: pointerEvent.pointerId } : {}),
    };
    suppressEvent(event);
  };

  const onPressUpOrClick = (event: Event) => {
    if (!suppressed) return;
    if (event.type === "pointerup") {
      const pointerEvent = event as PointerEvent;
      const matchesPointer = suppressed.pointerId === undefined || pointerEvent.pointerId === suppressed.pointerId;
      const matchesButton = typeof pointerEvent.button !== "number" || pointerEvent.button === suppressed.button;
      if (!matchesPointer && !matchesButton) return;
      suppressed.phase = "up";
      if (suppressed.upTimer !== undefined) clearTimeout(suppressed.upTimer);
      suppressed.upTimer = setTimeout(clearSuppressed, 100);
      suppressEvent(event);
      return;
    }
    if (event.type === "mouseup") {
      const mouseEvent = event as MouseEvent;
      if (typeof mouseEvent.button === "number" && mouseEvent.button !== suppressed.button) return;
      suppressed.phase = "up";
      if (suppressed.upTimer !== undefined) clearTimeout(suppressed.upTimer);
      suppressed.upTimer = setTimeout(clearSuppressed, 100);
      suppressEvent(event);
      return;
    }
    suppressEvent(event);
    if (event.type === "click" || event.type === "auxclick") clearSuppressed();
  };

  const onPointerCancel = () => {
    clearSuppressed();
  };

  window.addEventListener("blur", onWindowBlur);
  window.addEventListener("focus", onWindowFocus);
  window.addEventListener("keydown", onKeyDown, true);
  window.addEventListener("pointerdown", onPressDown, true);
  window.addEventListener("mousedown", onPressDown, true);
  window.addEventListener("pointerup", onPressUpOrClick, true);
  window.addEventListener("mouseup", onPressUpOrClick, true);
  window.addEventListener("click", onPressUpOrClick, true);
  window.addEventListener("auxclick", onPressUpOrClick, true);
  window.addEventListener("dblclick", onPressUpOrClick, true);
  window.addEventListener("pointercancel", onPointerCancel, true);

  const controller: GuardController = {
    deferResumeOnFocus: () => {
      beginActivationOnWindowFocus();
      return activation !== null || nowMs() <= skipFocusResumeUntil;
    },
    dispose: () => {
      clearActivation();
      clearSuppressed();
      window.removeEventListener("blur", onWindowBlur);
      window.removeEventListener("focus", onWindowFocus);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("pointerdown", onPressDown, true);
      window.removeEventListener("mousedown", onPressDown, true);
      window.removeEventListener("pointerup", onPressUpOrClick, true);
      window.removeEventListener("mouseup", onPressUpOrClick, true);
      window.removeEventListener("click", onPressUpOrClick, true);
      window.removeEventListener("auxclick", onPressUpOrClick, true);
      window.removeEventListener("dblclick", onPressUpOrClick, true);
      window.removeEventListener("pointercancel", onPointerCancel, true);
      if (activeGuard === controller) activeGuard = null;
    },
  };

  activeGuard = controller;
  return controller.dispose;
}
