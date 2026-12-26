import { expect, test, type Page } from "@playwright/test";
import { closeHub, comms, item, makeHub, newPage, openConv, pair } from "./fixtures/workspace-rail.js";

test.use({ serviceWorkers: "block", actionTimeout: 15_000 });
const rail = (page: Page) => page.locator("aside.conversation-workspace-rail");

test("a paper note flies once when a Bot writes to another, once when it is answered, and never for old records", async ({ browser }) => {
  const f = await makeHub("zh"), { context, page, errors } = await newPage(browser, "zh", { width: 1440, height: 900 });
  // The Host's answer is replaced: a real second Bot would take minutes.
  let items = [item(3), item(4)];
  await page.route(`**/api/conversations/${f.ids.main}/bot-comms`, route => route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(comms(f.ids.main!, items)) }));
  await page.addInitScript(() => {
    const flights: string[] = []; Object.assign(window, { noteFlights: flights });
    new MutationObserver(records => { for (const record of records) for (const node of record.addedNodes) if (node instanceof HTMLElement && node.matches(".workspace-comm-note")) flights.push(`${node.closest("section")?.querySelector(".has-note")?.getAttribute("data-comm-id")}:${node.dataset.back ?? "there"}`); })
      .observe(document, { subtree: true, childList: true });
  });
  const flights = () => page.evaluate(() => (window as unknown as { noteFlights: string[] }).noteFlights);
  const refresh = () => rail(page).getByRole("button", { name: "刷新工作区" }).click();
  const note = rail(page).locator(".workspace-comm-note"), cards = rail(page).locator(".workspace-comm-card");
  try {
    await pair(page, f, "zh"); await openConv(page, f.mainTitle);
    const trigger = page.getByRole("button", { name: "会话工作区", exact: true });
    if (await trigger.getAttribute("aria-expanded") !== "true") await trigger.click();
    await expect(cards).toHaveCount(2);
    const height = () => cards.first().evaluate(node => node.getBoundingClientRect().height);
    const before = await height();

    items = [item(1, { status: "running", createdAt: Date.now(), updatedAt: Date.now(), replyExcerpt: undefined }), ...items];
    await refresh();
    await expect(note).toHaveCount(1);
    await expect(cards.first()).toHaveClass(/has-note/);
    expect(await height()).toBe(before);
    await expect(note).toHaveCSS("pointer-events", "none");
    // From the sender's picture to the receiver's.
    const planeAt = () => page.evaluate(() => {
      const box = (node: Element) => { const r = node.getBoundingClientRect(); return r.left + r.width / 2; };
      const plane = document.querySelector(".workspace-comm-note svg"), pictures = [...document.querySelectorAll(".has-note .workspace-comm-route .profile-avatar")].map(box);
      return plane && pictures.length === 2 ? (box(plane) - pictures[0]!) / (pictures[1]! - pictures[0]!) : undefined;
    });
    const early = await planeAt(); expect(early).toBeLessThan(.4);
    if (process.env.COMM_NOTE_SHOTS) {
      const box = (await cards.first().locator("xpath=ancestor::section[1]").boundingBox())!;
      for (let i = 0; i < 16; i++) await page.screenshot({ path: `${process.env.COMM_NOTE_SHOTS}/there-${String(i).padStart(2, "0")}.png`, clip: { x: box.x - 4, y: box.y - 4, width: box.width + 8, height: 110 } });
    }
    else await expect.poll(planeAt, { intervals: [40] }).toBeGreaterThan(.8);
    // It lands and is gone; waiting shows nothing more.
    await expect(note).toHaveCount(0);
    await refresh(); await page.waitForTimeout(400);
    expect(await flights()).toEqual(["out:bot_arch:req-1:there"]);

    items = [{ ...items[0]!, status: "replied", replyExcerpt: "看完了，没有问题。", finishedAt: Date.now(), updatedAt: Date.now() }, ...items.slice(1)];
    await refresh();
    await expect(note).toHaveCount(1);
    expect(await planeAt()).toBeGreaterThan(.6);
    await expect(note).toHaveCount(0);
    expect(await flights()).toEqual(["out:bot_arch:req-1:there", "out:bot_arch:req-1:true"]);

    // Three at once give one flight, for the newest.
    const now = Date.now();
    items = [item(12, { status: "queued", createdAt: now, updatedAt: now }), item(11, { status: "queued", createdAt: now - 900, updatedAt: now - 900 }), item(10, { status: "queued", createdAt: now - 2000, updatedAt: now - 2000 }), ...items];
    await refresh(); await expect(note).toHaveCount(1); await expect(note).toHaveCount(0);
    expect((await flights()).slice(2)).toEqual(["out:bot_arch:req-12:there"]);

    // Closing and opening the rail replays nothing.
    await trigger.click(); await expect(rail(page)).toHaveCount(0); await trigger.click(); await expect(cards).toHaveCount(2);
    await page.waitForTimeout(500); expect(await flights()).toHaveLength(3);
    // Nothing under way in the list, but the Bot is replying here: a new message is noticed without a refresh.
    items = [item(3), item(4)]; await refresh(); await expect(cards).toHaveCount(2);
    await f.hub.store.publishBotMessage("bot_arch", { conversationId: f.ids.main!, blocks: [{ type: "text", text: "我去问一下 Reviewer。" }], status: "streaming" });
    await expect(page.locator(".message-avatar.is-working")).toHaveCount(1);
    items = [item(15, { status: "running", createdAt: Date.now(), updatedAt: Date.now(), replyExcerpt: undefined }), ...items];
    await expect(note).toHaveCount(1, { timeout: 8000 }); await expect(note).toHaveCount(0);
    expect((await flights()).slice(3)).toEqual(["out:bot_arch:req-15:there"]);
    // Reduced motion: the card simply appears.
    await page.emulateMedia({ reducedMotion: "reduce" });
    items = [item(20, { status: "queued", createdAt: Date.now(), updatedAt: Date.now() }), ...items];
    await refresh(); await expect(cards.first()).toHaveAttribute("data-comm-id", "out:bot_arch:req-20");
    await page.waitForTimeout(300); expect(await flights()).toHaveLength(4);
    expect(errors).toEqual([]);
  } finally { await context.close(); await closeHub(f); }
});
