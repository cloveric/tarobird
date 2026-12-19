import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { HubConnection } from "../src/connection.js";
import { CliSetupPage } from "../src/CliSetupPage.js";
import { CLI_SETUP, detectClis, signInCommand } from "../src/cli-setup.js";
import { hostEngineSchema, type EngineSettingsState } from "../../src/client-protocol/engine-settings.js";

const mocks = vi.hoisted(() => ({ copy: vi.fn(async () => undefined), open: vi.fn(async () => undefined), reveal: vi.fn() }));
vi.mock("../src/clipboard-write.js", () => ({ writeClipboardText: mocks.copy }));
vi.mock("../src/desktop-bridge.js", async load => ({ ...await load<object>(), openDesktopUrl: mocks.open }));
vi.mock("../src/CustomAgentsSettings.js", () => ({ CustomAgentRegistrationDialog: () => null, CustomAgentsSettings: () => null }));
vi.mock("../src/EngineSettings.js", () => ({ EngineSettings: () => null }));

const settings = (available: string[] = []): EngineSettingsState => ({
  revision: "1", platform: "darwin", searchPaths: [], receipt: null,
  engines: hostEngineSchema.options.map(id => ({ id, override: null, source: "auto" as const, command: id, executable: null, available: available.includes(id) })),
});
const agent = (available: boolean) => ({ id: "mine", name: "Mine", protocol: "acp-stdio", executable: "/mine", args: [], available, resolvedExecutable: null, verifiedAt: null, capabilities: null });
let root: Root, container: HTMLElement;
beforeEach(() => {
  const dom = parseHTML("<html><body><div id='root'></div></body></html>");
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", dom.window); vi.stubGlobal("document", dom.document); vi.stubGlobal("HTMLElement", dom.HTMLElement);
  vi.stubGlobal("matchMedia", () => ({ matches: false })); dom.HTMLElement.prototype.scrollIntoView = mocks.reveal;
  container = dom.document.getElementById("root") as unknown as HTMLElement; root = createRoot(container);
  mocks.copy.mockClear(); mocks.open.mockClear(); mocks.reveal.mockClear();
});
afterEach(async () => { await act(async () => root.unmount()); vi.unstubAllGlobals(); });

function host({ clis = [] as string[], agents = [] as ReturnType<typeof agent>[], platform = "darwin" } = {}) {
  const answer = { clis, agents, fail: false };
  const http = vi.fn(async (path: string, _init?: RequestInit) => {
    if (answer.fail) throw new Error("offline");
    return path.startsWith("/api/settings/custom-agents") ? { revision: "1", receipt: null, agents: answer.agents } : settings(answer.clis);
  });
  const state = { status: "online", hostPlatform: platform, customAgentsAvailable: true, engineSettingsAvailable: true };
  return { answer, http, connection: { state, http, subscribe: () => () => undefined } as unknown as HubConnection };
}
const button = (text: string) => [...container.querySelectorAll("button")].find(node => node.textContent?.includes(text))!;
const press = (node: Element) => act(async () => { node.dispatchEvent(new window.Event("click", { bubbles: true })); });
async function show(options?: Parameters<typeof host>[0]) {
  const fixture = host(options), next = vi.fn(), skip = vi.fn();
  await act(async () => root.render(<CliSetupPage connection={fixture.connection} rows={settings(options?.clis).engines} next={next} skip={skip}/>));
  return { ...fixture, next, skip };
}

it("covers every engine a host can detect, and repeats no command its vendor does not have", () => {
  expect(Object.keys(CLI_SETUP).sort()).toEqual([...hostEngineSchema.options].sort());
  expect(Object.entries(CLI_SETUP).filter(([, item]) => !item.install.win32).map(([id]) => id)).toEqual(["opencode"]);
  for (const item of Object.values(CLI_SETUP)) expect(item.docs).toMatch(/^https:\/\//);
  expect(CLI_SETUP.pi.install?.unix).toContain("--ignore-scripts");
});

it("starts the sign-in with the installed file when the installer leaves it off PATH", () => {
  // Seen on a Mac without any CLI: a new terminal finds neither of these by name.
  for (const id of ["claude", "antigravity", "omp"] as const) {
    expect(CLI_SETUP[id].run.unix).toBe(`~/.local/bin/${CLI_SETUP[id].command}`);
    expect(CLI_SETUP[id].run.win32).toMatch(new RegExp(`^& "\\$env:[A-Z]+\\\\.*\\\\${CLI_SETUP[id].command}\\.exe"$`));
  }
  // Its Windows installer runs in a child shell, so this window keeps the old PATH.
  expect(CLI_SETUP.codex.run.win32).toBe('& "$env:LOCALAPPDATA\\Programs\\OpenAI\\Codex\\bin\\codex.exe"');
  // PowerShell's default policy on Windows blocks the npm.ps1, pi.ps1 and dsh.ps1 shims.
  for (const id of ["deepseek", "pi"] as const) {
    expect(CLI_SETUP[id].install.win32).toBe(CLI_SETUP[id].install.unix.replace(/^npm /, "npm.cmd "));
    expect(CLI_SETUP[id].run.win32).toBe(CLI_SETUP[id].run.unix.replace(/^\w+/, "$&.cmd"));
  }
  for (const item of Object.values(CLI_SETUP)) for (const run of [item.run.unix, item.run.win32]) expect(run).toContain(item.command);
});

it("counts a working custom ACP agent as a usable CLI", async () => {
  const read = (options: Parameters<typeof host>[0]) => detectClis(host(options).connection, false, new AbortController().signal).then(result => result.usable);
  expect(await read({ clis: ["pi"] })).toBe(true);
  expect(await read({ agents: [agent(true)] })).toBe(true);
  expect(await read({ agents: [agent(false)] })).toBe(false);
  expect(await read({})).toBe(false);
});

it("starts on the host's system and shows the chosen engine's own command", async () => {
  await show({ platform: "win32" });
  expect(container.querySelector(".cli-setup-platforms [aria-pressed=true]")?.textContent).toBe("Windows");
  expect(container.querySelectorAll(".cli-setup-grid > button")).toHaveLength(8);
  expect(mocks.reveal).not.toHaveBeenCalled();
  const step = (index: number) => container.querySelectorAll(".cli-setup-detail li")[index]!;
  const code = (index: number) => step(index).querySelector("code")?.textContent;
  expect(code(0)).toBe("irm https://claude.ai/install.ps1 | iex");
  expect(step(0).querySelector("h3")?.textContent).toBe("在 PowerShell 里安装");
  await press(button("macOS"));
  await press(container.querySelector("[data-engine=kimi]")!);
  await press(step(0).querySelector("button")!);
  expect(mocks.copy).toHaveBeenCalledWith("curl -fsSL https://code.kimi.com/kimi-code/install.sh | bash");
  expect(step(0).querySelector("button")?.getAttribute("aria-label")).toBe("已复制");
  expect(step(1).querySelector("h3")?.textContent).toBe("运行并按提示登录");
  await press(step(1).querySelector("button")!);
  expect(mocks.copy).toHaveBeenLastCalledWith("~/.kimi-code/bin/kimi login");
  expect(step(1).querySelector("button")?.getAttribute("aria-label")).toBe("已复制");
  expect(step(0).querySelector("button")?.getAttribute("aria-label")).toBe("复制安装命令");
  await press(container.querySelector("[data-engine=pi]")!);
  expect(step(1).textContent).toBe("运行后输入 /login 登录pi");
  await press(container.querySelector("[data-engine=opencode]")!);
  expect(code(0)).toBe("curl -fsSL https://opencode.ai/v2/install | bash");
  await press(button("Windows"));
  // No command: the first step opens the vendor's page, and no second link repeats it.
  expect(code(0)).toBeUndefined();
  expect(step(0).textContent).toBe("从官网下载安装打开官网文档");
  expect([...container.querySelectorAll("button")].filter(node => node.textContent === "打开官网文档")).toHaveLength(1);
  await press(button("打开官网文档"));
  expect(mocks.open).toHaveBeenCalledWith("https://opencode.ai/docs/");
});

it("checks again with a fresh detection and continues only when something was found", async () => {
  const page = await show();
  await press(button("装好了，重新检测"));
  expect(page.http.mock.calls[0]![0]).toContain("refresh=1");
  expect(container.querySelector("[role=status]")?.textContent).toContain("还没有检测到可用的 CLI");
  page.answer.fail = true;
  await press(button("装好了，重新检测"));
  expect(container.querySelector("[role=status]")?.textContent).toContain("这次检测没有完成");
  Object.assign(page.answer, { fail: false, clis: ["kimi"] });
  await press(button("装好了，重新检测"));
  // The answer is shown first; only the button goes on.
  expect(container.querySelector("h1")?.textContent).toBe("已检测到可用的 AI 命令行工具（CLI）");
  expect(container.querySelector("[aria-pressed=true]")?.textContent).toBe("Kimi已检测到");
  expect(page.next).not.toHaveBeenCalled();
  await press(button("下一步：创建 Bot"));
  expect(page.next).toHaveBeenCalledTimes(1);
  await press(button("先跳过"));
  expect(page.skip).toHaveBeenCalledTimes(1);
});

it("names the CLIs that were found first and keeps the steps for the others", async () => {
  await show({ clis: ["claude", "pi"] });
  const names = [...container.querySelectorAll(".cli-setup-grid > button")].map(node => node.textContent);
  expect(names.slice(0, 3)).toEqual(["Claude Code已检测到", "Pi已检测到", "CodexOpenAI"]);
  expect(button("装好了，重新检测")).toBeUndefined();
  const detail = () => container.querySelector(".cli-setup-detail")!;
  expect(detail().textContent).toContain("已安装在这台电脑上。");
  expect(detail().querySelectorAll("li, .cli-setup-platforms")).toHaveLength(0);
  await press(container.querySelector("[data-engine=pi]")!);
  expect(detail().querySelector("h3")?.textContent).toBe("还没登录的话，运行后输入 /login 登录");
  await press(container.querySelector("[data-engine=codex]")!);
  expect(detail().querySelectorAll("li")).toHaveLength(2);
});

it("goes straight on when only a custom ACP agent was added", async () => {
  const page = await show();
  page.answer.agents = [agent(true)];
  await press(button("装好了，重新检测"));
  expect(page.next).toHaveBeenCalledTimes(1);
});

it("starts the sign-in of a found CLI with the file that was found", () => {
  expect(signInCommand("claude", "/opt/homebrew/bin/claude", false)).toBe("/opt/homebrew/bin/claude");
  expect(signInCommand("kimi", "/opt/a b/it's/kimi", false)).toBe("'/opt/a b/it'\\''s/kimi' login");
  expect(signInCommand("opencode", "C:\\Tools\\O'Neil\\opencode.exe", true)).toBe("& 'C:\\Tools\\O''Neil\\opencode.exe' auth login");
  expect(signInCommand("codex", null, true)).toBe(CLI_SETUP.codex.run.win32);
});
