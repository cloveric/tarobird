import { expect, test, type Page } from "@playwright/test";
import { execFile } from "node:child_process";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { HOST_PROFILE_KEY } from "../../src/hub/host-profile.js";
import { HubServer } from "../../src/hub/server.js";
import { waitForClientOnline } from "./fixtures/mobile.js";
import { preparePairing } from "./fixtures/pairing-invite.js";
import { createServer } from "./fixtures/vite.js";

test.use({ serviceWorkers: "block", locale: "zh-CN", viewport: { width: 1360, height: 860 }, actionTimeout: 12_000 });
const run = promisify(execFile), shots = process.env.PROJECT_FILES_SHOTS;
const shot = async (page: Page, name: string) => { if (shots) { await page.mouse.move(700, 5); await page.waitForTimeout(400); await page.screenshot({ path: path.join(shots, `${name}.png`) }); } };
const checkout = `import { useState } from "react";
import { PayButton } from "../components/PayButton";
import { formatPrice } from "../lib/price";

export function Checkout({ cart }: { cart: Cart }) {
  const [paying, setPaying] = useState(false);
  const total = cart.items.reduce((sum, item) => sum + item.price * item.count, 0);

  return (
    <main className="checkout">
      <h1>确认订单</h1>
      <ul>
        {cart.items.map(item => (
          <li key={item.id}>
            <span>{item.title}</span>
            <strong>{formatPrice(item.price)}</strong>
          </li>
        ))}
      </ul>
      <footer className="checkout-bar">
        <span>合计 {formatPrice(total)}</span>
        <PayButton busy={paying} onClick={() => setPaying(true)} />
      </footer>
    </main>
  );
}
`;

test("shows a project's files, passes one to a Bot and switches between checkouts", async ({ page }) => {
  test.setTimeout(90_000);
  const root = await realpath(await mkdtemp(path.join(os.tmpdir(), "project-files-"))), state = path.join(root, "hub");
  const first = path.join(root, "bookshop"), second = path.join(root, "bookshop-login");
  const files: Record<string, string> = { "README.md": "# 小书店\n\n一个卖二手书的小网站。\n", "package.json": "{}\n", "docs/design.md": "# 设计\n", "public/logo.svg": "<svg/>\n", "src/main.tsx": "\n",
    "src/components/PayButton.tsx": "\n", "src/lib/price.ts": "\n", "src/pages/Checkout.tsx": "old\n", "src/pages/Home.tsx": "\n", "src/pages/Login.tsx": "export const Login = 1;\n" };
  for (const repo of [first, second]) {
    for (const [file, text] of Object.entries(files)) { await mkdir(path.dirname(path.join(repo, file)), { recursive: true }); await writeFile(path.join(repo, file), text); }
    const git = (...args: string[]) => run("git", ["-C", repo, "-c", "user.name=Fixture", "-c", "user.email=fixture@example.com", ...args]);
    await git("init", "-q"); await git("remote", "add", "origin", "git@github.com:octo/bookshop.git"); await git("add", "."); await git("commit", "-q", "-m", "initial");
  }
  await writeFile(path.join(first, "src/pages/Checkout.tsx"), checkout);
  const bots = [["b1", "小凤凰", "pastel-phoenix", first], ["b2", "小狐", "pastel-fox", second], ["b3", "奶兔", "cream-bunny", first]] as const;
  for (const [id, , , workspacePath] of bots) { await mkdir(path.join(state, "bots", id), { recursive: true }); await writeFile(path.join(state, "bots", id, "config.json"), JSON.stringify({ workspacePath })); }
  const hub = await HubServer.start({ stateDir: state, clientDir: path.resolve("dist"), githubCli: {
    repositories: async () => ({ login: "octo", repositories: [{ name: "octo/bookshop", fork: false, archived: false, private: false, pushedAt: Date.now() }], truncated: false }),
    work: async () => ({ pulls: [], issues: [{ number: 18, title: "登录后回到原来的页面", updatedAt: Date.now() }] }) } });
  (hub as unknown as { botManager: unknown }).botManager = { owns: async (id: string) => bots.some(bot => bot[0] === id), beginShutdown: () => {}, close: async () => {}, shutdownComplete: true };
  try {
    await hub.store.db.run("INSERT INTO meta(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", [HOST_PROFILE_KEY, JSON.stringify({ name: "macmini", revision: 1 })]);
    for (const [id, name, avatar] of bots) {
      await hub.store.db.run("INSERT INTO bots(id,name,secret_hash,online,engine) VALUES(?,?,'fixture',1,'claude')", [id, name]);
      await hub.store.db.run("INSERT INTO meta(key,value) VALUES(?,?)", [`bot-avatar-default:v1:${id}`, avatar]);
    }
    const chats: Record<string, string> = {};
    for (const [title, id, workspacePath, text] of [["文案检查", "b3", first, "14 个页面都看过了。"], ["登录页改版", "b2", second, "新版登录页已经放到预览地址。"], ["付款页修复", "b1", first, "按钮已经移到底部栏上方。"]] as const) {
      chats[title] = (await hub.store.createConversation("owner", [id], title, title, { workspacePath })).id;
      await hub.store.publishBotMessage(id, { conversationId: chats[title]!, blocks: [{ type: "text", text }], status: "complete" });
    }
    await page.goto(hub.url); await preparePairing(page, hub); await page.getByRole("button", { name: "配对此设备", exact: true }).click();
    await hub.auth.approve(await page.getByLabel("配对码", { exact: true }).innerText(), "local-owner"); await page.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" }); await waitForClientOnline(page);
    const ws = page.locator(".host-workspace:not([hidden])");
    await ws.getByRole("group", { name: "列表排列方式", exact: true }).getByRole("button", { name: "按项目", exact: true }).click();
    await page.getByRole("button", { name: "选择仓库", exact: true }).first().click();
    const picker = page.getByRole("dialog"); await picker.locator("[data-repository='octo/bookshop']").click(); await picker.getByRole("button", { name: /^添加/ }).click();

    const project = ws.locator(".project-page"), tabs = project.getByRole("group", { name: "显示", exact: true }), view = project.locator(".project-files");
    await expect(project.locator(".project-row")).toHaveCount(3);
    await expect(project.locator(".project-work[data-kind=issues]")).toBeVisible();
    await tabs.getByRole("button", { name: "文件", exact: true }).click();
    await expect(tabs.getByRole("button", { pressed: true })).toHaveText("文件");
    await expect(project.locator(".project-row,.project-work")).toHaveCount(0);
    // The folder with the latest activity comes first. In a browser no file manager can be opened.
    const folder = view.getByRole("button", { name: "文件夹：bookshop · macmini", exact: true });
    await expect(folder).toBeVisible();
    await expect(view.getByRole("button", { name: "打开文件夹", exact: true })).toHaveCount(0);
    const row = (name: string) => view.locator(".wf-row-main").filter({ hasText: new RegExp(`^${name.replace(".", "\\.")}`) });
    await expect(row("README.md")).toBeVisible();
    await expect(view.getByText(".git", { exact: true })).toHaveCount(0);
    await expect(view.getByText("点左边的文件查看内容", { exact: true })).toBeVisible();
    await shot(page, "1-tree");
    await row("src").click(); await row("pages").click(); await row("Checkout.tsx").click();
    const preview = view.locator(".wf-preview");
    await expect(preview.locator(".wf-file-title > strong")).toHaveText("Checkout.tsx");
    await expect(preview.locator(".wf-file-title > small")).toHaveText("src/pages · 26 行");
    await expect(preview.locator(".wf-numbered > pre")).toHaveText(checkout, { useInnerText: false });
    expect((await preview.locator(".wf-numbered > span").textContent())!.split("\n")).toEqual(Array.from({ length: 26 }, (_, index) => String(index + 1)));
    // Tree and file stand side by side, and line 26 sits beside its text.
    const [tree, code] = await Promise.all([view.locator(".wf-body").boundingBox(), preview.boundingBox()]);
    expect(tree!.x + tree!.width).toBeLessThanOrEqual(code!.x + 1);
    const heights = await preview.locator(".wf-numbered").evaluate(node => [...node.children].map(child => Math.round(child.getBoundingClientRect().height)));
    expect(Math.abs(heights[0]! - heights[1]!)).toBeLessThan(24);
    await shot(page, "2-file");
    await view.getByRole("button", { name: /^只看改动/ }).click();
    await expect(view.locator(".wf-row-main").filter({ hasText: "README.md" })).toHaveCount(0);
    await expect(view.locator(".wf-row-main").filter({ hasText: "Checkout.tsx" })).toBeVisible();
    await view.getByRole("button", { name: /^只看改动/ }).click();

    // A message in the other folder moves it to the front of the list, not of the page.
    await hub.store.publishBotMessage("b2", { conversationId: chats["登录页改版"]!, blocks: [{ type: "text", text: "又改了一处。" }], status: "complete" });
    await page.waitForTimeout(600);
    await expect(preview.locator(".wf-file-title > strong")).toHaveText("Checkout.tsx");
    await folder.click();
    const choice = page.getByRole("menu", { name: "选择文件夹", exact: true }).or(page.locator(".project-files-menu"));
    await expect(choice.getByRole("button").or(choice.getByRole("menuitem"))).toHaveCount(2);
    await shot(page, "3-folders");
    await choice.getByText("bookshop-login", { exact: true }).click();
    await expect(view.getByRole("button", { name: "文件夹：bookshop-login · macmini", exact: true })).toBeVisible();
    await row("src").click(); await row("pages").click(); await row("Login.tsx").click();
    await expect(preview.locator(".wf-numbered > pre")).toHaveText("export const Login = 1;");
    // Back in the first folder the tree stands where it was left.
    await view.getByRole("button", { name: "文件夹：bookshop-login · macmini", exact: true }).click(); await page.locator(".project-files-menu").getByText("bookshop", { exact: true }).click();
    await expect(row("Checkout.tsx")).toBeVisible();
    if (!await preview.locator(".wf-file-title").count()) await row("Checkout.tsx").click();

    await preview.getByRole("button", { name: "引用给 Bot", exact: true }).click();
    const people = page.locator(".project-assign");
    await expect(people.locator("[data-item]")).toHaveCount(2);
    await shot(page, "4-mention");
    await people.locator("[data-item]").filter({ hasText: "付款页修复" }).click();
    const composer = page.locator(".composer textarea, .composer [contenteditable=true]").filter({ visible: true }).first();
    await expect.poll(() => composer.evaluate(node => "value" in node ? String(node.value) : node.textContent)).toContain("src/pages/Checkout.tsx");
    await shot(page, "5-draft");
  } finally { await hub.close(); await rm(root, { recursive: true, force: true }); }
});

test("offers the file manager only for this computer and explains what is missing", async ({ page }) => {
  const server = await createServer({ server: { host: "127.0.0.1" } }); await server.listen();
  try {
    const open = async (query: string) => { await page.goto(`${server.resolvedUrls!.local[0]}e2e/fixtures/project-files.html?${query}`); };
    const calls = () => page.evaluate(() => (window as unknown as { projectFiles: { opened: string[] } }).projectFiles.opened);
    await open("hosts=here,remote");
    const button = page.getByRole("button", { name: "打开文件夹", exact: true });
    await expect(page.getByRole("button", { name: "文件夹：demo · here", exact: true })).toBeVisible();
    await button.click();
    await expect.poll(calls).toEqual(["here chat bot"]);
    await page.getByRole("button", { name: "文件夹：demo · here", exact: true }).click();
    await page.locator(".project-files-menu").getByText("remote · ~/demo", { exact: true }).click();
    await expect(page.getByRole("button", { name: "文件夹：demo · remote", exact: true })).toBeVisible();
    await expect(button).toHaveCount(0);

    await open("hosts=here&open=fails");
    await button.click();
    await expect(page.getByRole("alert")).toHaveText("没能打开文件夹，请确认它还在原来的位置。");
    await open("hosts=here&open=never");
    await expect(page.getByText("README.md", { exact: true })).toBeVisible();
    await expect(button).toHaveCount(0);

    await open("hosts=old");
    await expect(page.getByText("old 上的 TaroBird 需要更新，才能在这里看文件。", { exact: true })).toBeVisible();
    await open("hosts=here&folders=none");
    await expect(page.getByText(/^还没有对话在这个项目的文件夹里工作/)).toBeVisible();
    await open("hosts=here&folders=fails");
    await expect(page.getByText("暂时读不到这个项目的文件夹。", { exact: true })).toBeVisible();
    await page.evaluate(() => { (window as unknown as { projectFiles: { folders: string } }).projectFiles.folders = ""; });
    await page.getByRole("button", { name: "重试", exact: true }).click();
    await expect(page.getByText("README.md", { exact: true })).toBeVisible();

    // Too narrow for two panes: one at a time.
    await page.setViewportSize({ width: 560, height: 700 });
    await page.getByText("README.md", { exact: true }).click();
    await expect(page.locator(".wf-body")).toBeHidden();
    await expect(page.locator(".wf-preview-content")).toContainText("Demo");
    await page.getByRole("button", { name: "返回目录", exact: true }).click();
    await expect(page.locator(".wf-body")).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  } finally { await server.close(); }
});
