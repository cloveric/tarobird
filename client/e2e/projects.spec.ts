import { expect, test, type Locator, type Page } from "@playwright/test";
import { execFile } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import type { ProjectRepositories, ProjectWork } from "../../src/client-protocol/projects.js";
import { HubError } from "../../src/hub/store.js";
import { HubServer } from "../../src/hub/server.js";
import { clickAppAction } from "./fixtures/desktop-actions.js";
import { isPhone, mobileHome, openMobilePage, showAllRailPages, waitForClientOnline } from "./fixtures/mobile.js";
import { preparePairing } from "./fixtures/pairing-invite.js";

test.use({ serviceWorkers: "block" });
const run = promisify(execFile);
const workspace = (page: Page) => page.locator(".host-workspace:not([hidden])");
const list = (page: Page) => workspace(page).locator(".project-list");
const projectPage = (page: Page) => workspace(page).locator(".project-page");
const rail = (page: Page) => workspace(page).getByRole("group", { name: "列表排列方式", exact: true });
const repository = (name: string, daysAgo: number, fields = {}) => ({ name, fork: false, archived: false, private: false, pushedAt: Date.now() - daysAgo * 86_400_000, ...fields });

const noWork = async (): Promise<ProjectWork> => ({ pulls: [], issues: [] });

async function copyProjectLogin(page: Page, panel: Locator, host: string) {
  const command = "gh auth login --hostname github.com --web --skip-ssh-key";
  const writes: string[] = [];
  await page.exposeFunction("recordProjectCopy", (text: string) => { writes.push(text); });
  await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { configurable: true,
    value: { writeText: (window as Window & { recordProjectCopy?: (text: string) => Promise<void> }).recordProjectCopy } }));
  await panel.getByRole("button", { name: "连接 GitHub", exact: true }).click();
  await expect(panel.locator(".project-gh-help")).toContainText(host);
  await expect(panel.locator(".project-gh-help code")).toHaveText(command);
  // A paired Host at a loopback address is still remote to the browser.
  await expect(panel.getByRole("button", { name: "在本机登录" })).toHaveCount(0);
  expect(writes).toEqual([]);
  await panel.getByRole("button", { name: "复制登录命令" }).click();
  await expect(panel.getByText("已复制", { exact: true })).toBeVisible();
  expect(writes).toEqual([command]);
}

async function pair(page: Page, hub: HubServer, name: string, add = false) {
  await hub.profile.update({ name, revision: (await hub.profile.read()).revision });
  if (add && isPhone(page)) {
    await openMobilePage(page, "me");
    await mobileHome(page).getByRole("button", { name: "设备与网络", exact: true }).click();
    await page.getByRole("button", { name: "连接另一台电脑", exact: true }).click();
  } else if (add) await clickAppAction(page, "连接另一台主机", workspace(page).getByRole("button", { name: "连接另一台主机", exact: true }));
  else await page.goto(hub.url);
  await page.getByLabel("主机名称", { exact: true }).fill(name);
  await page.getByLabel("Hub 地址", { exact: true }).fill(hub.url);
  await preparePairing(page, hub);
  await page.getByRole("button", { name: "配对此设备", exact: true }).click();
  await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner");
  await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" });
  await waitForClientOnline(page);
}

test("projects collect conversations, groups and Teamwork from every Host by repository", async ({ page }) => {
  test.setTimeout(120_000);
  const root = await mkdtemp(path.join(os.tmpdir(), "projects-"));
  const github = { value: { login: "octo", repositories: [repository("octo/demo", 0), repository("octo/site", 3), repository("octo/old", 900, { archived: true }), repository("team/api", 1)], truncated: false } as ProjectRepositories, signedOut: true };
  let releaseAlpha = () => {}, releaseBravo = () => {}, reverse = false;
  const holdAlpha = new Promise<void>(resolve => { releaseAlpha = resolve; });
  const holdBravo = new Promise<void>(resolve => { releaseBravo = resolve; });
  const a = await HubServer.start({ stateDir: path.join(root, "a"), clientDir: path.resolve("dist"), githubCli: { repositories: async () => { await holdAlpha; if (github.signedOut) throw new HubError("github_cli_signed_out", 409); return github.value; }, work: noWork } });
  const b = await HubServer.start({ stateDir: path.join(root, "b"), origins: [a.url], githubCli: { repositories: async () => { if (reverse) await holdBravo; throw new HubError("github_cli_missing", 409); }, work: noWork } });
  try {
    const checkout = path.join(root, "checkout");
    await run("git", ["init", "-q", checkout]);
    await run("git", ["-C", checkout, "remote", "add", "origin", "git@github.com:octo/demo.git"]);
    for (const hub of [a, b]) await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES('writer','Writer','x',1,'codex')");
    await a.store.createConversation("owner", ["writer"], "Fix login", "login", { workspacePath: checkout });
    const release = await b.store.createConversation("owner", ["writer"], "Release notes", "notes", { workspacePath: checkout });
    await b.store.publishBotMessage("writer", { conversationId: release.id, blocks: [{ type: "text", text: "Draft is ready" }], status: "complete" });
    const outside = await a.store.createConversation("owner", ["writer"], "Unrelated chat", "unrelated");
    await b.store.createConversation("owner", ["writer"], "Launch group", "group", { type: "group" });
    const flow = await b.teamworks.create("owner", { config: { name: "Nightly checks", nodes: [], edges: [] } });
    await page.setViewportSize({ width: 1360, height: 860 });
    await pair(page, a, "Fixture Alpha");
    await pair(page, b, "Fixture Bravo", true);

    // Between 按 Bot and 最近; the page explains itself while there is no project.
    await expect(rail(page).getByRole("button").filter({ hasText: /^(按对话|按 Bot|按项目|最近|全览)$/ })).toHaveText(["按对话", "按 Bot", "按项目", "最近", "全览"]);
    await rail(page).getByRole("button", { name: "按项目", exact: true }).click();
    await expect(projectPage(page).getByRole("heading", { name: "按 GitHub 项目整理对话", exact: true })).toBeVisible();
    // Force both arrival orders: the Host where signing in is enough should be suggested first.
    const reply = (hub: HubServer) => page.waitForResponse(response => response.url() === hub.url + "/api/projects/repositories" && response.status() === 409);
    const [first] = await Promise.all([reply(b), projectPage(page).getByRole("button", { name: "选择仓库", exact: true }).click()]);
    await first.finished();
    releaseAlpha();
    // A signed-out GitHub CLI says so; repositories in use can still be picked.
    const picker = page.getByRole("dialog", { name: "选择要管理的仓库", exact: true });
    await expect(picker.getByRole("alert").first()).toContainText("Fixture Alpha 上的 GitHub CLI 还没有登录");
    await expect(picker.locator("[data-repository='octo/demo']")).toContainText("2 个对话");
    await expect(picker.getByRole("alert").last()).toContainText("Fixture Bravo 上没有安装");
    await expect(picker.getByRole("link", { name: "安装 GitHub CLI" })).toHaveAttribute("href", "https://cli.github.com/");
    await copyProjectLogin(page, picker, "Fixture Alpha");
    const demo = picker.locator("[data-repository='octo/demo'] input");
    await demo.check();
    reverse = true;
    const [second] = await Promise.all([reply(a), picker.getByRole("button", { name: "重试", exact: true }).click()]);
    await second.finished();
    releaseBravo();
    await expect(picker.getByRole("alert").first()).toContainText("Fixture Alpha 上的 GitHub CLI 还没有登录");
    await expect(demo).toBeChecked();
    github.signedOut = false;
    await picker.getByRole("button", { name: "重试", exact: true }).click();
    await expect(picker.getByText("Fixture Alpha 已连接 GitHub")).toBeVisible();
    await expect(picker.getByRole("alert")).toContainText("Fixture Bravo 上没有安装");
    await expect(picker.getByRole("button", { name: "连接 GitHub" })).toHaveCount(0);
    await expect(demo).toBeChecked();
    // The signed-in account's repositories first, without archived ones.
    await expect(picker.locator("[data-repository]")).toHaveCount(2);
    await picker.getByRole("button", { name: "显示", exact: true }).click();
    await expect(picker.locator("[data-repository='octo/old']")).toContainText("已归档");
    await picker.getByLabel("仓库所有者", { exact: true }).selectOption({ label: "team" });
    await expect(picker.locator("[data-repository]")).toHaveCount(1);
    await picker.getByLabel("仓库所有者", { exact: true }).selectOption({ label: "全部所有者" });
    await expect(demo).toBeChecked();
    await picker.locator("[data-repository='octo/site']").click();
    await picker.getByRole("button", { name: "添加 2 个", exact: true }).click();

    // Both Hosts' conversations in that repository, each with its Host.
    const rows = projectPage(page).locator(".project-rows > li");
    await expect(projectPage(page).getByRole("heading", { name: "demo", exact: true })).toBeVisible();
    await expect(rows).toHaveCount(2);
    await expect(rows.filter({ hasText: "Fix login" })).toContainText("Fixture Alpha");
    await expect(rows.filter({ hasText: "Release notes" })).toContainText("Fixture Bravo");
    await expect(list(page).locator(".project-group")).toHaveCount(2);
    await expect(list(page).locator(".project-item").filter({ hasText: "Release notes" })).toContainText("Fixture Bravo");

    // Groups and Teamwork are added by hand.
    await projectPage(page).getByRole("button", { name: "新建", exact: true }).click();
    await projectPage(page).getByRole("button", { name: "加入已有的…", exact: true }).click();
    const adding = page.getByRole("dialog", { name: "加入「demo」", exact: true });
    await expect(adding.locator("[data-item]")).toHaveCount(3);
    await adding.locator("[data-item]").filter({ hasText: "Launch group" }).click();
    await adding.locator("[data-item]").filter({ hasText: "Nightly checks" }).click();
    await adding.getByRole("button", { name: "加入 2 个", exact: true }).click();
    await expect(rows).toHaveCount(4);
    await projectPage(page).getByRole("button", { name: /^TeamWork/ }).click();
    await expect(rows).toHaveCount(1);
    await expect(rows).toContainText("Nightly checks");

    // Both Hosts keep the projects.
    for (const hub of [a, b]) await expect.poll(async () => JSON.stringify(await hub.store.db.all("SELECT value FROM meta WHERE key='projects:owner'"))).toContain(flow.id);

    // Only messages inside the projects count. A new message updates a folded
    // project without making its ordinary expanded state permanent.
    const filters = workspace(page).getByRole("group", { name: "筛选项目", exact: true });
    const unread = filters.getByRole("button", { name: /^未读/ });
    await list(page).getByRole("button", { name: "收起「demo」" }).click();
    await expect(list(page).locator(".project-item")).toHaveCount(0);
    const before = Number((await unread.locator(".sidebar-unread-total").allTextContents())[0] ?? 0);
    for (const [hub, id] of [[a, outside.id], [b, release.id]] as const) {
      await hub.store.publishBotMessage("writer", { conversationId: id, blocks: [{ type: "text", text: "Ready for review" }], status: "complete" });
    }
    await expect(unread.locator(".sidebar-unread-total")).toHaveText(String(before + 1));
    await unread.click();
    await expect(list(page).locator(".project-group")).toHaveCount(1);
    await expect(list(page).locator(".project-item")).toHaveCount(1);
    await expect(list(page).locator(".project-item")).toContainText("Release notes");
    await filters.getByRole("button", { name: "全部", exact: true }).click();
    await expect(list(page).locator(".project-item")).toHaveCount(0);
    await list(page).getByRole("button", { name: "展开「demo」" }).click();
    await unread.click();

    // Opening a conversation keeps the list; another Host's workspace shows the same one.
    await list(page).locator(".project-item").filter({ hasText: "Release notes" }).click();
    await expect(workspace(page).getByRole("heading", { name: "Release notes", exact: true })).toBeVisible();
    await expect(projectPage(page)).toHaveCount(0);
    await expect(unread).toHaveAttribute("aria-pressed", "true");
    await expect(unread.locator(".sidebar-unread-total")).toHaveCount(0);
    await expect(list(page).locator(".project-item")).toHaveCount(0);
    await filters.getByRole("button", { name: "全部", exact: true }).click();
    await expect(list(page).locator(".project-item[aria-current=page]")).toContainText("Release notes");

    // A new group from the project belongs to it; cancelling returns to the project.
    await list(page).locator(".project-group-name").filter({ hasText: "demo" }).click();
    await projectPage(page).getByRole("button", { name: "新建", exact: true }).click();
    await projectPage(page).getByRole("button", { name: "新群组", exact: true }).click();
    await page.getByRole("dialog", { name: "选择运行主机", exact: true }).getByRole("button", { name: /Fixture Alpha/ }).click();
    const creation = page.getByRole("dialog").filter({ visible: true });
    await expect(creation).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(creation).toHaveCount(0);
    await expect(projectPage(page).getByRole("heading", { name: "demo", exact: true })).toBeVisible();
    await projectPage(page).getByRole("button", { name: "新建", exact: true }).click();
    await projectPage(page).getByRole("button", { name: "新群组", exact: true }).click();
    await page.getByRole("dialog", { name: "选择运行主机", exact: true }).getByRole("button", { name: /Fixture Alpha/ }).click();
    const group = page.getByRole("dialog", { name: "新建群组", exact: true });
    await group.getByPlaceholder("为这段对话起个名字").fill("Review group");
    await group.getByRole("checkbox").first().check();
    await group.getByRole("button", { name: "创建群组", exact: true }).click();
    await expect(workspace(page).getByRole("heading", { name: "Review group", exact: true })).toBeVisible();
    await expect(list(page).locator(".project-group[aria-label=demo] .project-item").filter({ hasText: "Review group" })).toHaveAttribute("aria-current", "page");
    // So does a new Teamwork once it is saved; closing it returns to the project.
    await list(page).locator(".project-group-name").filter({ hasText: "demo" }).click();
    await projectPage(page).getByRole("button", { name: "新建", exact: true }).click();
    await projectPage(page).getByRole("button", { name: "新 TeamWork", exact: true }).click();
    await page.getByRole("textbox", { name: "工作流名称", exact: true }).fill("Weekly review");
    await page.getByRole("button", { name: "保存", exact: true }).click();
    await expect.poll(async () => (await Promise.all([a, b].map(hub => hub.teamworks.list("owner")))).flat().map(item => item.name).sort()).toEqual(["Nightly checks", "Weekly review"]);
    await page.locator(".teamwork-topbar").getByRole("button", { name: "返回聊天", exact: true }).click();
    await expect(rows.filter({ hasText: "Weekly review" })).toHaveCount(1);
    await expect(rows).toHaveCount(6);

    // Taking out a conversation that belongs through its folder lasts.
    await rows.filter({ hasText: "Fix login" }).getByRole("button", { name: "「Fix login」的选项", exact: true }).click();
    await projectPage(page).getByRole("button", { name: "移出项目", exact: true }).click();
    await expect(rows).toHaveCount(5);
    await page.reload();
    await waitForClientOnline(page);
    await expect(list(page).locator(".project-group")).toHaveCount(2);
    await list(page).locator(".project-group-name").filter({ hasText: "demo" }).click();
    await expect(rows).toHaveCount(5);
    await expect(rows.filter({ hasText: "Fix login" })).toHaveCount(0);

    // Search narrows projects and what is in them.
    await workspace(page).getByLabel("查找项目或对话", { exact: true }).fill("launch");
    await expect(list(page).locator(".project-item")).toHaveCount(1);
    await workspace(page).getByRole("button", { name: "清除查找", exact: true }).click();

    // Removing a project removes the grouping only.
    await projectPage(page).getByRole("button", { name: "项目选项", exact: true }).click();
    await projectPage(page).getByRole("button", { name: "移除项目…", exact: true }).click();
    await page.getByRole("dialog", { name: "移除项目「demo」？", exact: true }).getByRole("button", { name: "移除项目", exact: true }).click();
    await expect(list(page).locator(".project-group")).toHaveCount(1);
    expect((await b.store.conversations("owner")).map(chat => chat.title)).toContain("Release notes");
    for (const hub of [a, b]) await expect.poll(async () => JSON.stringify(await hub.store.db.all("SELECT value FROM meta WHERE key='projects:owner'"))).toContain("removed");

    // Choosing the same checkout again is a fresh group. No old exclusions or manual links carry over.
    await workspace(page).getByRole("button", { name: "添加项目", exact: true }).click();
    await picker.locator("[data-repository='octo/demo']").click();
    await picker.getByRole("button", { name: "添加", exact: true }).click();
    await expect(projectPage(page).getByRole("heading", { name: "demo", exact: true })).toBeVisible();
    await expect(rows).toHaveCount(2);
    await expect(rows.filter({ hasText: "Fix login" })).toHaveCount(1);
    await expect(rows.filter({ hasText: "Release notes" })).toHaveCount(1);
    expect((await b.teamworks.list("owner")).map(item => item.name)).toContain("Nightly checks");
    expect((await b.store.conversations("owner")).map(chat => chat.title)).toContain("Launch group");
    expect((await run("git", ["-C", checkout, "remote", "get-url", "origin"])).stdout.trim()).toBe("git@github.com:octo/demo.git");

    // The ninth match stays accessible without leaving the filtered list.
    const reviews = [];
    for (let index = 0; index < 9; index++) {
      reviews.push(await a.store.createConversation("owner", ["writer"], `Review ${index}`, `review_${index}`, { workspacePath: checkout }));
    }
    // Direct store setup skips the server's conversation broadcast. Refresh the
    // directory before publishing messages so all nine chats are known.
    await page.reload();
    await waitForClientOnline(page);
    await expect(list(page).locator(".project-group-name").filter({ hasText: "demo" }).locator(".project-count")).toHaveText("11");
    for (const chat of reviews) {
      await a.store.publishBotMessage("writer", { conversationId: chat.id, blocks: [{ type: "text", text: "Ready" }], status: "complete" });
    }
    await unread.click();
    await workspace(page).getByLabel("查找项目或对话", { exact: true }).fill("Review");
    const matches = list(page).locator(".project-item");
    const more = list(page).getByRole("button", { name: "查看全部 9 个", exact: true });
    await expect(more).toBeVisible({ timeout: 10_000 });
    await expect(matches).toHaveCount(8);
    await more.click();
    await expect(matches).toHaveCount(9);
    await expect(unread).toHaveAttribute("aria-pressed", "true");
    await expect(matches.filter({ hasText: "Review" })).toHaveCount(9);

    await rail(page).getByRole("button", { name: "按对话", exact: true }).click();
    await expect(list(page)).toHaveCount(0);
    await expect(projectPage(page)).toHaveCount(0);
  } finally { releaseAlpha(); releaseBravo(); await page.close(); await b.close(); await a.close(); await rm(root, { recursive: true, force: true }); }
});

test("a project shows its open pull requests and Issues, and hands them to a conversation", async ({ page }) => {
  test.setTimeout(120_000);
  const root = await mkdtemp(path.join(os.tmpdir(), "project-work-")), at = Date.now();
  const github: { problem?: string; value: ProjectWork } = { problem: "github_cli_signed_out", value: {
    pulls: [{ number: 21, title: "Sign in again after a restart", state: "ready", updatedAt: at }, { number: 22, title: "Shorten the release notes", state: "conflict", updatedAt: at - 9_000 },
      { number: 23, title: "Update a dependency", state: "conflict", updatedAt: at - 10_000 }, { number: 24, title: "Try a new layout", state: "draft", updatedAt: at - 11_000 }],
    issues: [{ number: 7, title: "Broken link on the first page", updatedAt: at }, { number: 8, title: "Slow start", updatedAt: at - 1_000 }],
  } };
  const a = await HubServer.start({ stateDir: path.join(root, "a"), clientDir: path.resolve("dist"), githubCli: { repositories: async () => { throw new HubError("github_cli_missing", 409); }, work: async () => { throw new HubError("github_cli_missing", 409); } } });
  const b = await HubServer.start({ stateDir: path.join(root, "b"), origins: [a.url], githubCli: { repositories: async () => ({ login: "octo", repositories: [repository("octo/demo", 0)], truncated: false }), work: async () => { if (github.problem) throw new HubError(github.problem, 409); return github.value; } } });
  try {
    const checkout = path.join(root, "checkout");
    await run("git", ["init", "-q", checkout]);
    await run("git", ["-C", checkout, "remote", "add", "origin", "https://github.com/octo/demo.git"]);
    for (const hub of [a, b]) await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES('writer','Writer','x',1,'codex')");
    const say = async (hub: HubServer, title: string, text: string) => {
      const chat = await hub.store.createConversation("owner", ["writer"], title, title, { workspacePath: checkout });
      await hub.store.publishBotMessage("writer", { conversationId: chat.id, blocks: [{ type: "text", text }], status: "complete" });
      return chat;
    };
    const login = await say(a, "Fix login", "Opened https://github.com/octo/demo/pull/21");
    const notes = await say(b, "Release notes", "Opened https://github.com/octo/demo/pull/22");
    for (let index = 0; index < 10; index++) await say(a, `Older chat ${index}`, "Done");
    await page.setViewportSize({ width: 1360, height: 860 });
    await pair(page, a, "Fixture Alpha");
    await pair(page, b, "Fixture Bravo", true);
    await rail(page).getByRole("button", { name: "按项目", exact: true }).click();
    await projectPage(page).getByRole("button", { name: "选择仓库", exact: true }).click();
    const picker = page.getByRole("dialog", { name: "选择要管理的仓库", exact: true });
    await picker.locator("[data-repository='octo/demo']").click();
    await picker.getByRole("button", { name: "添加", exact: true }).click();

    // One Host without the GitHub CLI and one that is signed out: the second is worth fixing.
    await expect(projectPage(page).getByRole("alert")).toContainText("Fixture Bravo 上的 GitHub CLI 还没有登录");
    await copyProjectLogin(page, projectPage(page), "Fixture Bravo");
    github.problem = "github_cli_failed";
    await projectPage(page).getByRole("button", { name: "重试", exact: true }).click();
    await expect(projectPage(page).getByRole("alert")).toContainText("Fixture Bravo 无法读取 octo/demo");
    await expect(projectPage(page).getByRole("alert")).toContainText("仓库权限");
    await expect(projectPage(page).getByRole("button", { name: "连接 GitHub" })).toHaveCount(0);
    github.problem = undefined;
    await projectPage(page).getByRole("button", { name: "重试", exact: true }).click();
    const work = (number: number) => projectPage(page).locator(`[data-work="octo/demo#${number}"]`);
    const pulls = projectPage(page).getByRole("region", { name: "PR", exact: true });
    // Conflicts first, three to begin with; each with the conversation that made it, on either Host.
    await expect(pulls.locator("li")).toHaveCount(3);
    expect(await pulls.locator("li").evaluateAll(items => items.map(item => (item as HTMLElement).dataset.work))).toEqual(["octo/demo#22", "octo/demo#23", "octo/demo#21"]);
    await expect(projectPage(page).getByRole("alert")).toHaveCount(0);
    await expect(work(21)).toContainText("Fix login"); await expect(work(21)).toContainText("可合并");
    await expect(work(22)).toContainText("Release notes"); await expect(work(22)).toContainText("有冲突");
    await expect(work(21).getByRole("link", { name: "在 GitHub 打开 #21", exact: true })).toHaveAttribute("href", "https://github.com/octo/demo/pull/21");
    await pulls.getByRole("button", { name: "查看全部", exact: true }).click();
    await expect(work(24)).toContainText("草稿");
    // A long list of conversations is cut so that this stays in reach; its rows name their pull request.
    const rows = projectPage(page).locator(".project-rows > li[data-item]");
    await expect(rows).toHaveCount(8);
    await projectPage(page).getByRole("button", { name: "查看全部 12 个", exact: true }).click();
    await expect(rows).toHaveCount(12);
    await expect(rows.filter({ hasText: "Fix login" }).locator(".project-row-pulls")).toHaveText("#21");

    // A conflict goes back to its conversation, as a request in the message box.
    const box = workspace(page).getByRole("textbox", { name: "消息", exact: true });
    const back = () => list(page).locator(".project-group-name").filter({ hasText: "demo" }).click();
    await work(22).getByRole("button", { name: "让它处理 #22", exact: true }).click();
    await expect(workspace(page).getByRole("heading", { name: "Release notes", exact: true })).toBeVisible();
    await expect(box).toHaveValue("这个 PR 和目标分支有冲突，请解决：Shorten the release notes\nhttps://github.com/octo/demo/pull/22");
    expect(await b.store.db.all("SELECT id FROM messages WHERE conversation_id=? AND author_type='user'", [notes.id])).toHaveLength(0);

    // An Issue joins what is already written there; doing it twice does not repeat it.
    await back();
    await work(21).locator(".project-work-owner").click();
    await expect(workspace(page).getByRole("heading", { name: "Fix login", exact: true })).toBeVisible();
    await box.fill("Look at this first.");
    const request = "请处理这个 Issue：Broken link on the first page\nhttps://github.com/octo/demo/issues/7";
    for (let turn = 0; turn < 2; turn++) {
      await back();
      await work(7).getByRole("button", { name: "指派 #7", exact: true }).click();
      const menu = page.getByRole("group", { name: "交给项目里的对话", exact: true });
      await expect(menu.getByRole("button").filter({ hasText: "Release notes" })).toContainText("Fixture Bravo");
      await menu.getByRole("button").filter({ hasText: "Fix login" }).click();
      await expect(box).toHaveValue(`Look at this first.\n\n${request}`);
    }
    await expect(box).toBeFocused();
    await box.press("Enter");
    await expect.poll(async () => JSON.stringify(await a.store.db.all("SELECT blocks_json FROM messages WHERE conversation_id=? AND author_type='user'", [login.id]))).toContain("issues/7");
    // Once sent, the Issue names the conversation that has it.
    await back();
    await expect(work(7).locator(".project-work-owner")).toHaveText("Fix login");
    await expect(work(8).locator(".project-work-owner")).toHaveCount(0);

    // Or a new conversation, which joins the project.
    await work(8).getByRole("button", { name: "指派 #8", exact: true }).click();
    await page.getByRole("group", { name: "交给项目里的对话", exact: true }).getByRole("button", { name: /^新开对话…/ }).click();
    const creation = page.getByRole("dialog", { name: "新建对话", exact: true });
    await creation.locator(".creation-host-rail").getByRole("button", { name: /Fixture Bravo/ }).click();
    await creation.getByRole("checkbox", { name: "Writer" }).check();
    await creation.getByRole("button", { name: "创建对话", exact: true }).click();
    await expect(box).toHaveValue("请处理这个 Issue：Slow start\nhttps://github.com/octo/demo/issues/8");
    await expect(list(page).locator(".project-count")).toHaveText("13");
  } finally { await page.close(); await b.close(); await a.close(); await rm(root, { recursive: true, force: true }); }
});

test("project conversation menus target the clicked Host and chat without navigating", async ({ page }) => {
  test.setTimeout(90_000);
  const root = await mkdtemp(path.join(os.tmpdir(), "project-menus-"));
  const githubCli = {
    repositories: async () => ({ login: "octo", repositories: [repository("octo/demo", 0)], truncated: false }),
    work: async (): Promise<ProjectWork> => ({
      pulls: [{ number: 21, title: "Sign in", state: "conflict", updatedAt: Date.now() }],
      issues: [{ number: 7, title: "Docs", updatedAt: Date.now() }],
    }),
  };
  const a = await HubServer.start({ stateDir: path.join(root, "a"), clientDir: path.resolve("dist"), githubCli });
  const b = await HubServer.start({ stateDir: path.join(root, "b"), origins: [a.url], githubCli });
  try {
    const checkout = path.join(root, "checkout");
    await run("git", ["init", "-q", checkout]);
    await run("git", ["-C", checkout, "remote", "add", "origin", "https://github.com/octo/demo.git"]);
    for (const hub of [a, b]) {
      await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES('writer','Writer','x',1,'codex')");
      await hub.store.db.run("INSERT INTO conversations(id,type,title,owner_id,created_at,client_action_id,workspace_path) VALUES('same_chat','direct','Review','owner',?,'same',?)", [Date.now(), checkout]);
      await hub.store.db.run("INSERT INTO conversation_members VALUES('same_chat','user','owner',0),('same_chat','bot','writer',0)");
    }
    await b.store.publishBotMessage("writer", { conversationId: "same_chat", blocks: [{ type: "text", text: "https://github.com/octo/demo/pull/21" }], status: "complete" });
    await b.store.publishBotMessage("writer", { conversationId: "same_chat", blocks: [{ type: "text", text: "Checking" }], status: "streaming" });
    const other = await a.store.createConversation("owner", ["writer"], "Shared", "other");
    await a.store.db.run("INSERT INTO users(id,name,role) VALUES('another','Another','member')");
    await a.store.db.run("UPDATE conversations SET owner_id='another' WHERE id=?", [other.id]);
    const group = await a.store.createConversation("owner", ["writer"], "Outside", "group", { type: "group" });
    const topic = await a.store.createConversation("owner", [], "Topic", "topic", { parentId: group.id });
    await a.store.sendMessage("owner", { conversationId: topic.id, clientMsgId: "issue", text: "https://github.com/octo/demo/issues/7", attachments: [] });
    await pair(page, a, "Fixture Alpha");
    await pair(page, b, "Fixture Bravo", true);
    await rail(page).getByRole("button", { name: "按项目", exact: true }).click();
    await projectPage(page).getByRole("button", { name: "选择仓库", exact: true }).click();
    const picker = page.getByRole("dialog", { name: "选择要管理的仓库", exact: true });
    await picker.locator("[data-repository='octo/demo']").click();
    await picker.getByRole("button", { name: "添加", exact: true }).click();
    const alpha = list(page).locator(".project-item").filter({ hasText: "Fixture Alpha" });
    const bravo = list(page).locator(".project-item").filter({ hasText: "Fixture Bravo" });
    const detail = projectPage(page).locator(".project-row").filter({ hasText: "Fixture Bravo" });
    const menu = page.getByRole("menu", { name: "对话操作", exact: true });
    const shortcut = workspace(page).locator(".desktop-rail-shortcut[data-shortcut-conversation-id='same_chat']");
    const back = () => list(page).locator(".project-group-name").click();
    await expect(detail).toContainText("工作中");
    await expect(projectPage(page).locator(".project-row").filter({ hasText: "Fixture Alpha" })).toContainText("空闲");

    // The project itself and the row's ellipsis keep their own actions.
    await list(page).locator(".project-group-name").click({ button: "right" });
    await expect(menu).toHaveCount(0);
    await projectPage(page).getByRole("button", { name: "项目选项" }).click();
    await expect(projectPage(page).getByText("管理仓库…")).toBeVisible();
    await page.keyboard.press("Escape");
    await detail.locator("..").locator(".project-row-more").click();
    await expect(projectPage(page).getByText("移出项目")).toBeVisible();
    await page.keyboard.press("Escape");

    // The same id and title on two Hosts must never fall back to the current selection.
    await alpha.click();
    await expect(alpha).toHaveAttribute("aria-current", "page");
    await bravo.locator(".project-picture .profile-avatar").click({ button: "right" });
    await expect(menu.getByRole("menuitem")).toHaveText(["固定到侧边栏", "重命名F2"]);
    await menu.getByText("固定到侧边栏").click();
    await expect(shortcut).toHaveAttribute("data-shortcut-host-id", (await bravo.locator("..").getAttribute("data-host-id"))!);
    await expect(alpha).toHaveAttribute("aria-current", "page");
    await bravo.click({ button: "right" });
    await menu.getByText("重命名").click();
    const dialog = page.getByRole("dialog", { name: "重命名对话" });
    await expect(dialog).toContainText("Fixture Bravo");
    await dialog.getByRole("textbox").fill("Cancelled");
    await dialog.getByText("取消").click();
    await expect(bravo).toContainText("Review");
    await expect(alpha).toHaveAttribute("aria-current", "page");
    await back();
    await detail.locator(".project-picture .profile-avatar").click({ button: "right" });
    await menu.getByText("重命名").click();
    await dialog.getByRole("textbox").fill("Revised");
    await dialog.getByText("保存").click();
    await expect(dialog).toHaveCount(0);
    await expect(detail).toContainText("Revised");
    await expect(shortcut).toHaveAttribute("title", /^Revised/);
    expect((await a.store.conversations("owner")).find(chat => chat.id === "same_chat")!.title).toBe("Review");
    expect((await b.store.conversations("owner"))[0]!.title).toBe("Revised");
    await page.reload();
    await waitForClientOnline(page);
    await expect(shortcut).toHaveAttribute("title", /^Revised/);
    await back();
    await expect(detail).toContainText("Revised");
    const owner = projectPage(page).locator('[data-work="octo/demo#21"] .project-work-owner');
    await projectPage(page).getByRole("button", { name: "让它处理 #21" }).click({ button: "right" });
    await expect(menu.getByText("取消固定")).toBeVisible();
    await page.keyboard.press("Escape");
    await owner.locator(".project-picture .profile-avatar").click({ button: "right" });
    await menu.getByText("取消固定").click();
    await expect(shortcut).toHaveCount(0);

    // Work links can refer to a topic whose picture is its parent group.
    const issue = projectPage(page).locator('[data-work="octo/demo#7"]');
    await issue.locator(".project-work-owner").click({ button: "right" });
    await menu.getByText("重命名").click();
    const topicDialog = page.getByRole("dialog", { name: "重命名话题" });
    await expect(topicDialog.getByRole("textbox")).toHaveValue("Topic");
    await topicDialog.getByText("取消").click();
    await issue.getByRole("button", { name: "指派 #7" }).click();
    await page.locator(".project-assign [data-item]").filter({ hasText: "Revised" }).click({ button: "right" });
    await expect(menu).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(issue.getByRole("button", { name: "指派 #7" })).toBeFocused();

    // The right edge of the row leaves less than one menu width.
    const bounds = (await detail.boundingBox())!;
    await detail.click({ button: "right", position: { x: bounds.width - 5, y: bounds.height / 2 } });
    await expect(menu).toBeInViewport({ ratio: 1 });
    await projectPage(page).getByRole("heading", { name: "demo", exact: true }).click();
    await expect(menu).toHaveCount(0);
    await detail.press("Shift+F10");
    await expect(menu).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(detail).toBeFocused();
    await detail.press("F2");
    await expect(dialog).toContainText("Fixture Bravo");
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);

    // A menu in a native modal must stay interactive and leave checkboxes alone.
    await projectPage(page).getByRole("button", { name: "新建", exact: true }).click();
    await projectPage(page).getByText("加入已有的…").click();
    const add = page.getByRole("dialog", { name: "加入「demo」" });
    const shared = add.locator("[data-item]").filter({ hasText: "Shared" });
    await shared.locator(".project-picture .profile-avatar").click({ button: "right" });
    await expect(menu.getByText("重命名")).toBeDisabled();
    await page.keyboard.press("Escape");
    await expect(shared.getByRole("checkbox")).not.toBeChecked();
    await add.locator("[data-item]").filter({ hasText: "Outside" }).click({ button: "right" });
    await page.getByRole("menu", { name: "群组操作" }).getByText("重命名群组").click();
    await expect(dialog.getByRole("textbox")).toHaveValue("Outside");
    await dialog.getByText("取消").click();
    await expect(add.getByRole("checkbox", { checked: true })).toHaveCount(0);
    await page.keyboard.press("Escape");
    await expect(add).toHaveCount(0);
    await owner.click();
    await expect(bravo).toHaveAttribute("aria-current", "page");
    await expect(workspace(page).getByRole("textbox", { name: "消息", exact: true })).toHaveValue("");
    await page.reload();
    await waitForClientOnline(page);
    await expect(bravo).toContainText("Revised");
    await expect(shortcut).toHaveCount(0);

    await alpha.click();
    await bravo.click({ button: "right" });
    await expect(menu.getByText("重命名")).toBeEnabled();
    await b.close();
    await expect(menu.getByText("重命名")).toBeDisabled();
    await expect(menu.getByText("连接恢复后即可操作")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(menu).toHaveCount(0);
    await expect(alpha).toHaveAttribute("aria-current", "page");
  } finally { await page.close(); await b.close(); await a.close(); await rm(root, { recursive: true, force: true }); }
});

test.describe("phone projects", () => {
  test.use({ hasTouch: true, viewport: { width: 344, height: 780 } });

  test("pick a repository, open its chat, return, and read issues and PRs", async ({ page }) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "phone-projects-"));
    let signedOut = true;
    const at = Date.now(), long = "octo/a-very-long-name-for-a-repository";
    const hub = await HubServer.start({ stateDir: path.join(root, "host"), clientDir: path.resolve("dist"), githubCli: {
      repositories: async () => {
        if (signedOut) throw new HubError("github_cli_signed_out", 409);
        return { login: "octo", repositories: [repository("octo/demo", 0), repository(long, 1)], truncated: false };
      },
      work: async () => ({ pulls: [{ number: 21, title: "Polish layout", state: "ready", updatedAt: at }], issues: [{ number: 8, title: "Slow start", updatedAt: at }] }),
    } });
    try {
      const checkout = path.join(root, "demo");
      await run("git", ["init", "-q", checkout]);
      await run("git", ["-C", checkout, "remote", "add", "origin", "git@github.com:octo/demo.git"]);
      await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES('writer','Writer','x',1,'codex')");
      const login = await hub.store.createConversation("owner", ["writer"], "Fix login", "login", { workspacePath: checkout });
      await hub.store.publishBotMessage("writer", { conversationId: login.id, blocks: [{ type: "text", text: "Looking at the form" }], status: "streaming" });
      await hub.store.createConversation("owner", ["writer"], "Unrelated chat", "other");
      await pair(page, hub, "Fixture");
      const button = (name: string) => page.getByRole("button", { name, exact: true });
      await showAllRailPages(page);
      await button("按项目").click();
      await button("选择仓库").click();
      const dialog = page.getByRole("dialog", { name: "选择要管理的仓库" });
      await expect(dialog).toBeVisible();
      expect((await dialog.boundingBox())!.height).toBe(780);
      await copyProjectLogin(page, dialog, "Fixture");
      expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
      signedOut = false;
      await button("重试").click();
      await expect(dialog.getByText("Fixture 已连接 GitHub")).toBeVisible();
      await expect(button("连接 GitHub")).toHaveCount(0);
      for (const repo of ["octo/demo", long]) await dialog.locator(`[data-repository="${repo}"] input`).check();
      await button("添加 2 个").click();
      const panel = page.locator(".mobile-projects:visible");
      await expect(panel.getByText("Fix login", { exact: true })).toBeVisible();
      await expect(panel.getByText("Unrelated chat")).toHaveCount(0);
      // The wrapper around the mark is inline here, so the mark has to keep its own size.
      const mark = panel.locator('.project-state-mark[data-state="working"]');
      expect(await mark.evaluate((node: HTMLElement) => [node.offsetWidth, node.offsetHeight])).toEqual([8, 8]);
      // The wider animation should overflow the slot equally on both sides.
      const offset = await mark.locator(".busy-mark").evaluate(icon => {
        const slot = icon.parentElement!.getBoundingClientRect();
        const box = icon.getBoundingClientRect();
        return [(box.left + box.right - slot.left - slot.right) / 2, (box.top + box.bottom - slot.top - slot.bottom) / 2];
      });
      expect(offset[0]).toBeCloseTo(0, 0);
      expect(offset[1]).toBeCloseTo(0, 0);
      await panel.getByText("Fix login").click();
      await button("打开会话列表").click();
      await expect(panel.getByText("octo/demo")).toBeVisible();
      await button("Issue 1").click();
      await expect(panel.getByRole("link", { name: /Slow start/ })).toHaveAttribute("href", "https://github.com/octo/demo/issues/8");
      await button("PR 1").click();
      await expect(panel.getByRole("link", { name: /Polish layout/ })).toHaveAttribute("href", "https://github.com/octo/demo/pull/21");
      await page.setViewportSize({ width: 850, height: 258 });
      await expect(panel.getByRole("link", { name: /Polish layout/ })).toBeVisible();
      await button("Issue 1").click();
      await expect(panel.getByRole("link", { name: /Slow start/ })).toBeInViewport();
      await page.setViewportSize({ width: 344, height: 780 });
      await expect(panel.getByRole("link", { name: /Slow start/ })).toBeVisible();
      await button("返回项目列表").click();
      const search = panel.getByRole("textbox", { name: "查找项目或对话" });
      await search.fill("Fix login");
      await expect(panel.getByText("octo/demo")).toBeVisible();
      await expect(panel.getByText(long)).toHaveCount(0);
      await button("清除查找").click();
      await panel.getByText(long).click();
      await expect(panel.getByText("还没有对话")).toBeVisible();
      for (const [width, height] of [[344, 780], [740, 350]] as const) {
        await page.setViewportSize({ width, height });
        await expect(panel).toBeVisible();
        expect(await panel.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
      }
    } finally { await page.close(); await hub.close(); await rm(root, { recursive: true, force: true }); }
  });

  test("a late Issue from another Host cannot replace the selected Host's Issue", async ({ page }) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "project-hosts-"));
    const repositories = async () => ({ login: "octo", repositories: [repository("octo/site", 0)], truncated: false });
    const issues = (title: string) => ({ pulls: [], issues: [{ number: 8, title, updatedAt: Date.now() }] });
    let release!: () => void, began!: () => void;
    const held = new Promise<void>(resolve => { release = resolve; });
    const asked = new Promise<void>(resolve => { began = resolve; });
    const a = await HubServer.start({ stateDir: path.join(root, "a"), clientDir: path.resolve("dist"),
      githubCli: { repositories, work: async () => { began(); await held; return issues("From Alpha"); } } });
    const b = await HubServer.start({ stateDir: path.join(root, "b"), origins: [a.url],
      githubCli: { repositories, work: async () => issues("From Bravo") } });
    try {
      await pair(page, a, "Alpha");
      await pair(page, b, "Bravo", true);
      await openMobilePage(page, "projects");
      const select = async (name: string) => {
        await mobileHome(page).locator(".mh-host-trigger").click();
        await mobileHome(page).getByRole("menuitemradio", { name, exact: true }).click();
      };
      await select("Alpha");
      const panel = mobileHome(page).locator(".mobile-projects");
      await panel.getByRole("button", { name: "选择仓库" }).click();
      const dialog = page.getByRole("dialog", { name: "选择要管理的仓库" });
      await dialog.locator('[data-repository="octo/site"] input').check();
      await dialog.getByRole("button", { name: "添加", exact: true }).click();
      await asked;
      await select("Bravo");
      await panel.getByRole("button", { name: "Issue 1" }).click();
      const issue = panel.getByRole("link");
      await expect(issue).toContainText("From Bravo");
      const late = page.waitForResponse(response => response.url().startsWith(a.url + "/api/projects/work?"));
      release();
      await (await late).finished();
      await panel.getByRole("button", { name: /^PR/ }).click();
      await panel.getByRole("button", { name: "Issue 1" }).click();
      await expect(issue).toContainText("From Bravo");
    } finally { release(); await page.close(); await b.close(); await a.close(); await rm(root, { recursive: true, force: true }); }
  });
});

// The desktop island, the tray and notifications all open a conversation this way.
test("opening a conversation from outside the window leaves the project page", async ({ page }) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "projects-open-"));
  const hub = await HubServer.start({ stateDir: root, clientDir: path.resolve("dist"), githubCli: { repositories: async () => ({ login: "octo", repositories: [], truncated: false }), work: noWork } });
  try {
    await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES('writer','Writer','x',1,'codex')");
    const chat = await hub.store.createConversation("owner", ["writer"], "Finished work", "finished");
    await pair(page, hub, "Alpha");
    await rail(page).getByRole("button", { name: "按项目", exact: true }).click();
    await expect(projectPage(page)).toBeVisible();
    await page.evaluate(conversationId => window.dispatchEvent(new CustomEvent("tarocub-navigate", { detail: { conversationId }, cancelable: true })), chat.id);
    await expect(workspace(page).locator(".conversation-main > .conversation-header")).toContainText("Finished work");
    await expect(projectPage(page)).toHaveCount(0);
  } finally { await hub.close(); await rm(root, { recursive: true, force: true }); }
});
