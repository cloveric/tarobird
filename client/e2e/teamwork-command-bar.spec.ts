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
      // The bar stays inside the canvas and never overlaps zoom controls or minimap.
      const barBox = (await bar.boundingBox())!;
      for (const select of await selects.all()) {
        const box = (await select.boundingBox())!;
        expect(box.x).toBeGreaterThanOrEqual(barBox.x);
        expect(box.x + box.width).toBeLessThanOrEqual(barBox.x + barBox.width + 0.5);
      }
      const zoomBox = (await page.locator(".teamwork-zoom-pill").boundingBox())!;
      expect(zoomBox.y + zoomBox.height, `${lang} ${width}px zoom pill clears command bar`).toBeLessThanOrEqual(barBox.y + 0.5);
      const minimap = page.locator(".teamwork-minimap");
      if (await minimap.isVisible()) {
        const minimapBox = (await minimap.boundingBox())!;
        expect(minimapBox.y + minimapBox.height, `${lang} ${width}px minimap clears command bar`).toBeLessThanOrEqual(barBox.y + 0.5);
      }
      await bar.screenshot({ path: info.outputPath("command-bar.png") });
    });
  }

  for (const [lang, width, height] of [["zh", 700, 900], ["en", 700, 900], ["zh", 390, 844], ["en", 390, 844]] as const) {
    test(`zoom controls and minimap clear wrapped command bar (${lang}, ${width}px)`, async ({ page }) => {
      await page.setViewportSize({ width, height });
      await page.goto(`${baseUrl}?layout=row${lang === "en" ? "&lang=en" : ""}`);
      if (width <= 420) {
        await page.getByRole("button", { name: lang === "en" ? /collapse/i : "收起左侧会话栏" }).click();
      }
      const bar = page.locator(".teamwork-command-bar");
      const zoom = page.locator(".teamwork-zoom-pill");
      const minimap = page.locator(".teamwork-minimap");
      await expect(bar).toBeVisible();
      await expect(zoom).toBeVisible();
      await expect(minimap).toBeVisible();
      const policySelect = bar.locator("select").nth(1);
      for (const value of await policySelect.locator("option").evaluateAll(options => options.map(option => (option as HTMLOptionElement).value))) {
        await policySelect.selectOption(value);
        // ResizeObserver updates `--teamwork-command-height` on the next animation frame.
        await expect.poll(async () => {
          const barBox = (await bar.boundingBox())!;
          const zoomBox = (await zoom.boundingBox())!;
          const minimapBox = (await minimap.boundingBox())!;
          return Math.max(zoomBox.y + zoomBox.height - barBox.y, minimapBox.y + minimapBox.height - barBox.y);
        }, { message: `${lang} ${width}px ${value} overlays clear command bar` }).toBeLessThanOrEqual(0.5);
      }
    });
  }
});
