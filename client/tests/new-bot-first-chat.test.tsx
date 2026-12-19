import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { BotCatalog } from "../../src/client-protocol/bots.js";
import type { Conversation } from "../../src/client-protocol/index.js";
import { permissionOptions } from "../../src/state/permission-options.js";
import type { Bot, HubConnection } from "../src/connection.js";
import { WorkspaceNewBot } from "../src/HostCreation.js";
import { setLocale } from "../src/i18n.js";

const saved = new Map<string, string>();
const firstChat = () => saved.get("tarobird:first-chat:v1");

vi.mock("../src/CreationDialog.js", () => ({
  CreationDialog: ({ title, subtitle, children, className }: { title: string; subtitle?: string; children: React.ReactNode; className?: string }) => <div className={className} title={title} data-subtitle={subtitle}>{children}</div>,
}));

vi.mock("../src/EngineSettings.js", async load => ({ ...await load<object>(), EngineSettings: () => null }));
// The created page offers it; this file covers creation, not the installer's polling.
vi.mock("../src/LocalAsrSetup.js", () => ({ LocalAsrSetup: () => null }));

const bot = { id: "bot_1", name: "研究助手", online: 1, engine: "codex", model: "", effort: "" } as unknown as Bot;
const conversation = { id: "conversation_1" } as Conversation;
const catalog: BotCatalog = {
  engines: [{ id: "codex", available: true, defaultModel: "", defaultEffort: "", models: [{ id: "", efforts: [""] }] }],
};
let root: Root, container: HTMLElement;

beforeEach(() => {
  const dom = parseHTML("<html><body><div id='root'></div></body></html>");
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", dom.window);
  vi.stubGlobal("document", dom.document);
  vi.stubGlobal("HTMLElement", dom.HTMLElement);
  saved.clear();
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

function host(initial: Partial<HubConnection["state"]> = {}) {
  const listeners = new Set<() => void>();
  let state = { status: "online", bots: [], user: { id: "owner", role: "owner" }, ...initial } as HubConnection["state"];
  const createBot = vi.fn(async () => bot);
  const createConversation = vi.fn(async () => conversation);
  const connection = {
    get state() { return state; }, createBot, createConversation, isClosed: false, isReadOnly: false, identity: { hubPublicKey: "host" },
    http: vi.fn(async () => catalog),
    subscribe: (listener: () => void) => { listeners.add(listener); return () => listeners.delete(listener); },
  } as unknown as HubConnection;
  const change = (next: Partial<HubConnection["state"]>) => act(async () => {
    state = { ...state, ...next };
    for (const listener of listeners) listener();
  });
  return { connection, createBot, createConversation, change };
}
const render = async (connection: HubConnection, props: { localHost?: boolean; soleHost?: boolean } = {}) => {
  const opened = vi.fn();
  const view = (next = props) => act(async () => root.render(<WorkspaceNewBot connection={connection} localHost soleHost
    {...next} close={() => {}} setup={() => {}} opened={opened}/>));
  await view();
  return { opened, view };
};
const buttons = () => [...container.querySelectorAll(".new-bot-footer button")].map(button => button.textContent!.trim());
const firstRunButtons = ["切换到完整设置（工作区 / 幕僚长 / 高级）", "创建并开始对话"];
const button = (text: string) => [...container.querySelectorAll("button")].find(item => item.textContent!.trim() === text)!;
const fill = async (name: string) => {
  const input = container.querySelector("input[required]") as HTMLInputElement;
  const key = Object.keys(input).find(item => item.startsWith("__reactProps$"))!;
  await act(async () => (input as unknown as Record<string, { onChange: (event: unknown) => void }>)[key]!.onChange({ target: { value: name } }));
};
/** Submit as the browser does: implicit submission uses the form's first submit button. */
const submit = async () => {
  const event = new window.Event("submit", { bubbles: true, cancelable: true });
  Object.defineProperty(event, "submitter", { value: container.querySelector("form button[type=submit]") });
  await act(async () => { container.querySelector("form")!.dispatchEvent(event); });
};

it("creates the first local Bot and opens its chat in one step", async () => {
  const { connection, createBot, createConversation, change } = host();
  createConversation.mockImplementation(async () => { await Promise.resolve(); return conversation; });
  const { opened } = await render(connection);
  expect(buttons()).toEqual(firstRunButtons);
  await fill("研究助手");
  createBot.mockImplementation(async () => { await change({ bots: [bot] }); return bot; });
  expect(firstChat()).toBeUndefined();
  opened.mockImplementation(() => expect(firstChat()).toBe(JSON.stringify({ hostKey: "host", conversationId: "conversation_1" })));
  await submit();
  expect(createBot).toHaveBeenCalledOnce();
  expect(createConversation).toHaveBeenCalledWith(expect.objectContaining({ botIds: ["bot_1"], clientActionId: "first_bot_1", titleFromFirstPrompt: true }));
  expect(opened).toHaveBeenCalledWith(conversation);
});

it("falls back to the created page and retries only the chat", async () => {
  const { connection, createBot, createConversation } = host();
  createConversation.mockRejectedValueOnce(new Error("socket_closed"));
  const { opened } = await render(connection);
  await fill("研究助手");
  await submit();
  expect(opened).not.toHaveBeenCalled();
  expect(firstChat()).toBeUndefined();
  expect(container.querySelector(".bot-created h3")?.textContent).toBe("研究助手 已创建");
  expect(container.querySelector(".bot-created [role=alert]")?.textContent).toContain("重试会继续同一次创建");
  await act(async () => { button("重试打开对话").click(); });
  expect(opened).toHaveBeenCalledWith(conversation);
  expect(createBot).toHaveBeenCalledOnce();
  expect(createConversation.mock.calls.map(call => (call as unknown as [{ clientActionId: string }])[0].clientActionId)).toEqual(["first_bot_1", "first_bot_1"]);
  expect(firstChat()).toContain("conversation_1");
});

it("keeps Create Bot as the default for later Bots and offers the chat beside it", async () => {
  const { connection, createBot, createConversation } = host({ bots: [{ ...bot, id: "bot_0" }] });
  const { opened } = await render(connection);
  expect(buttons()).toEqual(["创建并对话", "创建 Bot"]);
  expect(container.querySelector("form button[type=submit]")?.textContent).toContain("创建 Bot");
  await fill("代码助手");
  await submit();
  expect(createBot).toHaveBeenCalledOnce();
  expect(createConversation).not.toHaveBeenCalled();
  expect(container.querySelector(".bot-created")).toBeTruthy();
  await act(async () => { button("开始对话").click(); });
  expect(opened).toHaveBeenCalledWith(conversation);
});

it("opens the chat for a later Bot only from its own button", async () => {
  const { connection, createBot, createConversation } = host({ bots: [{ ...bot, id: "bot_0" }] });
  const { opened } = await render(connection);
  await fill("代码助手");
  Object.assign(container.querySelector("form")!, { reportValidity: () => true });
  Object.defineProperty(button("创建并对话"), "form", { value: container.querySelector("form") });
  await act(async () => { button("创建并对话").click(); });
  expect(createBot).toHaveBeenCalledOnce();
  expect(createConversation).toHaveBeenCalledOnce();
  expect(opened).toHaveBeenCalledWith(conversation);
  expect(firstChat()).toBeUndefined();
});

it.each([
  ["a deleted Bot", { deletedBots: [{ ...bot, id: "bot_0" }] }, {}],
  ["another host on this device", {}, { soleHost: false }],
  ["a remote host", {}, { localHost: false }],
] as const)("does not treat %s as a first run", async (_name, state, props) => {
  await render(host(state as Partial<HubConnection["state"]>).connection, props);
  expect(buttons()).toEqual(["创建并对话", "创建 Bot"]);
});

it("decides once the host is online and keeps the answer", async () => {
  // A reconnecting host has no directory yet; its Bots arrive with the status.
  const existing = host({ status: "connecting" });
  await render(existing.connection);
  expect(buttons()).toEqual(["创建并对话", "创建 Bot"]);
  await existing.change({ status: "online", bots: [{ ...bot, id: "bot_0" }] });
  expect(buttons()).toEqual(["创建并对话", "创建 Bot"]);

  await act(async () => root.render(null));
  const fresh = host({ status: "connecting" });
  const { view } = await render(fresh.connection);
  await fresh.change({ status: "online" });
  expect(buttons()).toEqual(firstRunButtons);
  await fresh.change({ status: "connecting" });
  await fresh.change({ status: "online", bots: [bot] });
  await view({ soleHost: false });
  expect(buttons()).toEqual(firstRunButtons);
});

const permissions = { defaultChoice: "bypass", choices: permissionOptions("codex") } as const;
const sections = () => ({
  title: container.querySelector("[title]")!.getAttribute("title"),
  permission: (container.querySelector(".permission-select select") as HTMLSelectElement | null)?.value,
  superagent: !!container.querySelector(".new-bot-role"), workspace: !!container.querySelector(".new-bot-directory"),
  advanced: !!container.querySelector(".bot-fields > details"), paths: !!container.querySelector(".new-bot-engine-settings"),
});
const withEverything = { dispatchAvailable: true, engineSettingsAvailable: true } as Partial<HubConnection["state"]>;

it("starts the first Bot from a short card and switches to the full form once", async () => {
  catalog.engines[0]!.permissions = permissions as never;
  const { connection, createBot } = host(withEverything);
  await render(connection);
  expect(sections()).toEqual({ title: "创建你的第一个 Bot", permission: "bypass", superagent: false, workspace: false, advanced: false, paths: false });
  expect(container.querySelector(".new-bot-model")).toBeTruthy();
  await fill("研究助手");
  const name = container.querySelector("input[required]") as HTMLInputElement;
  // The engine was found, so the card does not ask to install it.
  const notes = () => [...container.querySelectorAll(".new-bot-cli, .permission-select > p")].map(item => item.textContent);
  expect(notes()).toEqual(["已检测到 Codex。第一次对话前，请先在终端里登录。", "跳过工具权限确认，并允许工作区以外的访问。想更严格可在上面改。"]);
  await act(async () => { button("切换到完整设置（工作区 / 幕僚长 / 高级）").click(); });
  expect(sections()).toEqual({ title: "新建 Bot", permission: "bypass", superagent: true, workspace: true, advanced: true, paths: true });
  expect(notes()).toEqual([expect.stringContaining("安装此引擎的 CLI"), "跳过工具权限确认，并允许工作区以外的访问。", expect.stringMatching(/^默认：/)]);
  // The same form grew around the draft; there is no switch back.
  expect(container.querySelector("input[required]")).toBe(name);
  expect(name.value).toBe("研究助手");
  expect(container.querySelector(".first-bot-full")).toBeNull();
  expect(buttons()).toEqual(["创建并开始对话"]);
  await submit();
  expect(createBot).toHaveBeenCalledWith(expect.objectContaining({ name: "研究助手", permission: "bypass", workspace: "" }));
  delete catalog.engines[0]!.permissions;
});

it("locks the switch while a creation is uncertain", async () => {
  const { connection, createBot } = host(withEverything);
  createBot.mockRejectedValueOnce(new Error("socket_closed"));
  await render(connection);
  await fill("研究助手");
  const full = () => container.querySelector(".first-bot-full") as HTMLButtonElement;
  expect(full().disabled).toBe(false);
  await submit();
  expect(full().disabled).toBe(true);
  expect(container.querySelector(".new-bot-submit")?.textContent).toContain("重试创建");
});

it("gives later Bots the full form at once", async () => {
  await render(host({ ...withEverything, bots: [{ ...bot, id: "bot_0" }] }).connection);
  expect(sections()).toMatchObject({ title: "新建 Bot", superagent: true, workspace: true, advanced: true, paths: true });
  expect(container.querySelector(".first-bot-full")).toBeNull();
});
