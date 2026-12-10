import { expect, test } from "@playwright/test";
import { createServer } from "./fixtures/vite.js";

test.use({ serviceWorkers: "block" });

test.describe("Team work command bar", () => {
  let server: Awaited<ReturnType<typeof createServer>>;
  let baseUrl = "";

  test.beforeAll(async () => {
    server = await createServer({
      optimizeDeps: { entries: ["e2e/fixtures/teamwork-canvas.tsx"] },
      server: { port: 0, host: "127.0.0.1", hmr: false },
    });
    await server.listen();
    baseUrl = `${server.resolvedUrls!.local[0]}e2e/fixtures/teamwork-canvas.html`;
  });

  test.afterAll(async () => {
    await server.close();
  });

  // 768px and 700px keep the left conversation panel open, the narrowest bar.
  for (const [lang, width] of [["zh", 1440], ["en", 1440], ["zh", 900], ["en", 900], ["zh", 768], ["en", 768], ["zh", 700], ["en", 700]] as const) {
    test(`run settings show their whole choice (${lang}, ${width}px)`, async ({ page }, info) => {
      await page.setViewportSize({ width, height: 900 });
      await page.goto(`${baseUrl}${lang === "en" ? "?lang=en" : ""}`);
      const bar = page.locator(".teamwork-command-bar");
      await expect(page.getByRole("complementary", { name: lang === "en" ? /conversations and Bots/i : "网络会话与 Bot 列表" })).toBeVisible();
      const selects = bar.locator("select");
      await expect(selects).toHaveCount(2);
      for (const select of await selects.all()) {
        for (const value of await select.locator("option").evaluateAll(options => options.map(option => (option as HTMLOptionElement).value))) {
          await select.selectOption(value);
          const room = await select.evaluate((el: HTMLSelectElement) => {
            const style = getComputedStyle(el);
            const context = document.createElement("canvas").getContext("2d")!;
            context.font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
            // The menu arrow sits in the right padding; the text must fit beside it.
            const needed = context.measureText(el.options[el.selectedIndex]!.text).width + parseFloat(style.paddingLeft) + parseFloat(style.paddingRight);
            return Math.round(el.clientWidth - needed);
          });
          expect(room, `${lang} ${value}`).toBeGreaterThanOrEqual(0);
        }
      }
      // The bar stays inside the canvas.
      const barBox = (await bar.boundingBox())!;
      for (const select of await selects.all()) {
        const box = (await select.boundingBox())!;
        expect(box.x).toBeGreaterThanOrEqual(barBox.x);
        expect(box.x + box.width).toBeLessThanOrEqual(barBox.x + barBox.width + 0.5);
      }
      await bar.screenshot({ path: info.outputPath("command-bar.png") });
    });
  }

  for (const [lang, width, height, pastLabel, watchLabel] of [
    ["zh", 1280, 820, "历史目标", "监听流"],
    ["en", 1280, 820, "Past goals", "Watch run"],
    ["ja", 1280, 820, "過去の目標", "監視フロー"],
    ["zh", 390, 844, "历史目标", "监听流"],
  ] as const) {
    test(`shows latest run goal, reuses a past goal, and orders drawer history above nodes (${lang}, ${width}px)`, async ({ page }) => {
      await page.setViewportSize({ width, height });
      await page.goto(`${baseUrl}?pastGoals=1${lang === "zh" ? "" : `&lang=${lang}`}`);
      if (width <= 760) {
        await page.getByRole("button", { name: "收起左侧会话栏" }).click();
      }
      const bar = page.locator(".teamwork-command-bar");
      const latestToggle = bar.locator(".teamwork-latest-goal-toggle");
      await expect(latestToggle).toBeVisible();
      await expect(latestToggle).toContainText("整理本周所有发布说明");
      await expect(latestToggle).toHaveAttribute("aria-expanded", "false");

      // Clicking the latest goal strip expands the full multi-line goal.
      await latestToggle.click();
      await expect(latestToggle).toHaveAttribute("aria-expanded", "true");
      await expect(latestToggle).toContainText("补充边界说明与回滚验证步骤");

      // Opening "Past goals" dropdown shows all 3 runs, including watch-mode label, and reuses in 2 clicks.
      const historyBtn = bar.locator(".teamwork-past-goals-btn");
      await expect(historyBtn).toContainText(pastLabel);
      await historyBtn.click();
      const popover = bar.locator(".teamwork-past-goals-popover");
      await expect(popover).toBeVisible();
      await expect(popover.locator(".teamwork-past-goal-item")).toHaveCount(3);
      await expect(popover).toContainText(watchLabel);

      // Pick the second run ("梳理跨主机权限边界测试用例") to fill the goal box and edit it.
      await popover.locator(".teamwork-past-goal-pick").nth(1).click();
      await expect(popover).toBeHidden();
      const input = bar.locator(".teamwork-goal-input");
      await expect(input).toHaveValue("梳理跨主机权限边界测试用例");
      await input.fill("梳理跨主机权限边界测试用例（补充回归）");
      await expect(input).toHaveValue("梳理跨主机权限边界测试用例（补充回归）");

      // Re-open dropdown and inspect the first run in the drawer; history must sit above per-node outputs.
      await historyBtn.click();
      await popover.locator(".teamwork-past-goal-action").nth(1).click();
      const drawer = page.locator(".teamwork-drawer");
      await expect(drawer).toBeVisible();
      const positions = await drawer.evaluate(el => {
        const historyEl = el.querySelector(".teamwork-drawer-history");
        const cards = el.querySelectorAll(".teamwork-audit-card");
        const firstCard = cards[0];
        return {
          historyTop: historyEl?.getBoundingClientRect().top ?? -1,
          firstCardTop: firstCard?.getBoundingClientRect().top ?? -1,
        };
      });
      expect(positions.historyTop).toBeGreaterThanOrEqual(0);
      if (positions.firstCardTop >= 0) {
        expect(positions.historyTop).toBeLessThan(positions.firstCardTop);
      }
    });
  }
});
