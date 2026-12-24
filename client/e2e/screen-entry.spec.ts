import { openComputer } from "./fixtures/desktop-actions.js";
import { test, expect, type Page } from "@playwright/test";
import type { ViteDevServer } from "vite";
import { createServer } from "./fixtures/vite.js";
import { closeSidePanel, openFilesTab, openSideConversation, sidePanelToggle } from "./fixtures/side-panel.js";
let server: ViteDevServer;
test.beforeAll(async()=>{server=await createServer({server:{host:"127.0.0.1",port:0}});await server.listen();});
test.afterAll(async()=>{await server?.close();});
const entry=(page:Page)=>page.locator(".conversation-header").getByRole("button",{name:"查看并控制",exact:true});
const panel=(page:Page)=>page.getByRole("complementary",{name:"远程屏幕",exact:true});

const chatRect = (page: Page) => page.locator(".conversation-main").evaluate(el => {
  const { left, right } = el.getBoundingClientRect();
  return [left, right];
});
const workspaceButton = (page: Page) => page.getByRole("button", { name: "会话工作区", exact: true });

async function dragDivider(page: Page, label: string, delta: number, yOffset = 200) {
  const divider = page.getByRole("separator", { name: label, exact: true });
  await divider.hover({ position: { x: 4, y: yOffset } });
  const hit = await divider.evaluate((element, offset) => {
    const { left, top } = element.parentElement!.getBoundingClientRect();
    const x = left + 5, y = top + offset;
    let nativeDrag = false;
    for (const node of document.querySelectorAll("[data-tauri-drag-region], .side-resize-handle")) {
      const region = getComputedStyle(node).getPropertyValue("app-region");
      if (region !== "drag" && region !== "no-drag") continue;
      const { left, top, right, bottom } = node.getBoundingClientRect();
      if (x >= left && x < right && y >= top && y < bottom) nativeDrag = region === "drag";
    }
    return { x, y, matches: [left, x].every(at => document.elementFromPoint(at, y) === element), nativeDrag };
  }, yOffset);
  expect(hit.matches).toBe(true);
  expect(hit.nativeDrag).toBe(false);
  const before = await chatRect(page);
  await page.mouse.move(hit.x, hit.y);
  await page.mouse.down();
  await page.mouse.move(hit.x + delta, hit.y, { steps: 4 });
  expect(await divider.evaluate(element => getComputedStyle(element, "::after").opacity)).toBe("0");
  await page.mouse.up();
  await expect.poll(async () => (await chatRect(page))[1]! - before[1]!).toBeCloseTo(delta, 0);
}

for (const layout of ["modern", "classic"]) test(`the Windows ${layout} sidebar divider takes mouse drags and keeps its width across views`, async ({ page }) => {
  const sizes: number[] = [];
  await page.exposeFunction("resizeFixture", async (width: number, height: number) => {
    sizes.push(width);
    await page.setViewportSize({ width, height });
  });
  await page.setViewportSize({ width: 1240, height: 840 });
  await page.goto(server.resolvedUrls!.local[0] + `e2e/fixtures/screen-entry.html?files&resizable&windows&${layout}`);
  await expect(page.locator("html")).toHaveAttribute("data-window-chrome", "windows-overlay");
  await expect(page.locator("html")).toHaveAttribute("data-desktop-layout", layout);
  await sidePanelToggle(page).click();
  await expect(page.locator(".side-panel-start:visible")).toBeVisible();
  await expect(page.locator(".app-shell")).toHaveAttribute("data-side-window", "expanded");
  await dragDivider(page, "调整工作台宽度", -84, 22);
  const wider = await chatRect(page);
  await openFilesTab(page);
  await expect(page.locator(".workspace-files-panel:visible")).toBeVisible();
  expect(await chatRect(page)).toEqual(wider);
  await dragDivider(page, "调整文件面板宽度", 44);
  const narrower = await chatRect(page);
  await entry(page).click();
  await expect(panel(page)).toBeVisible();
  expect(await chatRect(page)).toEqual(narrower);
  const screenDivider = panel(page).getByRole("separator", { name: "调整屏幕面板宽度" });
  expect(await screenDivider.evaluate(el => el.getBoundingClientRect().right <= el.parentElement!.querySelector(".screen-stage")!.getBoundingClientRect().left)).toBe(true);
  await dragDivider(page, "调整屏幕面板宽度", -24);
  const screenAdjusted = await chatRect(page);
  await panel(page).getByRole("button", { name: "展开屏幕", exact: true }).click();
  await expect(screenDivider).toHaveCount(0);
  await panel(page).getByRole("button", { name: "返回并排", exact: true }).click();
  await expect.poll(() => chatRect(page)).toEqual(screenAdjusted);
  await workspaceButton(page).click();
  await expect(page.locator(".conversation-workspace-rail")).toBeVisible();
  expect(await chatRect(page)).toEqual(screenAdjusted);
  await workspaceButton(page).click();
  await expect(panel(page)).toBeVisible();
  expect(await chatRect(page)).toEqual(screenAdjusted);
  expect(sizes).toEqual([1640]);
});

test.describe("Windows maximized at 150% scaling", () => {
  test.use({ deviceScaleFactor: 1.5 });
  for (const width of [960, 1024, 1080]) test(`the dock can resize both ways at ${width} CSS pixels`, async ({ page }) => {
    await page.setViewportSize({ width, height: 780 });
    await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/screen-entry.html?files&windows");
    await sidePanelToggle(page).click();
    await expect(page.locator(".side-panel-start:visible")).toBeVisible();
    await expect(page.locator(".app-shell")).toHaveAttribute("data-side-window", "split");
    const initial = await chatRect(page);
    await dragDivider(page, "调整工作台宽度", -12);
    await dragDivider(page, "调整工作台宽度", 36);
    await openFilesTab(page);
    await expect(page.locator(".workspace-files-panel:visible")).toBeVisible();
    expect((await chatRect(page))[1]! - initial[1]!).toBeCloseTo(24, 0);
    await page.getByRole("button", { name: "收起侧栏", exact: true }).click();
    await expect(page.locator(".app-shell > .sidebar")).toBeHidden();
    await dragDivider(page, "调整文件面板宽度", -92);
    expect(page.viewportSize()!.width).toBe(width);
  });
});

for (const width of [1360, 900]) test(`workspace, side tabs and screen share the chat boundary at ${width}px`, async ({ page }) => {
  await page.setViewportSize({ width, height: 840 });
  // Give the window room to expand, so an inadvertent request would resize it.
  await page.exposeFunction("resizeFixture", (width: number, height: number) => page.setViewportSize({ width, height }));
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/screen-entry.html?files&resizable&chrome");
  const rail = page.locator(".conversation-workspace-rail");
  await workspaceButton(page).click();
  await expect(rail).toBeVisible();
  const initial = await chatRect(page);
  expect((await rail.boundingBox())!.width).toBeCloseTo(width === 900 ? 284 : 340, 0);
  await dragDivider(page, "调整工作区宽度", -42, 22);
  const workspaceAdjusted = await chatRect(page);
  await expect(page.locator(".app-shell")).not.toHaveAttribute("data-side-window", /.+/);
  await sidePanelToggle(page).click();
  await expect(page.locator(".side-panel-start:visible")).toBeVisible({ timeout: 12_000 });
  await expect.poll(() => chatRect(page)).toEqual(workspaceAdjusted);
  await openFilesTab(page);
  const files = page.locator(".workspace-files-panel:visible");
  await expect(files).toBeVisible();
  expect(await chatRect(page)).toEqual(workspaceAdjusted);
  await files.getByRole("separator").first().press("Shift+ArrowLeft");
  const dragged = await chatRect(page);
  expect(dragged[1]).toBeLessThan(workspaceAdjusted[1]!);
  await entry(page).click();
  await expect(panel(page)).toBeVisible();
  expect(await chatRect(page)).toEqual(dragged);
  await workspaceButton(page).click();
  await expect(rail).toBeVisible();
  expect(await chatRect(page)).toEqual(dragged);
  await rail.getByRole("separator", { name: "调整工作区宽度" }).dblclick();
  await expect.poll(() => chatRect(page)).toEqual(initial);
  await workspaceButton(page).click();
  await expect(panel(page)).toBeVisible();
  expect(await chatRect(page)).toEqual(initial);
  // Opening Workspace first leaves both the native frame and its minimum width alone.
  expect(await page.evaluate(() => (window as any).screenEntryFixture.calls.filter(
    (command: string) => command === "desktop_window_side_minimum" || command === "desktop_window_size",
  ))).toEqual([]);
  if (width === 900) {
    await expect(page.locator(".app-shell > .sidebar")).toBeHidden();
    await page.getByRole("button", { name: "展开侧栏", exact: true }).click();
    await expect(page.locator(".app-shell > .sidebar")).toBeVisible();
    await expect(panel(page)).toBeVisible();
  }
});

test("a live desktop resize survives switching from Home to Files, screen and workspace", async ({ page }) => {
  const sizes: number[] = [];
  await page.exposeFunction("resizeFixture", async (width: number, height: number) => {
    sizes.push(width);
    await page.setViewportSize({ width, height });
  });
  await page.setViewportSize({ width: 1240, height: 840 });
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/screen-entry.html?files&resizable");
  await expect(entry(page)).toBeVisible();
  const original = await chatRect(page);
  await sidePanelToggle(page).click();
  await expect(page.locator(".side-panel-start:visible")).toBeVisible({ timeout: 12_000 });
  const shell = page.locator(".app-shell");
  await expect(shell).toHaveAttribute("data-side-window", "expanded");
  await page.setViewportSize({ width: 1760, height: 840 });
  await expect.poll(() => shell.evaluate(el => (el as HTMLElement).style.getPropertyValue("--side-panel-width"))).toBe("520px");
  expect(await chatRect(page)).toEqual(original);
  await openFilesTab(page);
  await expect(page.locator(".workspace-files-panel:visible")).toBeVisible();
  expect(await chatRect(page)).toEqual(original);
  await entry(page).click();
  const viewer = panel(page);
  await expect(viewer).toBeVisible();
  expect(await chatRect(page)).toEqual(original);
  await viewer.getByRole("button", { name: "展开屏幕", exact: true }).click();
  await expect(viewer).toHaveClass(/screen-wide/);
  await viewer.getByRole("button", { name: "返回并排", exact: true }).click();
  await expect.poll(() => chatRect(page)).toEqual(original);
  await workspaceButton(page).click();
  await expect(page.locator(".conversation-workspace-rail")).toBeVisible();
  expect(await chatRect(page)).toEqual(original);
  await workspaceButton(page).click();
  await expect(viewer).toBeVisible();
  expect(await chatRect(page)).toEqual(original);
  expect(sizes).toEqual([1640]);
  await viewer.getByRole("button", { name: "断开并关闭屏幕", exact: true }).first().click();
  await expect.poll(() => sizes).toEqual([1640, 1240]);
  await expect(shell).not.toHaveAttribute("data-side-window", /.+/);
  expect(await chatRect(page)).toEqual(original);
});

test("toolbar requests one stream from the selected Host; close/reopen and Host switching preserve scope and draft",async({page},info)=>{
 await page.goto(server.resolvedUrls!.local[0]+"e2e/fixtures/screen-entry.html");
 const draft=page.getByRole("textbox",{name:"消息",exact:true});await draft.fill("保留主聊天草稿");
 await expect(entry(page)).toBeVisible();await expect(entry(page)).toHaveAttribute("aria-expanded","false");
 const icon = entry(page).locator("svg");
 await expect(icon).toHaveAttribute("aria-hidden","true");
 await expect(icon).toHaveCSS("width","18px");
 await expect(icon.locator("path[fill=currentColor]")).toHaveCount(1);
 const toolbar=page.locator(".conversation-header");await toolbar.screenshot({path:info.outputPath("screen-shortcut-header.png")});
 await entry(page).click();await expect(panel(page)).toBeVisible();await expect(entry(page)).toHaveAttribute("aria-expanded","true");
 await expect(panel(page).getByRole("button",{name:"连接屏幕",exact:true})).toBeEnabled();
 await expect.poll(()=>page.evaluate(()=>(window as any).screenEntryFixture.calls.filter((v:string)=>/^(open|configure):/.test(v)))).toEqual(["open:a"]);
 await page.screenshot({path:info.outputPath("screen-shortcut-open.png")});
 await page.setViewportSize({width:1000,height:900});
 await expect(entry(page)).toBeInViewport();
 expect(await toolbar.evaluate(node=>node.scrollWidth<=node.clientWidth+1)).toBe(true);
 await toolbar.screenshot({path:info.outputPath("screen-shortcut-narrow-header.png")});
 await entry(page).click();await expect(panel(page)).toHaveCount(0);await expect(draft).toHaveValue("保留主聊天草稿");
 await entry(page).click();
 await expect.poll(()=>page.evaluate(()=>(window as any).screenEntryFixture.calls.filter((v:string)=>v.startsWith("open:")))).toEqual(["open:a","open:a"]);
 await page.getByRole("button",{name:"Switch fixture host"}).click();await expect(panel(page)).toHaveCount(0);
 await entry(page).click();
 await expect.poll(()=>page.evaluate(()=>(window as any).screenEntryFixture.calls.filter((v:string)=>v.startsWith("open:")))).toEqual(["open:a","open:a","open:b"]);
 expect(await page.evaluate(()=>(window as any).screenEntryFixture.calls.filter((v:string)=>v.startsWith("configure:")))).toEqual([]);
});

test("an open viewer follows the Host into its other conversations until it is closed",async({page},info)=>{
 await page.goto(server.resolvedUrls!.local[0]+"e2e/fixtures/screen-entry.html?two");
 const conv=async(title:string)=>{await page.locator(".conversation-row").filter({has:page.getByText(title,{exact:true})}).first().click();await expect(page.getByRole("heading",{name:title,exact:true,level:1})).toBeVisible();};
 const rail=page.getByRole("button",{name:"会话工作区",exact:true});
 await entry(page).click();await expect(panel(page)).toBeVisible();
 await expect.poll(()=>page.evaluate(()=>(window as any).screenEntryFixture.calls.filter((v:string)=>v.startsWith("open:")))).toEqual(["open:a"]);
 // Another conversation of the same Host keeps the same viewer in its right column.
 await conv("主机 A 的第二个对话");await expect(panel(page)).toBeVisible();await expect(entry(page)).toHaveAttribute("aria-expanded","true");
 await page.screenshot({path:info.outputPath("screen-follows-second-conversation.png")});
 // A panel opened here takes the column and the viewer hides; closing it shows the viewer again.
 await rail.click();await expect(rail).toHaveAttribute("aria-expanded","true");await expect(panel(page)).toBeHidden();
 await expect(entry(page)).toHaveAttribute("aria-expanded","false");
 await rail.click();await expect(panel(page)).toBeVisible();
 await conv("主机 A 的工作对话");await expect(panel(page)).toBeVisible();
 // Its close button closes it for every conversation of this Host.
 await panel(page).getByRole("button",{name:"断开并关闭屏幕",exact:true}).first().click();await expect(panel(page)).toHaveCount(0);
 await conv("主机 A 的第二个对话");await expect(panel(page)).toHaveCount(0);await expect(entry(page)).toHaveAttribute("aria-expanded","false");
 // Each Host keeps its own: the other Host does not show this one's viewer.
 await entry(page).click();await expect(panel(page)).toBeVisible();
 await expect.poll(()=>page.evaluate(()=>(window as any).screenEntryFixture.calls.filter((v:string)=>v.startsWith("open:")))).toEqual(["open:a","open:a"]);
 await page.getByRole("button",{name:"Switch fixture host"}).click();await expect(panel(page)).toHaveCount(0);
 expect(await page.evaluate(()=>(window as any).screenEntryFixture.calls.filter((v:string)=>/^(open|configure):/.test(v)))).toEqual(["open:a","open:a"]);
});

test("a side conversation opened in a conversation takes the column there; closing it shows the Host viewer again",async({page})=>{
 await page.goto(server.resolvedUrls!.local[0]+"e2e/fixtures/screen-entry.html?two");
 const conv=async(title:string)=>{await page.locator(".conversation-row").filter({has:page.getByText(title,{exact:true})}).first().click();await expect(page.getByRole("heading",{name:title,exact:true,level:1})).toBeVisible();};
 const side=page.getByRole("complementary",{name:"侧边对话",exact:true});
 await entry(page).click();await expect(panel(page)).toBeVisible();
 await conv("主机 A 的第二个对话");await expect(panel(page)).toBeVisible();
 await openSideConversation(page);await expect(side).toBeVisible();await expect(panel(page)).toBeHidden();
 await conv("主机 A 的工作对话");await expect(panel(page)).toBeVisible();
 await conv("主机 A 的第二个对话");await expect(side).toBeVisible();await expect(panel(page)).toBeHidden();
 // The viewer button brings the viewer in front of the side conversation, which stays open underneath.
 await entry(page).click();await expect(panel(page)).toBeVisible();await expect(side).toBeHidden();
 await openSideConversation(page);await expect(side).toBeVisible();await expect(panel(page)).toBeHidden();
 // Closing the side panel leaves the side conversation alive behind it and shows the Host viewer again.
 await closeSidePanel(page);await expect(side).toBeHidden();await expect(panel(page)).toBeVisible();
});

test("unready shortcut stays discoverable, explains readiness and opens settings without granting access",async({page})=>{
 await page.goto(server.resolvedUrls!.local[0]+"e2e/fixtures/screen-entry.html");await expect(entry(page)).toBeVisible();
 await page.evaluate(()=>{(window as any).screenEntryFixture.statuses.a.permission="none";});await entry(page).click();
 await expect(panel(page).getByText("请在目标 Mac 的远程屏幕设置中授权此设备。",{exact:true})).toBeVisible();
 await expect(panel(page).getByRole("button",{name:"连接屏幕",exact:true})).toBeDisabled();
 await panel(page).getByRole("button",{name:"屏幕控制设置",exact:true}).click();
 await expect(page.getByRole("dialog",{name:"屏幕控制设置",exact:true})).toBeVisible();
 await expect(page.getByRole("dialog",{name:"屏幕控制设置",exact:true}).getByRole("region",{name:"远程屏幕",exact:true})).toBeVisible();
 expect(await page.evaluate(()=>(window as any).screenEntryFixture.calls.filter((v:string)=>/^(open|configure):/.test(v)))).toEqual([]);
 await page.getByRole("button",{name:"关闭屏幕控制设置",exact:true}).click();
 await page.evaluate(()=>{const f=(window as any).screenEntryFixture;f.statuses.a.permission="view";f.statuses.a.desktop=null;window.dispatchEvent(new Event("focus"));});
 // The desktop service is gone, but this Host was read as a Mac a moment ago, so the sentence still names it.
 await expect(panel(page).getByText("主机在线，但桌面服务未运行。请在目标 Mac 打开 TaroBird。",{exact:true})).toBeVisible();
 await expect(panel(page).getByRole("button",{name:"连接屏幕",exact:true})).toBeDisabled();
});

test("screen control and connection routes live together in settings without duplicate workspace entries",async({page},info)=>{
 await page.goto(server.resolvedUrls!.local[0]+"e2e/fixtures/screen-entry.html");
 // The fixture's host switch is pinned over the footer: open the menu from the keyboard.
 const trigger=page.getByRole("button",{name:/^工作台：/}).filter({visible:true}),openMenu=async()=>{await trigger.focus();await page.keyboard.press("Enter");};
 await openMenu();
 const menu=page.getByRole("group",{name:"工作台",exact:true});
 await expect(menu).toBeVisible();
 await expect(menu.getByRole("button",{name:/屏幕控制设置|连接线路|插件市场|设备与网络|连接另一台主机|ADHD/})).toHaveCount(0);
 await page.keyboard.press("Escape");
 await page.locator('.sidebar-footer [data-settings-entry="settings"]').filter({visible:true}).focus();
 await page.keyboard.press("Enter");
 await page.locator('.settings-navigation [data-section="network"]').click();
 await openComputer(page);
 const network=page.locator(".network-detail"),entry=network.getByRole("button",{name:/^屏幕控制设置/});
 await expect(entry).toBeVisible();
 await network.screenshot({path:info.outputPath("network-screen-control.png")});
 await entry.click();const dialog=page.getByRole("dialog",{name:"屏幕控制设置",exact:true});
 await expect(dialog.getByRole("region",{name:"远程屏幕",exact:true})).toBeVisible();await expect(dialog.getByRole("button",{name:"查看屏幕",exact:true})).toBeVisible();
 await dialog.getByRole("button",{name:"返回主机详情",exact:true}).click();await expect(dialog).toHaveCount(0);
 // The computer's page lists its routes next to a row that leads here, instead of repeating the section.
 await expect(network.locator(".screen-settings")).toHaveCount(0);await expect(network.getByRole("region",{name:"连接线路",exact:true})).toBeVisible();
 expect(await page.evaluate(()=>(window as any).screenEntryFixture.calls.filter((v:string)=>/^(open|configure):/.test(v)))).toEqual([]);
});

test("on a Mac every viewer control takes clicks, also where the expanded viewer covers the title-bar handle",async({page},info)=>{
 await page.goto(server.resolvedUrls!.local[0]+"e2e/fixtures/screen-entry.html?chrome");
 await page.waitForFunction(()=>!!(window as any).screenEntryFixture);await page.evaluate(()=>{const s=(window as any).screenEntryFixture.statuses.a;s.permission="control";s.desktop.accessibility=true;});
 // The real Mac window chrome marks the conversation header as a native drag handle.
 await expect(page.locator(".conversation-header[data-tauri-drag-region]")).toHaveCount(1);
 await entry(page).click();const p=panel(page);await expect(p.getByRole("button",{name:"查看并控制",exact:true})).toBeVisible();
 // Electron builds native hit regions from computed app-region in document
 // order (drag adds, no-drag subtracts), whatever the z-index. A control whose
 // centre ends inside a drag region starts a window drag instead of a click.
 const swallowed=()=>page.evaluate(()=>{
  const regions=[...document.querySelectorAll("*")].flatMap(node=>{const value=getComputedStyle(node).getPropertyValue("app-region"),r=node.getBoundingClientRect();return (value==="drag"||value==="no-drag")&&r.width>0&&r.height>0?[{drag:value==="drag",r}]:[];});
  const panel=document.querySelector(".remote-screen-panel")!;
  return [...panel.querySelectorAll<HTMLElement>("button,select")].filter(node=>node.getBoundingClientRect().width>0).filter(node=>{
   const b=node.getBoundingClientRect(),x=b.left+b.width/2,y=b.top+b.height/2;let drag=false;
   for(const {drag:value,r} of regions)if(x>=r.left&&x<r.right&&y>=r.top&&y<r.bottom)drag=value;return drag;
  }).map(node=>node.getAttribute("aria-label")??node.textContent?.trim());
 });
 expect(await swallowed()).toEqual([]);
 await p.getByRole("button",{name:"展开屏幕",exact:true}).click();await expect(p).toHaveClass(/screen-wide/);
 // The expanded viewer's toolbar lies over the conversation header.
 const header=await page.locator(".conversation-header").boundingBox(),start=await p.getByRole("button",{name:"查看并控制",exact:true}).boundingBox();
 expect(start!.y+start!.height/2).toBeLessThan(header!.y+header!.height);
 expect(await swallowed()).toEqual([]);
 await page.screenshot({path:info.outputPath("expanded-viewer-over-title-handle.png")});
 // Side by side again: the header handle still drags where nothing covers it.
 await p.getByRole("button",{name:"返回并排",exact:true}).click();
 expect(await page.locator(".conversation-header").evaluate(node=>getComputedStyle(node).getPropertyValue("app-region"))).toBe("drag");
});

test("phone and non-Electron headers do not offer an unsupported viewer",async({page})=>{
 await page.goto(server.resolvedUrls!.local[0]+"e2e/fixtures/screen-entry.html?web");
 await expect(page.locator(".conversation-header")).toBeVisible();await expect(entry(page)).toHaveCount(0);
 await page.setViewportSize({width:390,height:844});await page.goto(server.resolvedUrls!.local[0]+"e2e/fixtures/screen-entry.html");
 await page.getByRole("listitem").filter({hasText:"主机 A 的工作对话"}).getByRole("button").click();
 await expect(page.getByRole("textbox",{name:"消息",exact:true})).toBeVisible();await expect(entry(page)).toHaveCount(0);
});

test("a wide iOS workspace keeps the screen viewer with the conversation that opened it", async ({ page }) => {
  await page.setViewportSize({ width: 1000, height: 800 });
  await page.addInitScript(() => {
    Object.assign(window, {
      webkit: { messageHandlers: { bridge: {} } },
      Capacitor: {
        PluginHeaders: [{ name: "App", methods: [{ name: "getState", rtype: "promise" }, { name: "addListener", rtype: "callback" }, { name: "removeListener", rtype: "promise" }] }],
        nativePromise: async (_plugin: string, method: string) => method === "getState" ? { isActive: true } : {},
        nativeCallback: () => "app-listener",
      },
    });
  });
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/screen-entry.html?web&two");
  await page.getByRole("button", { name: "更多聊天操作", exact: true }).click();
  await page.getByRole("button", { name: "查看并控制", exact: true }).click();
  const viewer = page.locator(".remote-screen-panel.screen-mobile");
  await expect(viewer).toBeVisible();

  const second = "主机 A 的第二个对话";
  const row = page.locator(".conversation-row").filter({ has: page.getByText(second, { exact: true }) }).first();
  // The mobile viewer overlays the navigation. Select the row with a hardware keyboard.
  await row.press("Enter");
  await expect(page.getByRole("heading", { name: second, exact: true, level: 1 })).toBeVisible();
  await expect(viewer).toBeHidden();
});

for (const platform of ["mac", "windows"]) test(`closing workspace and side tabs keeps the bot left and the reply width control usable on ${platform}`, async ({ page }) => {
  await page.setViewportSize({ width: 1350, height: 800 });
  await page.goto(server.resolvedUrls!.local[0] + `e2e/fixtures/screen-entry.html?files&resizable&reply&chrome&${platform}`);
  const row = page.locator(".message.bot[data-message-id=reply]");
  const toggle = row.locator(".native-run-width");
  const bounds = () => row.evaluate(el => {
    const { left, width } = el.getBoundingClientRect();
    return { left, width, avatar: el.querySelector(".message-avatar")!.getBoundingClientRect().left };
  });
  await expect(toggle).toBeVisible();
  const initial = await bounds();
  for (const widened of [false, true]) {
    if (widened) await toggle.click();
    await expect(toggle).toHaveAttribute("aria-pressed", String(widened));
    const before = await bounds();
    if (widened) expect(before.width).toBeGreaterThan(initial.width);
    await workspaceButton(page).click();
    await expect(toggle).toBeHidden();
    const split = await bounds();
    await sidePanelToggle(page).click();
    await expect(sidePanelToggle(page)).toHaveAttribute("aria-expanded", "true");
    await expect.poll(bounds).toEqual(split);
    await sidePanelToggle(page).click();
    await expect(workspaceButton(page)).toHaveAttribute("aria-expanded", "true");
    await expect.poll(bounds).toEqual(split);
    await workspaceButton(page).click();
    await expect(workspaceButton(page)).toHaveAttribute("aria-expanded", "false");
    await expect.poll(bounds).toEqual(widened ? before : { ...split, left: initial.left, avatar: initial.avatar });
    await expect(toggle).toBeVisible();
    await expect(toggle).toHaveAttribute("aria-pressed", String(widened));
  }
  await toggle.click();
  await expect(toggle).toHaveAttribute("aria-pressed", "false");
  await expect.poll(async () => (await bounds()).width).toBeLessThan(initial.width);
});

// Keep the visible reading measure and input stable, while the scroller
// itself must be able to reclaim the pane for explicitly widened replies.
const readingWidths = (page: Page) => page.locator(".conversation-main > .message-scroll .message.bot[data-message-id=reply], .conversation-main > .composer-wrap").evaluateAll(elements =>
  elements.map(element => element.getBoundingClientRect().width));

for (const platform of ["windows", "mac"]) test(`closing a resized side panel keeps chat width and can reopen on ${platform}`, async ({ page }) => {
  const sizes: number[] = [], pending: number[] = [];
  await page.exposeFunction("resizeFixture", async (width: number, height: number) => {
    sizes.push(width);
    if (sizes.length === 3) pending.push((await page.locator(".conversation-main").boundingBox())!.width);
    await page.setViewportSize({ width, height });
  });
  await page.setViewportSize({ width: 1130, height: 800 });
  await page.goto(server.resolvedUrls!.local[0] + `e2e/fixtures/screen-entry.html?files&resizable&chrome&${platform}`);
  const shell = page.locator(".app-shell");
  await sidePanelToggle(page).click();
  await expect(shell).toHaveAttribute("data-side-window", "expanded");
  await dragDivider(page, "调整工作台宽度", -76);
  await workspaceButton(page).click();
  await dragDivider(page, "调整工作区宽度", 20);
  const chat = await chatRect(page);
  await workspaceButton(page).click();
  await expect(page.locator(".side-panel-start:visible")).toBeVisible();
  expect(await chatRect(page)).toEqual(chat);
  await closeSidePanel(page);
  await expect(shell).not.toHaveAttribute("data-side-window");
  expect(sizes).toEqual([1530, 1074]);
  await expect.poll(() => chatRect(page)).toEqual(chat);
  await sidePanelToggle(page).click();
  await expect(shell).toHaveAttribute("data-side-window", "expanded");
  await expect.poll(() => chatRect(page)).toEqual(chat);
  expect(sizes).toEqual([1530, 1074, 1530]);
  expect(pending).toEqual([chat[1]! - chat[0]!]);
});

for (const mode of ["normal", "maximized", "fullscreen"]) test(`closing the last inline workspace respects a ${mode} window`, async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/screen-entry.html?reply&files&chrome&" + (mode === "normal" ? "resizable" : mode));
  await workspaceButton(page).click();
  await dragDivider(page, "调整工作区宽度", -60);
  const before = await readingWidths(page);
  expect(before).toHaveLength(2);
  await workspaceButton(page).click();
  await expect(page.locator(".conversation-workspace-rail")).toBeHidden();
  if (mode === "normal") {
    await expect.poll(() => readingWidths(page)).toEqual(before);
    await workspaceButton(page).click();
    await expect.poll(() => readingWidths(page)).toEqual(before);
    await workspaceButton(page).click();
    await page.setViewportSize({ width: 1310, height: 800 });
  }
  await expect.poll(async () => (await readingWidths(page)).every((w, i) => w > before[i]! + 200)).toBe(true);
});

test("a narrow workspace restores the list without squeezing the conversation or locking its divider", async ({ page }) => {
  await page.setViewportSize({ width: 930, height: 800 });
  await page.goto(server.resolvedUrls!.local[0] + "e2e/fixtures/screen-entry.html?reply&files&chrome&windows&resizable");
  const list = page.locator(".app-shell > .sidebar");
  await workspaceButton(page).click();
  await expect(list).toBeHidden();
  await dragDivider(page, "调整工作区宽度", -28);
  const before = await readingWidths(page);
  expect(before).toHaveLength(2);
  await workspaceButton(page).click();
  await expect(list).toBeVisible();
  await expect.poll(() => readingWidths(page)).toEqual(before);
  const restored = (await list.boundingBox())!.width;
  await list.getByRole("separator", { name: "调整侧栏宽度" }).press("ArrowRight");
  await expect.poll(async () => (await list.boundingBox())!.width).toBeGreaterThan(restored);
});
