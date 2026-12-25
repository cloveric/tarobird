import { act, createElement } from "react";
import { parseHTML } from "linkedom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

// React evaluates canUseDOM and isInputEventSupported once at module load time.
// Provide a minimal document with `oninput` before importing react-dom/client so
// controlled <input> onChange events fire under linkedom just as in real browsers.
vi.hoisted(() => {
  if (typeof globalThis.document === "undefined") {
    const doc = { createElement: () => ({ style: {} }), oninput: null };
    (globalThis as Record<string, unknown>).document = doc;
    (globalThis as Record<string, unknown>).window = { document: doc };
  }
});

import { createRoot, type Root } from "react-dom/client";
import type { BotDashboard, DashboardUsageBucket } from "../../src/client-protocol/dashboard.js";
import type { Bot, HubConnection } from "../src/connection.js";
import { setLocale } from "../src/i18n.js";
import { USAGE_PROJECT_GROUPS_STORAGE_KEY, usageBotKey } from "../src/usage-overview.js";
import { UsageOverviewWorkspace, type UsageOverviewHostSource } from "../src/UsageOverviewWorkspace.js";

let root: Root;
let container: HTMLElement;
let storageMap: Map<string, string>;

function bucket(overrides: Partial<DashboardUsageBucket> = {}): DashboardUsageBucket {
  return {
    totalInputTokens: 0,
    totalOutputTokens: 0,
    totalCachedTokens: 0,
    totalCostUsd: 0,
    requestCount: 0,
    unmeteredRequestCount: 0,
    lastUpdatedAt: "2026-12-10T10:00:00.000Z",
    ...overrides,
  };
}

function makeDashboard(
  usage: BotDashboard["usage"],
  options: { engine?: string | null; model?: string | null; warnings?: string[] } = {},
): BotDashboard {
  return {
    generatedAt: "2026-12-10T12:00:00.000Z",
    live: null,
    config: {
      engine: options.engine ?? "claude",
      model: options.model ?? "sonnet",
      effort: "high",
      approvalMode: null,
      budgetUsd: null,
    },
    sessions: 1,
    usage,
    cron: [],
    crew: null,
    warnings: options.warnings ?? [],
  };
}

function makeBot(overrides: Partial<Bot> & { id: string; name: string }): Bot {
  return {
    engine: "claude",
    model: "sonnet",
    effort: "high",
    online: 1,
    ...overrides,
  };
}

function makeMockConnection(
  initial: {
    status: "online" | "offline" | "connecting";
    bots: Bot[];
    role?: "owner" | "member";
    dashboards: Record<string, BotDashboard | (() => Promise<BotDashboard>)>;
  },
) {
  const listeners = new Set<() => void>();
  const conn = {
    state: {
      status: initial.status,
      bots: initial.bots,
      user: { id: "owner", name: "Owner", role: initial.role ?? "owner" },
      cacheRevision: 0,
      outbox: 0,
      avatars: [],
    },
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    http: vi.fn(async (url: string) => {
      const match = url.match(/^\/api\/bots\/([^/]+)\/dashboard$/);
      if (!match) throw new Error(`unexpected_url:${url}`);
      const botId = decodeURIComponent(match[1]!);
      const entry = initial.dashboards[botId];
      if (!entry) throw new Error(`missing_dashboard:${botId}`);
      return typeof entry === "function" ? await entry() : entry;
    }),
  };
  return {
    connection: conn as unknown as HubConnection,
    emit(next: Partial<{ status: "online" | "offline" | "connecting"; bots: Bot[] }>) {
      conn.state = { ...conn.state, ...next };
      for (const listener of listeners) listener();
    },
  };
}

function setInputValue(input: HTMLInputElement, value: string) {
  const proto = Object.getPrototypeOf(input) as object;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
  if (setter) setter.call(input, value);
  else input.value = value;
  input.dispatchEvent(new window.Event("input", { bubbles: true }));
  input.dispatchEvent(new window.Event("change", { bubbles: true }));
}

function submitForm(form: HTMLFormElement) {
  form.dispatchEvent(new window.Event("submit", { bubbles: true, cancelable: true }));
}

async function flushMicrotasks() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

beforeEach(() => {
  const dom = parseHTML("<html><body><div id='root'></div></body></html>");
  storageMap = new Map();
  const mockStorage = {
    getItem: (key: string) => storageMap.get(key) ?? null,
    setItem: (key: string, value: string) => {
      storageMap.set(key, value);
    },
    removeItem: (key: string) => {
      storageMap.delete(key);
    },
    clear: () => {
      storageMap.clear();
    },
  };
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("window", dom.window);
  vi.stubGlobal("document", dom.document);
  vi.stubGlobal("Node", dom.Node);
  vi.stubGlobal("HTMLElement", dom.HTMLElement);
  vi.stubGlobal("HTMLInputElement", dom.HTMLInputElement);
  vi.stubGlobal("Event", dom.Event);
  vi.stubGlobal("localStorage", mockStorage);
  setLocale("zh");
  container = document.getElementById("root")!;
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});

const query = <T extends Element = HTMLElement>(selector: string) => container.querySelector(selector) as unknown as T;
const text = (selector: string) => query(selector)?.textContent ?? "";
const figure = (id: string) => text(`[data-usage-figure="${id}"]`);
const row = (hostId: string, botId: string) => query(`[data-usage-row='${usageBotKey(hostId, botId)}']`);
const click = (element: Element | null | undefined) => act(async () => (element as HTMLElement).click());
const button = (name: string, scope = "button") => [...container.querySelectorAll<HTMLButtonElement>(scope)].find((item) => (item.getAttribute("aria-label") ?? item.textContent) === name);
const group = (name: string) => [...container.querySelectorAll<HTMLButtonElement>(".usage-group")].find((item) => item.textContent?.includes(name));
const bot = (name: string) => query<HTMLInputElement>(`input[aria-label="计入汇总：${name}"]`);
const openPicker = () => click(query(".usage-picker-button"));
async function saveGroup(name: string) {
  await click(query(".usage-group-new"));
  const input = query<HTMLInputElement>('input[aria-label="新项目组名称"]');
  await act(async () => setInputValue(input, name));
  await act(async () => submitForm(input.closest("form") as HTMLFormElement));
}
async function render(hosts: UsageOverviewHostSource[], close = vi.fn(), now: Date | undefined = new Date("2026-12-10T12:00:00.000Z")) {
  await act(async () => root.render(createElement(UsageOverviewWorkspace, { hosts, close, now })));
  await flushMicrotasks();
  return close;
}
const ledger = (total: DashboardUsageBucket, monthly: Record<string, DashboardUsageBucket>, daily: Record<string, DashboardUsageBucket> = {}) =>
  makeDashboard({ source: "current", total, daily, monthly });

describe("UsageOverviewWorkspace", () => {
  it.each([false, true])("distinguishes missing owner access from offline hosts (mobile %s)", async mobile => {
    vi.stubGlobal("matchMedia", () => ({ matches: mobile, addEventListener() {}, removeEventListener() {} }));
    const member = makeMockConnection({ status: "online", role: "member", bots: [makeBot({ id: "memberbot", name: "Test" })], dashboards: {} });
    await render([{ id: "member", name: "Member", connection: member.connection, bots: [] }]);
    expect(member.connection.http).not.toHaveBeenCalled();
    expect(text(".usage-notices")).toBe("Member 需要管理员权限，没有计入合计");
    expect(row("member", "memberbot").textContent).toContain("暂未获取（需要管理员权限，未计为 0）");
    expect(container.textContent).not.toContain("离线");
    expect(figure("tokens")).toContain("暂未获取");
  });

  it("refreshes once at UTC month rollover, including after a long month", async () => {
    vi.useFakeTimers();
    try {
      vi.setSystemTime(new Date("2026-12-01T00:00:00Z"));
      const alpha = makeBot({ id: "alpha", name: "Test" });
      const dec = bucket({ totalInputTokens: 1200, totalOutputTokens: 1, totalCostUsd: 0.01, requestCount: 1 });
      const host = makeMockConnection({ status: "online", bots: [alpha], dashboards: { alpha: ledger(dec, { "2026-12": dec, "2027-01": { ...dec, totalInputTokens: 3500 } }) } });
      const hosts = [{ id: "a", name: "A", connection: host.connection, bots: [alpha] }];
      await act(async () => root.render(createElement(UsageOverviewWorkspace, { hosts, close: vi.fn() })));
      await act(async () => vi.advanceTimersByTimeAsync(31 * 86_400_000 - 1));
      expect(host.connection.http).toHaveBeenCalledTimes(1);
      expect(text(".usage-month")).toBe("2026年12月");
      expect(figure("tokens")).toContain("1,201");
      await act(async () => vi.advanceTimersByTimeAsync(1));
      expect(text(".usage-month")).toBe("2027年1月");
      expect(figure("tokens")).toContain("3,501");
      expect(host.connection.http).toHaveBeenCalledTimes(2);
    } finally { vi.useRealTimers(); }
  });

  it("sums hosts for months, dates and all time, follows the chosen Bots and keeps saved groups", async () => {
    const alpha = makeBot({ id: "alpha", name: "前端助手" }), beta = makeBot({ id: "beta", name: "代码助手", engine: "codex", model: "gpt-5" }), gamma = makeBot({ id: "gamma", name: "后端助手", model: "opus" });
    const aDec = bucket({ totalInputTokens: 10000, totalOutputTokens: 2000, totalCachedTokens: 3000, totalCostUsd: 0.25, requestCount: 4, unmeteredRequestCount: 1 });
    const aNov = bucket({ totalInputTokens: 4000, totalOutputTokens: 1000, totalCachedTokens: 500, totalCostUsd: 0.1, requestCount: 2 });
    const aDay5 = bucket({ totalInputTokens: 6000, totalOutputTokens: 1200, totalCachedTokens: 1800, totalCostUsd: 0.15, requestCount: 2 });
    const aAll = bucket({ totalInputTokens: 14000, totalOutputTokens: 3000, totalCachedTokens: 3500, totalCostUsd: 0.35, requestCount: 6, unmeteredRequestCount: 1 });
    // Tokens without any amount: never $0.
    const bDec = bucket({ totalInputTokens: 5000, totalOutputTokens: 1500, totalCachedTokens: 500, requestCount: 3 });
    const cDec = bucket({ totalInputTokens: 8000, totalOutputTokens: 2000, totalCachedTokens: 1000, totalCostUsd: 0.2, requestCount: 5 });
    const cNov = bucket({ totalInputTokens: 2000, totalOutputTokens: 500, totalCostUsd: 0.05, requestCount: 1 });
    const cAll = bucket({ totalInputTokens: 10000, totalOutputTokens: 2500, totalCachedTokens: 1000, totalCostUsd: 0.25, requestCount: 6 });
    const a = makeMockConnection({ status: "online", bots: [alpha, beta], dashboards: {
      alpha: ledger(aAll, { "2026-12": aDec, "2026-11": aNov }, { "2026-12-05": aDay5 }), beta: ledger(bDec, { "2026-12": bDec }, { "2026-12-09": bDec }) } });
    const b = makeMockConnection({ status: "online", bots: [gamma], dashboards: { gamma: ledger(cAll, { "2026-12": cDec, "2026-11": cNov }, { "2026-12-05": cDec }) } });
    await render([
      { id: "host-a", name: "macmini", connection: a.connection, bots: [alpha, beta] },
      { id: "host-b", name: "workstation", connection: b.connection, bots: [gamma] },
    ]);

    expect(figure("tokens")).toBe("Tokens33,000输入 23,000 · 输出 5,500");
    expect(figure("amount")).toBe("参考金额$0.45引擎上报");
    expect(figure("cache")).toContain("16.4%");
    expect(figure("cache")).toContain("缓存 4,500");
    // 12 turns with usage and one without: an average over 12 next to 13 would look like a wrong sum.
    expect(figure("turns")).toBe("轮次131 次没有上报用量");
    expect(text(".usage-footnotes")).toContain("1 次没有计入金额");
    expect(query(".usage-notices")).toBeNull();
    // Largest first; the row says where a number is missing.
    expect([...container.querySelectorAll("[data-usage-row] .bot-name-label")].map((item) => item.textContent)).toEqual(["前端助手", "后端助手", "代码助手"]);
    expect(row("host-a", "beta").textContent).toContain("未上报");
    expect(row("host-a", "beta").textContent).not.toContain("$0");
    // One column per day of the month, and only the recorded days have a bar.
    expect(container.querySelectorAll(".usage-column")).toHaveLength(31);
    expect([...container.querySelectorAll(".usage-column")].filter((item) => item.children.length).map((item) => item.getAttribute("data-usage-day"))).toEqual(["2026-12-05", "2026-12-09"]);

    await openPicker();
    await click(bot("macmini · 前端助手"));
    await click(bot("macmini · 代码助手"));
    expect(figure("tokens")).toContain("11,000");
    expect(figure("amount")).toContain("$0.20");
    expect(figure("turns")).toBe("轮次5平均每轮 2,200");
    expect(container.querySelectorAll("[data-usage-row]")).toHaveLength(1);

    await saveGroup("后端专项");
    expect(storageMap.get(USAGE_PROJECT_GROUPS_STORAGE_KEY)).toContain("后端专项");
    expect(text(".usage-picker-button")).toBe("后端专项1");
    await click(group("全部 Bot"));
    expect(figure("tokens")).toContain("33,000");
    await click(group("后端专项"));
    expect(figure("tokens")).toContain("11,000");
    await click(button("重命名项目组：后端专项"));
    const rename = query<HTMLInputElement>('input[aria-label="项目组名称"]');
    await act(async () => setInputValue(rename, "核心后端"));
    await act(async () => submitForm(rename.closest("form") as HTMLFormElement));
    expect(storageMap.get(USAGE_PROJECT_GROUPS_STORAGE_KEY)).toContain("核心后端");
    await click(button("删除项目组：核心后端"));
    expect(storageMap.get(USAGE_PROJECT_GROUPS_STORAGE_KEY)).toBe("[]");
    await click(group("全部 Bot"));

    // The month before: 5,500 + 2,500 tokens. Nothing is older, and nothing is newer than this month.
    expect(button("下个月")!.disabled).toBe(true);
    await click(button("上个月"));
    expect(figure("tokens")).toContain("8,000");
    expect(figure("amount")).toContain("$0.15");
    expect(button("上个月")!.disabled).toBe(true);
    await click(button("下个月"));
    expect(figure("tokens")).toContain("33,000");

    await click(button("日期"));
    const start = query<HTMLInputElement>('input[aria-label="开始日期"]'), end = query<HTMLInputElement>('input[aria-label="结束日期"]');
    await act(async () => { setInputValue(start, "2026-12-05"); setInputValue(end, "2026-12-05"); });
    expect(figure("tokens")).toContain("20,000");
    expect(figure("amount")).toContain("$0.35");

    await click(button("全部"));
    expect(figure("tokens")).toContain("41,000");
    expect(figure("amount")).toContain("$0.60");
    // November has no days in these ledgers, so months are the honest columns.
    expect([...container.querySelectorAll(".usage-column")].map((item) => item.getAttribute("data-usage-day"))).toEqual(["2026-11", "2026-12"]);
  });

  it("opens one Bot from its row and steps back with Escape before it closes", async () => {
    const alpha = makeBot({ id: "alpha", name: "前端助手" });
    const day = bucket({ totalInputTokens: 1000, totalOutputTokens: 200, totalCachedTokens: 3000, totalCostUsd: 0.5, estimatedCostUsd: 0.25, estimateRatesDate: "2026-12-24", reportedCostRequestCount: 1, estimatedRequestCount: 1, unpricedRequestCount: 1, requestCount: 4, unmeteredRequestCount: 1 });
    const host = makeMockConnection({ status: "online", bots: [alpha], dashboards: { alpha: ledger(day, { "2026-12": day }, { "2026-12-05": day }) } });
    const close = await render([{ id: "a", name: "macmini", connection: host.connection, bots: [alpha] }]);
    expect(row("a", "alpha").textContent).toContain("≈ $0.75");

    await click(row("a", "alpha").querySelector("button"));
    expect(text("h1")).toBe("前端助手");
    expect(figure("tokens")).toBe("Tokens4,200占全部 100.0%");
    expect(figure("amount")).toBe("参考金额≈ $0.75引擎上报 $0.50 · 估算 $0.25");
    expect(text(".usage-kinds")).toContain("缓存3,00071.4%");
    expect(text(".usage-notes")).toContain("1 次没有上报用量");
    expect(text(".usage-notes")).toContain("1 次有 tokens，但没有可用的标价");
    expect(text(".usage-notes")).toContain("1 次是旧记录");
    expect(text(".usage-notes")).toContain("核对于 2026-12-24");
    expect([...container.querySelectorAll(".usage-days tbody tr")].map((item) => item.textContent)).toEqual(["12-0551,0002003,000≈ $0.75"]);

    const escape = () => act(async () => {
      const event = new window.Event("keydown", { bubbles: true, cancelable: true });
      Object.defineProperty(event, "key", { value: "Escape" });
      window.dispatchEvent(event);
    });
    await escape();
    expect(text("h1")).toBe("用量");
    expect(close).not.toHaveBeenCalled();
    await openPicker();
    await escape();
    expect(query(".usage-picker-panel")).toBeNull();
    await escape();
    expect(close).toHaveBeenCalledTimes(1);
  });

  it("shows offline Host and unreadable ledger as unavailable (never 0) and fills in on reconnect", async () => {
    const ok = makeBot({ id: "alpha", name: "在线助手" }), broken = makeBot({ id: "broken", name: "损坏账本助手" }), remote = makeBot({ id: "gamma", name: "远端助手", model: "opus" });
    const okBucket = bucket({ totalInputTokens: 2000, totalOutputTokens: 500, totalCachedTokens: 500, totalCostUsd: 0.08, requestCount: 2 });
    const remoteBucket = bucket({ totalInputTokens: 4000, totalOutputTokens: 1000, totalCostUsd: 0.12, requestCount: 3 });
    const a = makeMockConnection({ status: "online", bots: [ok, broken], dashboards: { alpha: ledger(okBucket, { "2026-12": okBucket }), broken: makeDashboard(null, { warnings: ["usage.json: unreadable"] }) } });
    const b = makeMockConnection({ status: "offline", bots: [remote], dashboards: { gamma: ledger(remoteBucket, { "2026-12": remoteBucket }) } });
    await render([
      { id: "host-a", name: "macmini", connection: a.connection, bots: [ok, broken] },
      { id: "host-b", name: "workstation", connection: b.connection, bots: [remote] },
    ]);
    expect(text(".usage-notices")).toBe("workstation 离线，没有计入合计损坏账本助手 暂未获取，没有计入合计");
    expect(row("host-a", "broken").textContent).toContain("暂未获取（账本不可读，未计为 0）");
    expect(row("host-b", "gamma").textContent).toContain("暂未获取（主机离线，未计为 0）");
    expect(row("host-b", "gamma").querySelector("button")).toBeNull();
    expect(figure("tokens")).toContain("3,000");
    expect(figure("amount")).toContain("$0.08");

    await act(async () => { b.emit({ status: "online" }); });
    await flushMicrotasks();
    expect(figure("tokens")).toContain("8,000");
    expect(figure("amount")).toContain("$0.20");
    expect(text(".usage-notices")).toBe("损坏账本助手 暂未获取，没有计入合计");
  });

  it("renders cleanly in English and Japanese locales", async () => {
    const alpha = makeBot({ id: "alpha", name: "Alpha" });
    const b = bucket({ totalInputTokens: 100, totalOutputTokens: 50, totalCostUsd: 0.01, requestCount: 1 });
    const host = makeMockConnection({ status: "online", bots: [alpha], dashboards: { alpha: ledger(b, { "2026-12": b }) } });
    setLocale("en");
    await render([{ id: "h1", name: "macmini", connection: host.connection, bots: [alpha] }]);
    for (const word of ["Usage", "December 2026", "Reference cost", "Reported by the engine", "Cached input", "Days follow UTC"]) expect(container.textContent).toContain(word);
    await act(async () => { setLocale("ja"); });
    for (const word of ["使用量", "2026年12月", "参考金額", "エンジン報告", "入力のキャッシュ率", "日付は UTC 基準です"]) expect(container.textContent).toContain(word);
  });

  it("keeps offline, loading, invalid and empty states apart", async () => {
    const alpha = makeBot({ id: "alpha", name: "在线助手" }), gamma = makeBot({ id: "gamma", name: "离线助手", model: "opus" });
    const dec = bucket({ totalInputTokens: 4000, totalOutputTokens: 1000, totalCostUsd: 0.25, requestCount: 2 });
    const a = makeMockConnection({ status: "online", bots: [alpha], dashboards: { alpha: ledger(dec, { "2026-12": dec }) } });
    const b = makeMockConnection({ status: "offline", bots: [], dashboards: {} });
    const values = () => [...container.querySelectorAll(".usage-figures strong")].map((item) => item.textContent);

    // An offline Host without a known Bot list still shows up as missing.
    await render([{ id: "host-a", name: "macmini", connection: a.connection, bots: [alpha] }, { id: "host-b", name: "workstation", connection: b.connection, bots: [] }]);
    expect(figure("amount")).toContain("$0.25");
    expect(text(".usage-notices")).toBe("workstation 离线，没有计入合计");
    expect(text("tr.is-host")).toBe("workstation暂未获取（主机离线，未计为 0）");

    await render([{ id: "host-b", name: "workstation", connection: b.connection, bots: [] }]);
    expect(values()).toEqual(["暂未获取", "暂未获取", "暂未获取", "暂未获取"]);

    let resolveAlpha!: (value: BotDashboard) => void;
    const loading = makeMockConnection({ status: "online", bots: [alpha], dashboards: { alpha: () => new Promise<BotDashboard>((resolve) => { resolveAlpha = resolve; }) } });
    const offline = makeMockConnection({ status: "offline", bots: [gamma], dashboards: {} });
    await render([{ id: "host-a", name: "macmini", connection: loading.connection, bots: [alpha] }, { id: "host-b", name: "workstation", connection: offline.connection, bots: [gamma] }]);
    expect(values()).toEqual(["读取中…", "读取中…", "读取中…", "读取中…"]);
    await act(async () => { resolveAlpha(ledger(dec, { "2026-12": dec })); });
    await flushMicrotasks();
    expect(figure("amount")).toContain("$0.25");

    await click(button("日期"));
    const start = query<HTMLInputElement>('input[aria-label="开始日期"]'), end = query<HTMLInputElement>('input[aria-label="结束日期"]');
    await act(async () => { setInputValue(start, "2026-12-15"); setInputValue(end, "2026-12-01"); });
    expect(values()).toEqual(["—", "—", "—", "—"]);
    expect(text('[role="alert"]')).toContain("开始日期不能晚于结束日期");

    await click(button("按月"));
    await openPicker();
    await click(button("清空"));
    expect(values()).toEqual(["—", "—", "—", "—"]);
    expect(text(".usage-empty")).toBe("还没有选择 Bot");
  });

  it("flags offline-empty Hosts referenced by saved groups and prunes stale deleted-Bot keys on edit/save", async () => {
    const alpha = makeBot({ id: "alpha", name: "前端助手" }), beta = makeBot({ id: "beta", name: "后端助手", model: "opus" }), gamma = makeBot({ id: "gamma", name: "远端助手" });
    const month = (input: number, usd: number) => { const value = bucket({ totalInputTokens: input, totalOutputTokens: 1000, totalCostUsd: usd, requestCount: 2 }); return ledger(value, { "2026-12": value }); };
    storageMap.set(USAGE_PROJECT_GROUPS_STORAGE_KEY, JSON.stringify([
      { id: "g-offline", name: "跨主机组", botKeys: [usageBotKey("host-a", "alpha"), usageBotKey("host-b", "gamma")], updatedAt: 1000 },
      { id: "g-stale", name: "含已删 Bot", botKeys: [usageBotKey("host-a", "alpha"), usageBotKey("host-a", "deleted-bot")], updatedAt: 2000 },
    ]));
    const a = makeMockConnection({ status: "online", bots: [alpha, beta], dashboards: { alpha: month(3000, 0.2), beta: month(2000, 0.1) } });
    const b = makeMockConnection({ status: "offline", bots: [], dashboards: { gamma: month(5000, 0.3) } });
    await render([{ id: "host-a", name: "macmini", connection: a.connection, bots: [alpha, beta] }, { id: "host-b", name: "workstation", connection: b.connection, bots: [] }]);

    await openPicker();
    await click(group("跨主机组"));
    expect(text(".usage-notices")).toBe("workstation 离线，没有计入合计");
    expect(figure("amount")).toContain("$0.20");

    await click(group("含已删 Bot"));
    await click(bot("macmini · 前端助手"));
    await click(bot("macmini · 后端助手"));
    await saveGroup("纯净新组");
    const saved = JSON.parse(storageMap.get(USAGE_PROJECT_GROUPS_STORAGE_KEY)!) as Array<{ name: string; botKeys: string[] }>;
    expect(saved.find((item) => item.name === "纯净新组")?.botKeys).toEqual([usageBotKey("host-a", "beta")]);

    await click(group("跨主机组"));
    await act(async () => b.emit({ status: "online", bots: [gamma] }));
    await flushMicrotasks();
    expect(figure("amount")).toContain("$0.50");
    expect(query(".usage-notices")).toBeNull();
  });

  it("names the All Bots choice even when a saved group holds the same Bots", async () => {
    const alpha = makeBot({ id: "alpha", name: "前端助手" }), beta = makeBot({ id: "beta", name: "后端助手" });
    const dec = bucket({ totalInputTokens: 1000, totalOutputTokens: 200, totalCostUsd: 0.05, requestCount: 1 });
    const host = makeMockConnection({ status: "online", bots: [alpha, beta], dashboards: { alpha: ledger(dec, { "2026-12": dec }), beta: ledger(dec, { "2026-12": dec }) } });
    await render([{ id: "host-a", name: "macmini", connection: host.connection, bots: [alpha, beta] }]);
    await openPicker();
    await saveGroup("全员项目组");
    expect(text(".usage-picker-button")).toBe("全员项目组2");
    await click(group("全部 Bot"));
    expect(group("全部 Bot")!.getAttribute("aria-pressed")).toBe("true");
    expect(group("全员项目组")!.getAttribute("aria-pressed")).toBe("false");
    expect(text(".usage-picker-button")).toBe("全部 Bot2");
  });
});
