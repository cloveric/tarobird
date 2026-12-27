import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { openDesktopUrl } from "../src/desktop-bridge.js";
import { FirstChatSetup } from "../src/FirstChatSetup.js";
import { forgetFirstChat, rememberFirstChat, useFirstChat } from "../src/first-chat.js";
import { setLocale } from "../src/i18n.js";

vi.mock("../src/desktop-bridge.js", async importOriginal => ({
  ...await importOriginal<typeof import("../src/desktop-bridge.js")>(),
  openDesktopUrl: vi.fn(),
}));

let root: Root, container: HTMLElement;
const saved = new Map<string, string>();
beforeEach(() => {
  const dom = parseHTML("<html><body><div id='root'></div></body></html>");
  vi.mocked(openDesktopUrl).mockReset().mockResolvedValue(undefined);
  saved.clear();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", dom.window);
  vi.stubGlobal("document", dom.document);
  vi.stubGlobal("HTMLElement", dom.HTMLElement);
  vi.stubGlobal("localStorage", { getItem: (key: string) => saved.get(key) ?? null, setItem: (key: string, value: string) => { saved.set(key, value); }, removeItem: (key: string) => { saved.delete(key); } });
  setLocale("zh");
  container = dom.document.getElementById("root") as unknown as HTMLElement;
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
  setLocale("zh");
});

const actions = () => ({ askBot: vi.fn(), openMore: vi.fn(), dismiss: vi.fn() });
const press = (label: string) => act(async () => { [...container.querySelectorAll("button")].find(button => button.textContent!.includes(label))!.click(); });
const releases = "https://github.com/cloveric/tarovoice/releases/latest";

it.each(["linux", undefined] as const)("omits local speech downloads on %s without leaving an empty third slot", async platform => {
  const run = actions(), phonePairing = { open: vi.fn(), dismiss: vi.fn() };
  await act(async () => root.render(<FirstChatSetup platform={platform} phonePairing={phonePairing} {...run}/>));
  expect(container.textContent).not.toMatch(/千问|Qwen|清语|部署|本[地机]语音/);
  expect(container.querySelector(".first-chat-trio")).toBeNull();
  expect(container.querySelectorAll("article")).toHaveLength(2);
  await press("配置搜索"); expect(run.askBot.mock.calls).toEqual([["search"]]);
  await press("更多能力"); expect(run.openMore).toHaveBeenCalledOnce();
  await press("收起"); expect(run.dismiss).toHaveBeenCalledOnce();
  expect(openDesktopUrl).not.toHaveBeenCalled();
  expect(container.querySelector("h3")!.children).toHaveLength(0);
});

it.each([["darwin", "Apple 芯片 Mac"], ["win32", "Windows x64"]] as const)("offers only QingYu on %s", async (platform, system) => {
  const run = actions();
  await act(async () => root.render(<FirstChatSetup platform={platform} {...run}/>));
  const voice = container.querySelector("article")!;
  expect(voice.textContent).toContain(`推荐清语 · ${system}`);
  expect(voice.textContent).toContain("启用兼容的本机识别服务");
  expect(voice.textContent).not.toMatch(/千问|Qwen|部署|协助配置|语音设置/);
  expect(voice.querySelectorAll("button")).toHaveLength(1);
  expect(openDesktopUrl).not.toHaveBeenCalled();
  await press("下载清语");
  expect(vi.mocked(openDesktopUrl).mock.calls).toEqual([[releases]]);
  expect(run.askBot).not.toHaveBeenCalled();
  await press("配置搜索"); expect(run.askBot.mock.calls).toEqual([["search"]]);
  await press("更多能力"); expect(run.openMore).toHaveBeenCalledOnce();
  await press("收起"); expect(run.dismiss).toHaveBeenCalledOnce();
  expect([...container.querySelectorAll("svg")].map(icon => icon.getAttribute("class"))).toEqual([
    expect.stringContaining("lucide-x"), expect.stringContaining("lucide-audio-lines"), expect.stringContaining("lucide-external-link"),
    expect.stringContaining("lucide-globe"), expect.stringContaining("lucide-arrow-right")]);
  expect(voice.querySelector("button")!.className).toBe("primary");
});

it("keeps a failed download retryable without opening a setup draft", async () => {
  vi.mocked(openDesktopUrl).mockRejectedValueOnce(new Error("not available"));
  const run = actions();
  await act(async () => root.render(<FirstChatSetup platform="win32" {...run}/>));
  await press("下载清语");
  expect(container.querySelector('[role="alert"]')?.textContent).toContain("请重试");
  await press("下载清语");
  expect(container.querySelector('[role="alert"]')).toBeNull();
  expect(vi.mocked(openDesktopUrl).mock.calls).toEqual([[releases], [releases]]);
  expect(run.askBot).not.toHaveBeenCalled();
});

it("translates the single QingYu action", async () => {
  await act(async () => root.render(<FirstChatSetup platform="darwin" {...actions()}/>));
  for (const [locale, system, download] of [["en", "QingYu · Apple silicon Mac", "Download QingYu"], ["ja", "QingYu · Apple シリコン Mac", "QingYu をダウンロード"]] as const) {
    await act(async () => setLocale(locale));
    const voice = container.querySelector("article")!;
    expect(voice.querySelector("small")!.textContent).toBe(system);
    expect([...voice.querySelectorAll("button")].map(button => button.textContent)).toEqual([download]);
    expect(voice.textContent).not.toMatch(/清语|千问|本机|Qwen/);
  }
});

it("matches exactly one chat on one host until it is forgotten", async () => {
  const shown: string[] = [];
  const Probe = ({ host, chat }: { host?: string; chat?: string }) => { if (useFirstChat(host, chat).isFirstChat) shown.push(`${host}/${chat}`); return null; };
  const view = <><Probe host="host_a" chat="chat_1"/><Probe host="host_b" chat="chat_1"/><Probe host="host_a" chat="chat_2"/><Probe host="host_a"/><Probe chat="chat_1"/></>;
  await act(async () => root.render(view));
  expect(shown).toEqual([]);
  await act(async () => rememberFirstChat(undefined, "chat_1"));
  expect(saved.size).toBe(0);
  await act(async () => rememberFirstChat("host_a", "chat_1"));
  expect(new Set(shown)).toEqual(new Set(["host_a/chat_1"]));
  shown.length = 0;
  await act(async () => forgetFirstChat());
  expect(shown).toEqual([]);
  expect(saved.size).toBe(0);
});

it("only opens the device dialog on request and keeps the three actions independent", async () => {
  const run = actions(), phonePairing = { open: vi.fn(), dismiss: vi.fn() };
  await act(async () => root.render(<FirstChatSetup {...run} platform="darwin" phonePairing={phonePairing}/>));
  expect(container.querySelectorAll("article")).toHaveLength(3);
  expect(phonePairing.open).not.toHaveBeenCalled();
  await press("连接手机");
  expect(phonePairing.open).toHaveBeenCalledOnce();
  expect(phonePairing.dismiss).not.toHaveBeenCalled();
  await press("稍后再说");
  expect(phonePairing.dismiss).toHaveBeenCalledOnce();
  for (const action of Object.values(run)) expect(action).not.toHaveBeenCalled();
});

it("keeps legacy suggestions and never recreates a used or replaced first-chat marker", async () => {
  const key = "tarobird:first-chat:v1";
  const legacy = JSON.stringify({ hostKey: "host", conversationId: "one" });
  saved.set(key, legacy);
  let state!: ReturnType<typeof useFirstChat>;
  const Probe = () => { state = useFirstChat("host", "one"); return null; };
  await act(async () => root.render(<Probe/>));
  expect(state).toEqual({ isFirstChat: true });
  await act(async () => rememberFirstChat("host", "one"));
  const defer = state.dismissPhone!;
  await act(async () => defer());
  expect(saved.get(key)).toEqual(legacy);
  expect(state).toEqual({ isFirstChat: true });
  await act(async () => forgetFirstChat());
  await act(async () => defer());
  expect(saved.size).toBe(0);
  await act(async () => rememberFirstChat("other", "two"));
  const other = saved.get(key);
  await act(async () => defer());
  expect(saved.get(key)).toEqual(other);
  expect(state.isFirstChat).toBe(false);
});
