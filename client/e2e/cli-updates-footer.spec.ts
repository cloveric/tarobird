import { expect, test, type Page } from "@playwright/test";
import type { CliUpdates } from "../../src/client-protocol/cli-updates.js";
import { createServer } from "./fixtures/vite.js";
import type {} from "./fixtures/cli-updates-footer.js";

let server: Awaited<ReturnType<typeof createServer>>;
let base: string;
const endpoint = "/api/settings/engines/updates";
const checkRoute = `${endpoint}?actions=1&nodeInfo=1`;
const refreshRoute = `${checkRoute}&refresh=1`;
const installRoute = `${endpoint}/install`;
const codex = { engine: "codex", installed: "0.150.0", latest: "0.159.3" } as const;
const claude = { engine: "claude", installed: "2.1.0", latest: "2.2.0" } as const;
const codexTarget = { ...codex, installId: "a".repeat(64) };
const installableCodex = { ...codexTarget, canInstall: true };
const installableClaude = { ...claude, installId: "b".repeat(64), canInstall: true };
const checkInterval = 4 * 60 * 60 * 1000;

test.beforeAll(async () => {
  server = await createServer({ server: { port: 0, host: "127.0.0.1" } });
  await server.listen();
  base = new URL("e2e/fixtures/cli-updates-footer.html", server.resolvedUrls!.local[0]).href;
});

test.afterAll(async () => { await server?.close(); });

const requests = (page: Page) => page.evaluate(() => window.cliUpdatesFooterFixture.requests());
const metrics = (page: Page) => page.locator(".resources-footer-metrics");
const badge = (page: Page) => page.locator(".cli-updates-trigger");
const respond = (page: Page, index: number, updates: CliUpdates["updates"], unavailable: CliUpdates["unavailable"] = []) =>
  page.evaluate(({ index, updates, unavailable }) => window.cliUpdatesFooterFixture.respond(index, { checkedAt: Date.now(), updates, unavailable }), { index, updates, unavailable });
const fail = (page: Page, index: number, code?: string) =>
  page.evaluate(({ index, code }) => window.cliUpdatesFooterFixture.fail(index, code), { index, code });

async function openEnglishPanel(page: Page) {
  await badge(page).click();
  const details = page.getByRole("group", { name: "CLI updates" });
  await expect(details).toBeVisible();
  return details;
}

test("an empty Windows update check reserves no footer space and later updates still appear", async ({ page }) => {
  await page.clock.install();
  await page.goto(`${base}?noResources&platform=win32`);
  const footer = page.locator(".workspace-rail-footer");
  await expect.poll(() => requests(page)).toHaveLength(1);
  await expect(footer).toHaveCount(0);
  await respond(page, 0, []);
  await page.clock.fastForward(checkInterval + 1000);
  await expect.poll(() => requests(page)).toHaveLength(2);
  await expect(footer).toHaveCount(0);
  await respond(page, 1, [codex]);
  await expect(badge(page)).toHaveText("1");
  await page.clock.fastForward(checkInterval + 1000);
  await expect.poll(() => requests(page)).toHaveLength(3);
  await respond(page, 2, []);
  await expect(footer).toHaveCount(0);
});

test("shows old-Host guidance and keeps an empty result visible only until the panel closes", async ({ page }) => {
  await page.goto(base);
  await expect(metrics(page)).toContainText("CPU 31%");
  await expect(page.locator(".resources-footer-button")).toHaveAttribute("title", /Alpha.*整机 CPU 31%.*可用内存 4.00 GB \/ 16.00 GB/);
  await expect(metrics(page)).toContainText("内存 75%");
  await expect.poll(() => requests(page)).toEqual([{ host: "Alpha", route: checkRoute, aborted: false }]);
  await expect(badge(page)).toHaveCount(0);
  await respond(page, 0, [codex]);

  await expect(badge(page)).toHaveAccessibleName("1 个 CLI 更新");
  await expect(badge(page)).toHaveText("1");
  await expect(badge(page)).toHaveAttribute("title", "1 个 CLI 更新");
  await expect(badge(page).locator("svg")).toBeVisible();
  await badge(page).click();
  const details = page.getByRole("group", { name: "CLI 更新" });
  await expect(details).toContainText("主机：Alpha");
  await expect(details.getByRole("listitem")).toContainText("Codex");
  await expect(details.getByRole("listitem")).toContainText("0.150.0 → 0.159.3");
  await expect(details.getByRole("button", { name: "更新 Codex", exact: true })).toHaveCount(0);
  await expect(details).toContainText("请更新主机，或在主机上手动更新 CLI。");

  await page.keyboard.press("Escape");
  await expect(details).toHaveCount(0);
  await expect(badge(page)).toBeFocused();
  await badge(page).click();
  await details.getByRole("button", { name: "查看 Codex 的 CLI 更新指南" }).click();
  expect(await page.evaluate(() => window.cliUpdatesFooterFixture.opened)).toEqual(["https://github.com/openai/codex"]);

  await badge(page).click();
  await details.getByRole("button", { name: "重新检查" }).click();
  await expect(details.getByRole("button", { name: "正在检查…" })).toBeDisabled();
  await expect.poll(() => requests(page)).toEqual([
    { host: "Alpha", route: checkRoute, aborted: false },
    { host: "Alpha", route: refreshRoute, aborted: false },
  ]);
  await respond(page, 1, []);
  await expect(badge(page)).toHaveText("");
  await expect(badge(page)).toHaveAccessibleName("CLI 更新");
  await expect(details).toContainText("没有可用的 CLI 更新。");
  await expect(details.getByRole("button", { name: "重新检查" })).toBeEnabled();
  await page.keyboard.press("Escape");
  await expect(details).toHaveCount(0);
  await expect(badge(page)).toHaveCount(0);
  await expect(metrics(page)).toBeVisible();
});

test("distinguishes system activity from TaroBird and follows the selected Host", async ({ page }) => {
  await page.clock.install();
  await page.goto(base);
  const button = page.locator(".resources-footer-button");
  await expect(metrics(page)).toContainText("CPU 31%");
  await page.evaluate(() => {
    window.cliUpdatesFooterFixture.systems.Alpha = { cpuPercent: 46, cpuCores: 18 };
    window.cliUpdatesFooterFixture.systems.Beta = { cpuPercent: 81, cpuCores: 32, memoryUsedPercent: 50, memoryFreeBytes: 8 * 2 ** 30 };
    window.cliUpdatesFooterFixture.readings.Alpha = { cpu: 332.4, cores: 18 };
    window.cliUpdatesFooterFixture.readings.Beta = { cpu: 112, cores: 32 };
  });
  await page.clock.fastForward(3_100);
  await expect(metrics(page)).toContainText("CPU 46%");
  await expect(button).toHaveAccessibleDescription(/Alpha.*整机 CPU 46%.*内存 75%/);
  // A second immediate request would pick up the spike from opening the dialog.
  await page.evaluate(() => { window.cliUpdatesFooterFixture.systems.Alpha = { cpuPercent: 62 }; });
  await button.click();
  const system = page.getByRole("region", { name: "整机概况" });
  await expect(system).toContainText("CPU 46%");
  await expect(system).toContainText("内存 75%");
  await expect(system).toContainText("可用内存 4.00 GB / 16.00 GB");
  await page.getByRole("button", { name: "刷新资源" }).click();
  await expect(system).toContainText("CPU 62%");
  await expect(page.locator(".resources-card-totals")).toContainText("TaroBird CPU 占比 18.5%");
  await expect(page.locator(".resources-meta-row")).toContainText("单核合计 332.4%");
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Switch host" }).click();
  await expect(metrics(page)).toContainText("CPU 81%");
  await expect(button).toHaveAttribute("title", /Beta.*整机 CPU 81%.*内存 50%/);
  await button.click();
  await expect(system).toContainText("CPU 81%");
  await expect(page.locator(".resources-card-totals")).toContainText("TaroBird CPU 占比 3.5%");
  await expect(page.locator(".resources-meta-row")).toContainText("单核合计 112%");
  await page.keyboard.press("Escape");
  await page.evaluate(() => window.cliUpdatesFooterFixture.hide(true));
  await page.clock.fastForward(31_000);
  await page.evaluate(() => window.cliUpdatesFooterFixture.hide(false));
  await expect(button).toHaveAttribute("data-stale", "true");
  await expect(button).toHaveAttribute("title", /81%.*上次采样于/);
  await page.evaluate(() => window.cliUpdatesFooterFixture.setOnline("Beta", false));
  await expect(metrics(page)).toHaveCount(0);
  await expect(button).toHaveAttribute("title", "资源管理");
});

test("distinguishes small, zero, single-core, over-capacity and missing CPU samples", async ({ page }) => {
  await page.clock.install();
  await page.goto(base + "?locale=en&platform=win32");
  await page.locator(".resources-footer-button").click();
  const totals = page.locator(".resources-card-totals");
  await expect(totals).toContainText("Per-core CPU 7.5%");
  for (const [cpu, cores, expected] of [[65, 32, "2.0%"], [0.2, 32, "<0.1%"], [0, 32, "0%"], [42.5, 1, "42.5%"], [115, 1, "100%"]] as const) {
    await page.evaluate(reading => { window.cliUpdatesFooterFixture.readings.Alpha = reading; }, { cpu, cores });
    await page.clock.fastForward(15_100);
    await expect(totals).toContainText("TaroBird CPU share " + expected);
  }
  await expect(totals.locator("[title]")).toHaveAttribute("title", /115%/);
  await page.evaluate(() => { window.cliUpdatesFooterFixture.readings.Alpha = { cpu: 0, cores: 32, method: "fallback_self" }; });
  await page.clock.fastForward(15_100);
  await expect(totals).toContainText("CPU —");
});

test("only shows measured whole-system CPU, including a genuine idle reading", async ({ page }) => {
  await page.clock.install();
  await page.goto(base + "?locale=en");
  const button = page.locator(".resources-footer-button");
  await expect(metrics(page)).toContainText("CPU 31%");
  for (const cpuSource of ["cpu_ticks", "loadavg_estimate", "unavailable", undefined] as const) {
    await page.evaluate(source => {
      window.cliUpdatesFooterFixture.systems.Alpha = { cpuSource: source, cpuPercent: source === "loadavg_estimate" ? 96 : 0 };
    }, cpuSource);
    await page.clock.fastForward(3_100);
    await expect(metrics(page)).toContainText(cpuSource === "cpu_ticks" ? "CPU 0%" : "CPU —");
    await expect(button).toHaveAccessibleDescription(!cpuSource ? /Update the Host/ : cpuSource === "cpu_ticks" ? /System CPU 0%/ : /System CPU unavailable/);
    await expect(metrics(page)).toContainText("Memory 75%");
  }
});

for (const locale of ["zh", "en", "ja"]) {
  test(`keeps both system readings on one line with an update badge in ${locale}`, async ({ page }) => {
    await page.clock.install();
    await page.goto(`${base}?locale=${locale}&width=208`);
    await expect.poll(() => requests(page)).toHaveLength(1);
    await respond(page, 0, [installableCodex, claude, { engine: "kimi", installed: "1.0.0", latest: "2.0.0" }]);
    await expect(badge(page)).toHaveText("3");
    await page.evaluate(() => { window.cliUpdatesFooterFixture.systems.Alpha = { cpuPercent: 100, memoryUsedPercent: 100, memoryFreeBytes: 0 }; });
    await page.clock.fastForward(3_100);
    await expect(metrics(page).locator("b")).toHaveText(["100%", "100%"]);
    for (const width of [208, 240, 280, 300, 380]) {
      const fit = await page.locator(".workspace-rail-footer").evaluate((el, width) => {
        el.parentElement!.style.width = width + "px";
        const [first, second] = [...el.querySelectorAll("b")].map(node => node.getBoundingClientRect());
        const badge = el.querySelector(".cli-updates-trigger")!.getBoundingClientRect();
        const button = el.querySelector(".resources-footer-button")!.getBoundingClientRect();
        const footer = el.getBoundingClientRect();
        return first!.top === second!.top && badge.left >= footer.left && badge.right <= button.left
          && button.right <= footer.right && el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight;
      }, width);
      expect(fit, `${locale} at ${width}px`).toBe(true);
    }
  });
}

test("keeps the update badge left of both readings and outside Resource Manager on narrow Windows rails", async ({ page }) => {
  await page.goto(`${base}?platform=win32&locale=ja&width=208`);
  await expect.poll(() => requests(page)).toHaveLength(1);
  await respond(page, 0, [installableCodex, claude]);
  await expect(badge(page)).toHaveAccessibleName("CLI の更新 2 件");
  await expect(badge(page)).toHaveText("2");
  await expect(badge(page)).toHaveAttribute("title", "CLI の更新 2 件");
  await expect(badge(page).locator("svg")).toBeVisible();
  await expect(metrics(page)).toContainText("CPU 31%");
  await expect(metrics(page)).toContainText("メモリ 75%");
  const [footer, values, button] = await Promise.all([
    page.locator(".workspace-rail-footer").boundingBox(), metrics(page).boundingBox(), badge(page).boundingBox(),
  ]);
  expect(await page.locator(".workspace-rail-footer").evaluate(el => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight)).toBe(true);
  expect(button!.x).toBeGreaterThanOrEqual(footer!.x);
  expect(button!.x - footer!.x).toBeLessThan(10);
  expect(button!.x + button!.width).toBeLessThanOrEqual(values!.x);
  expect(values!.x + values!.width).toBeLessThanOrEqual(footer!.x + footer!.width);
  expect(Math.abs(button!.y + button!.height / 2 - values!.y - values!.height / 2)).toBeLessThanOrEqual(1);

  await badge(page).click();
  const details = page.getByRole("group", { name: "CLI の更新" });
  await expect(details).toContainText("Claude Code");
  await expect(details.getByRole("button", { name: "再確認" })).toBeVisible();
  await expect(details.getByRole("button", { name: "Codex を更新" })).toBeVisible();
  await expect(badge(page)).toHaveText("2");
  await expect(metrics(page)).toBeVisible();
  const panel = await details.boundingBox();
  expect(panel!.y + panel!.height).toBeLessThan(button!.y);
  expect(panel!.x).toBeGreaterThanOrEqual(8);
  expect(panel!.x + panel!.width).toBeLessThanOrEqual(page.viewportSize()!.width - 8);

  await page.locator(".resources-footer-button").click();
  await expect(details).toHaveCount(0);
  await expect(page.getByRole("dialog")).toBeVisible();
  expect(await requests(page)).toHaveLength(1);
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(badge(page)).toHaveText("2");
});

test("retains prior update counts through failed and partial checks", async ({ page }) => {
  await page.goto(`${base}?locale=en`);
  await expect.poll(() => requests(page)).toHaveLength(1);
  await respond(page, 0, [installableCodex, installableClaude]);
  await expect(badge(page)).toHaveText("2");
  const details = await openEnglishPanel(page);
  const recheck = details.getByRole("button", { name: "Check again" });
  const updateCodex = details.getByRole("button", { name: "Update Codex", exact: true });
  const updateClaude = details.getByRole("button", { name: "Update Claude Code", exact: true });
  await recheck.click();
  await expect.poll(() => requests(page)).toHaveLength(2);
  await expect(updateCodex).toBeDisabled();
  await expect(badge(page)).toHaveText("2");
  await fail(page, 1);
  await expect(details).toContainText("Could not check for CLI updates. Try again.");
  await expect(badge(page)).toHaveText("2");
  await expect(updateCodex).toBeDisabled();
  await expect(updateClaude).toBeDisabled();

  await recheck.click();
  await expect.poll(() => requests(page)).toHaveLength(3);
  await respond(page, 2, [installableClaude], ["codex"]);
  await expect(details).toContainText("Could not check Codex.");
  await expect(badge(page)).toHaveText("2");
  await expect(updateCodex).toBeDisabled();
  await expect(updateClaude).toBeEnabled();
  await recheck.click();
  await expect.poll(() => requests(page)).toHaveLength(4);
  await respond(page, 3, [], ["codex"]);
  await expect(badge(page)).toHaveText("1");
  await expect(details).toContainText("0.150.0 → 0.159.3");
  await expect(updateClaude).toHaveCount(0);
  await recheck.click();
  await expect.poll(() => requests(page)).toHaveLength(5);
  await respond(page, 4, []);
  await expect(badge(page)).toHaveText("");
  await expect(details).toContainText("No CLI updates available.");
});

test("submits only explicit, version-bound actions, can retry, and shows the verified version after reopening", async ({ page }) => {
  await page.goto(`${base}?locale=en`);
  await expect.poll(() => requests(page)).toHaveLength(1);
  await respond(page, 0, [installableCodex, installableClaude]);
  await expect(badge(page)).toHaveText("2");
  const details = await openEnglishPanel(page);
  expect(await requests(page)).toHaveLength(1);
  await details.getByRole("button", { name: "Update Codex", exact: true }).click();
  const pending = details.getByRole("button", { name: "Updating Codex…", exact: true });
  await expect(pending).toBeDisabled();
  await pending.dispatchEvent("click");
  const otherUpdate = details.getByRole("button", { name: "Update Claude Code", exact: true });
  await expect(otherUpdate).toBeDisabled();
  await otherUpdate.dispatchEvent("click");
  const expectedInstall = { host: "Alpha", route: installRoute, aborted: false, method: "POST", body: codexTarget };
  await expect.poll(() => requests(page)).toEqual([
    { host: "Alpha", route: checkRoute, aborted: false },
    expectedInstall,
  ]);
  await page.keyboard.press("Escape");
  await expect(details).toHaveCount(0);
  await openEnglishPanel(page);
  await expect(pending).toBeVisible();
  await fail(page, 1, "cli_update_failed");
  await expect(details).toContainText("CLI update failed. Retry.");
  await details.getByRole("button", { name: "Retry updating Codex" }).click();
  await expect.poll(() => requests(page).then(all => all.slice(1))).toEqual([expectedInstall, expectedInstall]);

  await page.keyboard.press("Escape");
  await page.evaluate(() => window.cliUpdatesFooterFixture.respond(2, { engine: "codex", installed: "0.159.3" }));
  await expect.poll(() => requests(page).then(all => all[3])).toEqual({ host: "Alpha", route: refreshRoute, aborted: false });
  await expect(badge(page)).toHaveText("2");
  await openEnglishPanel(page);
  await respond(page, 3, []);
  await expect(details).toContainText("Updated to 0.159.3");
  await expect(details).toContainText("No CLI updates available.");
  await expect(details.getByRole("button", { name: "Update Codex", exact: true })).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expect(badge(page)).toHaveCount(0);
  await expect(metrics(page)).toBeVisible();
});

test("requires a fresh target after an uncertain result and rejects rows without an install ID", async ({ page }) => {
  await page.goto(`${base}?locale=en`);
  await expect.poll(() => requests(page)).toHaveLength(1);
  await respond(page, 0, [installableCodex, { ...claude, canInstall: true }]);
  await expect(badge(page)).toHaveText("2");
  const details = await openEnglishPanel(page);
  await expect(details.getByRole("button", { name: "Update Claude Code", exact: true })).toHaveCount(0);
  await details.getByRole("button", { name: "Update Codex", exact: true }).click();
  await expect.poll(() => requests(page)).toHaveLength(2);
  await fail(page, 1, "fixture-private-diagnostic");
  await expect(details).toContainText("Could not confirm the CLI update. Check again.");
  await expect(details).not.toContainText("fixture-private-diagnostic");
  await expect(details.getByRole("button", { name: "Retry updating Codex" })).toBeDisabled();
  await details.getByRole("button", { name: "Check again" }).click();
  await expect.poll(() => requests(page)).toHaveLength(3);
  const nextId = "c".repeat(64);
  await respond(page, 2, [{ ...installableCodex, installId: nextId }]);
  await details.getByRole("button", { name: "Update Codex", exact: true }).click();
  await expect.poll(() => requests(page).then(all => all[3]?.body)).toEqual({ ...codexTarget, installId: nextId });
});

test("discards replies from the previous Host and can show an update without resource data", async ({ page }) => {
  await page.goto(`${base}?noResources&locale=en`);
  await expect.poll(() => requests(page)).toHaveLength(1);
  await expect(badge(page)).toHaveCount(0);
  await page.getByRole("button", { name: "Switch host" }).click();
  await expect.poll(() => requests(page)).toEqual([
    { host: "Alpha", route: checkRoute, aborted: true },
    { host: "Beta", route: checkRoute, aborted: false },
  ]);
  await respond(page, 1, [claude]);
  await expect(badge(page)).toHaveAccessibleName("1 CLI update");
  await respond(page, 0, [codex]);
  const details = await openEnglishPanel(page);
  await expect(details).toContainText("Host: Beta");
  await expect(details).toContainText("Claude Code");
  await expect(details).not.toContainText("Codex");
});

test("does not keep update actions or version receipts when permissions change", async ({ page }) => {
  await page.goto(`${base}?noResources&locale=en`);
  await expect.poll(() => requests(page)).toHaveLength(1);
  await respond(page, 0, [installableCodex]);
  await expect(badge(page)).toHaveText("1");
  const details = await openEnglishPanel(page);
  await details.getByRole("button", { name: "Update Codex", exact: true }).click();
  await expect.poll(() => requests(page)).toHaveLength(2);
  await page.evaluate(() => window.cliUpdatesFooterFixture.setRole("Alpha", "member"));
  await expect(badge(page)).toHaveCount(0);
  await expect(details).toHaveCount(0);
  await expect.poll(() => requests(page).then(all => all[1]?.aborted)).toBe(true);
  await page.evaluate(() => window.cliUpdatesFooterFixture.respond(1, { engine: "codex", installed: "0.159.3" }));
  await page.getByRole("button", { name: "Switch host" }).click();
  await expect.poll(() => requests(page).then(all => all.slice(2))).toEqual([{ host: "Beta", route: checkRoute, aborted: false }]);
  await respond(page, 2, [claude]);
  await openEnglishPanel(page);
  await expect(details).toContainText("Host: Beta");
  await expect(details).not.toContainText("0.159.3");
});

for (const query of ["legacy", "member", "readOnly", "platform=android", "platform=ios"]) {
  test(`does not query ineligible workspaces (${query})`, async ({ page }) => {
    await page.goto(`${base}?${query}`);
    await expect(metrics(page)).toBeVisible();
    expect(await requests(page)).toEqual([]);
    await expect(badge(page)).toHaveCount(0);
  });
}

test("hides an initial failed check and resumes automatic checks only in the foreground", async ({ page }) => {
  await page.clock.install();
  await page.goto(`${base}?locale=en`);
  await expect.poll(() => requests(page)).toHaveLength(1);
  await fail(page, 0);
  await expect(badge(page)).toHaveCount(0);
  await expect(metrics(page)).toBeVisible();

  await page.evaluate(() => window.cliUpdatesFooterFixture.hide(true));
  await page.clock.fastForward(checkInterval + 1000);
  expect(await requests(page)).toHaveLength(1);
  await page.evaluate(() => window.cliUpdatesFooterFixture.hide(false));
  await expect.poll(() => requests(page)).toHaveLength(2);
  await respond(page, 1, [codex]);
  await expect(badge(page)).toHaveText("1");
  await page.clock.fastForward(checkInterval + 1000);
  await expect.poll(() => requests(page)).toHaveLength(3);
  await respond(page, 2, []);
  await expect(badge(page)).toHaveCount(0);
});

test("keeps compact CLI rows aligned during an update and labels manual-only entries", async ({ page }) => {
  await page.goto(base + "?platform=win32");
  await expect.poll(() => requests(page)).toHaveLength(1);
  await respond(page, 0, [installableClaude, installableCodex,
    { engine: "deepseek", installed: "0.2.2-rc.5", latest: "0.3.0-rc.3", canInstall: false }]);
  await badge(page).click();
  const panel = page.locator(".cli-updates-panel");
  const manual = panel.locator("li").filter({ hasText: "DeepSeek" });
  await expect(manual.getByText("手动更新", { exact: true })).toHaveAttribute("title", /手动更新/);
  await expect(manual.getByRole("button")).toHaveCount(0);
  const marks = panel.locator(".cli-mark > .bot-brand-icon");
  await expect(marks).toHaveCount(3);
  for (const mark of await marks.all()) {
    await expect(mark).toBeVisible();
    await expect(mark).toHaveCSS("width", "22px");
    await expect(mark).toHaveCSS("height", "22px");
  }
  const layout = () => panel.evaluate(el => [el.clientWidth, el.scrollWidth, ...Array.from(el.querySelectorAll("li"), row => row.offsetHeight)]);
  const before = await layout();
  expect(before[0]).toBe(before[1]);
  await panel.getByRole("button", { name: "更新 Claude Code", exact: true }).click();
  await expect(panel.getByRole("button", { name: "正在更新 Claude Code…" })).toHaveAttribute("aria-busy", "true");
  await expect(panel.getByRole("button", { name: "更新 Codex", exact: true })).toBeDisabled();
  expect(await layout()).toEqual(before);
  await page.evaluate(() => { document.documentElement.dataset.modelIcons = "hidden"; });
  await expect(panel.locator(".cli-mark").first()).toBeHidden();
  await expect(manual).toContainText("0.2.2-rc.5 → 0.3.0-rc.3");
});

test("shows the selected Host Node requirement and makes DeepSeek installable on recheck", async ({ page }) => {
  await page.goto(base);
  await expect.poll(() => requests(page)).toHaveLength(1);
  const row = { engine: "deepseek" as const, installed: "0.2.2-rc.5", latest: "0.3.0-rc.3" };
  await respond(page, 0, [{ ...row, canInstall: false, nodeUpgrade: {
    installed: "24.20.0", minimum: "24.22.3", alternative: "26.13.1",
  } }]);
  await badge(page).click();
  const panel = page.locator(".cli-updates-panel");
  await expect(panel.getByText("请先升级 Node.js", { exact: true })).toBeVisible();
  await expect(panel.locator(".cli-updates-row-status")).toContainText(/24\.20\.0.*24\.22\.3.*26\.13\.1.*重新检查/);
  await expect(panel.getByText("手动更新", { exact: true })).toHaveCount(0);
  await expect(panel.locator(".cli-updates-install")).toHaveCount(0);
  expect(await panel.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  await panel.getByRole("button", { name: "重新检查", exact: true }).click();
  await expect.poll(() => requests(page).then(rows => rows[1]?.route)).toBe(refreshRoute);
  const installId = "d".repeat(64);
  await respond(page, 1, [{ ...row, canInstall: true, installId }]);
  await expect(panel).not.toContainText("Node.js");
  await panel.getByRole("button", { name: "更新 DeepSeek", exact: true }).click();
  await expect.poll(() => requests(page).then(rows => rows[2]?.body)).toEqual({ ...row, installId });
});
