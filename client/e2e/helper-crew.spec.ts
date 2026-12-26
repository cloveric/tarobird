import { expect, test, type Page } from "@playwright/test";
import { closeSettings, openSettings } from "./fixtures/settings.js";
import { closeHub, makeHub, newPage, openConv, pair } from "./fixtures/workspace-rail.js";

test.use({ serviceWorkers: "block", actionTimeout: 15_000 });
const rail = (page: Page) => page.locator("aside.conversation-workspace-rail");
const helper = (id: string, status = "running") => ({ id, kind: "subagent", mode: "background", status, label: `查资料 ${id}`, canStop: false, startedAt: Date.now() - 20_000, updatedAt: Date.now() });

test("copies of the Bot jump out for its helpers, tick when done and jump back", async ({ browser }) => {
  const f = await makeHub("zh"), { context, page, errors } = await newPage(browser, "zh", { width: 1440, height: 900 }), shots = process.env.HELPER_CREW_SHOTS;
  let tasks = [helper("a")], reads = 0;
  await page.route(`**/api/conversations/${f.ids.main}/tasks?**`, route => { reads++; return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ supported: true, tasks }) }); });
  const row = rail(page).locator(".workspace-helper-row"), seats = row.locator(".workspace-helper-seat"), title = row.locator(".workspace-item-title");
  const refresh = () => rail(page).getByRole("button", { name: "刷新工作区" }).click();
  const height = () => row.evaluate(node => node.getBoundingClientRect().height);
  const film = async (name: string, count: number) => {
    const box = (await row.boundingBox())!;
    for (let i = 0; i < count; i++) await page.screenshot({ path: `${shots}/${name}-${String(i).padStart(2, "0")}.png`, clip: { x: box.x - 6, y: box.y - 14, width: box.width + 12, height: box.height + 22 } });
  };
  try {
    await pair(page, f, "zh"); await openConv(page, f.mainTitle);
    const trigger = page.getByRole("button", { name: "会话工作区", exact: true });
    if (await trigger.getAttribute("aria-expanded") !== "true") await trigger.click();
    // Already at work when the rail was read: it is simply there.
    await expect(title).toHaveText("请了 1 个帮手"); await expect(seats).toHaveCount(1);
    const jumping = (index: number) => seats.nth(index).locator(".workspace-helper-body").evaluate(node => node.getAnimations().length);
    expect(await jumping(0)).toBe(0);
    const before = await height();

    // New ones are found without a refresh, because a helper is at work.
    tasks = ["a", "b", "c"].map(id => helper(id));
    await expect(title).toHaveText("请了 3 个帮手", { timeout: 7000 }); await expect(seats).toHaveCount(3);
    expect(await jumping(1)).toBe(1);
    if (shots) await film("out", 14);
    expect(await height()).toBe(before);
    // The text keeps its place and the copies stay inside the row.
    const inside = await row.evaluate(node => { const row = node.getBoundingClientRect(), text = node.querySelector(".workspace-item-main")!.getBoundingClientRect(), crew = node.querySelector(".workspace-helper-crew")!.getBoundingClientRect(); return crew.left >= text.right - 1 && crew.right <= row.right + .5; });
    expect(inside).toBe(true);

    // One finished, one stopped: a tick only for the first.
    tasks = [helper("a", "done"), helper("b", "stopped"), helper("c")];
    await refresh();
    await expect(row.locator(".workspace-helper-tick")).toHaveCount(1);
    await expect(title).toHaveText("请了 1 个帮手");
    if (shots) await film("back", 18);
    await expect(seats).toHaveCount(1);
    // More than there is room for: the title has the number.
    tasks = ["c", "d", "e", "f", "g", "h"].map(id => helper(id));
    await refresh(); await expect(title).toHaveText("请了 6 个帮手"); await expect(seats).toHaveCount(4);
    if (shots) { await page.waitForTimeout(1500); await film("four", 1); }

    // Another conversation has none of them, and coming back finds them in place.
    await openConv(page, "发布群"); await expect(row).toHaveCount(0);
    await openConv(page, f.mainTitle); await expect(seats).toHaveCount(4); expect(await jumping(3)).toBe(0);
    // The last ones say goodbye before the row goes.
    await page.waitForTimeout(1500); expect(await jumping(3)).toBe(0);
    await row.evaluate(node => { (window as unknown as { helperRow: Element }).helperRow = node; });
    tasks = tasks.map(task => helper(task.id, "done"));
    await refresh(); await expect(title).toHaveText("帮手已全部完成"); await expect(row.locator(".workspace-helper-tick")).toHaveCount(4);
    // The same row, with the goodbye alone: nobody jumps out again.
    expect(await row.evaluate(node => (window as unknown as { helperRow: Element }).helperRow === node)).toBe(true);
    expect(await jumping(3)).toBe(1);
    expect(await height()).toBe(before);
    if (shots) await film("end", 20);
    await expect(row).toHaveCount(0);
    // Nobody at work, nothing asked.
    await page.waitForTimeout(300); const idle = reads; await page.waitForTimeout(5000); expect(reads).toBe(idle);

    // Reduced motion shows the copies without a jump and lets them go at once.
    await page.emulateMedia({ reducedMotion: "reduce" });
    tasks = [helper("i")]; await refresh(); await expect(seats).toHaveCount(1); expect(await row.evaluate(node => node.querySelector(".workspace-helper-crew")!.getAnimations({ subtree: true }).length)).toBe(0);
    tasks = [helper("i", "done")]; await refresh(); await expect(row).toHaveCount(0);
    await page.emulateMedia({ reducedMotion: "no-preference" });
    // The avatar switch leaves the row as it was before.
    await openSettings(page); await page.getByRole("switch", { name: "动态头像", exact: true }).click(); await closeSettings(page);
    tasks = [helper("j")]; await refresh(); await expect(title).toHaveText("请了 1 个帮手"); await expect(seats).toHaveCount(0);
    expect(await height()).toBe(before);
    tasks = [helper("j", "done")]; await refresh(); await expect(row).toHaveCount(0);
    expect(errors).toEqual([]);
  } finally { await context.close(); await closeHub(f); }
});
