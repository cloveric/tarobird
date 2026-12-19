import { expect, test, type Page } from "@playwright/test";
import type { ViteDevServer } from "vite";
import { colorPalettes, monoAccents } from "../src/palettes.js";
import { noviceNetworkFixture } from "./fixtures/novice-network.js";
import { createServer } from "./fixtures/vite.js";

let server: ViteDevServer;
test.beforeAll(async () => { server = await createServer({ server: { host: "127.0.0.1", port: 0, strictPort: false } }); await server.listen(); });
test.afterAll(async () => { await server?.close(); });
const open = (page: Page, query: string) => page.goto(`${server.resolvedUrls!.local[0]}e2e/fixtures/pairing-design.html?${query}`);

/** The painting is 1344x756 and covers the page from its bottom edge; the
 * highest feather starts 49% down. */
const layout = (page: Page) => page.evaluate(() => {
  const box = (selector: string) => { const r = document.querySelector(selector)!.getBoundingClientRect(); return { left: r.left + scrollX, top: r.top + scrollY, right: r.right + scrollX, bottom: r.bottom + scrollY }; };
  const page = box(".desktop-welcome-page"), width = page.right - page.left, height = page.bottom - page.top, scale = Math.max(width / 1344, height / 756);
  return { page, bird: page.bottom - 756 * scale * .51, logo: box(".desktop-welcome .wordmark"), actions: box(".desktop-welcome-actions"), language: box(".desktop-welcome-language"), privacy: box(".desktop-welcome-privacy"),
    overflowX: document.documentElement.scrollWidth - innerWidth, scrollHeight: document.documentElement.scrollHeight, background: getComputedStyle(document.querySelector(".desktop-welcome-page")!).backgroundImage };
});

for (const platform of ["macos", "windows"] as const) test(`${platform}: the painting, text and buttons fit every window size and language`, async ({ page }, info) => {
  test.setTimeout(120_000);
  for (const lang of ["zh", "en", "ja"]) {
    await open(page, `platform=${platform}&running=1&lang=${lang}`);
    await expect(page.locator(".desktop-welcome-service")).toBeVisible();
    for (const [width, height] of [[1200, 820], [1920, 1080], [1600, 700], [1120, 624], [960, 640], [600, 480], [390, 800]] as const) {
      await page.setViewportSize({ width, height });
      const at = `${lang} ${width}x${height}`, box = await layout(page);
      expect(box.background, at).toContain("tb-pano-desk");
      expect(box.overflowX, at).toBeLessThanOrEqual(0);
      // Window buttons: 78x52 at the top left on macOS, up to 300px at the top right on Windows.
      expect(box.logo.top, at).toBeGreaterThanOrEqual(52);
      expect(box.actions.bottom, at).toBeLessThanOrEqual(box.bird + 2);
      expect(box.language.right, at).toBeLessThanOrEqual(box.privacy.left);
      expect(box.page.bottom - box.privacy.bottom, at).toBeGreaterThanOrEqual(16);
      if (width >= 1200 && height >= 800) expect(box.scrollHeight, at).toBe(height); // nothing to scroll
      // The window of a small laptop screen: nothing is cut off at its bottom.
      if (width === 1120) for (const item of [".desktop-welcome-language", ".desktop-welcome-privacy", ".desktop-welcome-actions"]) await expect(page.locator(item), at).toBeInViewport({ ratio: 1 });
      await page.locator(".desktop-welcome-privacy").scrollIntoViewIfNeeded();
      await expect(page.locator(".desktop-welcome-privacy")).toBeInViewport({ ratio: 1 });
      await page.evaluate(() => scrollTo(0, 0));
      if ([1200, 1120, 600].includes(width)) await page.screenshot({ path: info.outputPath(`welcome-${lang}-${width}.png`), animations: "disabled" });
    }
  }
  await expect(page.locator(".desktop-welcome-privacy")).toContainText(platform === "macos" ? "キーチェーン" : "承認したデバイス");
  if (platform === "windows") await expect(page.locator(".desktop-welcome-privacy")).not.toContainText("macOS");
});

test("every palette keeps its own primary button, and dark mode shades the window buttons", async ({ page }, info) => {
  await page.setViewportSize({ width: 1200, height: 820 });
  await open(page, "platform=macos");
  await expect(page.locator(".desktop-welcome-actions .primary")).toBeVisible();
  await page.addStyleTag({ content: "*{transition:none!important}" }); // read settled colours
  for (const scheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme: scheme });
    for (const theme of ["light", "dark", "system"]) {
      const read = (palette: string, accent: string) => page.evaluate(([theme, palette, accent]) => {
        Object.assign(document.documentElement.dataset, { theme, palette, monoAccent: accent });
        const style = getComputedStyle(document.querySelector(".desktop-welcome-actions .primary")!);
        return { button: style.backgroundColor, page: getComputedStyle(document.querySelector(".desktop-welcome-page")!).backgroundImage };
      }, [theme, palette, accent] as const);
      for (const accent of ["none", ...monoAccents.map(item => typeof item === "string" ? item : (item as { id: string }).id)]) expect((await read("mono", accent)).button, `${scheme} ${theme} ${accent}`).toBe("rgb(231, 226, 220)");
      for (const palette of colorPalettes.map(item => typeof item === "string" ? item : (item as { id: string }).id)) {
        const { button } = await read(palette, "none"), [r, g, b] = button.match(/[\d.]+/g)!.map(Number);
        expect(Math.max(r!, g!, b!), `${scheme} ${theme} ${palette} ${button}`).toBeGreaterThan(60); // never black
      }
      const dark = theme === "dark" || theme === "system" && scheme === "dark", background = (await read("mono", "none")).page;
      expect(background.startsWith("linear-gradient(rgba(28, 22, 17"), `${scheme} ${theme}`).toBe(dark);
      if (dark && theme === "dark" && scheme === "dark") await page.screenshot({ path: info.outputPath("welcome-dark.png"), animations: "disabled" });
    }
  }
});

test("the language choice applies at once and is kept, and empty space moves the window", async ({ page }) => {
  const fixture = await noviceNetworkFixture();
  const errors: string[] = []; page.on("pageerror", error => errors.push(error.message));
  try {
    await page.setViewportSize({ width: 1200, height: 820 });
    await page.goto(fixture.origin + "__novice");
    const welcome = page.locator(".desktop-welcome-page"), language = page.getByLabel(/Language/);
    await expect(page.getByRole("heading", { name: "把你的 AI 助手，安顿在这台电脑里", exact: true })).toBeVisible();
    await expect(welcome.locator("input")).toHaveCount(0);
    await language.selectOption({ label: "日本語" });
    await expect(page.getByRole("button", { name: "はじめる", exact: true })).toBeVisible();
    await language.selectOption({ label: "English" });
    await expect(page.getByRole("heading", { name: "Give your AI assistants a home on this computer", exact: true })).toBeVisible();
    await page.reload();
    await expect(page.getByRole("button", { name: "Get started", exact: true })).toBeVisible();
    await expect(language).toHaveValue("en");
    if (process.platform === "darwin") {
      await expect(welcome).toHaveAttribute("data-tauri-drag-region", "");
      // Blank sky and the sill hit the page itself, not a child covering it.
      for (const [x, y] of [[300, 30], [60, 400], [600, 600], [1120, 300]]) expect(await page.evaluate(([x, y]) => document.elementFromPoint(x!, y!)?.className, [x, y])).toBe("pairing-page desktop-welcome-page");
    }
    expect(errors).toEqual([]);
  } finally { await page.close(); await fixture.close(); }
});
