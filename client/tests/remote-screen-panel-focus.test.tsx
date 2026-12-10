import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ScreenJoin } from "../../src/client-protocol/remote-screen.js";
import { writeScreenFrame } from "../../src/client-protocol/screen-wire.js";
import type { HubConnection } from "../src/connection.js";
import { setLocale } from "../src/i18n.js";

const bridge = vi.hoisted(() => ({ invoke: vi.fn(async (_command: string, _args?: unknown): Promise<unknown> => null) }));
vi.mock("@capacitor/core", () => ({ Capacitor: { getPlatform: () => "web", isNativePlatform: () => false }, registerPlugin: () => ({}) }));
vi.mock("../src/desktop-bridge.js", () => ({ invoke: bridge.invoke, isDesktop: () => true, isElectron: () => true }));
vi.mock("../src/mobile-screen-viewer-transport.js", () => ({
  isMobileScreenApp: () => false,
  mobileScreenViewerTransport: () => { throw new Error("unexpected_mobile_transport"); },
  screenViewerFlight: async () => 16,
}));
vi.mock("../src/remote-screen.css", () => ({}));

import { RemoteScreenPanel } from "../src/RemoteScreenPanel.js";
import { installMacFirstMouseGuard, MAC_FIRST_MOUSE_ACTIVATION_WINDOW_MS } from "../src/macos-first-mouse-guard.js";

// Interactive React DOM test of RemoteScreenPanel focus-pause behavior (#766).
// Synthetic MessagePort/VideoDecoder doubles only; no OS input or real displays.
const display = { id: "display", nativeId: "1", name: "Primary", revision: 1, x: 0, y: 0, width: 1280, height: 720, scale: 1, rotation: 0 as const };
const session = {
  id: "screen_panel_focus", desktopId: "desktop_panel", deviceId: "viewer_panel",
  deviceName: "Desktop", generation: "generation_panel", display,
  controlAllowed: true, state: "viewing" as const, createdAt: 1000,
};
const stamp = { sessionId: session.id, generation: session.generation };

let root: Root | undefined;
let domWindow: Window & typeof globalThis;
let domDoc: Document;
let hasFocus = true;
let visibilityState: "visible" | "hidden" = "visible";

function makeHarness() {
  const commands: Record<string, unknown>[] = [];
  let portOnMessage: ((event: { data: unknown }) => void) | undefined;
  let seq = 0;
  let generation = 1;
  let leaseCount = 0;
  let pendingControl = false;
  const leaseId = "p".repeat(43);

  const deliver = (data: unknown) => {
    portOnMessage?.({ data });
  };
  const sendFrame = () => {
    const bytes = writeScreenFrame(
      { key: true, codec: "vp8", sequence: ++seq, geometryRevision: 1, streamGeneration: generation, captureMs: Date.now(), width: 1280, height: 720 },
      new Uint8Array([1, 2, 3]),
    );
    deliver(bytes.buffer);
  };
  const sendStream = () => {
    deliver({
      type: "stream", streamGeneration: generation, geometryRevision: 1,
      codec: "vp8", codecString: "vp8", width: 1280, height: 720,
      contentRect: { x: 0, y: 0, width: 1280, height: 720 },
    });
    sendFrame();
  };
  const sendState = (controlling = false, challenge = "c".repeat(43)) => {
    deliver({
      type: "state",
      session: { ...session, state: controlling ? "controlling" : "viewing" },
      streamGeneration: generation,
      serverTime: Date.now(),
      ...(controlling ? { lease: { id: leaseId, expiresAt: Date.now() + 6000, challenge, challengeExpiresAt: Date.now() + 3000 } } : {}),
    });
  };

  const port = {
    set onmessage(fn: ((event: { data: unknown }) => void) | undefined) { portOnMessage = fn; },
    get onmessage() { return portOnMessage; },
    start() {},
    close() {},
    postMessage(data: Record<string, unknown>) {
      commands.push(data);
      if (data.type === "ack") {
        deliver({ type: "frame-ready", ...stamp, streamGeneration: generation, frameSequence: data.frameSequence, expiresAt: Date.now() + 2000 });
        if (pendingControl) {
          pendingControl = false;
          leaseCount++;
          sendState(true, String(leaseCount).padStart(43, "a"));
        }
      } else if (data.type === "control") {
        pendingControl = true;
        generation++;
        sendStream();
      } else if (data.type === "renew") {
        leaseCount++;
        sendState(true, String(leaseCount).padStart(43, "r"));
      } else if (data.type === "release") {
        pendingControl = false;
        sendState(false);
      }
    },
  };

  bridge.invoke.mockImplementation(async (command: string, args?: unknown) => {
    if (command === "screen_viewer_open") {
      const { channelId } = args as { channelId: string };
      const event = new domWindow.Event("message");
      Object.defineProperties(event, {
        source: { value: domWindow },
        origin: { value: "https://screen-panel.invalid" },
        data: { value: { type: "tarobot:screen-port:v1", channelId, sessionId: session.id } },
        ports: { value: [port] },
      });
      domWindow.dispatchEvent(event);
      sendState(false);
      sendStream();
      return { sessionId: session.id };
    }
    return null;
  });

  const connection = {
    state: { screenAvailable: true, screenQualityAvailable: false, screenFlightAvailable: false, screenAdaptiveAvailable: false, route: { name: "Direct", url: "http://127.0.0.1:8788" } },
    subscribe: () => () => {},
    identity: { hubPublicKey: "hub" },
    screenStatus: async () => ({
      supported: true, enabled: true, canManage: false, permission: "control",
      desktop: { desktopId: session.desktopId, instanceId: "inst", loginSession: "login", platform: "macos", capture: "granted", accessibility: true, locked: false, displays: [display] },
      sessions: [], serverTime: Date.now(),
    }),
    screenOpen: async () => ({
      join: { session, controlTicket: "a".repeat(43), mediaTicket: "b".repeat(43), expiresAt: Date.now() + 30_000, serverTime: Date.now() } satisfies ScreenJoin,
      network: { url: "https://example.invalid", publicKey: "x" },
    }),
    screenStop: async () => {},
  } as unknown as HubConnection;

  return { commands, connection, deliver, sendFrame, leaseId };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(1000);
  setLocale("zh");
  hasFocus = true;
  visibilityState = "visible";
  bridge.invoke.mockReset();

  const dom = parseHTML("<!doctype html><html><body><div id='root'></div></body></html>");
  domWindow = dom.window as unknown as Window & typeof globalThis;
  domDoc = dom.document as unknown as Document;

  Object.defineProperty(domDoc, "hasFocus", { configurable: true, value: () => hasFocus });
  Object.defineProperty(domDoc, "visibilityState", { configurable: true, get: () => visibilityState });
  let activeEl: Element | null = domDoc.body;
  Object.defineProperty(domDoc, "activeElement", { configurable: true, get: () => activeEl });
  const proto = dom.HTMLElement.prototype as unknown as {
    focus: () => void;
    blur: () => void;
    getBoundingClientRect: () => { left: number; top: number; width: number; height: number };
    setPointerCapture: () => void;
    hasPointerCapture: () => boolean;
    releasePointerCapture: () => void;
  };
  proto.focus = function focus(this: Element) { activeEl = this; };
  proto.blur = function blur(this: Element) { if (activeEl === this) activeEl = domDoc.body; };
  proto.getBoundingClientRect = () => ({ left: 0, top: 0, width: 1280, height: 720 });
  proto.setPointerCapture = () => {};
  proto.hasPointerCapture = () => false;
  proto.releasePointerCapture = () => {};

  const canvasProto = (domWindow as unknown as { HTMLCanvasElement?: { prototype: Record<string, unknown> } }).HTMLCanvasElement?.prototype;
  if (canvasProto) {
    canvasProto.getContext = () => ({ drawImage: () => {} });
  } else {
    const origCreate = domDoc.createElement.bind(domDoc);
    (domDoc as unknown as { createElement: (tag: string) => Element }).createElement = (tag: string) => {
      const el = origCreate(tag);
      if (tag.toLowerCase() === "canvas") {
        (el as unknown as { getContext: () => { drawImage: () => void } }).getContext = () => ({ drawImage: () => {} });
      }
      return el;
    };
  }

  (domWindow as unknown as { tarobotDesktop?: unknown }).tarobotDesktop = { version: 1, engine: "electron", platform: "darwin" };
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", domWindow);
  vi.stubGlobal("document", domDoc);
  vi.stubGlobal("location", { origin: "https://screen-panel.invalid" });
  vi.stubGlobal("HTMLElement", dom.HTMLElement);
  vi.stubGlobal("HTMLButtonElement", dom.HTMLButtonElement);
  vi.stubGlobal("Element", dom.Element);
  vi.stubGlobal("Node", dom.Node);
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => { cb(0); return 1; });
  vi.stubGlobal("cancelAnimationFrame", () => {});
  vi.stubGlobal("EncodedVideoChunk", class { timestamp: number; constructor(init: { timestamp: number }) { this.timestamp = init.timestamp; } });
  vi.stubGlobal("VideoDecoder", class {
    static async isConfigSupported(config: unknown) { return { supported: true, config }; }
    state = "unconfigured";
    constructor(private callbacks: { output: (frame: unknown) => void }) {}
    configure() { this.state = "configured"; }
    close() { this.state = "closed"; }
    decode(chunk: { timestamp: number }) { this.callbacks.output({ timestamp: chunk.timestamp, close() {} }); }
  });

  const container = domDoc.getElementById("root") as HTMLElement;
  root = createRoot(container);
});

afterEach(async () => {
  if (root) {
    await act(async () => { root!.unmount(); });
    root = undefined;
  }
  setLocale("zh");
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function mountAndControl(visible = true) {
  const h = makeHarness();
  let sendClicks = 0;
  const render = async (v: boolean) => {
    await act(async () => {
      root!.render(createElement("div", null,
        createElement("div", { className: "composer" },
          createElement("textarea", { "aria-label": "本地聊天草稿", defaultValue: "" }),
          createElement("button", { type: "button", onClick: () => { sendClicks++; } }, "发送"),
        ),
        createElement(RemoteScreenPanel, { connection: h.connection, hostName: "Remote Mac", visible: v, close: () => {} }),
      ));
    });
  };
  await render(visible);
  await act(async () => { await Promise.resolve(); await Promise.resolve(); });

  const buttonByText = (text: string) => [...domDoc.querySelectorAll("button")].find(b => b.textContent === text) as HTMLButtonElement | undefined;
  const connectBtn = buttonByText("连接屏幕")!;
  expect(connectBtn).toBeDefined();
  await act(async () => { connectBtn.click(); await Promise.resolve(); await Promise.resolve(); });
  await act(async () => { await Promise.resolve(); await Promise.resolve(); });

  const startBtn = buttonByText("开始控制")!;
  expect(startBtn).toBeDefined();
  expect(startBtn.disabled).toBe(false);
  await act(async () => { startBtn.click(); await Promise.resolve(); });
  expect(buttonByText("停止控制")).toBeDefined();

  const canvas = domDoc.querySelector("canvas") as HTMLCanvasElement;
  const chat = domDoc.querySelector("textarea[aria-label='本地聊天草稿']") as HTMLTextAreaElement;
  const status = () => domDoc.querySelector(".screen-state")?.textContent ?? "";
  return { ...h, render, buttonByText, canvas, chat, status, sendClicks: () => sendClicks };
}

function makePointerEvent(type: string, init: Record<string, unknown> = {}) {
  const ev = new domWindow.Event(type, { bubbles: true, cancelable: true });
  Object.assign(ev, { pointerId: 1, pointerType: "mouse", button: 0, clientX: 640, clientY: 360, ...init });
  return ev;
}

function makeKeyEvent(type: string, code: string, init: Record<string, unknown> = {}) {
  const ev = new domWindow.Event(type, { bubbles: true, cancelable: true });
  Object.assign(ev, { code, ctrlKey: false, altKey: false, shiftKey: false, isComposing: false, ...init });
  return ev;
}

it("pauses input on window blur with localized status, keeps lease alive, and delivers the first click on return", async () => {
  const h = await mountAndControl();
  expect(h.status()).toContain("正在控制");
  expect(h.canvas.style.cursor).toBe("none");

  // Hold a key before window loses focus.
  await act(async () => { h.canvas.dispatchEvent(makeKeyEvent("keydown", "ShiftLeft")); });
  expect(h.commands.filter(c => c.type === "input").map(c => c.event)).toEqual([{ kind: "key", code: "ShiftLeft", down: true }]);

  // Simulate clicking another monitor: OS window blurs (hasFocus=false, activeElement stays canvas, relatedTarget=null).
  hasFocus = false;
  await act(async () => {
    const blurEv = new domWindow.Event("focusout", { bubbles: true });
    Object.defineProperty(blurEv, "relatedTarget", { value: null });
    h.canvas.dispatchEvent(blurEv);
    domWindow.dispatchEvent(new domWindow.Event("blur"));
  });

  // Held key lifted immediately, lease NOT released, Stop button remains, local pointer restored, quiet paused status shown.
  expect(h.commands.filter(c => c.type === "release")).toEqual([]);
  expect(h.commands.filter(c => c.type === "input").map(c => c.event)).toEqual([
    { kind: "key", code: "ShiftLeft", down: true },
    { kind: "key", code: "ShiftLeft", down: false },
  ]);
  expect(h.buttonByText("停止控制")).toBeDefined();
  expect(h.buttonByText("开始控制")).toBeUndefined();
  expect(h.canvas.style.cursor).toBe("");
  expect(h.status()).toContain("已暂停输入，点击画面继续");

  // Verify EN and JA locale translations render cleanly while paused.
  await act(async () => { setLocale("en"); });
  expect(h.status()).toContain("Input paused · Click the screen to continue");
  await act(async () => { setLocale("ja"); });
  expect(h.status()).toContain("入力を一時停止中 · 画面をクリックして続行");
  await act(async () => { setLocale("zh"); });

  // While unfocused, typing and pointer moves do not reach the target, while lease renewals continue.
  const inputsAtPause = h.commands.filter(c => c.type === "input").length;
  await act(async () => {
    h.canvas.dispatchEvent(makeKeyEvent("keydown", "KeyX"));
    h.canvas.dispatchEvent(makePointerEvent("pointermove", { clientX: 200, clientY: 200 }));
  });
  expect(h.commands.filter(c => c.type === "input")).toHaveLength(inputsAtPause);

  await act(async () => {
    await vi.advanceTimersByTimeAsync(1100);
    h.sendFrame();
    await Promise.resolve();
  });
  expect(h.commands.filter(c => c.type === "renew").length).toBeGreaterThanOrEqual(1);
  expect(h.commands.filter(c => c.type === "release")).toEqual([]);

  // User returns and clicks directly on the remote picture: same lease resumes and first click lands immediately!
  hasFocus = true;
  await act(async () => {
    h.canvas.dispatchEvent(makePointerEvent("pointerdown", { clientX: 320, clientY: 180, button: 0 }));
    h.canvas.dispatchEvent(makePointerEvent("pointerup", { clientX: 320, clientY: 180, button: 0 }));
  });

  expect(h.commands.filter(c => c.type === "control")).toHaveLength(1);
  expect(h.commands.filter(c => c.type === "input").slice(inputsAtPause)).toMatchObject([
    { leaseId: h.leaseId, event: { kind: "button", x: 0.25, y: 0.25, button: 0, down: true, clicks: 1 } },
    { leaseId: h.leaseId, event: { kind: "button", x: 0.25, y: 0.25, button: 0, down: false, clicks: 1 } },
  ]);
  expect(h.status()).toContain("正在控制");
  expect(h.canvas.style.cursor).toBe("none");
});

it("still releases control on same-window chat focus, explicit stop while paused, Ctrl+Alt+Shift+Esc, hidden visibility, and panel hide", async () => {
  // 1. Clicking chat input inside the same focused window still releases immediately (unapproved same-window proposal omitted).
  {
    const h = await mountAndControl();
    await act(async () => {
      h.chat.focus();
      const blurEv = new domWindow.Event("focusout", { bubbles: true });
      Object.defineProperty(blurEv, "relatedTarget", { value: h.chat });
      h.canvas.dispatchEvent(blurEv);
    });
    expect(h.commands.filter(c => c.type === "release")).toHaveLength(1);
    expect(h.buttonByText("开始控制")).toBeDefined();
  }

  // 2. Explicit Stop button works even while input is paused.
  {
    const h = await mountAndControl();
    hasFocus = false;
    await act(async () => { domWindow.dispatchEvent(new domWindow.Event("blur")); });
    expect(h.status()).toContain("已暂停输入，点击画面继续");
    await act(async () => { h.buttonByText("停止控制")!.click(); });
    expect(h.commands.filter(c => c.type === "release")).toHaveLength(1);
    expect(h.buttonByText("开始控制")).toBeDefined();
  }

  // 3. Ctrl+Alt+Shift+Esc releases control.
  {
    hasFocus = true;
    const h = await mountAndControl();
    await act(async () => { h.canvas.dispatchEvent(makeKeyEvent("keydown", "Escape", { ctrlKey: true, altKey: true, shiftKey: true })); });
    expect(h.commands.filter(c => c.type === "release")).toHaveLength(1);
    expect(h.buttonByText("开始控制")).toBeDefined();
  }

  // 4. Document visibility hidden (minimize/hide) releases control while paused.
  {
    hasFocus = true;
    const h = await mountAndControl();
    hasFocus = false;
    await act(async () => { domWindow.dispatchEvent(new domWindow.Event("blur")); });
    visibilityState = "hidden";
    await act(async () => { domDoc.dispatchEvent(new domWindow.Event("visibilitychange")); });
    expect(h.commands.filter(c => c.type === "release")).toHaveLength(1);
    expect(h.commands.filter(c => c.type === "visibility" && c.visible === false)).toHaveLength(1);
    visibilityState = "visible";
  }

  // 5. Hiding the screen panel releases control while paused.
  {
    hasFocus = true;
    const h = await mountAndControl();
    hasFocus = false;
    await act(async () => { domWindow.dispatchEvent(new domWindow.Event("blur")); });
    await h.render(false);
    expect(h.commands.filter(c => c.type === "release")).toHaveLength(1);
  }

  // 6. Closing/unmounting the screen panel while paused disconnects cleanly.
  {
    hasFocus = true;
    const h = await mountAndControl();
    hasFocus = false;
    await act(async () => { domWindow.dispatchEvent(new domWindow.Event("blur")); });
    await act(async () => { root!.unmount(); });
    root = createRoot(domDoc.getElementById("root") as HTMLElement);
    expect(h.commands.filter(c => c.type === "disconnect")).toHaveLength(1);
  }
});

it("resumes on window focus return without requiring a click, keeps lease on unfocused pointercancel, and resets click streak across blur", async () => {
  const h = await mountAndControl();

  // Start a drag (button down) at (640, 360), then blur the window + fire pointercancel mid-drag.
  await act(async () => {
    h.canvas.dispatchEvent(makePointerEvent("pointerdown", { clientX: 640, clientY: 360, button: 0 }));
  });
  hasFocus = false;
  await act(async () => {
    domWindow.dispatchEvent(new domWindow.Event("blur"));
    h.canvas.dispatchEvent(makePointerEvent("pointercancel"));
  });

  // Button-up was lifted immediately; lease stayed alive (zero release).
  expect(h.commands.filter(c => c.type === "release")).toEqual([]);
  expect(h.commands.filter(c => c.type === "input").map(c => c.event)).toEqual([
    { kind: "button", x: 0.5, y: 0.5, button: 0, down: true, clicks: 1 },
    { kind: "button", x: 0.5, y: 0.5, button: 0, down: false, clicks: 1 },
  ]);
  expect(h.status()).toContain("已暂停输入，点击画面继续");

  // Alt+Tab / Cmd+Tab back (window focus without clicking): resumes immediately and accepts keyboard input on the same lease.
  hasFocus = true;
  await act(async () => { domWindow.dispatchEvent(new domWindow.Event("focus")); });
  expect(h.status()).toContain("正在控制");
  expect(h.canvas.style.cursor).toBe("none");

  const inputsBeforeReturn = h.commands.filter(c => c.type === "input").length;
  await act(async () => {
    h.canvas.dispatchEvent(makeKeyEvent("keydown", "KeyK"));
    h.canvas.dispatchEvent(makeKeyEvent("keyup", "KeyK"));
    // Clicking the same spot within 450ms after blur/resume starts a fresh clicks:1 (not double-click).
    h.canvas.dispatchEvent(makePointerEvent("pointerdown", { clientX: 640, clientY: 360, button: 0 }));
    h.canvas.dispatchEvent(makePointerEvent("pointerup", { clientX: 640, clientY: 360, button: 0 }));
  });
  expect(h.commands.filter(c => c.type === "control")).toHaveLength(1);
  expect(h.commands.filter(c => c.type === "input").slice(inputsBeforeReturn).map(c => c.event)).toEqual([
    { kind: "key", code: "KeyK", down: true },
    { kind: "key", code: "KeyK", down: false },
    { kind: "button", x: 0.5, y: 0.5, button: 0, down: true, clicks: 1 },
    { kind: "button", x: 0.5, y: 0.5, button: 0, down: false, clicks: 1 },
  ]);
});

it("macOS acceptFirstMouse guard: unfocused activating clicks on canvas deliver first click, Stop/chat release control, and normal buttons stay protected", async () => {
  // LinkeDOM omits W3C capture-phase ordering (it runs target listeners before window).
  // Intercept window capture listeners so this test faithfully mirrors browser capture order.
  const captured = new Map<string, Set<EventListenerOrEventListenerObject>>();
  const origAdd = domWindow.addEventListener.bind(domWindow);
  const origRemove = domWindow.removeEventListener.bind(domWindow);
  const isCapture = (opts?: boolean | AddEventListenerOptions) => (typeof opts === "boolean" ? opts : !!opts?.capture);
  domWindow.addEventListener = ((type: string, listener: EventListenerOrEventListenerObject, opts?: boolean | AddEventListenerOptions) => {
    if (isCapture(opts)) {
      let set = captured.get(type);
      if (!set) { set = new Set(); captured.set(type, set); }
      set.add(listener);
      return;
    }
    origAdd(type, listener, opts);
  }) as typeof domWindow.addEventListener;
  domWindow.removeEventListener = ((type: string, listener: EventListenerOrEventListenerObject, opts?: boolean | EventListenerOptions) => {
    if (isCapture(opts)) { captured.get(type)?.delete(listener); return; }
    origRemove(type, listener, opts);
  }) as typeof domWindow.removeEventListener;

  const dispatch = (target: Element, ev: Event) => {
    let stopped = false;
    let immediateStopped = false;
    const origStop = ev.stopPropagation.bind(ev);
    const origStopImm = ev.stopImmediatePropagation.bind(ev);
    ev.stopPropagation = () => { stopped = true; origStop(); };
    ev.stopImmediatePropagation = () => { stopped = true; immediateStopped = true; origStopImm(); };
    const listeners = captured.get(ev.type);
    if (listeners && listeners.size > 0) {
      Object.defineProperty(ev, "target", { configurable: true, writable: true, value: target });
      Object.defineProperty(ev, "currentTarget", { configurable: true, writable: true, value: domWindow });
      for (const listener of [...listeners]) {
        if (typeof listener === "function") listener.call(domWindow, ev);
        else listener.handleEvent(ev);
        if (immediateStopped) break;
      }
      delete (ev as { currentTarget?: unknown }).currentTarget;
      delete (ev as { target?: unknown }).target;
    }
    if (!stopped) target.dispatchEvent(ev);
  };

  const stopGuard = installMacFirstMouseGuard();
  try {
    const h = await mountAndControl();

    const makeMouse = (type: string, init: Record<string, unknown> = {}) => {
      const ev = new domWindow.Event(type, { bubbles: true, cancelable: true });
      Object.assign(ev, { button: 0, clientX: 320, clientY: 180, ...init });
      return ev;
    };

    const blurWindow = async () => {
      hasFocus = false;
      await act(async () => {
        const blurEv = new domWindow.Event("focusout", { bubbles: true });
        Object.defineProperty(blurEv, "relatedTarget", { value: null });
        h.canvas.dispatchEvent(blurEv);
        domWindow.dispatchEvent(new domWindow.Event("blur"));
      });
      expect(h.status()).toContain("已暂停输入，点击画面继续");
    };

    // 1. Unfocused activating click on <canvas>: window+canvas focus fires first,
    //    then pointerdown/pointerup lands on <canvas> on the same lease.
    await blurWindow();
    const inputsBeforeCanvasClick = h.commands.filter(c => c.type === "input").length;
    hasFocus = true;
    await act(async () => {
      domWindow.dispatchEvent(new domWindow.Event("focus"));
      h.canvas.dispatchEvent(new domWindow.Event("focusin", { bubbles: true }));
      dispatch(h.canvas, makePointerEvent("pointerdown", { clientX: 320, clientY: 180, button: 0 }));
      dispatch(h.canvas, makeMouse("mousedown", { clientX: 320, clientY: 180, button: 0 }));
      dispatch(h.canvas, makePointerEvent("pointerup", { clientX: 320, clientY: 180, button: 0 }));
      dispatch(h.canvas, makeMouse("mouseup", { clientX: 320, clientY: 180, button: 0 }));
      dispatch(h.canvas, makeMouse("click", { clientX: 320, clientY: 180, button: 0 }));
    });
    expect(h.commands.filter(c => c.type === "control")).toHaveLength(1);
    expect(h.commands.filter(c => c.type === "release")).toEqual([]);
    expect(h.commands.filter(c => c.type === "input").slice(inputsBeforeCanvasClick)).toMatchObject([
      { leaseId: h.leaseId, event: { kind: "button", x: 0.25, y: 0.25, button: 0, down: true, clicks: 1 } },
      { leaseId: h.leaseId, event: { kind: "button", x: 0.25, y: 0.25, button: 0, down: false, clicks: 1 } },
    ]);
    expect(h.status()).toContain("正在控制");
    expect(h.canvas.style.cursor).toBe("none");

    // 2. Unfocused activating click on "停止控制" releases control instead of resuming it
    //    (even when held longer than the activation window before mouseup/click).
    await blurWindow();
    const focusMsgsBeforeStop = h.commands.filter(c => c.type === "input-focus").length;
    const stopBtn = h.buttonByText("停止控制")!;
    expect(stopBtn).toBeDefined();
    hasFocus = true;
    await act(async () => {
      domWindow.dispatchEvent(new domWindow.Event("focus"));
      h.canvas.dispatchEvent(new domWindow.Event("focusin", { bubbles: true }));
      dispatch(stopBtn, makePointerEvent("pointerdown", { button: 0 }));
      dispatch(stopBtn, makeMouse("mousedown", { button: 0 }));
      await vi.advanceTimersByTimeAsync(MAC_FIRST_MOUSE_ACTIVATION_WINDOW_MS + 50);
      dispatch(stopBtn, makePointerEvent("pointerup", { button: 0 }));
      dispatch(stopBtn, makeMouse("mouseup", { button: 0 }));
      dispatch(stopBtn, makeMouse("click", { button: 0 }));
    });
    expect(h.commands.filter(c => c.type === "input-focus").slice(focusMsgsBeforeStop)).toEqual([]);
    expect(h.commands.filter(c => c.type === "release")).toHaveLength(1);
    expect(h.buttonByText("开始控制")).toBeDefined();

    // 3. When NOT paused-controlling, an unfocused activating click on "开始控制" or "发送"
    //    is suppressed (preserving standard macOS safety), while the next click works.
    hasFocus = false;
    await act(async () => { domWindow.dispatchEvent(new domWindow.Event("blur")); });
    hasFocus = true;
    const startBtn = h.buttonByText("开始控制")!;
    await act(async () => {
      domWindow.dispatchEvent(new domWindow.Event("focus"));
      dispatch(startBtn, makePointerEvent("pointerdown", { button: 0 }));
      dispatch(startBtn, makeMouse("mousedown", { button: 0 }));
      dispatch(startBtn, makePointerEvent("pointerup", { button: 0 }));
      dispatch(startBtn, makeMouse("mouseup", { button: 0 }));
      dispatch(startBtn, makeMouse("click", { button: 0 }));
    });
    expect(h.commands.filter(c => c.type === "control")).toHaveLength(1);
    expect(h.buttonByText("开始控制")).toBeDefined();

    // Second click now that window is active acquires control cleanly.
    await act(async () => {
      dispatch(startBtn, makePointerEvent("pointerdown", { button: 0 }));
      dispatch(startBtn, makeMouse("mousedown", { button: 0 }));
      dispatch(startBtn, makePointerEvent("pointerup", { button: 0 }));
      dispatch(startBtn, makeMouse("mouseup", { button: 0 }));
      dispatch(startBtn, makeMouse("click", { button: 0 }));
      await Promise.resolve();
    });
    expect(h.buttonByText("停止控制")).toBeDefined();

    // 4. Unfocused activating click on local chat composer <textarea> releases control
    //    without silently resuming, and local typing never reaches the remote machine.
    await blurWindow();
    const focusMsgsBeforeChat = h.commands.filter(c => c.type === "input-focus").length;
    const inputsBeforeChat = h.commands.filter(c => c.type === "input").length;
    const releasesBeforeChat = h.commands.filter(c => c.type === "release").length;
    hasFocus = true;
    await act(async () => {
      domWindow.dispatchEvent(new domWindow.Event("focus"));
      h.canvas.dispatchEvent(new domWindow.Event("focusin", { bubbles: true }));
      const pdown = makePointerEvent("pointerdown", { button: 0 });
      const mdown = makeMouse("mousedown", { button: 0 });
      dispatch(h.chat, pdown);
      dispatch(h.chat, mdown);
      expect(pdown.defaultPrevented).toBe(false);
      expect(mdown.defaultPrevented).toBe(false);
      // Native mousedown focuses the textarea and blurs canvas.
      h.chat.focus();
      const blurEv = new domWindow.Event("focusout", { bubbles: true });
      Object.defineProperty(blurEv, "relatedTarget", { value: h.chat });
      h.canvas.dispatchEvent(blurEv);
      dispatch(h.chat, makePointerEvent("pointerup", { button: 0 }));
      dispatch(h.chat, makeMouse("mouseup", { button: 0 }));
      dispatch(h.chat, makeMouse("click", { button: 0 }));
      // Even a key event on canvas after clicking chat cannot reach the remote machine.
      dispatch(h.canvas, makeKeyEvent("keydown", "KeyH"));
    });
    expect(domDoc.activeElement).toBe(h.chat);
    expect(h.commands.filter(c => c.type === "input-focus").slice(focusMsgsBeforeChat)).toEqual([]);
    expect(h.commands.filter(c => c.type === "release")).toHaveLength(releasesBeforeChat + 1);
    expect(h.commands.filter(c => c.type === "input")).toHaveLength(inputsBeforeChat);
    expect(h.buttonByText("开始控制")).toBeDefined();

    // 5. Re-acquire control, blur, then click an unrelated action button ("发送") in the
    //    unfocused window: releases remote control AND suppresses accidental Send click.
    await act(async () => {
      const btn = h.buttonByText("开始控制")!;
      dispatch(btn, makePointerEvent("pointerdown", { button: 0 }));
      dispatch(btn, makeMouse("mousedown", { button: 0 }));
      dispatch(btn, makePointerEvent("pointerup", { button: 0 }));
      dispatch(btn, makeMouse("mouseup", { button: 0 }));
      dispatch(btn, makeMouse("click", { button: 0 }));
      await Promise.resolve();
    });
    expect(h.buttonByText("停止控制")).toBeDefined();
    await blurWindow();
    const sendBtn = h.buttonByText("发送")!;
    hasFocus = true;
    await act(async () => {
      domWindow.dispatchEvent(new domWindow.Event("focus"));
      h.canvas.dispatchEvent(new domWindow.Event("focusin", { bubbles: true }));
      dispatch(sendBtn, makePointerEvent("pointerdown", { button: 0 }));
      dispatch(sendBtn, makeMouse("mousedown", { button: 0 }));
      dispatch(sendBtn, makePointerEvent("pointerup", { button: 0 }));
      dispatch(sendBtn, makeMouse("mouseup", { button: 0 }));
      dispatch(sendBtn, makeMouse("click", { button: 0 }));
    });
    expect(h.sendClicks()).toBe(0);
    expect(h.buttonByText("开始控制")).toBeDefined();
    expect(domDoc.activeElement).not.toBe(h.canvas);

    // 6. Re-acquire control, blur, then Cmd+Tab back (window focus without clicking):
    //    pressing a key immediately resumes synchronously and delivers the keystroke.
    await act(async () => {
      const btn = h.buttonByText("开始控制")!;
      dispatch(btn, makePointerEvent("pointerdown", { button: 0 }));
      dispatch(btn, makeMouse("mousedown", { button: 0 }));
      dispatch(btn, makePointerEvent("pointerup", { button: 0 }));
      dispatch(btn, makeMouse("mouseup", { button: 0 }));
      dispatch(btn, makeMouse("click", { button: 0 }));
      await Promise.resolve();
    });
    expect(h.buttonByText("停止控制")).toBeDefined();
    await blurWindow();
    const inputsBeforeCmdTabKey = h.commands.filter(c => c.type === "input").length;
    hasFocus = true;
    await act(async () => {
      domWindow.dispatchEvent(new domWindow.Event("focus"));
      h.canvas.dispatchEvent(new domWindow.Event("focusin", { bubbles: true }));
      // Key pressed immediately after Cmd+Tab (within activation window): resumes synchronously.
      dispatch(h.canvas, makeKeyEvent("keydown", "KeyM"));
      dispatch(h.canvas, makeKeyEvent("keyup", "KeyM"));
    });
    expect(h.status()).toContain("正在控制");
    expect(h.commands.filter(c => c.type === "input").slice(inputsBeforeCmdTabKey).map(c => c.event)).toEqual([
      { kind: "key", code: "KeyM", down: true },
      { kind: "key", code: "KeyM", down: false },
    ]);

    // And Cmd+Tab back with no click or keystroke resumes once the short activation window expires.
    await blurWindow();
    hasFocus = true;
    await act(async () => {
      domWindow.dispatchEvent(new domWindow.Event("focus"));
      h.canvas.dispatchEvent(new domWindow.Event("focusin", { bubbles: true }));
    });
    expect(h.status()).toContain("已暂停输入，点击画面继续");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MAC_FIRST_MOUSE_ACTIVATION_WINDOW_MS + 10);
    });
    expect(h.status()).toContain("正在控制");
    expect(h.canvas.style.cursor).toBe("none");
  } finally {
    stopGuard();
  }
});
