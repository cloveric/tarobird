import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { FirstChatSetup } from "../src/FirstChatSetup.js";
import { forgetFirstChat, rememberFirstChat, useIsFirstChat } from "../src/first-chat.js";
import { setLocale } from "../src/i18n.js";

let root: Root, container: HTMLElement;
const saved = new Map<string, string>();
beforeEach(() => {
  const dom = parseHTML("<html><body><div id='root'></div></body></html>");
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

const actions = () => ({ openVoice: vi.fn(), askBot: vi.fn(), openMore: vi.fn(), dismiss: vi.fn() });
const press = (label: string) => act(async () => { [...container.querySelectorAll("button")].find(button => button.textContent!.includes(label))!.click(); });

it("sends each card to its existing setup entry", async () => {
  const run = actions();
  await act(async () => root.render(<FirstChatSetup windows={false} {...run}/>));
  await press("前往部署"); expect(run.openVoice).toHaveBeenCalledOnce(); expect(run.askBot).not.toHaveBeenCalled();
  await press("配置搜索"); expect(run.askBot.mock.calls).toEqual([["search"]]);
  await press("更多能力"); expect(run.openMore).toHaveBeenCalledOnce();
  await press("收起"); expect(run.dismiss).toHaveBeenCalledOnce();
  // Plain title and outline icons only: four line icons plus the dismiss mark, no sparkles.
  expect([...container.querySelectorAll("svg")].map(icon => icon.getAttribute("class"))).toEqual([
    expect.stringContaining("lucide-x"), expect.stringContaining("lucide-audio-lines"), expect.stringContaining("lucide-arrow-right"),
    expect.stringContaining("lucide-globe"), expect.stringContaining("lucide-arrow-right")]);
  expect(container.querySelector("h3")!.children).toHaveLength(0);
});

it("asks the Bot for voice help on Windows instead of opening the unsupported installer", async () => {
  const run = actions();
  await act(async () => root.render(<FirstChatSetup windows {...run}/>));
  expect(container.textContent).not.toContain("前往部署");
  expect(container.textContent).toContain("Windows 暂不支持一键安装此服务");
  await press("让 Bot 协助配置"); expect(run.askBot.mock.calls).toEqual([["asr"]]); expect(run.openVoice).not.toHaveBeenCalled();
});

it("matches exactly one chat on one host until it is forgotten", async () => {
  const shown: string[] = [];
  const Probe = ({ host, chat }: { host?: string; chat?: string }) => { if (useIsFirstChat(host, chat)) shown.push(`${host}/${chat}`); return null; };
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
