import { describe, expect, it } from "vitest";
import { screenKeyCodeSchema } from "../src/client-protocol/remote-screen.js";
import {
  SCREEN_SHORTCUT_MOD,
  ScreenFullscreenShortcutMapper,
  screenFullscreenShortcutSummary,
  type ScreenKeyOutput,
} from "../src/client-protocol/screen-fullscreen-shortcuts.js";

const fmt = (events: ScreenKeyOutput[]) => events.map(e => `${e.down ? "+" : "-"}${e.code}`);

describe("ScreenFullscreenShortcutMapper — Windows → Mac (Priority 1)", () => {
  function winToMac(modifierMode: "command" | "physical" = "command") {
    return new ScreenFullscreenShortcutMapper({
      controller: "windows",
      target: "macos",
      modifierMode,
      fullscreenShortcutsEnabled: true,
    });
  }

  it("maps Alt+Tab (holding Alt + multiple Tab taps + Shift+Tab) to ⌘Tab with MetaLeft held until Alt releases", () => {
    const m = winToMac();
    expect(fmt(m.handleKey({ code: "AltLeft", down: true, native: true }).events)).toEqual(["+AltLeft"]);
    // First Tab lifts Option, presses ⌘, presses Tab.
    expect(fmt(m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual([
      "-AltLeft", "+MetaLeft", "+Tab",
    ]);
    expect(fmt(m.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual(["-Tab"]);
    expect(m.heldKeys).toEqual(["MetaLeft"]);

    // Second Tab tap keeps MetaLeft held!
    expect(fmt(m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual(["+Tab"]);
    expect(fmt(m.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual(["-Tab"]);

    // Shift+Tab while Alt still held -> reverses through macOS app switcher.
    expect(fmt(m.handleKey({ code: "ShiftLeft", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt | SCREEN_SHORTCUT_MOD.shift }).events)).toEqual(["+ShiftLeft"]);
    expect(fmt(m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt | SCREEN_SHORTCUT_MOD.shift }).events)).toEqual(["+Tab"]);
    expect(fmt(m.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt | SCREEN_SHORTCUT_MOD.shift }).events)).toEqual(["-Tab"]);
    expect(fmt(m.handleKey({ code: "ShiftLeft", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual(["-ShiftLeft"]);

    // Releasing Alt commits selection by lifting MetaLeft.
    expect(fmt(m.handleKey({ code: "AltLeft", down: false, native: true }).events)).toEqual(["-MetaLeft"]);
    expect(m.heldKeys).toEqual([]);
  });

  it("maps Shift+Alt+Tab when Shift is held before Alt", () => {
    const m = winToMac();
    expect(fmt(m.handleKey({ code: "ShiftLeft", down: true }).events)).toEqual(["+ShiftLeft"]);
    expect(fmt(m.handleKey({ code: "AltLeft", down: true, native: true }).events)).toEqual(["+AltLeft"]);
    expect(fmt(m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt | SCREEN_SHORTCUT_MOD.shift }).events)).toEqual([
      "-AltLeft", "+MetaLeft", "+Tab",
    ]);
    expect(fmt(m.handleKey({ code: "Tab", down: false, native: true }).events)).toEqual(["-Tab"]);
    expect(fmt(m.handleKey({ code: "AltLeft", down: false, native: true }).events)).toEqual(["-MetaLeft"]);
    expect(fmt(m.handleKey({ code: "ShiftLeft", down: false }).events)).toEqual(["-ShiftLeft"]);
    expect(m.heldKeys).toEqual([]);
  });

  it("maps Alt+F4 to ⌘Q with no stuck modifiers regardless of release order", () => {
    const m = winToMac();
    expect(fmt(m.handleKey({ code: "AltLeft", down: true, native: true }).events)).toEqual(["+AltLeft"]);
    expect(fmt(m.handleKey({ code: "F4", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual([
      "-AltLeft", "+MetaLeft", "+KeyQ",
    ]);
    expect(fmt(m.handleKey({ code: "F4", down: false, native: true }).events)).toEqual(["-KeyQ", "-MetaLeft"]);
    expect(fmt(m.handleKey({ code: "AltLeft", down: false, native: true }).events)).toEqual([]);
    expect(m.heldKeys).toEqual([]);

    // Now release Alt before F4.
    expect(fmt(m.handleKey({ code: "AltLeft", down: true, native: true }).events)).toEqual(["+AltLeft"]);
    expect(fmt(m.handleKey({ code: "F4", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual([
      "-AltLeft", "+MetaLeft", "+KeyQ",
    ]);
    expect(fmt(m.handleKey({ code: "AltLeft", down: false, native: true }).events)).toEqual(["-KeyQ", "-MetaLeft"]);
    expect(fmt(m.handleKey({ code: "F4", down: false, native: true }).events)).toEqual([]);
    expect(m.heldKeys).toEqual([]);
  });

  it("maps standalone Win tap to ⌘Space (Spotlight), Win+Space to ⌃Space, Win+D to F11, and Win+<other> via modifier remap", () => {
    const m = winToMac("command");
    // Standalone Win tap (with repeat down ignored).
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true, repeat: true, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false, native: true }).events)).toEqual(["+MetaLeft", "+Space", "-Space", "-MetaLeft"]);
    expect(m.heldKeys).toEqual([]);

    // Win+Space -> ⌃Space (repeated Space taps keep ControlLeft held).
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "Space", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+ControlLeft", "+Space"]);
    expect(fmt(m.handleKey({ code: "Space", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["-Space"]);
    expect(fmt(m.handleKey({ code: "Space", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+Space"]);
    expect(fmt(m.handleKey({ code: "Space", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["-Space"]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false, native: true }).events)).toEqual(["-ControlLeft"]);
    expect(m.heldKeys).toEqual([]);

    // Win+D -> F11 (Show Desktop), even when Win releases before D.
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "KeyD", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+F11"]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "KeyD", down: false, native: true }).events)).toEqual(["-F11"]);
    expect(m.heldKeys).toEqual([]);

    // Win+E follows modifierMode (`command` -> ⌃E; `physical` -> ⌘E).
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "KeyE", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+ControlLeft", "+KeyE"]);
    expect(fmt(m.handleKey({ code: "KeyE", down: false, native: true }).events)).toEqual(["-KeyE"]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false, native: true }).events)).toEqual(["-ControlLeft"]);

    const physical = winToMac("physical");
    expect(fmt(physical.handleKey({ code: "MetaLeft", down: true, native: true }).events)).toEqual([]);
    expect(fmt(physical.handleKey({ code: "KeyE", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+MetaLeft", "+KeyE"]);
    expect(fmt(physical.handleKey({ code: "KeyE", down: false, native: true }).events)).toEqual(["-KeyE"]);
    expect(fmt(physical.handleKey({ code: "MetaLeft", down: false, native: true }).events)).toEqual(["-MetaLeft"]);
  });

  it("maps Ctrl+Esc to ⌘Space, PrintScreen to ⌘⇧3, Shift/Alt+PrintScreen to ⌘⇧4, and leaves Ctrl+C/V untouched", () => {
    const m = winToMac("command");
    // Ctrl+C untouched
    expect(fmt(m.handleKey({ code: "ControlLeft", down: true }).events)).toEqual(["+MetaLeft"]);
    expect(fmt(m.handleKey({ code: "KeyC", down: true }).events)).toEqual(["+KeyC"]);
    expect(fmt(m.handleKey({ code: "KeyC", down: false }).events)).toEqual(["-KeyC"]);
    expect(fmt(m.handleKey({ code: "ControlLeft", down: false }).events)).toEqual(["-MetaLeft"]);

    // Ctrl+Esc -> ⌘Space (command mode reuses already-held MetaLeft)
    expect(fmt(m.handleKey({ code: "ControlLeft", down: true }).events)).toEqual(["+MetaLeft"]);
    expect(fmt(m.handleKey({ code: "Escape", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["+Space"]);
    expect(fmt(m.handleKey({ code: "Escape", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["-Space"]);
    expect(fmt(m.handleKey({ code: "ControlLeft", down: false }).events)).toEqual(["-MetaLeft"]);

    // PrintScreen -> ⌘⇧3
    expect(fmt(m.handleKey({ code: "PrintScreen", down: true, native: true }).events)).toEqual([
      "+MetaLeft", "+ShiftLeft", "+Digit3", "-Digit3", "-ShiftLeft", "-MetaLeft",
    ]);
    expect(fmt(m.handleKey({ code: "PrintScreen", down: false, native: true }).events)).toEqual([]);

    // Shift+PrintScreen -> ⌘⇧4 (preserves user's ShiftLeft)
    expect(fmt(m.handleKey({ code: "ShiftLeft", down: true }).events)).toEqual(["+ShiftLeft"]);
    expect(fmt(m.handleKey({ code: "PrintScreen", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.shift }).events)).toEqual([
      "+MetaLeft", "+Digit4", "-Digit4", "-MetaLeft",
    ]);
    expect(fmt(m.handleKey({ code: "PrintScreen", down: false, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "ShiftLeft", down: false }).events)).toEqual(["-ShiftLeft"]);

    // Alt+PrintScreen -> ⌘⇧4 (lifts Option first)
    expect(fmt(m.handleKey({ code: "AltLeft", down: true, native: true }).events)).toEqual(["+AltLeft"]);
    expect(fmt(m.handleKey({ code: "PrintScreen", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual([
      "-AltLeft", "+MetaLeft", "+ShiftLeft", "+Digit4", "-Digit4", "-ShiftLeft", "-MetaLeft",
    ]);
    expect(fmt(m.handleKey({ code: "PrintScreen", down: false, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "AltLeft", down: false, native: true }).events)).toEqual([]);
    expect(m.heldKeys).toEqual([]);
  });

  it("never forwards Ctrl+Alt+Del or Win+L, releases control + resets mapper, and Win release after Win+L does not fire Spotlight", () => {
    const m = winToMac();
    // Ctrl+Alt+Del releases control and lifts held modifiers immediately (never forwards Delete).
    expect(fmt(m.handleKey({ code: "ControlLeft", down: true }).events)).toEqual(["+MetaLeft"]);
    expect(fmt(m.handleKey({ code: "AltLeft", down: true, native: true }).events)).toEqual(["+AltLeft"]);
    const cad = m.handleKey({ code: "Delete", down: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl | SCREEN_SHORTCUT_MOD.alt });
    expect(cad.releaseControl).toBe(true);
    expect(cad.events.some(e => e.code === "Delete")).toBe(false);
    expect(fmt(cad.events).sort()).toEqual(["-AltLeft", "-MetaLeft"]);
    expect(m.heldKeys).toEqual([]);
    expect(m.handleKey({ code: "Delete", down: false, modifiers: SCREEN_SHORTCUT_MOD.ctrl | SCREEN_SHORTCUT_MOD.alt })).toEqual({ events: [], releaseControl: false });

    // Win+L releases control, clears winPending, never fires Spotlight on Win-up, and leaves normal typing clean.
    expect(m.handleKey({ code: "MetaLeft", down: true, native: true }).events).toEqual([]);
    expect(m.handleKey({ code: "KeyL", down: true, modifiers: SCREEN_SHORTCUT_MOD.meta })).toEqual({ events: [], releaseControl: true });
    expect(m.handleKey({ code: "KeyL", down: false, modifiers: SCREEN_SHORTCUT_MOD.meta })).toEqual({ events: [], releaseControl: false });
    expect(m.handleKey({ code: "MetaLeft", down: false, native: true }).events).toEqual([]);
    expect(fmt(m.handleKey({ code: "KeyA", down: true }).events)).toEqual(["+KeyA"]);
    expect(fmt(m.handleKey({ code: "KeyA", down: false }).events)).toEqual(["-KeyA"]);
    expect(m.heldKeys).toEqual([]);
  });
});

describe("ScreenFullscreenShortcutMapper — Mac → Windows, Win → Win, Mac → Mac", () => {
  it("Mac → Windows maps Cmd+Tab (held switcher) to Alt+Tab, Cmd+Space to Win, and Ctrl+Left/Right cleanly", () => {
    const m = new ScreenFullscreenShortcutMapper({
      controller: "mac",
      target: "windows",
      modifierMode: "command",
      fullscreenShortcutsEnabled: true,
    });

    // Cmd+Tab with repeated Tab taps
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true }).events)).toEqual(["+ControlLeft"]);
    expect(fmt(m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual([
      "-ControlLeft", "+AltLeft", "+Tab",
    ]);
    expect(fmt(m.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["-Tab"]);
    expect(fmt(m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+Tab"]);
    expect(fmt(m.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["-Tab"]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false, native: true }).events)).toEqual(["-AltLeft"]);
    // Duplicate DOM MetaLeft up is a safe no-op
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false }).events)).toEqual([]);
    expect(m.heldKeys).toEqual([]);

    // Native Cmd+Tab arriving before DOM MetaLeft down still works with zero duplicate modifier
    expect(fmt(m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+AltLeft", "+Tab"]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["-Tab"]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false, native: true }).events)).toEqual(["-AltLeft"]);
    expect(m.heldKeys).toEqual([]);

    // Cmd+Space -> Win tap
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true }).events)).toEqual(["+ControlLeft"]);
    expect(fmt(m.handleKey({ code: "Space", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual([
      "-ControlLeft", "+MetaLeft", "-MetaLeft",
    ]);
    expect(fmt(m.handleKey({ code: "Space", down: false, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false }).events)).toEqual([]);
    expect(m.heldKeys).toEqual([]);

    // Ctrl+ArrowLeft / ArrowRight -> literal ControlLeft + ArrowLeft/Right even in command mode
    expect(fmt(m.handleKey({ code: "ControlLeft", down: true }).events)).toEqual(["+MetaLeft"]);
    expect(fmt(m.handleKey({ code: "ArrowLeft", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual([
      "-MetaLeft", "+ControlLeft", "+ArrowLeft",
    ]);
    expect(fmt(m.handleKey({ code: "ArrowLeft", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["-ArrowLeft"]);
    expect(fmt(m.handleKey({ code: "ArrowRight", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["+ArrowRight"]);
    expect(fmt(m.handleKey({ code: "ArrowRight", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["-ArrowRight"]);
    expect(fmt(m.handleKey({ code: "ControlLeft", down: false }).events)).toEqual(["-ControlLeft"]);
    expect(m.heldKeys).toEqual([]);

    // Cmd+C still maps to Ctrl+C
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true }).events)).toEqual(["+ControlLeft"]);
    expect(fmt(m.handleKey({ code: "KeyC", down: true }).events)).toEqual(["+KeyC"]);
    expect(fmt(m.handleKey({ code: "KeyC", down: false }).events)).toEqual(["-KeyC"]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false }).events)).toEqual(["-ControlLeft"]);
  });

  it("Win → Win passes native system shortcuts directly and maps PrintScreen to wire-compatible Win+Shift+S", () => {
    const m = new ScreenFullscreenShortcutMapper({
      controller: "windows",
      target: "windows",
      modifierMode: "command",
      fullscreenShortcutsEnabled: true,
    });
    expect(fmt(m.handleKey({ code: "AltLeft", down: true, native: true }).events)).toEqual(["+AltLeft"]);
    expect(fmt(m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual(["+Tab"]);
    expect(fmt(m.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual(["-Tab"]);
    expect(fmt(m.handleKey({ code: "AltLeft", down: false, native: true }).events)).toEqual(["-AltLeft"]);

    expect(fmt(m.handleKey({ code: "MetaLeft", down: true, native: true }).events)).toEqual(["+MetaLeft"]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false, native: true }).events)).toEqual(["-MetaLeft"]);

    const printEvents = m.handleKey({ code: "PrintScreen", down: true, native: true }).events;
    expect(fmt(printEvents)).toEqual(["+MetaLeft", "+ShiftLeft", "+KeyS", "-KeyS", "-ShiftLeft", "-MetaLeft"]);
    for (const ev of printEvents) expect(screenKeyCodeSchema.safeParse(ev.code).success).toBe(true);
    expect(fmt(m.handleKey({ code: "PrintScreen", down: false, native: true }).events)).toEqual([]);

    // Alt+PrintScreen lifts held AltLeft before firing Win+Shift+S so remote PC gets Snipping Tool, not Alt+Win+Shift+S.
    expect(fmt(m.handleKey({ code: "AltLeft", down: true, native: true }).events)).toEqual(["+AltLeft"]);
    expect(fmt(m.handleKey({ code: "PrintScreen", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt }).events)).toEqual([
      "-AltLeft", "+MetaLeft", "+ShiftLeft", "+KeyS", "-KeyS", "-ShiftLeft", "-MetaLeft",
    ]);
    expect(fmt(m.handleKey({ code: "PrintScreen", down: false, native: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "AltLeft", down: false, native: true }).events)).toEqual([]);
    expect(m.heldKeys).toEqual([]);

    // Native Ctrl+Esc arriving before DOM ControlLeft synthesizes ControlLeft and reconciles cleanly with DOM.
    expect(fmt(m.handleKey({ code: "Escape", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual([
      "+ControlLeft", "+Escape",
    ]);
    expect(fmt(m.handleKey({ code: "ControlLeft", down: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "Escape", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["-Escape"]);
    expect(fmt(m.handleKey({ code: "ControlLeft", down: false }).events)).toEqual(["-ControlLeft"]);
    expect(m.heldKeys).toEqual([]);

    // Native Ctrl+Esc with ControlRight arriving after native also reconciles and releases cleanly.
    expect(fmt(m.handleKey({ code: "Escape", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual([
      "+ControlLeft", "+Escape",
    ]);
    expect(fmt(m.handleKey({ code: "ControlRight", down: true }).events)).toEqual([]);
    expect(fmt(m.handleKey({ code: "Escape", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["-Escape"]);
    expect(fmt(m.handleKey({ code: "ControlRight", down: false }).events)).toEqual(["-ControlLeft"]);
    expect(m.heldKeys).toEqual([]);

    // Win+L on Win → Win lifts already-pressed MetaLeft and releases control.
    expect(fmt(m.handleKey({ code: "MetaLeft", down: true, native: true }).events)).toEqual(["+MetaLeft"]);
    const winL = m.handleKey({ code: "KeyL", down: true, modifiers: SCREEN_SHORTCUT_MOD.meta });
    expect(winL.releaseControl).toBe(true);
    expect(fmt(winL.events)).toEqual(["-MetaLeft"]);
    expect(m.heldKeys).toEqual([]);
  });

  it("Mac → Mac passes Cmd+Tab, Cmd+Space, and Ctrl+Left directly (even if native event precedes DOM modifier)", () => {
    const m = new ScreenFullscreenShortcutMapper({
      controller: "mac",
      target: "macos",
      modifierMode: "command",
      fullscreenShortcutsEnabled: true,
    });
    expect(fmt(m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+MetaLeft", "+Tab"]);
    expect(fmt(m.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["-Tab"]);
    expect(fmt(m.handleKey({ code: "MetaLeft", down: false, native: true }).events)).toEqual(["-MetaLeft"]);
    expect(m.heldKeys).toEqual([]);
  });

  it("reconciles Right Cmd (MetaRight) and Right Ctrl (ControlRight) cleanly when native events beat DOM on both Mac → Windows and Mac → Mac", () => {
    // 1. Mac → Windows: MetaRight+Tab (native arrives before DOM MetaRight down)
    const macWin = new ScreenFullscreenShortcutMapper({
      controller: "mac",
      target: "windows",
      modifierMode: "command",
      fullscreenShortcutsEnabled: true,
    });
    expect(fmt(macWin.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+AltLeft", "+Tab"]);
    expect(fmt(macWin.handleKey({ code: "MetaRight", down: true }).events)).toEqual([]);
    expect(fmt(macWin.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["-Tab"]);
    expect(fmt(macWin.handleKey({ code: "MetaRight", down: false, native: true, modifiers: 0 }).events)).toEqual(["-AltLeft"]);
    expect(fmt(macWin.handleKey({ code: "MetaRight", down: false, modifiers: 0 }).events)).toEqual([]);
    expect(macWin.heldKeys).toEqual([]);

    // Mac → Windows: MetaRight+Tab when DOM MetaRight down never arrives before native MetaRight up
    expect(fmt(macWin.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+AltLeft", "+Tab"]);
    expect(fmt(macWin.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["-Tab"]);
    expect(fmt(macWin.handleKey({ code: "MetaRight", down: false, native: true, modifiers: 0 }).events)).toEqual(["-AltLeft"]);
    expect(macWin.heldKeys).toEqual([]);

    // Mac → Windows: ControlRight+ArrowLeft (native arrives before DOM ControlRight down)
    expect(fmt(macWin.handleKey({ code: "ArrowLeft", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["+ControlLeft", "+ArrowLeft"]);
    expect(fmt(macWin.handleKey({ code: "ControlRight", down: true }).events)).toEqual([]);
    expect(fmt(macWin.handleKey({ code: "ArrowLeft", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["-ArrowLeft"]);
    expect(fmt(macWin.handleKey({ code: "ControlRight", down: false, native: true, modifiers: 0 }).events)).toEqual(["-ControlLeft"]);
    expect(fmt(macWin.handleKey({ code: "ControlRight", down: false, modifiers: 0 }).events)).toEqual([]);
    expect(macWin.heldKeys).toEqual([]);

    // Mac → Windows: ControlRight+Space (native beats DOM ControlRight down)
    expect(fmt(macWin.handleKey({ code: "Space", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["+MetaLeft", "+Space"]);
    expect(fmt(macWin.handleKey({ code: "ControlRight", down: true }).events)).toEqual([]);
    expect(fmt(macWin.handleKey({ code: "Space", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["-Space"]);
    expect(fmt(macWin.handleKey({ code: "ControlRight", down: false, native: true, modifiers: 0 }).events)).toEqual(["-MetaLeft"]);
    expect(macWin.heldKeys).toEqual([]);

    // 2. Mac → Mac: MetaRight+Tab (native arrives before DOM MetaRight down)
    const macMac = new ScreenFullscreenShortcutMapper({
      controller: "mac",
      target: "macos",
      modifierMode: "command",
      fullscreenShortcutsEnabled: true,
    });
    expect(fmt(macMac.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["+MetaLeft", "+Tab"]);
    expect(fmt(macMac.handleKey({ code: "MetaRight", down: true }).events)).toEqual([]);
    expect(fmt(macMac.handleKey({ code: "Tab", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.meta }).events)).toEqual(["-Tab"]);
    expect(fmt(macMac.handleKey({ code: "MetaRight", down: false, native: true, modifiers: 0 }).events)).toEqual(["-MetaLeft"]);
    expect(fmt(macMac.handleKey({ code: "MetaRight", down: false, modifiers: 0 }).events)).toEqual([]);
    expect(macMac.heldKeys).toEqual([]);

    // Mac → Mac: ControlRight+ArrowLeft (native arrives before DOM ControlRight down, and also without DOM down)
    expect(fmt(macMac.handleKey({ code: "ArrowLeft", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["+ControlLeft", "+ArrowLeft"]);
    expect(fmt(macMac.handleKey({ code: "ControlRight", down: true }).events)).toEqual([]);
    expect(fmt(macMac.handleKey({ code: "ArrowLeft", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["-ArrowLeft"]);
    expect(fmt(macMac.handleKey({ code: "ControlRight", down: false, native: true, modifiers: 0 }).events)).toEqual(["-ControlLeft"]);
    expect(macMac.heldKeys).toEqual([]);

    expect(fmt(macMac.handleKey({ code: "ArrowLeft", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["+ControlLeft", "+ArrowLeft"]);
    expect(fmt(macMac.handleKey({ code: "ArrowLeft", down: false, native: true, modifiers: SCREEN_SHORTCUT_MOD.ctrl }).events)).toEqual(["-ArrowLeft"]);
    expect(fmt(macMac.handleKey({ code: "ControlRight", down: false, native: true, modifiers: 0 }).events)).toEqual(["-ControlLeft"]);
    expect(macMac.heldKeys).toEqual([]);
  });
});

describe("Escape hatch, never-stuck reset, and summary table", () => {
  it("Ctrl+Alt+Shift+Esc is NEVER forwarded and immediately lifts all held keys (non-modifiers before modifiers)", () => {
    const m = new ScreenFullscreenShortcutMapper({
      controller: "windows",
      target: "macos",
      modifierMode: "command",
      fullscreenShortcutsEnabled: true,
    });
    m.handleKey({ code: "AltLeft", down: true, native: true });
    m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt });
    m.handleKey({ code: "ShiftLeft", down: true });
    m.handleKey({ code: "ControlLeft", down: true });

    const res = m.handleKey({
      code: "Escape",
      down: true,
      modifiers: SCREEN_SHORTCUT_MOD.ctrl | SCREEN_SHORTCUT_MOD.alt | SCREEN_SHORTCUT_MOD.shift,
    });
    expect(res.releaseControl).toBe(true);
    expect(res.events.some(e => e.code === "Escape")).toBe(false);
    // Non-modifier Tab is lifted BEFORE modifiers MetaLeft / ShiftLeft!
    const tabIdx = res.events.findIndex(e => e.code === "Tab" && !e.down);
    const metaIdx = res.events.findIndex(e => e.code === "MetaLeft" && !e.down);
    expect(tabIdx).toBeGreaterThanOrEqual(0);
    expect(metaIdx).toBeGreaterThan(tabIdx);
    expect(m.heldKeys).toEqual([]);
  });

  it("turning fullscreenShortcutsEnabled off releases all held virtual keys and restores normal remap", () => {
    const m = new ScreenFullscreenShortcutMapper({
      controller: "windows",
      target: "macos",
      modifierMode: "command",
      fullscreenShortcutsEnabled: true,
    });
    m.handleKey({ code: "AltLeft", down: true, native: true });
    m.handleKey({ code: "Tab", down: true, native: true, modifiers: SCREEN_SHORTCUT_MOD.alt });
    const releases = m.configure({ fullscreenShortcutsEnabled: false });
    expect(fmt(releases)).toEqual(["-Tab", "-MetaLeft"]);
    expect(m.heldKeys).toEqual([]);

    // With fullscreen shortcuts off, Alt+Tab does NOT remap to MetaLeft.
    expect(fmt(m.handleKey({ code: "AltLeft", down: true }).events)).toEqual(["+AltLeft"]);
    expect(fmt(m.handleKey({ code: "Tab", down: true }).events)).toEqual(["+Tab"]);
    expect(fmt(m.reset())).toEqual(["-Tab", "-AltLeft"]);
  });

  it("produces non-empty summary tables for all four controller→target pairs", () => {
    expect(screenFullscreenShortcutSummary("windows", "macos").map(i => `${i.from}->${i.to}`)).toEqual([
      "Alt+Tab->⌘Tab", "Win->⌘Space", "Win+Space->⌃Space", "Alt+F4->⌘Q", "Win+D->F11", "PrintScreen->⌘⇧3 / ⌘⇧4",
    ]);
    expect(screenFullscreenShortcutSummary("windows", "windows").length).toBeGreaterThanOrEqual(3);
    expect(screenFullscreenShortcutSummary("mac", "windows").map(i => `${i.from}->${i.to}`)).toEqual([
      "⌘Tab->Alt+Tab", "⌘Space->Win", "⌃← / ⌃→->Ctrl+← / Ctrl+→",
    ]);
    expect(screenFullscreenShortcutSummary("mac", "macos").length).toBeGreaterThanOrEqual(3);
  });
});
