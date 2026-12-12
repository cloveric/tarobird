import "fake-indexeddb/auto";
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CAPABILITIES, SERVER_CAPABILITIES } from "../../src/client-protocol/index.js";
import {
  REMOTE_SCREEN_HIDE_CURSOR_CAPABILITY,
  type ScreenJoin,
  type ScreenStatus,
} from "../../src/client-protocol/remote-screen.js";
import { writeScreenFrame } from "../../src/client-protocol/screen-wire.js";
import { HubConnection } from "../src/connection.js";
import { setLocale } from "../src/i18n.js";
import { RemoteScreenPanel } from "../src/RemoteScreenPanel.js";
import { RemoteScreenViewer, type ViewerState } from "../src/remote-screen-viewer.js";
import {
  readHideTargetCursorPreference,
  resolveDesktopCanvasPointer,
  resolveHideCursorUnavailable,
  SCREEN_HIDE_TARGET_CURSOR_KEY,
  writeHideTargetCursorPreference,
} from "../src/screen-cursor-preference.js";
import type { ScreenViewerPort, ScreenViewerTransport } from "../src/screen-viewer-transport.js";

vi.mock("@capacitor/core", () => ({ Capacitor: { isNativePlatform: () => false, getPlatform: () => "web" }, registerPlugin: () => ({}) }));
vi.mock("../src/transport.js", () => ({ hubSocket: vi.fn(), hubFetch: vi.fn(), usesPinnedTransport: () => false, allocateNativeScreen: vi.fn() }));

const display = { id: "display", nativeId: "1", name: "Primary", revision: 1, x: 0, y: 0, width: 1280, height: 720, scale: 1, rotation: 0 as const };
const baseSession = {
  id: "screen_hide_test",
  desktopId: "desktop_1",
  deviceId: "viewer_1",
  deviceName: "Viewer",
  generation: "generation_1",
  display,
  controlAllowed: true,
  state: "viewing" as const,
  createdAt: 1,
};

function makeMemoryStorage() {
  const data = new Map<string, string>();
  return {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => { data.set(key, value); },
    removeItem: (key: string) => { data.delete(key); },
    clear: () => { data.clear(); },
    data,
  };
}

function fakeViewerTransport() {
  const posted: Record<string, unknown>[] = [];
  let attachFn!: (port: ScreenViewerPort) => void;
  let deliver!: (message: unknown) => void;
  const port: ScreenViewerPort = {
    postMessage: message => { posted.push(message); },
    start: receive => { deliver = receive; },
    close: () => {},
  };
  const transport: ScreenViewerTransport = () => ({
    open: async (_network, handlers) => { attachFn = handlers.attach; },
    close: () => {},
  });
  return { transport, posted, attach: () => attachFn(port), deliver: (m: unknown) => deliver(m) };
}

class FakeDecoder {
  static async isConfigSupported(config: unknown) { return { supported: true, config }; }
  state = "unconfigured";
  private readonly output: (frame: { timestamp: number; close: () => void }) => void;
  constructor(init: { output: (frame: { timestamp: number; close: () => void }) => void }) { this.output = init.output; }
  configure() { this.state = "configured"; }
  decode(chunk: { timestamp: number }) { this.output({ timestamp: chunk.timestamp, close() {} }); }
  close() { this.state = "closed"; }
}
class FakeChunk {
  readonly timestamp: number;
  constructor(init: { timestamp: number }) { this.timestamp = init.timestamp; }
}

describe("remote screen target cursor hiding (issue #759 Part B)", () => {
  afterEach(() => {
    setLocale("zh");
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("advertises desktop.screen.hide-cursor.v1 in SERVER_CAPABILITIES only", () => {
    expect(SERVER_CAPABILITIES).toContain(REMOTE_SCREEN_HIDE_CURSOR_CAPABILITY);
    expect(CAPABILITIES).not.toContain(REMOTE_SCREEN_HIDE_CURSOR_CAPABILITY);
  });

  it("persists hideTargetCursor preference per viewer device and defaults to hidden (true)", () => {
    const storage = makeMemoryStorage();
    expect(readHideTargetCursorPreference(storage)).toBe(true);
    writeHideTargetCursorPreference(false, storage);
    expect(storage.data.get(SCREEN_HIDE_TARGET_CURSOR_KEY)).toBe("0");
    expect(readHideTargetCursorPreference(storage)).toBe(false);
    writeHideTargetCursorPreference(true, storage);
    expect(storage.data.get(SCREEN_HIDE_TARGET_CURSOR_KEY)).toBe("1");
    expect(readHideTargetCursorPreference(storage)).toBe(true);

    // Blocked storage degrades safely to default true without throwing
    const throwing = {
      getItem: () => { throw new Error("blocked"); },
      setItem: () => { throw new Error("blocked"); },
    };
    expect(readHideTargetCursorPreference(throwing)).toBe(true);
    expect(() => writeHideTargetCursorPreference(false, throwing)).not.toThrow();
  });

  it("resolves availability and canvas pointer mode cleanly across supported, off, unsupported, and older Hosts", () => {
    expect(resolveHideCursorUnavailable({
      mobile: false, hostSupportsHideCursor: false, connected: false,
    })).toBe("host_unsupported");
    expect(resolveHideCursorUnavailable({
      mobile: false, hostSupportsHideCursor: true, statusHideCursorAvailable: false, connected: false,
    })).toBe("host_unsupported");
    expect(resolveHideCursorUnavailable({
      mobile: false, hostSupportsHideCursor: true, statusHideCursorAvailable: true, connected: false,
    })).toBeUndefined();
    expect(resolveHideCursorUnavailable({
      mobile: false, hostSupportsHideCursor: true, connected: true, hideCursorNegotiated: false,
    })).toBe("host_unsupported");
    expect(resolveHideCursorUnavailable({
      mobile: false, hostSupportsHideCursor: true, connected: true, hideCursorNegotiated: true, hideCursorSupported: false,
    })).toBe("capture_unsupported");
    expect(resolveHideCursorUnavailable({
      mobile: false, hostSupportsHideCursor: true, connected: true, hideCursorNegotiated: true, hideCursorSupported: true,
    })).toBeUndefined();
    expect(resolveHideCursorUnavailable({
      mobile: true, hostSupportsHideCursor: false, connected: false,
    })).toBeUndefined();

    // ON + confirmed hidden -> aim dot ONLY (even without native pointer or with stale native shape)
    expect(resolveDesktopCanvasPointer({
      mobile: false, controlling: true, fresh: true, hideTargetCursor: true, targetCursorHidden: true, hideCursorSupported: true,
    })).toBe("aim");
    expect(resolveDesktopCanvasPointer({
      mobile: false, controlling: true, fresh: true, hideTargetCursor: true, pointer: "text", targetCursorHidden: true, hideCursorSupported: true,
    })).toBe("aim");

    // OFF -> keeps today's exact behavior
    expect(resolveDesktopCanvasPointer({
      mobile: false, controlling: true, fresh: true, hideTargetCursor: false, pointer: "text", targetCursorHidden: false, hideCursorSupported: true,
    })).toBe("text");
    expect(resolveDesktopCanvasPointer({
      mobile: false, controlling: true, fresh: true, hideTargetCursor: false, pointer: "embedded", targetCursorHidden: false, hideCursorSupported: true,
    })).toBe("embedded");
    expect(resolveDesktopCanvasPointer({
      mobile: false, controlling: true, fresh: true, hideTargetCursor: false, pointer: undefined, targetCursorHidden: false, hideCursorSupported: true,
    })).toBe("none");

    // ON + capturer unsupported -> hides viewer cursor rather than showing two pointers
    expect(resolveDesktopCanvasPointer({
      mobile: false, controlling: true, fresh: true, hideTargetCursor: true, pointer: "embedded", targetCursorHidden: false, hideCursorSupported: false,
    })).toBe("none");

    // Mobile or not controlling -> undefined
    expect(resolveDesktopCanvasPointer({
      mobile: true, controlling: true, fresh: true, hideTargetCursor: true, targetCursorHidden: true,
    })).toBeUndefined();
    expect(resolveDesktopCanvasPointer({
      mobile: false, controlling: false, fresh: true, hideTargetCursor: true, targetCursorHidden: true,
    })).toBeUndefined();
  });

  it("RemoteScreenViewer handles cursor-hide events, queues pre-attach toggles, and sends live hide-cursor commands", async () => {
    vi.stubGlobal("VideoDecoder", FakeDecoder);
    vi.stubGlobal("EncodedVideoChunk", FakeChunk);
    const f = fakeViewerTransport();
    const states: ViewerState[] = [];
    const surface = { width: 1280, height: 720, focus: vi.fn(), getContext: () => ({ drawImage: vi.fn() }), getBoundingClientRect: () => ({ left: 0, top: 0, width: 1280, height: 720 }) } as unknown as HTMLCanvasElement;
    const join: ScreenJoin = {
      session: baseSession,
      controlTicket: "c".repeat(43),
      mediaTicket: "m".repeat(43),
      expiresAt: Date.now() + 30_000,
      serverTime: Date.now(),
      hideCursor: true,
    };
    const viewer = new RemoteScreenViewer(join, surface, s => states.push(s), { transport: f.transport, inputActive: () => true });
    expect(viewer.state.hideCursorNegotiated).toBe(true);

    // Queue toggle before attach -> flushed on attach with monotonic seq
    expect(viewer.setHideTargetCursor(false)).toBe(true);
    await viewer.open({});
    f.attach();
    expect(f.posted).toContainEqual({ type: "hide-cursor", hide: false, seq: 1, sessionId: baseSession.id, generation: baseSession.generation });

    // Mismatched sessionId and uncorrelated startup cursor-hide (no seq) are ignored
    f.deliver({ type: "cursor-hide", sessionId: "other_session", supported: false, hidden: false, seq: 1 });
    f.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: true });
    expect(viewer.state.hideCursorSupported).toBeUndefined();
    expect(viewer.state.hideCursorLiveSwitchFailed).toBeUndefined();

    // If matching live unhide reply returned hidden: true after requesting false, flag liveSwitchFailed
    f.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: true, seq: 1 });
    expect(viewer.state.hideCursorSupported).toBe(true);
    expect(viewer.state.targetCursorHidden).toBe(true);
    expect(viewer.state.hideCursorLiveSwitchFailed).toBe(true);

    // Live toggle ON clears liveSwitchFailed and sends hide-cursor command with seq: 2
    expect(viewer.setHideTargetCursor(true)).toBe(true);
    expect(viewer.state.hideCursorLiveSwitchFailed).toBe(false);
    expect(f.posted.at(-1)).toEqual({ type: "hide-cursor", hide: true, seq: 2, sessionId: baseSession.id, generation: baseSession.generation });

    // Stale seq: 1 reply is ignored
    f.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false, seq: 1 });
    expect(viewer.state.hideCursorLiveSwitchFailed).toBe(false);

    // Matching live OFF -> ON failure (supported: true, hidden: false) flags liveSwitchFailed for bounded reconnect
    f.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false, seq: 2 });
    expect(viewer.state.hideCursorSupported).toBe(true);
    expect(viewer.state.targetCursorHidden).toBe(false);
    expect(viewer.state.hideCursorLiveSwitchFailed).toBe(true);

    // Capturer reporting definitively unsupported (supported: false) updates state cleanly without liveSwitchFailed
    expect(viewer.setHideTargetCursor(true)).toBe(true);
    expect(f.posted.at(-1)).toEqual({ type: "hide-cursor", hide: true, seq: 3, sessionId: baseSession.id, generation: baseSession.generation });
    f.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: false, hidden: false, seq: 3 });
    expect(viewer.state.hideCursorSupported).toBe(false);
    expect(viewer.state.targetCursorHidden).toBe(false);
    expect(viewer.state.hideCursorLiveSwitchFailed).toBe(false);
    viewer.dispose();
  });

  it("RemoteScreenViewer ignores stale startup and rapid ON -> OFF in-flight cursor-hide replies without false liveSwitchFailed", async () => {
    vi.stubGlobal("VideoDecoder", FakeDecoder);
    vi.stubGlobal("EncodedVideoChunk", FakeChunk);
    const f = fakeViewerTransport();
    const states: ViewerState[] = [];
    const surface = { width: 1280, height: 720, focus: vi.fn(), getContext: () => ({ drawImage: vi.fn() }), getBoundingClientRect: () => ({ left: 0, top: 0, width: 1280, height: 720 }) } as unknown as HTMLCanvasElement;
    const join: ScreenJoin = {
      session: baseSession,
      controlTicket: "c".repeat(43),
      mediaTicket: "m".repeat(43),
      expiresAt: Date.now() + 30_000,
      serverTime: Date.now(),
      hideCursor: true,
    };
    const viewer = new RemoteScreenViewer(join, surface, s => states.push(s), { transport: f.transport, inputActive: () => true });
    await viewer.open({});
    f.attach();

    // User toggles OFF while startup cursor-hide { hidden: true } (no seq) is still in transit
    expect(viewer.setHideTargetCursor(false)).toBe(true);
    expect(f.posted.at(-1)).toMatchObject({ type: "hide-cursor", hide: false, seq: 1 });
    f.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: true });
    expect(viewer.state.hideCursorLiveSwitchFailed).toBeUndefined();
    expect(viewer.state.targetCursorHidden).toBeUndefined();

    // Rapid ON -> OFF while ON reply { hidden: true, seq: 2 } is still in transit
    expect(viewer.setHideTargetCursor(true)).toBe(true);
    expect(viewer.setHideTargetCursor(false)).toBe(true);
    expect(f.posted.at(-2)).toMatchObject({ type: "hide-cursor", hide: true, seq: 2 });
    expect(f.posted.at(-1)).toMatchObject({ type: "hide-cursor", hide: false, seq: 3 });

    f.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: true, seq: 2 });
    expect(viewer.state.hideCursorLiveSwitchFailed).toBeUndefined();
    expect(viewer.state.targetCursorHidden).toBeUndefined();

    // Final matching seq: 3 arrives -> applies cleanly with liveSwitchFailed: false
    f.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false, seq: 3 });
    expect(viewer.state.hideCursorSupported).toBe(true);
    expect(viewer.state.targetCursorHidden).toBe(false);
    expect(viewer.state.hideCursorLiveSwitchFailed).toBe(false);
    viewer.dispose();
  });

  it("HubConnection negotiates screenHideCursorAvailable and appends query flags only for capable Hosts", async () => {
    const mkConnection = (screenHideCursorAvailable: boolean) => {
      const conn = Object.create(HubConnection.prototype) as HubConnection;
      const screenRequest = vi.fn().mockImplementation(async (url: string) => {
        if (url.startsWith("/api/screens/status")) {
          return { supported: true, enabled: true, canManage: false, permission: "control", desktop: null, sessions: [], serverTime: 1, ...(screenHideCursorAvailable ? { hideCursorAvailable: true } : {}) };
        }
        return {
          session: baseSession,
          controlTicket: "c".repeat(43),
          mediaTicket: "m".repeat(43),
          expiresAt: Date.now() + 30_000,
          serverTime: Date.now(),
          ...(screenHideCursorAvailable ? { hideCursor: true } : {}),
        };
      });
      Reflect.set(conn, "state", {
        route: { url: "https://example.invalid", name: "Direct" },
        screenHideCursorAvailable,
        screenUdpBoostAvailable: false,
      });
      Reflect.set(conn, "identity", { deviceId: "dev_1", hubPublicKey: "A".repeat(59) + "=" });
      Reflect.set(conn, "httpEpoch", new AbortController());
      Reflect.set(conn, "closed", false);
      Reflect.set(conn, "screenRequest", screenRequest);
      return { conn, screenRequest };
    };

    const modern = mkConnection(true);
    await modern.conn.screenStatus();
    expect(modern.screenRequest).toHaveBeenLastCalledWith("/api/screens/status?includeWindows=1&includeLinux=1&includeHideCursor=1");
    await modern.conn.screenOpen({ desktopId: "desktop_1", displayId: "display", displayRevision: 1, requestId: "req_1", codecs: ["vp8"] }, true, true);
    expect(modern.screenRequest.mock.calls.at(-1)?.[0]).toContain("&screenCursor=1&screenHideCursor=1");
    await modern.conn.screenOpen({ desktopId: "desktop_1", displayId: "display", displayRevision: 1, requestId: "req_2", codecs: ["vp8"] }, true, false);
    expect(modern.screenRequest.mock.calls.at(-1)?.[0]).toContain("&screenCursor=1&screenHideCursor=0");

    const legacy = mkConnection(false);
    await legacy.conn.screenStatus();
    expect(legacy.screenRequest).toHaveBeenLastCalledWith("/api/screens/status?includeWindows=1&includeLinux=1");
    await legacy.conn.screenOpen({ desktopId: "desktop_1", displayId: "display", displayRevision: 1, requestId: "req_3", codecs: ["vp8"] }, true, true);
    expect(legacy.screenRequest.mock.calls.at(-1)?.[0]).not.toContain("screenHideCursor");
  });
});

describe("RemoteScreenPanel desktop cursor hiding UI & click accuracy", () => {
  let root: Root | undefined;
  let container: HTMLElement;
  let storage: ReturnType<typeof makeMemoryStorage>;

  beforeEach(() => {
    const dom = parseHTML("<!doctype html><html><body><div id='root'></div></body></html>");
    const win = dom.window as unknown as Window & typeof globalThis;
    storage = makeMemoryStorage();
    const loc = { origin: "http://localhost", href: "http://localhost/", search: "" };
    Object.defineProperty(win, "location", { value: loc, configurable: true });
    Object.defineProperty(win, "localStorage", { value: storage, configurable: true });
    Object.defineProperty(win, "matchMedia", { value: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }), configurable: true });
    Object.defineProperty(win, "ResizeObserver", { value: class { observe() {} disconnect() {} }, configurable: true });
    Object.defineProperty(win.document, "visibilityState", { value: "visible", configurable: true });
    win.document.hasFocus = () => true;
    vi.stubGlobal("window", win);
    vi.stubGlobal("location", loc);
    vi.stubGlobal("document", win.document);
    vi.stubGlobal("HTMLElement", win.HTMLElement);
    vi.stubGlobal("HTMLButtonElement", win.HTMLButtonElement);
    vi.stubGlobal("HTMLCanvasElement", win.HTMLCanvasElement);
    vi.stubGlobal("Element", win.Element);
    vi.stubGlobal("Node", win.Node);
    vi.stubGlobal("Event", win.Event);
    vi.stubGlobal("MouseEvent", win.MouseEvent);
    vi.stubGlobal("CustomEvent", win.CustomEvent);
    vi.stubGlobal("localStorage", storage);
    vi.stubGlobal("ResizeObserver", win.ResizeObserver);
    vi.stubGlobal("matchMedia", win.matchMedia);
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => { cb(performance.now()); return 1; });
    vi.stubGlobal("cancelAnimationFrame", () => {});
    vi.stubGlobal("VideoDecoder", FakeDecoder);
    vi.stubGlobal("EncodedVideoChunk", FakeChunk);
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    container = win.document.getElementById("root")!;
    setLocale("zh");
  });

  afterEach(async () => {
    if (root) {
      await act(async () => { root?.unmount(); });
      root = undefined;
    }
    setLocale("zh");
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  function setupPanelHarness({
    hostSupportsHideCursor = true,
    statusHideCursorAvailable = true,
    joinHideCursor = true,
    joinLocalCursor = false,
  }: {
    hostSupportsHideCursor?: boolean;
    statusHideCursorAvailable?: boolean;
    joinHideCursor?: boolean;
    joinLocalCursor?: boolean;
  } = {}) {
    const commands: Record<string, unknown>[] = [];
    const opens: Array<{ localCursor: boolean; hideTargetCursor: boolean | undefined }> = [];
    let portReceive: ((data: unknown) => void) | undefined;
    let portListener: ((event: MessageEvent) => void) | undefined;

    const origAdd = window.addEventListener.bind(window);
    window.addEventListener = ((type: string, listener: EventListenerOrEventListenerObject, opts?: boolean | AddEventListenerOptions) => {
      if (type === "message" && typeof listener === "function") portListener = listener as (event: MessageEvent) => void;
      return origAdd(type, listener, opts);
    }) as typeof window.addEventListener;

    const fakePort = {
      onmessage: null as ((event: { data: unknown }) => void) | null,
      start() {},
      close() {},
      postMessage(data: Record<string, unknown>) {
        commands.push(data);
        if (data.type === "ack") {
          deliver({
            type: "frame-ready",
            sessionId: baseSession.id,
            generation: baseSession.generation,
            streamGeneration: data.frameSequence === 1 ? 1 : 2,
            frameSequence: data.frameSequence,
            expiresAt: Date.now() + 2000,
          });
        }
      },
    };
    const deliver = (data: unknown) => {
      portReceive?.(data);
      fakePort.onmessage?.({ data });
    };

    (window as unknown as { tarobotDesktop: unknown }).tarobotDesktop = {
      version: 1,
      engine: "electron",
      platform: "darwin",
      on: () => () => {},
      openSocket: async () => {},
      invoke: async (command: string, args: { channelId?: string }) => {
        if (command === "screen_viewer_open") {
          portListener?.({
            source: window,
            origin: window.location.origin,
            data: { type: "tarobot:screen-port:v1", channelId: args.channelId, sessionId: baseSession.id },
            ports: [fakePort],
          } as unknown as MessageEvent);
          return { sessionId: baseSession.id };
        }
        return null;
      },
    };

    const statusPayload: ScreenStatus = {
      supported: true,
      enabled: true,
      canManage: false,
      permission: "control",
      desktop: {
        desktopId: "desktop_1",
        instanceId: "inst_1",
        loginSession: "login_1",
        platform: "macos",
        capture: "granted",
        accessibility: true,
        locked: false,
        displays: [display],
      },
      sessions: [],
      serverTime: Date.now(),
      ...(hostSupportsHideCursor ? { hideCursorAvailable: statusHideCursorAvailable } : {}),
    };

    const connection = {
      state: {
        screenAvailable: true,
        screenQualityAvailable: true,
        screenHideCursorAvailable: hostSupportsHideCursor,
        route: { name: "Direct", url: "http://127.0.0.1:8788" },
      },
      subscribe: () => () => {},
      identity: { hubPublicKey: "A".repeat(59) + "=" },
      screenStatus: vi.fn(async () => statusPayload),
      screenOpen: vi.fn(async (input: { quality?: string }, localCursor = false, hideTargetCursor?: boolean) => {
        opens.push({ localCursor, hideTargetCursor });
        return {
          join: {
            session: baseSession,
            controlTicket: "c".repeat(43),
            mediaTicket: "m".repeat(43),
            expiresAt: Date.now() + 30_000,
            serverTime: Date.now(),
            ...(input.quality ? { quality: input.quality } : {}),
            ...(joinLocalCursor && localCursor ? { localCursor: true } : {}),
            ...(joinHideCursor && hostSupportsHideCursor && hideTargetCursor !== undefined ? { hideCursor: true } : {}),
          },
          network: { url: "https://example.invalid", publicKey: "x" },
          serverTimeOffsetMs: 0,
        };
      }),
      screenStop: vi.fn(async () => {}),
    } as unknown as HubConnection;

    return { connection, commands, opens, deliver };
  }

  async function flush() {
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await new Promise(resolve => setTimeout(resolve, 10));
    });
  }

  // Every session starts with the target cursor visible; `{ supported, hidden }` is what
  // the capturer answers to the live hide request sent once this viewer holds control.
  async function mountAndConnect(harness: ReturnType<typeof setupPanelHarness>, { supported, hidden }: { supported: boolean; hidden: boolean } = { supported: true, hidden: true }) {
    root = createRoot(container);
    await act(async () => {
      root!.render(createElement(RemoteScreenPanel, {
        connection: harness.connection,
        hostName: "Mac mini",
        visible: true,
        close: () => {},
      }));
    });
    await flush();

    // Stub canvas drawing context and geometry so clicks and decoded frames work under linkedom.
    const canvas = container.querySelector("canvas") as HTMLCanvasElement;
    (canvas as unknown as { getContext: () => unknown }).getContext = () => ({ drawImage: () => {} });
    canvas.getBoundingClientRect = () => ({ left: 100, top: 50, width: 1000, height: 500, right: 1100, bottom: 550, x: 100, y: 50, toJSON() {} });
    (canvas as unknown as { setPointerCapture: () => void }).setPointerCapture = () => {};
    (canvas as unknown as { hasPointerCapture: () => boolean }).hasPointerCapture = () => false;
    (canvas as unknown as { releasePointerCapture: () => void }).releasePointerCapture = () => {};
    canvas.focus = () => {
      Object.defineProperty(document, "activeElement", { value: canvas, configurable: true });
    };

    const connectBtn = Array.from(container.querySelectorAll("button")).find(b => b.textContent === "连接屏幕")!;
    await act(async () => { connectBtn.click(); });
    await flush();

    const now = Date.now();
    const frameBytes = writeScreenFrame({ key: true, codec: "vp8", sequence: 1, geometryRevision: 1, streamGeneration: 1, captureMs: now, width: 1280, height: 720 }, new Uint8Array([1, 2, 3])).buffer;
    await act(async () => {
      harness.deliver({ type: "state", session: baseSession, serverTime: now, streamGeneration: 1 });
      harness.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported, hidden: false });
      harness.deliver({ type: "stream", streamGeneration: 1, geometryRevision: 1, codec: "vp8", codecString: "vp8", width: 1280, height: 720, contentRect: { x: 0, y: 0, width: 1280, height: 720 } });
      harness.deliver(frameBytes);
    });
    await flush();

    // Start control and simulate Host granting lease on generation 2.
    const startBtn = container.querySelector('button[data-screen-control="start"]') as HTMLButtonElement;
    expect(startBtn, `status=${container.querySelector(".screen-state")?.textContent} cmds=${JSON.stringify(harness.commands)}`).toBeTruthy();
    expect(startBtn.disabled, `status=${container.querySelector(".screen-state")?.textContent} cmds=${JSON.stringify(harness.commands)}`).toBe(false);
    await act(async () => { startBtn.click(); });
    await flush();
    expect(harness.commands.some(c => c.type === "control"), `cmds=${JSON.stringify(harness.commands)}`).toBe(true);
    const frame2 = writeScreenFrame({ key: true, codec: "vp8", sequence: 2, geometryRevision: 1, streamGeneration: 2, captureMs: Date.now(), width: 1280, height: 720 }, new Uint8Array([1, 2, 3])).buffer;
    await act(async () => {
      harness.deliver({ type: "stream", streamGeneration: 2, geometryRevision: 1, codec: "vp8", codecString: "vp8", width: 1280, height: 720, contentRect: { x: 0, y: 0, width: 1280, height: 720 } });
      harness.deliver(frame2);
      harness.deliver({ type: "frame-ready", sessionId: baseSession.id, generation: baseSession.generation, streamGeneration: 2, frameSequence: 2, expiresAt: Date.now() + 2000 });
      harness.deliver({
        type: "state",
        session: { ...baseSession, state: "controlling" },
        serverTime: Date.now(),
        streamGeneration: 2,
        lease: { id: "l".repeat(43), expiresAt: Date.now() + 6000, challenge: "h".repeat(43), challengeExpiresAt: Date.now() + 3000 },
      });
    });
    await flush();
    const hideRequest = harness.commands.filter(c => c.type === "hide-cursor").at(-1);
    if (hideRequest) {
      await act(async () => {
        harness.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported, hidden, seq: hideRequest.seq });
      });
      await flush();
    }
    return canvas;
  }

  async function stopControl(harness: ReturnType<typeof setupPanelHarness>) {
    const stop = Array.from(container.querySelectorAll("button")).find(b => b.textContent === "停止控制")!;
    expect(stop).toBeTruthy();
    await act(async () => { stop.click(); });
    await flush();
    expect(harness.commands.some(c => c.type === "release")).toBe(true);
  }

  function openMorePopover() {
    const moreBtn = container.querySelector('button[aria-label="屏幕更多操作"], button[aria-label="More screen actions"], button[aria-label="その他の画面操作"]') as HTMLButtonElement;
    return act(async () => { moreBtn.click(); });
  }

  it("hides target cursor by default even without native cursor shape, shows only aim dot, keeps clicks accurate, and toggles OFF cleanly", async () => {
    const harness = setupPanelHarness({ joinLocalCursor: true, joinHideCursor: true });
    const canvas = await mountAndConnect(harness, { supported: true, hidden: true });

    // The session opens with the target cursor visible; holding control hid it live.
    expect(harness.opens[0]).toEqual({ localCursor: true, hideTargetCursor: false });
    expect(harness.commands.filter(c => c.type === "hide-cursor").map(c => [c.hide, c.seq])).toEqual([[true, 1]]);

    // Controlling with hidden target cursor -> aim dot ONLY (no inline cursor style)
    expect(canvas.className).toContain("screen-pointer-aim");
    expect(canvas.style.cursor).toBe("");

    // Click at (clientX=350, clientY=300) inside canvas rect (left=100, top=50, width=1000, height=500) -> exact (0.25, 0.5)
    await act(async () => {
      const down = Object.assign(new Event("pointerdown", { bubbles: true, cancelable: true }), { button: 0, clientX: 350, clientY: 300, pointerId: 1, pointerType: "mouse" });
      const up = Object.assign(new Event("pointerup", { bubbles: true, cancelable: true }), { button: 0, clientX: 350, clientY: 300, pointerId: 1, pointerType: "mouse" });
      canvas.dispatchEvent(down);
      canvas.dispatchEvent(up);
    });
    const buttonInputs = harness.commands
      .filter(c => c.type === "input" && (c.event as { kind?: string })?.kind === "button")
      .map(c => c.event as { x: number; y: number; button: number; down: boolean });
    expect(buttonInputs).toEqual([
      { kind: "button", x: 0.25, y: 0.5, button: 0, down: true, clicks: 1 },
      { kind: "button", x: 0.25, y: 0.5, button: 0, down: false, clicks: 1 },
    ]);

    // Open popover -> checkbox is ON and enabled
    await openMorePopover();
    const checkbox = container.querySelector('.screen-cursor-setting input[type="checkbox"]') as HTMLInputElement;
    expect(checkbox.checked).toBe(true);
    expect(checkbox.disabled).toBe(false);
    expect(container.querySelector(".screen-cursor-reason")).toBeNull();

    // Toggle OFF -> persists to localStorage, sends hide-cursor { hide: false }, restores localCursor behavior
    // (linkedom's input.click() does not flip .checked automatically before dispatching click)
    await act(async () => {
      checkbox.checked = false;
      checkbox.dispatchEvent(new Event("click", { bubbles: true }));
    });
    expect(storage.data.get(SCREEN_HIDE_TARGET_CURSOR_KEY)).toBe("0");
    expect(harness.commands.at(-1)).toMatchObject({ type: "hide-cursor", hide: false, seq: 2 });

    await act(async () => {
      harness.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false, seq: 2 });
      harness.deliver({ type: "cursor", sessionId: baseSession.id, leaseId: "l".repeat(43), shape: "text" });
    });
    expect(canvas.className).not.toContain("screen-pointer-aim");
    expect(canvas.style.cursor).toBe("text");
  });

  it("shows unavailable state with one-line reason in zh/en/ja and avoids two pointers when capturer cannot exclude cursor", async () => {
    const harness = setupPanelHarness({ joinLocalCursor: true, joinHideCursor: true });
    const canvas = await mountAndConnect(harness, { supported: false, hidden: false });

    // Does NOT show aim dot over the unhidable target cursor -> avoids two pointers
    expect(canvas.className).not.toContain("screen-pointer-aim");
    expect(canvas.style.cursor).toBe("none");

    // Saved preference stays untouched (still default true)
    expect(storage.data.get(SCREEN_HIDE_TARGET_CURSOR_KEY)).toBeUndefined();

    await openMorePopover();
    const checkbox = container.querySelector('.screen-cursor-setting input[type="checkbox"]') as HTMLInputElement;
    expect(checkbox.disabled).toBe(true);
    expect(checkbox.checked).toBe(false);
    expect(container.querySelector(".screen-cursor-reason")?.textContent).toBe("当前目标电脑的屏幕采集不支持隐藏鼠标指针。");

    await act(async () => { setLocale("en"); });
    expect(container.querySelector(".screen-cursor-setting")?.textContent).toContain("Hide target computer's cursor");
    expect(container.querySelector(".screen-cursor-reason")?.textContent).toBe("Screen capture on this target computer cannot exclude its cursor.");

    await act(async () => { setLocale("ja"); });
    expect(container.querySelector(".screen-cursor-setting")?.textContent).toContain("操作先パソコンのカーソルを非表示");
    expect(container.querySelector(".screen-cursor-reason")?.textContent).toBe("この接続先パソコンの画面キャプチャはカーソルを除外できません。");
  });

  it("shows only aim dot when target has no native cursor shape (localCursor omitted) and keeps clicks accurate", async () => {
    const harness = setupPanelHarness({ joinLocalCursor: false, joinHideCursor: true });
    const canvas = await mountAndConnect(harness, { supported: true, hidden: true });
    expect(canvas.className).toContain("screen-pointer-aim");
    expect(canvas.style.cursor).toBe("");
    await act(async () => {
      canvas.dispatchEvent(Object.assign(new Event("pointerdown", { bubbles: true, cancelable: true }), { button: 0, clientX: 600, clientY: 175, pointerId: 1, pointerType: "mouse" }));
      canvas.dispatchEvent(Object.assign(new Event("pointerup", { bubbles: true, cancelable: true }), { button: 0, clientX: 600, clientY: 175, pointerId: 1, pointerType: "mouse" }));
    });
    const clicks = harness.commands
      .filter(c => c.type === "input" && (c.event as { kind?: string })?.kind === "button")
      .map(c => c.event);
    expect(clicks).toEqual([
      { kind: "button", x: 0.5, y: 0.25, button: 0, down: true, clicks: 1 },
      { kind: "button", x: 0.5, y: 0.25, button: 0, down: false, clicks: 1 },
    ]);
  });

  it("shows unavailable state with update reason in zh/en/ja for older Hosts or older target Apps", async () => {
    const harness = setupPanelHarness({ hostSupportsHideCursor: false });
    root = createRoot(container);
    await act(async () => {
      root!.render(createElement(RemoteScreenPanel, {
        connection: harness.connection,
        hostName: "Legacy Mac",
        visible: true,
        close: () => {},
      }));
    });
    await flush();
    await openMorePopover();

    const checkbox = container.querySelector('.screen-cursor-setting input[type="checkbox"]') as HTMLInputElement;
    expect(checkbox.disabled).toBe(true);
    expect(checkbox.checked).toBe(false);
    expect(container.querySelector(".screen-cursor-reason")?.textContent).toBe("此主机或目标电脑的 App 暂不支持隐藏远端鼠标指针，请更新后重试。");

    await act(async () => { setLocale("en"); });
    expect(container.querySelector(".screen-cursor-reason")?.textContent).toBe("This Host or target App does not support hiding the target cursor yet. Update to enable.");

    await act(async () => { setLocale("ja"); });
    expect(container.querySelector(".screen-cursor-reason")?.textContent).toBe("このホストまたは接続先アプリはカーソル非表示にまだ対応していません。更新してからお試しください。");

    // Also verify new Host + older target App (status.hideCursorAvailable === false)
    await act(async () => { root?.unmount(); });
    setLocale("zh");
    const olderTarget = setupPanelHarness({ hostSupportsHideCursor: true, statusHideCursorAvailable: false, joinHideCursor: false });
    root = createRoot(container);
    await act(async () => {
      root!.render(createElement(RemoteScreenPanel, {
        connection: olderTarget.connection,
        hostName: "Older Target",
        visible: true,
        close: () => {},
      }));
    });
    await flush();
    await openMorePopover();
    const targetCheckbox = container.querySelector('.screen-cursor-setting input[type="checkbox"]') as HTMLInputElement;
    expect(targetCheckbox.disabled).toBe(true);
    expect(targetCheckbox.checked).toBe(false);
    expect(container.querySelector(".screen-cursor-reason")?.textContent).toBe("此主机或目标电脑的 App 暂不支持隐藏远端鼠标指针，请更新后重试。");
  });

  it("hides the target cursor only while this viewer holds control and restores it on release (view-only shows the real cursor)", async () => {
    const harness = setupPanelHarness({ joinLocalCursor: true, joinHideCursor: true });
    const hides = () => harness.commands.filter(c => c.type === "hide-cursor").map(c => [c.hide, c.seq]);
    const canvas = await mountAndConnect(harness, { supported: true, hidden: true });

    // Capture starts with the cursor visible; the hide request follows the control lease.
    expect(harness.opens).toEqual([{ localCursor: true, hideTargetCursor: false }]);
    const controlAt = harness.commands.findIndex(c => c.type === "control");
    const hideAt = harness.commands.findIndex(c => c.type === "hide-cursor");
    expect(controlAt).toBeGreaterThanOrEqual(0);
    expect(hideAt).toBeGreaterThan(controlAt);
    expect(hides()).toEqual([[true, 1]]);
    expect(canvas.className).toContain("screen-pointer-aim");

    // Stop control -> the target cursor is shown again on the same session.
    await stopControl(harness);
    expect(hides()).toEqual([[true, 1], [false, 2]]);
    const releaseAt = harness.commands.findIndex(c => c.type === "release");
    expect(harness.commands.findIndex(c => c.type === "hide-cursor" && c.hide === false)).toBeGreaterThan(releaseAt);
    await act(async () => {
      harness.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false, seq: 2 });
    });
    await flush();
    expect(canvas.className).not.toContain("screen-pointer-aim");
    expect(canvas.style.cursor).toBe("");
    expect(harness.opens).toHaveLength(1);

    // Turning the setting off while view-only sends nothing; turning it on again waits for control.
    await openMorePopover();
    const checkbox = container.querySelector('.screen-cursor-setting input[type="checkbox"]') as HTMLInputElement;
    await act(async () => {
      checkbox.checked = false;
      checkbox.dispatchEvent(new Event("click", { bubbles: true }));
    });
    await act(async () => {
      checkbox.checked = true;
      checkbox.dispatchEvent(new Event("click", { bubbles: true }));
    });
    expect(hides()).toEqual([[true, 1], [false, 2]]);
  });

  it("never reconnects while controlling when the capturer cannot switch live, explains it in zh/en/ja, and restores a stuck cursor once after release", async () => {
    // Part A: the live hide is ignored while controlling -> control is kept and a hint explains when it applies.
    const harness = setupPanelHarness({ joinLocalCursor: true, joinHideCursor: true });
    await mountAndConnect(harness, { supported: true, hidden: false });
    expect(harness.opens).toHaveLength(1);
    expect(harness.commands.some(c => c.type === "release")).toBe(false);
    expect(Array.from(container.querySelectorAll("button")).some(b => b.textContent === "停止控制")).toBe(true);

    await openMorePopover();
    const hint = () => container.querySelector(".screen-cursor-reason")?.textContent;
    expect(hint()).toBe("目标电脑不能在控制中途切换鼠标指针。为免断开控制，这次先保持不变，松开控制后或下次连接时再应用。");
    await act(async () => { setLocale("en"); });
    expect(hint()).toBe("The target can't switch its cursor during control. To keep control, nothing changes now; the setting applies after you release control or on the next connection.");
    await act(async () => { setLocale("ja"); });
    expect(hint()).toBe("操作先パソコンは操作中にカーソル表示を切り替えられません。操作を切らないよう今回はそのままにし、操作の終了後または次回の接続時に適用します。");
    await act(async () => { setLocale("zh"); });

    // Toggling while controlling still never reconnects.
    const checkbox = container.querySelector('.screen-cursor-setting input[type="checkbox"]') as HTMLInputElement;
    expect(checkbox.disabled).toBe(false);
    await act(async () => {
      checkbox.checked = false;
      checkbox.dispatchEvent(new Event("click", { bubbles: true }));
    });
    await act(async () => {
      harness.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false, seq: 2 });
    });
    await act(async () => {
      checkbox.checked = true;
      checkbox.dispatchEvent(new Event("click", { bubbles: true }));
    });
    await act(async () => {
      harness.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false, seq: 3 });
    });
    await flush();
    expect(harness.commands.filter(c => c.type === "hide-cursor").map(c => [c.hide, c.seq])).toEqual([[true, 1], [false, 2], [true, 3]]);
    expect(harness.opens).toHaveLength(1);
    expect(harness.commands.some(c => c.type === "release")).toBe(false);

    // Release: the cursor was never hidden, so nothing reconnects and the hint goes away.
    await stopControl(harness);
    await act(async () => {
      harness.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false, seq: 4 });
    });
    await flush();
    expect(harness.opens).toHaveLength(1);
    expect(hint()).toBeUndefined();

    // Part B: the live hide worked but the un-hide after release is ignored -> one reconnect, started visible.
    await act(async () => { root?.unmount(); });
    root = undefined;
    const stuck = setupPanelHarness({ joinLocalCursor: true, joinHideCursor: true });
    await mountAndConnect(stuck, { supported: true, hidden: true });
    await stopControl(stuck);
    expect(stuck.commands.filter(c => c.type === "hide-cursor").map(c => [c.hide, c.seq])).toEqual([[true, 1], [false, 2]]);
    await act(async () => {
      stuck.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: true, seq: 2 });
    });
    await flush();
    expect(stuck.opens).toEqual([
      { localCursor: true, hideTargetCursor: false },
      { localCursor: true, hideTargetCursor: false },
    ]);
    // The restored session reports a visible cursor; no further reconnect.
    await act(async () => {
      stuck.deliver({ type: "state", session: baseSession, serverTime: Date.now(), streamGeneration: 1 });
      stuck.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false });
    });
    await flush();
    expect(stuck.opens).toHaveLength(2);
  });

  it("toggling hideTargetCursor while screenOpen is awaiting never hides the cursor in view-only or reconnects", async () => {
    const harness = setupPanelHarness({ joinLocalCursor: true, joinHideCursor: true });
    let releaseOpen!: () => void;
    const origOpen = harness.connection.screenOpen;
    let firstCall = true;
    harness.connection.screenOpen = vi.fn(async (input, localCursor, hideTargetCursor) => {
      const resultPromise = origOpen(input, localCursor, hideTargetCursor);
      if (firstCall) {
        firstCall = false;
        await new Promise<void>(resolve => { releaseOpen = resolve; });
      }
      return resultPromise;
    }) as typeof harness.connection.screenOpen;

    root = createRoot(container);
    await act(async () => {
      root!.render(createElement(RemoteScreenPanel, {
        connection: harness.connection,
        hostName: "Mac mini",
        visible: true,
        close: () => {},
      }));
    });
    await flush();

    const canvas = container.querySelector("canvas") as HTMLCanvasElement;
    (canvas as unknown as { getContext: () => unknown }).getContext = () => ({ drawImage: () => {} });
    canvas.getBoundingClientRect = () => ({ left: 100, top: 50, width: 1000, height: 500, right: 1100, bottom: 550, x: 100, y: 50, toJSON() {} });
    canvas.focus = () => { Object.defineProperty(document, "activeElement", { value: canvas, configurable: true }); };

    // Open More popover before connecting so checkbox is visible during connect().
    await openMorePopover();
    const connectBtn = Array.from(container.querySelectorAll("button")).find(b => b.textContent === "连接屏幕")!;
    await act(async () => { connectBtn.click(); });
    await flush();
    expect(harness.opens).toEqual([{ localCursor: true, hideTargetCursor: false }]);

    // Toggle checkbox OFF while screenOpen is still awaiting!
    const checkbox = container.querySelector('.screen-cursor-setting input[type="checkbox"]') as HTMLInputElement;
    expect(checkbox.disabled).toBe(false);
    await act(async () => {
      checkbox.checked = false;
      checkbox.dispatchEvent(new Event("click", { bubbles: true }));
    });
    expect(storage.data.get(SCREEN_HIDE_TARGET_CURSOR_KEY)).toBe("0");

    // Resolve screenOpen -> the session started visible and nobody holds control: nothing to send.
    await act(async () => { releaseOpen(); });
    await flush();
    expect(harness.commands.filter(c => c.type === "hide-cursor")).toEqual([]);

    // Toggle back ON before any Hub `state` event: still view-only, so still nothing.
    await act(async () => {
      checkbox.checked = true;
      checkbox.dispatchEvent(new Event("click", { bubbles: true }));
    });
    expect(harness.commands.filter(c => c.type === "hide-cursor")).toEqual([]);

    // Uncorrelated startup event (no seq) arriving now is ignored and does not cause a reconnect.
    await act(async () => {
      harness.deliver({ type: "cursor-hide", sessionId: baseSession.id, supported: true, hidden: false });
    });
    await flush();
    expect(harness.opens).toHaveLength(1);
  });
});
