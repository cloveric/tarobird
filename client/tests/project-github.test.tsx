import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ProjectGitHub } from "../src/ProjectGitHub.js";
import { invoke } from "../src/desktop-bridge.js";

vi.mock("../src/desktop-bridge.js", () => ({ isDesktop: () => true, isElectron: () => true, invoke: vi.fn() }));
const local = "a".repeat(60), remote = "b".repeat(60), retry = vi.fn();
const login = "desktop_project_login", cancel = "desktop_project_login_cancel";
let root: Root, panel: HTMLElement;
const requests = () => vi.mocked(invoke).mock.calls.filter(([command]) => command !== "desktop_host");
const button = (label: string) => [...panel.querySelectorAll("button")].find(item => item.textContent === label);
const click = (label: string) => act(async () => { button(label)!.click(); });
const draw = (publicKey = local, code = "github_cli_signed_out") => act(async () => {
  root.render(<ProjectGitHub source={{ host: "Same label", publicKey, code }} retry={retry}/>);
});
const deferred = () => {
  let resolve!: (result: string) => void;
  const promise = new Promise<string>(done => { resolve = done; });
  return { promise, resolve };
};
const connect = "连接 GitHub", signIn = "在本机登录";
beforeEach(() => {
  const dom = parseHTML("<html><body><main></main></body></html>");
  vi.stubGlobal("window", dom.window);
  vi.stubGlobal("document", dom.document);
  vi.stubGlobal("HTMLElement", dom.HTMLElement);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  Object.defineProperty(window, "tarobotDesktop", { configurable: true, value: { platform: "darwin" } });
  panel = document.querySelector("main")!;
  root = createRoot(panel);
  vi.clearAllMocks();
});
afterEach(async () => {
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});

it("retains a pending login and its result through folding and rapid clicks until a read-only retry", async () => {
  const check = deferred();
  vi.mocked(invoke).mockImplementation(async command => command === "desktop_host" ? { publicKey: local } : check.promise);
  await draw(); expect(invoke).not.toHaveBeenCalled();
  await click(connect);
  await act(async () => { button(signIn)!.click(); button(signIn)!.click(); });
  await click(connect); expect(button(signIn)).toBeUndefined();
  await click(connect); expect(button(signIn)?.disabled).toBe(true);
  expect(panel.textContent).toContain("正在检查");
  expect(requests()).toEqual([[login, { publicKey: local, requestId: expect.any(String) }]]);
  await act(async () => { check.resolve("opened"); });
  await click(connect); await click(connect);
  expect(panel.textContent).toContain("请在终端完成授权");
  expect(button(signIn)?.disabled).toBe(true);
  await click("重试"); await click(connect);
  expect(retry).toHaveBeenCalledOnce();
  expect(button(signIn)?.disabled).toBe(false);
  expect(requests()).toHaveLength(1);
});

it("withdraws just the old request when changing to a same-name remote and ignores its late result on return", async () => {
  const old = deferred(), fresh = deferred();
  let count = 0;
  vi.mocked(invoke).mockImplementation(async command => {
    if (command === "desktop_host") return { publicKey: local };
    if (command === login) return (++count === 1 ? old : fresh).promise;
    return null;
  });
  await draw(); await click(connect); await click(signIn);
  const [first] = requests();
  await draw(remote);
  expect(button(signIn)).toBeUndefined(); expect(button("复制登录命令")).toBeDefined();
  expect(requests()).toEqual([first, [cancel, first![1]]]);
  await draw(local); await click(signIn);
  expect(requests()[2]![1]?.requestId).not.toEqual(first![1]?.requestId);
  await act(async () => { old.resolve("opened"); });
  expect(panel.textContent).toContain("正在检查");
  expect(panel.textContent).not.toContain("请在终端完成授权");
  await act(async () => { fresh.resolve("configured"); });
  expect(panel.textContent).toContain("已有 GitHub 账号");
  expect(button(signIn)).toBeUndefined();
});

it("allows another gesture after busy, IPC failure or cancellation and withdraws on a change of status", async () => {
  const held = deferred();
  let attempt = 0;
  vi.mocked(invoke).mockImplementation(async command => {
    if (command === "desktop_host") return { publicKey: local };
    if (command === cancel) return null;
    if (++attempt === 1) return "busy";
    if (attempt === 2) throw new Error("unavailable");
    return held.promise;
  });
  await draw(); await click(connect); await click(signIn);
  expect(panel.textContent).toContain("已有登录请求"); expect(button(signIn)?.disabled).toBe(false);
  await click(signIn);
  expect(panel.textContent).toContain("终端未能打开"); expect(button(signIn)?.disabled).toBe(false);
  await click(signIn);
  await click("重试");
  expect(requests()[3]).toEqual([cancel, requests()[2]![1]]);
  await click(connect); await click(signIn);
  await draw(local, "github_cli_failed");
  expect(requests()[5]).toEqual([cancel, requests()[4]![1]]);
  expect(button(connect)).toBeUndefined();
  await act(async () => { held.resolve("opened"); });
  expect(panel.textContent).not.toContain("请在终端完成授权");
});
