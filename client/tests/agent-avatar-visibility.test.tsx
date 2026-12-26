import { act, Profiler } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { AgentAvatar } from "../src/AgentAvatar.js";
import type { AgentState } from "../src/agent-state.js";
import { setAvatarMotion } from "../src/avatar-motion.js";

type Observation = Pick<IntersectionObserverEntry, "target" | "time" | "isIntersecting">;
const observers: ViewportObserver[] = [];
class ViewportObserver {
  observe = vi.fn();
  unobserve = vi.fn();
  disconnect = vi.fn();

  constructor(private onChange: (entries: Observation[]) => void) {
    observers.push(this);
  }

  report(target: Element, isIntersecting: boolean, time = performance.now()) {
    this.onChange([{ target, time, isIntersecting }]);
  }
}

let container: HTMLElement;
let root: Root;
let visibility: DocumentVisibilityState;
beforeEach(() => {
  const dom = parseHTML("<html><body><div id='root'></div></body></html>");
  visibility = "visible";
  Object.defineProperty(dom.document, "visibilityState", { get: () => visibility });
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", dom.window);
  vi.stubGlobal("document", dom.document);
  vi.stubGlobal("Node", dom.Node);
  vi.stubGlobal("HTMLElement", dom.HTMLElement);
  vi.stubGlobal("IntersectionObserver", ViewportObserver);
  observers.length = 0;
  container = document.getElementById("root")!;
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  setAvatarMotion(true);
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function avatar(state: AgentState, key: string = state) {
  return <AgentAvatar key={key} signal={{ state, at: Date.now() }} size={32} className={key} dispatcher>
    <span className="profile-avatar" role="img" aria-label="Example Bot"/>
  </AgentAvatar>;
}

it("shares viewport tracking and pauses each looping avatar independently", async () => {
  const renders = vi.fn();
  await act(async () => root.render(<Profiler id="avatars" onRender={renders}>
    {avatar("done")}{avatar("working")}{avatar("ask")}{avatar("failed")}{avatar("idle")}
  </Profiler>));
  const done = container.querySelector(".done")!;
  const working = container.querySelector(".working")!;
  const ask = container.querySelector(".ask")!;
  const portrait = done.querySelector(".profile-avatar");
  const phase = (done as HTMLElement).style.getPropertyValue("--agent-phase");
  expect(observers).toHaveLength(1);
  const [observer] = observers;
  expect(observer.observe.mock.calls).toEqual([[done], [working], [ask]]);
  expect(done.hasAttribute("data-agent-offscreen")).toBe(false);
  expect(done.hasAttribute("data-agent-enter")).toBe(false);

  await act(async () => {
    observer.report(done, false);
    observer.report(working, true);
    observer.report(ask, false);
  });
  expect(done.hasAttribute("data-agent-offscreen")).toBe(true);
  expect(ask.hasAttribute("data-agent-offscreen")).toBe(true);
  expect(working.hasAttribute("data-agent-offscreen")).toBe(false);
  expect(working.querySelectorAll(".agent-typing-dot")).toHaveLength(3);
  expect(ask.querySelector(".agent-badge")?.getAttribute("aria-hidden")).toBe("true");

  await act(async () => observer.report(done, true));
  expect(done.hasAttribute("data-agent-offscreen")).toBe(false);
  expect(done.hasAttribute("data-agent-enter")).toBe(false);
  expect(done.querySelector("[role=img]")).toBe(portrait);
  expect(portrait?.getAttribute("aria-label")).toBe("Example Bot");
  expect((done as HTMLElement).style.getPropertyValue("--agent-phase")).toBe(phase);
  expect(renders).toHaveBeenCalledTimes(1);
});

it("retains scroll geometry when the page hides and releases tracking when motion is off", async () => {
  await act(async () => root.render(<>{avatar("done")}{avatar("working")}</>));
  const done = container.querySelector(".done")!;
  const working = container.querySelector(".working")!;
  const [observer] = observers;
  observer.report(done, false);
  visibility = "hidden";
  document.dispatchEvent(new window.Event("visibilitychange"));
  expect(document.documentElement.hasAttribute("data-agent-avatar-page-hidden")).toBe(true);
  expect(observer.observe).toHaveBeenCalledTimes(2);
  expect(observer.unobserve).not.toHaveBeenCalled();

  visibility = "visible";
  document.dispatchEvent(new window.Event("visibilitychange"));
  expect(document.documentElement.hasAttribute("data-agent-avatar-page-hidden")).toBe(false);
  expect(done.hasAttribute("data-agent-offscreen")).toBe(true);
  expect(working.hasAttribute("data-agent-offscreen")).toBe(false);

  const previousObservation = performance.now();
  await act(async () => root.render(<>{avatar("idle", "done")}{avatar("working")}</>));
  await act(async () => root.render(<>{avatar("done")}{avatar("working")}</>));
  expect(container.querySelector(".done")).toBe(done);
  observer.report(done, false, previousObservation);
  expect(done.hasAttribute("data-agent-offscreen")).toBe(false);

  await act(async () => root.render(avatar("done")));
  expect(observer.unobserve).toHaveBeenCalledWith(working);
  expect(observer.disconnect).not.toHaveBeenCalled();
  await act(async () => setAvatarMotion(false));
  expect(observer.unobserve).toHaveBeenCalledWith(done);
  expect(observer.disconnect).toHaveBeenCalledTimes(1);
  observer.report(done, false);
  expect(done.hasAttribute("data-agent-offscreen")).toBe(false);
  expect(done.getAttribute("data-agent-motion")).toBe("off");
  expect(done.querySelector(".agent-badge")?.getAttribute("data-kind")).toBe("done");
  visibility = "hidden";
  document.dispatchEvent(new window.Event("visibilitychange"));
  expect(document.documentElement.hasAttribute("data-agent-avatar-page-hidden")).toBe(false);

  await act(async () => setAvatarMotion(true));
  expect(observers).toHaveLength(2);
  expect(document.documentElement.hasAttribute("data-agent-avatar-page-hidden")).toBe(true);
  expect(done.hasAttribute("data-agent-enter")).toBe(false);
});

it("lets the existing completion gesture expire while the resting loop is offscreen", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const clock = vi.spyOn(performance, "now").mockReturnValue(100);
  await act(async () => root.render(avatar("working", "bot")));
  const node = container.querySelector(".bot")!;
  const [observer] = observers;
  observer.report(node, false);
  clock.mockReturnValue(1400);
  await act(async () => root.render(avatar("done", "bot")));
  expect(observer.observe).toHaveBeenCalledTimes(1);
  expect(node.getAttribute("data-agent-enter")).toBe("done");
  expect(node.querySelector(".agent-spark")).toBeTruthy();
  expect(node.hasAttribute("data-agent-offscreen")).toBe(true);
  await act(async () => vi.advanceTimersByTime(2600));
  expect(node.hasAttribute("data-agent-enter")).toBe(false);
  expect(node.querySelector(".agent-spark")).toBeNull();
  observer.report(node, true);
  expect(node.hasAttribute("data-agent-offscreen")).toBe(false);
  expect(node.hasAttribute("data-agent-enter")).toBe(false);
});

it("keeps visible avatar motion available when intersection observation is unavailable", async () => {
  vi.stubGlobal("IntersectionObserver", undefined);
  await act(async () => root.render(avatar("working")));
  const node = container.querySelector(".working")!;
  expect(observers).toHaveLength(0);
  expect(node.hasAttribute("data-agent-offscreen")).toBe(false);
  expect(node.getAttribute("data-agent-motion")).toBe("on");
  expect(node.querySelectorAll(".agent-typing-dot")).toHaveLength(3);
});
