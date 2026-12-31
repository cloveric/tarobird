import { expect, test, type Browser, type Page } from "@playwright/test";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import { isCalendarEvent } from "../../src/client-protocol/calendar.js";
import { failed, FakeGoogle } from "../../tests/fixtures/fake-google.js";
import { UNSUPPORTED } from "../../src/gdocs/keychain.js";
import { CHINA, FakeLinks, vcalendar, vevent } from "../../tests/fixtures/ics.js";
import { closeHub, makeHub, newPage, openConv, pair, setTheme, tr, type Fixture, type Locale } from "./fixtures/workspace-rail.js";

test.describe.configure({ mode: "parallel" });
const day = (offset: number, from = new Date()) => { const date = new Date(from); date.setDate(date.getDate() + offset); return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, "0")}-${String(date.getDate()).padStart(2, "0")}`; };
const at = (offset: number, hour: number, minute = 0) => { const date = new Date(); date.setDate(date.getDate() + offset); date.setHours(hour, minute, 0, 0); return date.getTime(); };
/** Midday in the middle of a month, so that neither midnight nor a month's end moves what is tested. */
const NOW = new Date(2027, 2, 17, 12, 5).getTime();

const rail = (page: Page) => page.locator("aside.conversation-workspace-rail");
const googleLogin = process.env.VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN !== "0";
const cell = (page: Page, date: string) => rail(page).locator(".calendar-week").getByRole("button", { name: new RegExp(`^${Number(date.slice(5, 7))}月${Number(date.slice(8))}日`) });
const entries = (page: Page) => rail(page).locator(".calendar-entry strong");
const field = (page: Page, name: string) => rail(page).getByLabel(name, { exact: true });
const button = (page: Page, name: string) => rail(page).getByRole("button", { name, exact: true });
async function openCalendar(page: Page, f: Fixture, locale: Locale = "zh", welcome = false) {
  await openConv(page, f.mainTitle);
  if (!await rail(page).isVisible()) await page.locator(".workspace-rail-trigger:not(.files-trigger)").click();
  await rail(page).getByRole("tab", { name: tr(locale)("日历"), exact: true }).click();
  const month = rail(page).locator(".calendar-month"), later = rail(page).getByRole("button", { name: tr(locale)("先不接，直接记日程"), exact: true });
  await expect(month.or(later)).toBeVisible();
  if (!welcome && await later.isVisible()) await later.click();
  if (!welcome) await expect(month).toBeVisible();
}
async function device(browser: Browser, f: Fixture, { locale = "zh" as Locale, width = 1440, now = undefined as number | undefined, welcome = false } = {}) {
  const { page, context, errors } = await newPage(browser, locale, { width, height: 900 });
  page.setDefaultTimeout(10_000);
  if (now) await page.clock.setFixedTime(now);
  await pair(page, f, locale);
  await openCalendar(page, f, locale, welcome);
  return { page, context, errors };
}
const live = async (hub: HubServer) => (await hub.store.db.all<{ value: string }>("SELECT value FROM meta WHERE key='calendar:owner'")).flatMap(row => (JSON.parse(row.value) as { events: Parameters<typeof isCalendarEvent>[0][] }).events.filter(isCalendarEvent));

test("keeps entries of one day, several days and whole days on their dates, in both views and after reopening", async ({ browser }) => {
  const f = await makeHub("zh");
  try {
    const { page, errors } = await device(browser, f, { now: NOW });
    await expect(cell(page, "2027-03-17")).toHaveAttribute("aria-current", "date");
    await expect(rail(page).getByText("今天没有安排", { exact: true })).toBeVisible();
    // Without a title nothing is saved, and the form says why.
    await button(page, "新建日程").click(); await button(page, "保存").click();
    await expect(rail(page).getByRole("alert")).toHaveText("请填写标题");
    await field(page, "标题").fill("设计评审"); await field(page, "备注").fill("会议室 3");
    await expect(field(page, "开始时间")).toHaveValue("13:00");
    await field(page, "结束时间").fill("12:30");
    await expect(rail(page).getByRole("alert")).toHaveText("结束早于开始");
    await field(page, "开始时间").fill("09:15"); await field(page, "结束时间").fill("10:00");
    await button(page, "保存").click();
    await expect(entries(page)).toHaveText(["设计评审"]);
    // Several whole days, across the end of the month.
    await cell(page, "2027-03-30").dblclick();
    await field(page, "标题").fill("出差"); await rail(page).getByRole("switch", { name: "全天" }).check({ force: true });
    await field(page, "结束日期").fill("2027-04-02"); await button(page, "保存").click();
    for (const date of ["2027-03-30", "2027-03-31", "2027-04-01"]) { await cell(page, date).click(); await expect(entries(page)).toHaveText(["出差"]); }
    await expect(rail(page).locator(".calendar-bar h3")).toHaveText("2027年4月");
    await cell(page, "2027-04-03").click(); await expect(entries(page)).toHaveCount(0);
    // The upcoming list shows it once and gives the chosen day back.
    await button(page, "接下来").click(); await expect(entries(page)).toHaveText(["出差"]);
    await button(page, "当天").click(); await expect(cell(page, "2027-04-03").locator("xpath=..")).toHaveAttribute("aria-selected", "true");
    // Moving it to another month updates the month and the day.
    await cell(page, "2027-04-01").click(); await entries(page).click();
    await field(page, "开始日期").fill("2027-05-10");
    await expect(field(page, "结束日期")).toHaveValue("2027-05-13");
    await button(page, "保存").click();
    await expect(rail(page).locator(".calendar-bar h3")).toHaveText("2027年5月");
    await expect(rail(page).locator(".calendar-number.is-marked")).toHaveText(["10", "11", "12", "13"]);
    await button(page, "今天").click();
    await expect(rail(page).locator(".calendar-number.is-marked")).toHaveText(["17"]);
    await expect(entries(page)).toHaveText(["设计评审"]);
    await page.reload(); await openCalendar(page, f);
    await expect(entries(page)).toHaveText(["设计评审"]);
    // Deleting asks first.
    await entries(page).click(); await button(page, "删除日程").click(); await button(page, "取消").click();
    await expect(button(page, "删除日程")).toBeFocused();
    await button(page, "删除日程").click(); await button(page, "删除").click();
    await expect(rail(page).getByText("今天没有安排", { exact: true })).toBeVisible();
    await expect.poll(async () => (await live(f.hub)).map(event => event.title)).toEqual(["出差"]);
    expect(errors).toEqual([]);
  } finally { await closeHub(f); }
});

test("can be used with the keyboard alone, and Escape closes the form, not the workspace", async ({ browser }) => {
  const f = await makeHub("zh");
  try {
    const { page } = await device(browser, f, { now: NOW });
    await cell(page, "2027-03-17").focus();
    for (const [key, date] of [["ArrowDown", "2027-03-24"], ["ArrowRight", "2027-03-25"], ["Home", "2027-03-22"], ["End", "2027-03-28"], ["PageDown", "2027-04-28"], ["PageUp", "2027-03-28"], ["ArrowLeft", "2027-03-27"]]) { await page.keyboard.press(key!); await expect(cell(page, date!)).toBeFocused(); }
    await button(page, "新建日程").focus(); await page.keyboard.press("Enter");
    await expect(field(page, "标题")).toBeFocused();
    await page.keyboard.type("键盘"); await page.keyboard.press("Control+Enter");
    await expect(entries(page)).toHaveText(["键盘"]);
    await expect(rail(page).locator(".calendar-entry")).toBeFocused();
    await page.keyboard.press("Enter"); await expect(field(page, "标题")).toHaveValue("键盘");
    await button(page, "删除日程").focus(); await page.keyboard.press("Enter");
    await page.keyboard.press("Escape"); await expect(field(page, "标题")).toBeVisible();
    await page.keyboard.press("Escape"); await expect(rail(page).locator(".calendar-entry")).toBeFocused();
    await expect(rail(page)).toBeVisible();
  } finally { await closeHub(f); }
});

test("what is being written stays through other tabs, conversations and a closed workspace, and a day in the month sets its date", async ({ browser }) => {
  const f = await makeHub("zh");
  try {
    const { page } = await device(browser, f, { now: NOW });
    await button(page, "新建日程").click(); await field(page, "标题").fill("写到一半");
    await rail(page).getByRole("tab", { name: "文件", exact: true }).click(); await rail(page).getByRole("tab", { name: "日历", exact: true }).click();
    await expect(field(page, "标题")).toHaveValue("写到一半");
    // A double click is two clicks on a day, not another new entry.
    await cell(page, "2027-03-23").dblclick();
    await expect(field(page, "开始日期")).toHaveValue("2027-03-23"); await expect(field(page, "标题")).toHaveValue("写到一半");
    await button(page, "下个月").click(); await expect(field(page, "开始日期")).toHaveValue("2027-03-23");
    await page.locator(".workspace-rail-trigger:not(.files-trigger)").click(); await expect(rail(page)).toBeHidden();
    await openConv(page, "空白对话");
    if (!await rail(page).isVisible()) await page.locator(".workspace-rail-trigger:not(.files-trigger)").click();
    await rail(page).getByRole("tab", { name: "日历", exact: true }).click();
    await expect(field(page, "标题")).toHaveValue("写到一半");
    await button(page, "保存").click();
    await expect(entries(page)).toHaveText(["写到一半"]);
    // An entry that was only looked at gives way to the next day.
    await entries(page).click(); await cell(page, "2027-03-17").click();
    await expect(rail(page).getByText("今天没有安排", { exact: true })).toBeVisible();
    await expect.poll(async () => (await live(f.hub)).map(event => event.time.allDay || new Date(event.time.from).getDate())).toEqual([23]);
  } finally { await closeHub(f); }
});

test("goes on while the Host is killed and brings everything together afterwards", async ({ browser }) => {
  const f = await makeHub("zh");
  const port = Number(new URL(f.hub.url).port), stateDir = path.join(f.root, "hub");
  try {
    const { page } = await device(browser, f);
    await button(page, "新建日程").click(); await field(page, "标题").fill("断网前"); await button(page, "保存").click();
    await expect.poll(async () => (await live(f.hub)).length).toBe(1);
    await f.hub.close();
    await expect(rail(page).getByText("已保存在这台设备，连上主机后同步。")).toBeVisible();
    await button(page, "新建日程").click(); await field(page, "标题").fill("断网时"); await button(page, "保存").click();
    await entries(page).getByText("断网前", { exact: true }).click(); await field(page, "标题").fill("断网时改名"); await button(page, "保存").click();
    // The Host comes back with a calendar that was damaged while it was down.
    f.hub = await HubServer.start({ stateDir, port, clientDir: path.resolve("dist") });
    await f.hub.store.db.run("UPDATE meta SET value='{\"version\":1,\"events\":[{\"id\"' WHERE key='calendar:owner'");
    await expect(rail(page).getByText("已保存在这台设备，连上主机后同步。")).toHaveCount(0, { timeout: 40_000 });
    await expect.poll(async () => (await live(f.hub).catch(() => [])).map(event => event.title).sort(), { timeout: 40_000 }).toEqual(["断网时", "断网时改名"].sort());
    await expect(entries(page)).toHaveCount(2);
  } finally { await closeHub(f); }
});

test("two devices that change one entry at the same time both keep their part", async ({ browser }) => {
  const f = await makeHub("zh");
  try {
    const a = await device(browser, f), b = await device(browser, f);
    await button(a.page, "新建日程").click(); await field(a.page, "标题").fill("一起改"); await button(a.page, "保存").click();
    await expect(entries(b.page)).toHaveText(["一起改"]);
    await entries(a.page).click(); await entries(b.page).click();
    await field(a.page, "标题").fill("改了标题"); await field(b.page, "备注").fill("加了备注");
    await button(b.page, "保存").click(); await expect.poll(async () => (await live(f.hub))[0]?.notes).toBe("加了备注");
    await button(a.page, "保存").click();
    for (const page of [a.page, b.page]) { await expect(entries(page)).toHaveText(["改了标题"]); await expect(rail(page).locator(".calendar-entry-detail")).toHaveText("加了备注"); }
    // Deleted on one while the other still writes: what was written is not lost.
    await entries(a.page).click(); await field(a.page, "标题").fill("还要保留");
    await entries(b.page).click(); await button(b.page, "删除日程").click(); await button(b.page, "删除").click();
    await expect.poll(async () => (await live(f.hub)).length).toBe(0);
    await button(a.page, "保存").click();
    await expect(entries(b.page)).toHaveText(["还要保留"]);
  } finally { await closeHub(f); }
});

test("shows and changes Google events, and stays calm when Google does not", async ({ browser }) => {
  let google!: FakeGoogle;
  const f = await makeHub("zh", { google: dir => google = new FakeGoogle(dir) });
  await google.configure(); google.signIn();
  const call = google.timed("客户电话", at(0, 9), at(0, 10)); google.timed("例会", at(0, 11), at(0, 12), { attendees: [{ self: true, email: "me@example.com" }, { email: "guest@example.com" }] });
  google.allDay("发布周", day(0), day(1));
  try {
    const { page, context, errors } = await device(browser, f);
    await expect(entries(page)).toHaveText(["发布周", "客户电话", "例会"]);
    // With guests: only to read, with the way to Google.
    await entries(page).getByText("例会").click();
    await expect(rail(page).getByRole("link", { name: "在 Google 日历中打开" })).toHaveAttribute("href", /^https:\/\/www\.google\.com\/calendar\//);
    await expect(rail(page).locator("input, textarea")).toHaveCount(0);
    await button(page, "返回日历").click();
    // Changed in Google while the form is open.
    await entries(page).getByText("客户电话").click(); await field(page, "备注").fill("我的备注");
    google.edit(call.id, { summary: "客户电话（改期）" });
    await button(page, "保存").click();
    await expect(rail(page).getByRole("alert")).toContainText("刚在 Google 日历里被改过");
    await expect(field(page, "标题")).toHaveValue("客户电话（改期）"); await expect(field(page, "备注")).toHaveValue("我的备注");
    await button(page, "保存").click();
    await expect(entries(page)).toHaveText(["发布周", "客户电话（改期）", "例会"]);
    expect(google.events.get(call.id)).toMatchObject({ summary: "客户电话（改期）", description: "我的备注" });
    // The answer to a new event gets lost; trying again adds nothing twice.
    await button(page, "新建日程").click(); await field(page, "标题").fill("午饭"); google.loseAnswer = 1;
    await button(page, "保存").click(); await expect(rail(page).getByRole("alert")).toContainText("主机连不上 Google");
    await button(page, "保存").click(); await expect(entries(page).getByText("午饭")).toHaveCount(1);
    expect([...google.events.values()].filter(event => event.summary === "午饭")).toHaveLength(1);
    // Google away: what is known stays, the person's own entries work.
    google.offline = true; await page.getByRole("button", { name: "刷新工作区" }).click();
    await expect(rail(page).getByRole("alert")).toContainText("主机连不上 Google");
    await expect(entries(page).getByText("发布周")).toBeVisible();
    google.offline = false; await button(page, "重试").click(); await expect(rail(page).getByRole("alert")).toHaveCount(0);
    google.next.push(() => failed(403, "accessNotConfigured")); await page.getByRole("button", { name: "刷新工作区" }).click();
    await expect(rail(page).getByRole("alert")).toContainText("Google Calendar API");
    google.revoked = true; google.endAccess(); await button(page, "重试").click();
    await expect(rail(page).getByRole("alert")).toContainText("Google 登录已失效");
    // The account stays in the list, with the way back in where this build has one.
    await button(page, "查看连接").click(); await expect(rail(page).locator(".paper-card.is-google")).toBeVisible();
    await expect(rail(page).getByRole("button", { name: /登录|重新连接/ })).toHaveCount(googleLogin ? 1 : 0);
    await button(page, "返回").click(); await expect(button(page, "我的日历")).toBeFocused();
    if (googleLogin) {
      await context.route("https://accounts.google.com/**", route => route.fulfill({ body: "Google" }));
      await button(page, "查看连接").click(); await expect(rail(page).locator(".paper-card.is-google")).toContainText("Google 登录已失效，请重新连接。");
      await rail(page).locator(".is-calendars").screenshot({ path: test.info().outputPath("ended.png") });
      await button(page, "登录").click();
      await google.consent((await rail(page).getByRole("link", { name: "重新打开浏览器" }).getAttribute("href"))!, true);
      await expect(rail(page).getByRole("switch", { name: "显示 Google" })).toBeChecked();
      await button(page, "返回").click(); await expect(entries(page).getByText("发布周")).toBeVisible(); await expect(rail(page).getByRole("alert")).toHaveCount(0);
    }
    expect(errors).toEqual([]);
  } finally { await closeHub(f); }
});

if (googleLogin) test("opens directly on Google sign-in, signs in on the selected Host and disconnects again", async ({ browser }) => {
  let google!: FakeGoogle;
  const f = await makeHub("zh", { google: dir => google = new FakeGoogle(dir) });
  google.builtIn = true; google.allDay("来自 Google", day(0));
  try {
    const { page, context, errors } = await device(browser, f, { welcome: true });
    await context.route("https://accounts.google.com/**", route => route.fulfill({ body: "Google" }));
    const consent = async (allow: boolean) => google.consent((await rail(page).getByRole("link", { name: "重新打开浏览器" }).getAttribute("href"))!, allow);
    await expect(rail(page).getByRole("heading", { name: "把你的日历接进来" })).toBeVisible();
    await expect(rail(page).locator(".paper-sky img")).toBeVisible();
    await expect(rail(page)).not.toContainText(/Microsoft|Exchange|CalDAV|本机日历/);
    await expect(button(page, "用 Google 登录")).toBeEnabled();
    await rail(page).locator(".is-connect").screenshot({ path: test.info().outputPath("welcome.png") });
    // Nothing asks for a file or a setup in Google Cloud.
    await expect(rail(page).locator("input")).toHaveCount(0);
    // What is asked for and why, before going to Google.
    await expect(rail(page)).toContainText("不存成副本，也不发给 AI 模型");
    await expect(rail(page).getByRole("link", { name: "隐私政策" })).toHaveAttribute("href", "https://tarobird.896686.xyz/privacy#google-zh");
    await button(page, "用 Google 登录").click(); await expect(rail(page).getByRole("status")).toContainText("去浏览器点一下「允许」");
    await button(page, "取消").click(); await expect(button(page, "用 Google 登录")).toBeEnabled();
    // Going back on Google's page, then trying again.
    await button(page, "用 Google 登录").click(); await consent(false);
    await expect(rail(page).getByRole("alert")).toContainText("上次登录没有完成");
    await button(page, "用 Google 登录").click();
    expect(new URL((await rail(page).getByRole("link", { name: "重新打开浏览器" }).getAttribute("href"))!).searchParams.get("scope")).toBe("https://www.googleapis.com/auth/calendar.events.owned");
    await consent(true);
    await expect(entries(page)).toHaveText(["来自 Google"]);
    // Not asked again after reopening, nor after signing out.
    await page.reload(); await openCalendar(page, f, "zh", true); await expect(entries(page)).toHaveText(["来自 Google"]);
    await button(page, "我的日历").click(); await expect(rail(page).getByRole("switch", { name: "显示 Google" })).toBeChecked();
    await button(page, "管理").click(); await button(page, "断开 Google 账号").click(); await expect(rail(page)).toContainText("日历会停止使用这个账号"); await button(page, "断开").click();
    await expect(button(page, "添加日历账户")).toBeVisible();
    await page.keyboard.press("Escape"); await expect(entries(page)).toHaveCount(0); await expect(rail(page)).toBeVisible();
    await expect(button(page, "添加日历账户")).toBeFocused();
    expect(errors).toEqual([]);
  } finally { await closeHub(f); }
});

if (googleLogin) test("in a low window every step of the sign-in starts at its top, and nothing turns grey under the pointer", async ({ browser }) => {
  let google!: FakeGoogle;
  const f = await makeHub("zh", { google: dir => google = new FakeGoogle(dir) });
  await google.configure(); google.timed("来自 Google", at(0, 9), at(0, 10));
  try {
    const { page, context, errors } = await device(browser, f, { welcome: true });
    await context.route("https://accounts.google.com/**", route => route.fulfill({ body: "Google" }));
    await page.setViewportSize({ width: 1100, height: 480 });
    const top = () => rail(page).locator(".workspace-body").evaluate(body => body.scrollTop);
    await expect(button(page, "用 Google 登录")).toBeInViewport(); expect(await top()).toBe(0);
    await button(page, "用 Google 登录").click();
    await expect(rail(page).getByRole("status")).toContainText("去浏览器点一下「允许」"); expect(await top()).toBe(0);
    await button(page, "取消").scrollIntoViewIfNeeded(); expect(await top()).toBeGreaterThan(0);
    await google.consent((await rail(page).getByRole("link", { name: "重新打开浏览器" }).getAttribute("href"))!, true);
    await expect(entries(page)).toHaveText(["来自 Google"]); expect(await top()).toBe(0);
    // The colour lies behind the words of the entry, and behind the number of the day.
    for (const theme of ["light", "dark"] as const) {
      await setTheme(page, theme);
      for (const item of [rail(page).locator(".calendar-entry"), cell(page, day(0))]) { await item.hover(); await expect(item).toHaveCSS("background-color", "rgba(0, 0, 0, 0)"); }
    }
    expect(errors).toEqual([]);
  } finally { await closeHub(f); }
});
test("an entry takes the hours it lasts, what overlaps stands side by side, and the present moment has its place", async ({ browser }) => {
  const f = await makeHub("zh");
  try {
    const { page } = await device(browser, f, { now: NOW });
    const row = (title: string) => rail(page).locator(".calendar-row").filter({ hasText: title }), box = async (title: string) => (await row(title).boundingBox())!;
    const add = async (title: string, start?: string, end?: string) => {
      await button(page, "新建日程").last().click(); await field(page, "标题").fill(title);
      if (start && end) { await field(page, "开始时间").fill(start); await field(page, "结束时间").fill(end); } else await rail(page).getByRole("switch", { name: "全天" }).check({ force: true });
      await button(page, "保存").click(); await expect(entries(page).getByText(title, { exact: true })).toBeVisible();
    };
    const hoursShown = () => rail(page).locator(".calendar-hours > i > b").allTextContents(), present = rail(page).locator(".calendar-now");
    // Near an entry of the afternoon the hours begin with the present one; its own time stands in place of 12:00.
    await add("对稿", "13:30", "15:00");
    expect(await hoursShown()).toEqual(["13:00", "14:00", "15:00", "16:00"]); await expect(present).toContainText("现在 12:05");
    await add("晨会", "09:00", "09:30"); await add("电话", "14:00", "14:30"); await add("出差");
    expect(await hoursShown()).toEqual(["09:00", "10:00", "11:00", "13:00", "14:00", "15:00"]);
    await expect(async () => {
      const [draft, early, call, trip, now, dates] = [await box("对稿"), await box("晨会"), await box("电话"), await box("出差"), (await present.boundingBox())!, (await rail(page).locator(".calendar-number").last().boundingBox())!];
      expect(draft.height / early.height).toBeGreaterThan(2.7); expect(draft.height / early.height).toBeLessThan(3.4);
      expect(call.x).toBeGreaterThanOrEqual(draft.x + draft.width); expect(early.width).toBeGreaterThan(draft.width * 1.8);
      expect(call.x + call.width).toBeLessThanOrEqual(early.x + early.width + 1);
      expect(trip.y).toBeGreaterThan(dates.y + dates.height); expect(early.y).toBeGreaterThan(trip.y + trip.height);
      expect(now.y).toBeGreaterThan(early.y + early.height); expect(now.y).toBeLessThan(draft.y);
    }).toPass({ timeout: 5_000 });
    // Read out in the order of the day, with the time also where there is no room to show it.
    expect(await rail(page).locator(".calendar-hours > ul > li").allTextContents()).toEqual(["09:00晨会到 09:30", "12:05现在 12:05", "13:30对稿到 15:00", "14:00电话到 14:30"].map(text => expect.stringContaining(text)));
    // The same title keeps its colour on another day, in the list and as the dot in the month.
    const hue = async (title: string) => /is-(blue|coral|amber|violet|green|pink)/.exec((await row(title).getAttribute("class"))!)![1]!, before = await hue("晨会");
    await cell(page, "2027-03-18").click(); await add("晨会", "16:00", "17:00");
    expect(await hue("晨会")).toBe(before); await expect(present).toHaveCount(0);
    await cell(page, "2027-03-19").click(); await expect(cell(page, "2027-03-18").locator(".calendar-dots > i")).toHaveClass(`is-${before}`);
    await expect(cell(page, "2027-03-17").locator(".calendar-dots > i")).toHaveCount(3);
    await button(page, "接下来").click(); expect(await hue("晨会")).toBe(before);
  } finally { await closeHub(f); }
});
if (googleLogin) test("a Host whose keychain is closed opens on the month and says why Google cannot be added", async ({ browser }) => {
  let google!: FakeGoogle;
  const f = await makeHub("zh", { google: dir => google = new FakeGoogle(dir) });
  try {
    google.builtIn = true; google.vault.read = () => Promise.reject(new Error("system_keychain_unavailable"));
    const { page } = await device(browser, f, { welcome: true });
    await expect(rail(page).getByText("今天没有安排", { exact: true })).toBeVisible();
    await button(page, "添加日历账户").click();
    await expect(rail(page).getByRole("alert")).toContainText("主机无法读取或保存 Google 登录信息，请检查主机的安全存储权限后重试。");
    await button(page, "订阅日历链接").click(); await expect(field(page, "日历链接")).toBeVisible();
    expect(google.requests).toEqual([]);
  } finally { await closeHub(f); }
});

// No client on the Host (Docker, built from source, an older version), a Host that cannot keep a sign-in (an older one on Windows), or a build without the entry.
for (const host of ["no-client", "unsupported", ...googleLogin ? [] : ["ready"]]) test(`without a usable Google sign-in the calendar opens on the month and offers only the link (${host})`, async ({ browser }, info) => {
  let google!: FakeGoogle;
  const f = await makeHub("zh", { google: dir => google = new FakeGoogle(dir) });
  try {
    google.builtIn = host !== "no-client";
    if (host === "unsupported") google.vault.read = () => Promise.reject(new Error(UNSUPPORTED));
    const { page } = await device(browser, f, { welcome: true });
    await expect(rail(page).locator(".calendar-month")).toBeVisible();
    await expect(rail(page).getByText(/Google|登录|添加日历账户/)).toHaveCount(0);
    await expect(rail(page).locator(".calendar-source-marks img")).toHaveCount(0);
    await rail(page).locator(".workspace-calendar").screenshot({ path: info.outputPath("month.png") });
    await button(page, "订阅日历链接").click();
    await expect(field(page, "日历链接")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(rail(page).locator(".calendar-month")).toBeVisible();
    await expect(button(page, "订阅日历链接")).toBeFocused();
    expect(google.requests).toHaveLength(0);
  } finally { await closeHub(f); }
});

test("stays quick and in shape with two thousand entries, long words and hasty clicks", async ({ browser }) => {
  const f = await makeHub("en");
  const start = new Date(), length = new Date(start.getFullYear(), start.getMonth() + 1, 0).getDate();
  const events = Array.from({ length: 1999 }, (_, index) => { const from = new Date(start.getFullYear(), start.getMonth(), 1 + index % length, 7 + index % 12).getTime(); return { id: `e${index}`, title: index % 9 ? `Entry ${index}` : `Donaudampfschifffahrtsgesellschaftskapitänsmütze ${"长".repeat(60)} ${index}`, time: { allDay: false, from, to: from + 1_800_000 }, notes: "x".repeat(index % 300), updatedAt: 1 }; });
  await f.hub.store.db.run("INSERT INTO meta(key,value) VALUES('calendar:owner',?)", [JSON.stringify({ version: 1, events })]);
  try {
    const { page, errors } = await device(browser, f, { locale: "en", width: 800 });
    await expect.poll(() => entries(page).count()).toBeGreaterThan(60);
    const began = Date.now();
    for (let index = 0; index < 12; index++) await rail(page).getByRole("button", { name: index % 2 ? "Previous month" : "Next month" }).click();
    expect(Date.now() - began).toBeLessThan(6000);
    for (const theme of ["light", "dark"] as const) {
      await setTheme(page, theme);
      // Nothing is cut off or pushes the rail wider.
      expect(await rail(page).evaluate(node => [...node.querySelectorAll<HTMLElement>(".workspace-calendar, .calendar-agenda, .calendar-hours, .calendar-row, .calendar-month, .calendar-choice, .workspace-tab, .calendar-bar")].filter(item => item.scrollWidth > item.clientWidth + 1).map(item => item.className))).toEqual([]);
    }
    expect(await rail(page).evaluate(node => node.scrollLeft)).toBe(0);
    await rail(page).getByRole("button", { name: "New event", exact: true }).click(); await rail(page).getByLabel("Title", { exact: true }).fill("Number 2000"); await rail(page).getByRole("button", { name: "Save", exact: true }).click();
    await rail(page).getByRole("button", { name: "New event", exact: true }).click(); await rail(page).getByLabel("Title", { exact: true }).fill("One too many"); await rail(page).getByRole("button", { name: "Save", exact: true }).click();
    await expect(rail(page).getByRole("alert")).toContainText("limit of 2000");
    expect(errors).toEqual([]);
  } finally { await closeHub(f); }
});

test("shows a company's Outlook calendar beside Google and the person's own entries", async ({ browser }) => {
  const LINK = "https://outlook.office365.com/owa/calendar/abc@example.com/secret/calendar.ics", links = new FakeLinks(), zone = ";TZID=China Standard Time", stamp = (offset: number) => day(offset).replaceAll("-", "");
  const file = (title: string) => vcalendar(...CHINA, ...vevent("w", `DTSTART;VALUE=DATE:${stamp(0)}`, "RRULE:FREQ=DAILY;COUNT=3", `SUMMARY:${title}`, "LOCATION:3 楼会议室", "DESCRIPTION:____\\n议程"), ...vevent("x", `DTSTART${zone}:${stamp(1)}T140000`, `DTEND${zone}:${stamp(1)}T150000`, "SUMMARY:客户会"));
  links.files.set(LINK, file("公司周会")); links.files.set("https://example.com/page", "<html></html>");
  let google!: FakeGoogle;
  const f = await makeHub("zh", { google: dir => google = new FakeGoogle(dir), links });
  await google.configure(); google.signIn(); google.allDay("私人日程", day(0));
  try {
    const { page, errors } = await device(browser, f), card = (name: string) => rail(page).locator(".paper-card", { hasText: name });
    await button(page, "我的日历").click(); if (googleLogin) await button(page, "添加日历账户").click();
    await button(page, "订阅日历链接").click();
    const link = rail(page).getByLabel("日历链接", { exact: true }), add = rail(page).getByRole("button", { name: /^添加$|正在读取/ });
    for (const [url, message] of [["outlook", "请粘贴以 https:// 或 webcal:// 开头"], ["https://example.com/page", "不是 HTML 链接"], ["https://example.com/gone.ics", "这个链接打不开了"]] as const) { await link.fill(url); await add.click(); await expect(rail(page).getByRole("alert")).toContainText(message); await expect(link).toHaveValue(url); }
    // The link of the web page works too, because Outlook shows both side by side.
    await link.fill(LINK.replace(".ics", ".html")); await rail(page).getByLabel("名称（可不填）").fill("公司"); await add.click();
    await expect(card("公司")).toContainText("只能查看");
    await expect(page.locator("body")).not.toContainText("secret");
    await button(page, "返回").click();
    await expect(entries(page)).toHaveText(["公司周会", "私人日程"]);
    await expect(rail(page).locator(".calendar-entry-detail")).toHaveText("3 楼会议室");
    // Only to read, with the way to Outlook.
    await entries(page).getByText("公司周会").click();
    await expect(rail(page).locator(".calendar-reading")).toContainText("重复日程"); await expect(rail(page).locator("input, textarea")).toHaveCount(0);
    await expect(rail(page).getByRole("link", { name: "打开 Outlook" })).toHaveAttribute("href", "https://outlook.office.com/calendar/");
    await cell(page, day(1)).click(); await expect(entries(page)).toHaveText(["公司周会", "客户会"]); await button(page, "今天").click();
    // Switched off and on again, also after reopening the App.
    await button(page, "我的日历").click(); await rail(page).getByRole("switch", { name: "显示 公司" }).uncheck({ force: true }); await button(page, "返回").click();
    await expect(entries(page)).toHaveText(["私人日程"]);
    await page.reload(); await openCalendar(page, f); await expect(entries(page)).toHaveText(["私人日程"]);
    await button(page, "我的日历").click(); await rail(page).getByRole("switch", { name: "显示 公司" }).check({ force: true }); await rail(page).getByRole("switch", { name: "显示 TaroBird" }).uncheck({ force: true }); await button(page, "返回").click();
    // An entry written into a calendar that is switched off switches it on.
    await button(page, "新建日程").click(); await field(page, "标题").fill("自己的"); await button(page, "TaroBird").click(); await button(page, "保存").click();
    await expect(entries(page).getByText("自己的")).toBeVisible();
    // Unpublished meanwhile: what is known stays, and the calendar says so.
    links.files.delete(LINK); const reads = links.reads.length;
    await expect(async () => { await page.getByRole("button", { name: "刷新工作区" }).click(); await expect.poll(() => links.reads.length, { timeout: 500 }).toBeGreaterThan(reads); }).toPass({ timeout: 15_000 });
    await expect(rail(page).getByRole("alert")).toContainText("可能已经取消发布"); await expect(entries(page).getByText("公司周会")).toBeVisible();
    await rail(page).getByRole("alert").getByRole("button", { name: "查看" }).click();
    await button(page, "管理").click(); await button(page, "移除 公司").click(); await button(page, "移除").click();
    await expect(button(page, googleLogin ? "添加日历账户" : "订阅日历链接")).toBeVisible();
    await button(page, "返回").click();
    await expect(entries(page).getByText("公司周会")).toHaveCount(0); await expect(rail(page).getByRole("alert")).toHaveCount(0);
    expect(errors).toEqual([]);
  } finally { await closeHub(f); }
});

test("a double click on a day of the next month adds there, not under the turned page", async ({ browser }) => {
  const f = await makeHub("zh");
  try {
    const { page } = await device(browser, f, { now: NOW });
    await cell(page, "2027-04-02").dblclick();
    await expect(field(page, "开始日期")).toHaveValue("2027-04-02");
    await expect(rail(page).locator(".calendar-bar h3").first()).toHaveText("2027年4月");
  } finally { await closeHub(f); }
});

test("keeps the calendars and the new entry in one small capsule, however little or much the day holds", async ({ browser }) => {
  let google!: FakeGoogle;
  const f = await makeHub("zh", { google: dir => google = new FakeGoogle(dir) });
  await google.configure(); google.signIn(); google.timed("喝水", at(0, 8), at(0, 9));
  try {
    const { page } = await device(browser, f);
    const dock = rail(page).locator(".calendar-dock"), box = async () => (await dock.boundingBox())!;
    // On an empty day it lies below the large button there, also in a low window.
    await page.setViewportSize({ width: 1440, height: 760 }); await cell(page, day(1)).first().click();
    const large = (await rail(page).locator(".calendar-empty button").boundingBox())!; expect((await box()).y).toBeGreaterThanOrEqual(large.y + large.height);
    await expect(rail(page).locator(".calendar-add")).toHaveCount(0); await page.setViewportSize({ width: 1440, height: 900 }); await button(page, "今天").click();
    await expect(entries(page)).toHaveText(["喝水"]);
    const few = await box(), calendar = (await rail(page).locator(".workspace-calendar").boundingBox())!;
    expect(few.height).toBeLessThanOrEqual(52); expect(few.width).toBeLessThanOrEqual(100);
    // A connected calendar is only its mark; the name stays for a pointer and a screen reader.
    await expect(button(page, "我的日历")).toHaveAttribute("title", "我的日历"); await expect(rail(page).getByText("我的日历", { exact: true })).toHaveCount(0);
    expect(calendar.y + calendar.height - few.y - few.height).toBeLessThanOrEqual(20);
    for (let hour = 9; hour < 21; hour++) google.timed(`事项 ${hour}`, at(0, hour), at(0, hour, 30));
    await page.getByRole("button", { name: "刷新工作区" }).click(); await expect(entries(page)).toHaveCount(13);
    // It stays where it was while the day scrolls below it, and covers nothing at the end.
    expect(Math.abs((await box()).y - few.y)).toBeLessThanOrEqual(1);
    await entries(page).last().scrollIntoViewIfNeeded(); await rail(page).locator(".calendar-dock").hover();
    await page.mouse.wheel(0, 5_000);
    await expect.poll(async () => { const last = (await rail(page).locator(".calendar-hours .calendar-row.is-block").last().boundingBox())!; return (await box()).y - last.y - last.height; }).toBeGreaterThanOrEqual(0);
    await button(page, "我的日历").click(); await expect(rail(page).getByRole("switch", { name: "显示 Google" })).toBeChecked();
  } finally { await closeHub(f); }
});
