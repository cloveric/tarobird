import { expect, test, type Page } from "@playwright/test";
import path from "node:path";
import { monoAccents } from "../src/palettes.js";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { newBotEngine } from "./fixtures/new-bot-engine.js";
import { noviceNetworkFixture } from "./fixtures/novice-network.js";
import { passCliCheck } from "./fixtures/first-run.js";

test.use({ serviceWorkers: "block", viewport: { width: 1280, height: 820 }, permissions: ["clipboard-read", "clipboard-write"] });

const ids = ["codex", "claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode"];
const setup = (page: Page) => page.locator(".cli-setup-page");
/** The part between the title and the buttons scrolls in a low window. */
const body = (page: Page) => page.locator(".cli-setup-body");
const firstCard = (page: Page) => page.getByRole("dialog", { name: "创建你的第一个 Bot", exact: true });

/** A disposable host whose CLI detection starts empty; everything else is real. */
async function freshHost(page: Page) {
  const installed = new Set<string>(), reads: string[] = [];
  await page.route("**/api/settings/engines?**", route => {
    reads.push(new URL(route.request().url()).search);
    return route.fulfill({ json: { revision: "1", platform: process.platform, searchPaths: [], receipt: null,
      engines: ids.map(id => ({ id, override: null, source: "auto", command: id, executable: installed.has(id) ? `/bin/${id}` : null, available: installed.has(id) })) } });
  });
  const fixture = await noviceNetworkFixture({ entrypoint: path.resolve("../tests/fixtures/managed-bot-worker.mjs"), env: { ...process.env, CODEX_EXECUTABLE: process.execPath } });
  const errors: string[] = []; page.on("pageerror", error => errors.push(error.message));
  await page.goto(fixture.origin + "__novice");
  await page.getByRole("button", { name: "将这台电脑设为主机", exact: true }).click();
  await waitForClientOnline(page);
  await expect(setup(page)).toBeVisible();
  return { installed, reads, errors, close: async () => { await page.close(); await fixture.close(); } };
}

test("a host without any CLI gets the setup page, then the first-Bot card once one is installed", async ({ page }, info) => {
  test.setTimeout(120_000);
  const host = await freshHost(page);
  try {
    const view = setup(page), command = view.locator(".cli-setup-detail li").first().locator("code");
    await expect(firstCard(page)).toHaveCount(0);
    // A card over the dimmed main window, which must not stay reachable behind it.
    const frame = page.getByRole("dialog", { name: "安装并登录一个 AI 命令行工具（CLI）", exact: true });
    await expect.poll(async () => (await frame.boundingBox())!.width).toBe(840);
    expect(await view.evaluate(node => getComputedStyle(node).backgroundColor), "the main window shows through").toMatch(/rgba\(.*, 0?\.\d+\)|\/ 0?\.\d+\)/);
    await expect.poll(() => frame.locator("header > img").evaluate(node => (node as HTMLImageElement).naturalWidth)).toBe(256);
    await expect(page.locator(".host-workspace")).toHaveAttribute("inert", "");
    await expect(view.locator(".cli-setup-grid > button")).toHaveCount(8);
    const system = { darwin: "macOS", win32: "Windows", linux: "Linux" }[process.platform as "darwin"];
    await expect(view.getByRole("button", { name: system, exact: true })).toHaveAttribute("aria-pressed", "true");
    // Everything fits the default window, including the two ways on.
    await expect(view.getByRole("button", { name: "装好了，重新检测", exact: true })).toBeInViewport({ ratio: 1 });
    await expect(view.locator(".cli-setup-content > header")).toBeInViewport({ ratio: 1 });
    await page.screenshot({ path: info.outputPath("cli-setup.png"), animations: "disabled" });

    await view.getByRole("button", { name: "Windows", exact: true }).click();
    await view.locator("[data-engine=kimi]").click();
    await expect(view.getByRole("heading", { name: "Kimi", exact: true })).toBeVisible();
    await expect(command).toHaveText("irm https://code.kimi.com/kimi-code/install.ps1 | iex");
    await view.getByRole("button", { name: "复制安装命令", exact: true }).click();
    await expect(view.getByRole("button", { name: "已复制", exact: true })).toBeVisible();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe("irm https://code.kimi.com/kimi-code/install.ps1 | iex");
    await view.getByRole("button", { name: "复制登录命令", exact: true }).click();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toBe('& "$env:USERPROFILE\\.kimi-code\\bin\\kimi.exe" login');
    await view.locator("[data-engine=opencode]").click();
    await expect(command).toHaveCount(0);
    await expect(view.getByRole("button", { name: "打开官网文档", exact: true })).toBeVisible();

    // The path and ACP dialogs reuse the existing settings and return here.
    for (const [entry, title] of [["装过了但没检测到？", "指定程序路径"], ["用其他 CLI（ACP）", "添加其他 CLI（ACP）…"]] as const) {
      await view.getByRole("button", { name: entry, exact: true }).click();
      const dialog = page.getByRole("dialog", { name: title, exact: true });
      await expect(dialog).toBeVisible();
      await page.screenshot({ path: info.outputPath(`dialog-${title.length}.png`), animations: "disabled" });
      await dialog.getByRole("button", { name: "返回", exact: true }).first().click();
      await expect(dialog).toHaveCount(0);
    }

    await view.getByRole("button", { name: "装好了，重新检测", exact: true }).click();
    await expect(view.getByRole("status")).toHaveText("还没有检测到可用的 CLI。请确认安装已完成，或指定程序路径。");
    // The window of a small laptop screen: the answer and both ways on stay in view.
    await page.setViewportSize({ width: 1120, height: 624 });
    await body(page).evaluate(node => { node.scrollTop = 0; });
    for (const item of [view.getByRole("status"), view.getByRole("button", { name: "装好了，重新检测", exact: true }), view.getByRole("button", { name: "先跳过", exact: true })]) await expect(item).toBeInViewport({ ratio: 1 });
    await page.screenshot({ path: info.outputPath("cli-setup-low.png"), animations: "disabled" });
    // Both steps stay above the buttons, in every language and for every engine.
    for (const locale of ["en", "ja", "zh"]) {
      await page.evaluate(async value => { const module = "/src/i18n.ts"; (await import(module)).setLocale(value); }, locale);
      await body(page).evaluate(node => { node.scrollTop = 0; });
      for (const engine of ["codex", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode", "claude"]) {
        await view.locator(`[data-engine=${engine}]`).click();
        await expect.poll(async () => {
          const [step, footer] = await Promise.all([view.locator(".cli-setup-detail li").last().boundingBox(), view.locator("footer").boundingBox()]);
          return step!.y + step!.height <= footer!.y;
        }, { message: `${locale} ${engine} steps above the buttons` }).toBe(true);
      }
      await page.screenshot({ path: info.outputPath(`cli-setup-low-${locale}.png`), animations: "disabled" });
    }
    await body(page).evaluate(node => { node.scrollTop = node.scrollHeight; });
    const [steps, footer] = await Promise.all([view.locator(".cli-setup-detail").boundingBox(), view.locator("footer").boundingBox()]);
    expect(steps!.y + steps!.height, "nothing stays hidden below the buttons").toBeLessThanOrEqual(footer!.y);
    await page.setViewportSize({ width: 1280, height: 820 });
    expect(host.reads.at(-1)).toContain("refresh=1");

    // Quitting to install something and coming back continues on this page.
    await page.reload();
    await expect(view).toBeVisible();
    host.installed.add("codex");
    await view.getByRole("button", { name: "装好了，重新检测", exact: true }).click();
    // What was found is shown first, with the sign-in for that very file.
    await expect(view.getByRole("heading", { name: "已检测到可用的 AI 命令行工具（CLI）", exact: true })).toBeVisible();
    await expect(view.locator(".cli-setup-grid > button").first()).toHaveText(/Codex\s*已检测到/);
    await expect(view.locator(".cli-setup-signin code")).toHaveText(process.platform === "win32" ? "& '/bin/codex'" : "/bin/codex");
    await expect(firstCard(page)).toHaveCount(0);
    await page.setViewportSize({ width: 1120, height: 624 });
    for (const locale of ["en", "ja", "zh"]) {
      await page.evaluate(async value => { const module = "/src/i18n.ts"; (await import(module)).setLocale(value); }, locale);
      await expect(view.locator("footer .primary")).toBeInViewport({ ratio: 1 });
      await page.screenshot({ path: info.outputPath(`cli-found-${locale}.png`), animations: "disabled" });
    }
    await page.setViewportSize({ width: 1280, height: 820 });
    await passCliCheck(page);
    await expect(firstCard(page)).toBeVisible();
    await expect(view).toHaveCount(0);
    await newBotEngine(firstCard(page)).expectValue("codex");
    await expect(page.locator(".host-workspace")).not.toHaveAttribute("inert", "");
    expect(host.errors).toEqual([]);
  } finally { await host.close(); }
});

test("the setup page can be skipped for good and works in a small window", async ({ page }, info) => {
  test.setTimeout(120_000);
  const host = await freshHost(page);
  try {
    const view = setup(page), grid = view.locator(".cli-setup-grid");
    for (const locale of ["zh", "en", "ja"]) {
      await page.evaluate(async value => { const module = "/src/i18n.ts"; (await import(module)).setLocale(value); }, locale);
      for (const [width, height] of [[1280, 820], [600, 480]] as const) {
        await page.setViewportSize({ width, height });
        expect(await grid.evaluate(node => getComputedStyle(node).display), `${locale} ${width}`).toBe(width > 820 ? "flex" : "grid");
        for (const part of [view, body(page)]) expect(await part.evaluate(node => node.scrollWidth <= node.clientWidth), `${locale} ${width}`).toBe(true);
        await page.screenshot({ path: info.outputPath(`cli-setup-${locale}-${width}.png`), animations: "disabled" });
        // Engine names never break inside a word, and the default window needs no scrolling.
        expect(await view.locator(".cli-setup-grid strong").evaluateAll(nodes => nodes.filter(node => node.scrollWidth > node.clientWidth || node.getClientRects().length !== 1 || node.getBoundingClientRect().height > 24).map(node => node.textContent)), `${locale} ${width}`).toEqual([]);
        if (width === 1280) expect(await body(page).evaluate(node => node.scrollHeight <= node.clientHeight), `${locale} ${width}`).toBe(true);
        await view.locator("footer .primary").scrollIntoViewIfNeeded();
        await expect(view.locator("footer .primary")).toBeInViewport({ ratio: 1 });
        await body(page).evaluate(node => { node.scrollTop = 0; });
      }
    }
    await page.evaluate(async () => { const module = "/src/i18n.ts"; (await import(module)).setLocale("zh"); });
    await page.setViewportSize({ width: 1280, height: 820 });
    // Plain Monochrome must not turn the page's main button black.
    for (const theme of ["light", "dark", "system"]) for (const accent of ["none", ...monoAccents.map(item => typeof item === "string" ? item : (item as { id: string }).id)]) {
      const colour = await page.evaluate(([nextTheme, nextAccent]) => {
        Object.assign(document.documentElement.dataset, { palette: "mono", theme: nextTheme, monoAccent: nextAccent });
        return getComputedStyle(document.querySelector(".cli-setup-page .primary")!).backgroundColor;
      }, [theme, accent] as const);
      expect(colour, `${theme} ${accent}`).toBe("rgb(231, 226, 220)");
    }
    await page.evaluate(() => Object.assign(document.documentElement.dataset, { theme: "dark", monoAccent: "none" }));
    await page.screenshot({ path: info.outputPath("cli-setup-dark.png"), animations: "disabled" });

    await view.getByRole("button", { name: "先跳过", exact: true }).click();
    await expect(view).toHaveCount(0);
    await expect(page.locator(".welcome-actions")).toBeVisible();
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await page.reload();
    await waitForClientOnline(page);
    await expect(page.locator(".welcome-actions")).toBeVisible();
    await expect(view).toHaveCount(0);
    expect(host.errors).toEqual([]);
  } finally { await host.close(); }
});
