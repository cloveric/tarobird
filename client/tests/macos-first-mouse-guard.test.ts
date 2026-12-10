import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  installMacFirstMouseGuard,
  isLocalFocusTarget,
  MAC_FIRST_MOUSE_ACTIVATION_WINDOW_MS,
} from "../src/macos-first-mouse-guard.js";

let domWindow: Window & typeof globalThis;
let domDoc: Document;
let hasFocus = true;
let activeEl: Element | null = null;
let stopGuard: (() => void) | undefined;
let dispatchCapturing: (target: Element, ev: Event) => void;

/** LinkeDOM omits the W3C capture phase and runs target listeners before window.
 * Track window capture listeners separately so unit tests exercise real capture order. */
function installWindowCaptureShim(win: Window & typeof globalThis) {
  const captured = new Map<string, Set<EventListenerOrEventListenerObject>>();
  const origAdd = win.addEventListener.bind(win);
  const origRemove = win.removeEventListener.bind(win);
  const isCapture = (opts?: boolean | AddEventListenerOptions) =>
    typeof opts === "boolean" ? opts : !!opts?.capture;

  win.addEventListener = ((type: string, listener: EventListenerOrEventListenerObject, opts?: boolean | AddEventListenerOptions) => {
    if (isCapture(opts)) {
      let set = captured.get(type);
      if (!set) { set = new Set(); captured.set(type, set); }
      set.add(listener);
      return;
    }
    origAdd(type, listener, opts);
  }) as typeof win.addEventListener;

  win.removeEventListener = ((type: string, listener: EventListenerOrEventListenerObject, opts?: boolean | EventListenerOptions) => {
    if (isCapture(opts)) {
      captured.get(type)?.delete(listener);
      return;
    }
    origRemove(type, listener, opts);
  }) as typeof win.removeEventListener;

  return (target: Element, ev: Event) => {
    let stopped = false;
    let immediateStopped = false;
    const origStop = ev.stopPropagation.bind(ev);
    const origStopImm = ev.stopImmediatePropagation.bind(ev);
    ev.stopPropagation = () => { stopped = true; origStop(); };
    ev.stopImmediatePropagation = () => { stopped = true; immediateStopped = true; origStopImm(); };

    const listeners = captured.get(ev.type);
    if (listeners && listeners.size > 0) {
      Object.defineProperty(ev, "target", { configurable: true, writable: true, value: target });
      Object.defineProperty(ev, "currentTarget", { configurable: true, writable: true, value: win });
      for (const listener of [...listeners]) {
        if (typeof listener === "function") listener.call(win, ev);
        else listener.handleEvent(ev);
        if (immediateStopped) break;
      }
      delete (ev as { currentTarget?: unknown }).currentTarget;
      delete (ev as { target?: unknown }).target;
    }
    if (!stopped) target.dispatchEvent(ev);
  };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(1000);
  hasFocus = true;

  const dom = parseHTML(
    `<!doctype html><html><body>
      <div class="composer">
        <textarea aria-label="消息"></textarea>
        <button id="send-btn" type="button">发送</button>
      </div>
      <button id="delete-btn" type="button">删除</button>
      <a id="ext-link" href="https://example.org">外链</a>
      <input id="text-input" type="text" />
      <input id="checkbox-input" type="checkbox" />
      <input id="disabled-input" type="text" disabled />
      <div id="rich-edit" contenteditable="true"><span>editable</span></div>
      <div id="non-edit" contenteditable="false">static</div>
      <iframe id="widget-frame"></iframe>
    </body></html>`,
  );
  domWindow = dom.window as unknown as Window & typeof globalThis;
  domDoc = dom.document as unknown as Document;
  activeEl = domDoc.body;

  Object.defineProperty(domDoc, "hasFocus", { configurable: true, value: () => hasFocus });
  Object.defineProperty(domDoc, "activeElement", { configurable: true, get: () => activeEl });
  dispatchCapturing = installWindowCaptureShim(domWindow);
  (domWindow as unknown as { tarobotDesktop?: unknown }).tarobotDesktop = {
    version: 1,
    engine: "electron",
    platform: "darwin",
  };

  vi.stubGlobal("window", domWindow);
  vi.stubGlobal("document", domDoc);
  vi.stubGlobal("Element", dom.Element);
  vi.stubGlobal("Node", dom.Node);
  vi.stubGlobal("HTMLElement", dom.HTMLElement);
});

afterEach(() => {
  stopGuard?.();
  stopGuard = undefined;
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

function pointerEvent(type: string, init: Record<string, unknown> = {}) {
  const ev = new domWindow.Event(type, { bubbles: true, cancelable: true });
  Object.assign(ev, { pointerId: 1, pointerType: "mouse", button: 0, ...init });
  return ev;
}

function mouseEvent(type: string, init: Record<string, unknown> = {}) {
  const ev = new domWindow.Event(type, { bubbles: true, cancelable: true });
  Object.assign(ev, { button: 0, ...init });
  return ev;
}

function dispatchClickSequence(target: Element, init: Record<string, unknown> = {}) {
  const events = [
    pointerEvent("pointerdown", init),
    mouseEvent("mousedown", init),
    pointerEvent("pointerup", init),
    mouseEvent("mouseup", init),
    mouseEvent("click", init),
  ];
  for (const ev of events) dispatchCapturing(target, ev);
  return events;
}

it("suppresses activating first clicks on normal buttons and links on macOS Electron, while letting the next click through", () => {
  stopGuard = installMacFirstMouseGuard();
  const sendBtn = domDoc.getElementById("send-btn")!;
  const link = domDoc.getElementById("ext-link")!;

  let sendClicks = 0;
  let linkDefaultPrevented = false;
  sendBtn.addEventListener("click", () => { sendClicks++; });
  domWindow.addEventListener("click", ev => {
    if (ev.target === link && !ev.defaultPrevented) linkDefaultPrevented = false;
  });

  // Blur the macOS window, then activate by clicking directly on Send.
  hasFocus = false;
  domWindow.dispatchEvent(new domWindow.Event("blur"));

  hasFocus = true;
  domWindow.dispatchEvent(new domWindow.Event("focus"));
  const firstEvents = dispatchClickSequence(sendBtn);
  expect(firstEvents.every(ev => ev.defaultPrevented)).toBe(true);
  expect(sendClicks).toBe(0);

  // Now the window is active: the second click works normally.
  const secondEvents = dispatchClickSequence(sendBtn);
  expect(secondEvents.some(ev => ev.defaultPrevented)).toBe(false);
  expect(sendClicks).toBe(1);

  // Repeat on an external link: defaultPrevented blocks preload's installExternalLinks too.
  hasFocus = false;
  domWindow.dispatchEvent(new domWindow.Event("blur"));
  hasFocus = true;
  domWindow.dispatchEvent(new domWindow.Event("focus"));
  const linkEvents = dispatchClickSequence(link);
  linkDefaultPrevented = linkEvents.at(-1)!.defaultPrevented;
  expect(linkDefaultPrevented).toBe(true);
});

it("does not wedge the next click if a suppressed activating press releases outside the window", () => {
  stopGuard = installMacFirstMouseGuard();
  const deleteBtn = domDoc.getElementById("delete-btn")!;
  let deleteClicks = 0;
  deleteBtn.addEventListener("click", () => { deleteClicks++; });

  hasFocus = false;
  domWindow.dispatchEvent(new domWindow.Event("blur"));
  hasFocus = true;
  domWindow.dispatchEvent(new domWindow.Event("focus"));

  // Press down on Delete, then drag outside and release (no pointerup/mouseup/click in window).
  const down = pointerEvent("pointerdown");
  const mdown = mouseEvent("mousedown");
  dispatchCapturing(deleteBtn, down);
  dispatchCapturing(deleteBtn, mdown);
  expect(down.defaultPrevented).toBe(true);
  expect(mdown.defaultPrevented).toBe(true);

  // Later deliberate click inside the now-active window must work immediately.
  dispatchClickSequence(deleteBtn);
  expect(deleteClicks).toBe(1);
});

it("allows clicks after Cmd+Tab once a key is pressed or after the short activation window expires", () => {
  stopGuard = installMacFirstMouseGuard();
  const sendBtn = domDoc.getElementById("send-btn")!;
  let clicks = 0;
  sendBtn.addEventListener("click", () => { clicks++; });

  // 1. Cmd+Tab + keydown immediately ends the activation window.
  hasFocus = false;
  domWindow.dispatchEvent(new domWindow.Event("blur"));
  hasFocus = true;
  domWindow.dispatchEvent(new domWindow.Event("focus"));
  dispatchCapturing(domDoc.body, new domWindow.Event("keydown", { bubbles: true }));
  dispatchClickSequence(sendBtn);
  expect(clicks).toBe(1);

  // 2. Cmd+Tab + wait past activation window lets subsequent clicks pass normally.
  hasFocus = false;
  domWindow.dispatchEvent(new domWindow.Event("blur"));
  hasFocus = true;
  domWindow.dispatchEvent(new domWindow.Event("focus"));
  vi.advanceTimersByTime(MAC_FIRST_MOUSE_ACTIVATION_WINDOW_MS + 10);
  dispatchClickSequence(sendBtn);
  expect(clicks).toBe(2);
});

it("never blocks background right-click, same-window iframe focus shifts, or non-darwin platforms", () => {
  stopGuard = installMacFirstMouseGuard();
  const deleteBtn = domDoc.getElementById("delete-btn")!;
  let clicks = 0;
  let rightDowns = 0;
  deleteBtn.addEventListener("click", () => { clicks++; });
  deleteBtn.addEventListener("mousedown", ev => { if ((ev as MouseEvent).button === 2) rightDowns++; });

  // Right-click while inactive is never blocked on macOS.
  hasFocus = false;
  domWindow.dispatchEvent(new domWindow.Event("blur"));
  const rightDown = mouseEvent("mousedown", { button: 2 });
  dispatchCapturing(deleteBtn, rightDown);
  expect(rightDown.defaultPrevented).toBe(false);
  expect(rightDowns).toBe(1);

  // Focus back cleanly and expire activation.
  hasFocus = true;
  domWindow.dispatchEvent(new domWindow.Event("focus"));
  vi.advanceTimersByTime(MAC_FIRST_MOUSE_ACTIVATION_WINDOW_MS + 10);

  // Focusing an embedded iframe inside the same window must not arm inactive-window suppression.
  activeEl = domDoc.getElementById("widget-frame")!;
  domWindow.dispatchEvent(new domWindow.Event("blur"));
  activeEl = domDoc.body;
  domWindow.dispatchEvent(new domWindow.Event("focus"));
  dispatchClickSequence(deleteBtn);
  expect(clicks).toBe(1);

  // On Windows Electron, installMacFirstMouseGuard is a no-op.
  stopGuard();
  (domWindow as unknown as { tarobotDesktop?: unknown }).tarobotDesktop = {
    version: 1,
    engine: "electron",
    platform: "win32",
  };
  stopGuard = installMacFirstMouseGuard();
  hasFocus = false;
  domWindow.dispatchEvent(new domWindow.Event("blur"));
  hasFocus = true;
  domWindow.dispatchEvent(new domWindow.Event("focus"));
  dispatchClickSequence(deleteBtn);
  expect(clicks).toBe(2);
});

it("identifies local focus targets while excluding action buttons and toggle inputs", () => {
  expect(isLocalFocusTarget(domDoc.querySelector("textarea")!)).toBe(true);
  expect(isLocalFocusTarget(domDoc.querySelector(".composer")!)).toBe(true);
  expect(isLocalFocusTarget(domDoc.getElementById("text-input")!)).toBe(true);
  expect(isLocalFocusTarget(domDoc.querySelector("#rich-edit span")!)).toBe(true);

  expect(isLocalFocusTarget(domDoc.getElementById("send-btn")!)).toBe(false);
  expect(isLocalFocusTarget(domDoc.getElementById("delete-btn")!)).toBe(false);
  expect(isLocalFocusTarget(domDoc.getElementById("ext-link")!)).toBe(false);
  expect(isLocalFocusTarget(domDoc.getElementById("checkbox-input")!)).toBe(false);
  expect(isLocalFocusTarget(domDoc.getElementById("disabled-input")!)).toBe(false);
  expect(isLocalFocusTarget(domDoc.getElementById("non-edit")!)).toBe(false);
});
