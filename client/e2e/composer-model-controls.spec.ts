import { composerModelFixture as fixture } from "./fixtures/composer-model.js";
import { test, expect, type Page } from "@playwright/test";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { selectConversation, waitForClientOnline } from "./fixtures/mobile.js";
import { DEFAULT_PALETTE } from "../src/palettes.js";

test.use({ serviceWorkers: "block" });
const controls=(page:Page)=>page.locator(".host-workspace:not([hidden]) .composer-model-controls");
const modelTrigger = (page: Page) => controls(page).getByRole("button", { name: /^此对话模型：/ });

async function expectButtonNames(group: ReturnType<Page["getByRole"]>, names: readonly string[]) {
  const buttons = group.getByRole("button");
  await expect(buttons).toHaveCount(names.length);
  for (const [index, name] of names.entries()) await expect(buttons.nth(index)).toHaveAccessibleName(name);
}

async function expectControlsBesideSend(page: Page) {
  const toolbar = page.locator(".host-workspace:not([hidden]) .composer-toolbar");
  const geometry = await toolbar.evaluate(node => {
    const group = node.querySelector(".composer-model-controls")!;
    // Stop and Send share one group while a reply runs; alone, Send is that group.
    const button = node.querySelector(".send-button")!, actions = button.closest(".composer-actions") ?? button;
    const bounds = group.getBoundingClientRect(), send = actions.getBoundingClientRect();
    const compact = getComputedStyle(group).order === "-1";
    return { compact, bottom: bounds.bottom, sendTop: send.top, adjacent: group.nextElementSibling === actions,
      gap: send.left - bounds.right, centerOffset: bounds.top + bounds.height / 2 - (send.top + send.height / 2),
      fits: node.scrollWidth <= node.clientWidth };
  });
  expect(geometry.adjacent).toBe(true);
  expect(geometry.fits).toBe(true);
  if (geometry.compact) {
    // Narrow chat columns place the settings on row one and Send on row two.
    expect(geometry.bottom).toBeLessThanOrEqual(geometry.sendTop);
    expect(geometry.sendTop - geometry.bottom).toBeLessThanOrEqual(14);
  } else {
    expect(geometry.gap).toBeGreaterThanOrEqual(0);
    expect(geometry.gap).toBeLessThanOrEqual(14);
    expect(Math.abs(geometry.centerOffset)).toBeLessThanOrEqual(1);
  }
}

test("desktop composer model and effort save through shared settings and retain the draft",async({page},info)=>{
  const f=await fixture(page);
  try {
    await selectConversation(page,f.direct.title);
    await page.getByLabel("消息",{exact:true}).fill("保留输入中的草稿");
    const model=modelTrigger(page);
    const effort=model.locator(".composer-effort-value");
    await expect(model).toHaveAccessibleName(/gpt-6\.1-sol/);
    await expect(model).toHaveAccessibleName(/high/);
    await expect(controls(page).locator(".composer-effort-trigger")).toHaveCount(0);
    await expect(model.locator(".composer-model-name")).toHaveText("gpt-6.1-sol");await expect(effort).toHaveText("high");
    for(const theme of ["light","dark","cli"]) {
      await page.evaluate(({theme,palette})=>{document.documentElement.dataset.theme=theme==="dark"?"dark":"light";document.documentElement.dataset.palette=theme==="cli"?theme:palette;},{theme,palette:DEFAULT_PALETTE});
      await page.locator(".host-workspace:not([hidden]) .composer").screenshot({path:info.outputPath(`composer-${theme}.png`),animations:"disabled"});
      await expectControlsBesideSend(page);
    }
    for (const width of [900, 761]) {
      await page.setViewportSize({width,height:900});
      await expect(model).toBeVisible();await expect(effort).toBeVisible();
      await expectControlsBesideSend(page);
      await expect(page.getByRole("button",{name:"发送消息",exact:true})).toBeInViewport();
    }
    await page.setViewportSize({width:1360,height:900});
    await model.click();
    const modelMenu=page.getByRole("group",{name:"此对话模型",exact:true});
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(modelMenu).toContainText("仅影响当前对话");
    await modelMenu.getByRole("button",{name:/^gpt-6-luna\b/}).click();
    await expect(modelMenu).toBeVisible();
    await expect(model.locator(".composer-model-name")).toHaveText("gpt-6-luna");await expect(effort).toHaveText("high");
    const effortMenu=page.getByRole("group",{name:"此对话思考强度",exact:true});
    await expect(effortMenu.getByRole("button",{name:"ultra",exact:true})).toHaveCount(0);
    await effortMenu.getByRole("button",{name:"max",exact:true}).click();
    await expect(effortMenu).toBeVisible();await expect(effort).toHaveText("max");
    await effortMenu.getByRole("button",{name:"low",exact:true}).click();
    await expect(effortMenu).toBeVisible();
    await expect(effort).toHaveText("low");
    await page.keyboard.press("Escape");
    await expect(model).toBeFocused();
    await expect(page.getByLabel("消息",{exact:true})).toHaveValue("保留输入中的草稿");
    // Global changes is OFF by default: per-conversation model & effort overrides keep Bot defaults intact (#343).
    expect(await f.config("alpha")).toMatchObject({model:"gpt-6.1-sol",effort:"high"});
    expect((await f.hub.store.conversation("owner", f.direct.id)).modelOverrides).toEqual({alpha:"gpt-6-luna"});
    expect((await f.hub.store.conversation("owner", f.direct.id)).effortOverrides).toEqual({alpha:"low"});
    expect(await f.config("beta")).toMatchObject({model:"opus",effort:"high"});
    expect(await readFile(path.join(f.root,"alpha/session.json"),"utf8")).toBe("preserved-session");
    expect(f.calls()).toBe(0);expect(await f.hub.store.db.get("SELECT COUNT(*) AS count FROM messages")).toEqual({count:0});
    await page.reload();await waitForClientOnline(page);await selectConversation(page,f.direct.title);
    await expect(model.locator(".composer-model-name")).toHaveText("gpt-6-luna");await expect(effort).toHaveText("low");
    await expect(page.getByLabel("消息",{exact:true})).toHaveValue("保留输入中的草稿");
    const run=await f.hub.store.publishBotMessage("alpha",{conversationId:f.direct.id,status:"streaming",blocks:[{type:"text",text:"正在处理"}]});
    await expect(page.locator(".host-workspace:not([hidden]) .composer-stop")).toBeVisible();
    await expectControlsBesideSend(page);
    await f.hub.store.publishBotMessage("alpha",{id:run.id,conversationId:f.direct.id,status:"complete",blocks:[{type:"text",text:"处理完成"}]});
    await expect(page.locator(".host-workspace:not([hidden]) .composer-stop")).toHaveCount(0);
    await page.setViewportSize({width:390,height:844});await expect(page.locator(".composer-model-controls")).toHaveCount(0);
    await page.setViewportSize({width:1360,height:900});await selectConversation(page,f.direct.title);
    await f.gateways[0]!.disconnect();
    // Both model and effort stay enabled while an override is active so the owner can clear back to Use Bot default.
    await expect(model).toBeEnabled();
    await model.click();
    await modelMenu.locator(".composer-model-list").getByRole("button",{name:/^使用 Bot 默认/}).click();
    await expect(model.locator(".composer-model-name")).toHaveText("gpt-6.1-sol");
    await expect(model).toBeEnabled();
    await effortMenu.getByRole("button",{name:"使用 Bot 默认",exact:true}).click();
    await expect(model).toBeDisabled();
    await f.hub.store.db.run("INSERT INTO bot_grants(user_id,bot_id) VALUES(?,?)",["owner","beta"]);
    await f.hub.store.db.run("UPDATE users SET role='member' WHERE id='owner'");
    await page.reload();await waitForClientOnline(page);await selectConversation(page,f.other.title);
    await expect(model).toBeDisabled();await expect(model).toHaveAttribute("title","仅拥有者可修改 Bot 设置");
  }finally{await f.dispose();}
});

test("group controls target the chosen Bot and ADHD omits composer model controls",async({page},info)=>{
  const f=await fixture(page);
  try {
    await selectConversation(page,f.group.title);await expect(controls(page)).toHaveCount(0);
    const recipients=page.locator(".host-workspace:not([hidden]) .composer-recipients");
    await recipients.click();await page.getByRole("group",{name:"回复的 Bot",exact:true}).getByRole("checkbox",{name:"beta",exact:true}).click();await recipients.click();
    await expect(modelTrigger(page).locator(".composer-model-name")).toHaveText("opus");
    await page.getByLabel("消息", { exact: true }).fill("@alpha，请看这里");
    await expect(modelTrigger(page).locator(".composer-model-name")).toHaveText("gpt-6.1-sol");
    await page.getByLabel("消息", { exact: true }).fill("");
    await expect(modelTrigger(page).locator(".composer-model-name")).toHaveText("opus");
    await modelTrigger(page).click();
    const menu=page.getByRole("group",{name:"此对话思考强度",exact:true});
    await expect(page.getByRole("group",{name:"此对话模型",exact:true})).toContainText("仅影响当前对话");
    await menu.getByRole("button",{name:"max",exact:true}).click();await expect(menu.getByRole("button",{name:"max",exact:true})).toHaveAttribute("aria-pressed","true");
    await page.keyboard.press("Escape");
    expect(await f.config("alpha")).toMatchObject({effort:"high"});expect(await f.config("beta")).toMatchObject({effort:"high"});
    expect((await f.hub.store.conversation("owner", f.group.id)).effortOverrides).toEqual({beta:"max"});
    await recipients.click();await page.getByRole("group",{name:"回复的 Bot",exact:true}).getByRole("checkbox",{name:"alpha",exact:true}).click();await recipients.click();
    await expect(controls(page)).toHaveCount(0);
    const panes=[f.direct,f.other];
    for(let i=0;i<4;i++)panes.push(await f.hub.store.createConversation("owner",["alpha"],`布局窗口 ${i+1}`,`layout-${i}`));
    await page.reload();await waitForClientOnline(page);
    await page.getByRole("button",{name:"打开 ADHD 模式",exact:true}).click();
    for(const chat of panes)await page.getByRole("checkbox",{name:`加入面板：测试主机 · ${chat.title}`,exact:true}).check();
    await page.getByLabel("ADHD 每行窗口数").selectOption("6");
    const first=page.locator(`.adhd-card[data-pane-conversation="${f.direct.id}"]`),second=page.locator(`.adhd-card[data-pane-conversation="${f.other.id}"]`);
    await first.locator(".composer textarea").fill("窗口自己的草稿");
    await expect(page.locator(".adhd-card")).toHaveCount(6);
    expect((await first.boundingBox())!.width).toBeLessThanOrEqual(310);
    expect(await page.locator(".adhd-grid").evaluate(node=>getComputedStyle(node).gridTemplateColumns.split(" ").length)).toBe(6);
    for(const card of [first,second]) {
      await expect(card.locator(".composer-model-controls")).toHaveCount(0);
      await expect(card.locator(".send-button")).toBeInViewport();
      expect(await card.locator(".composer").evaluate(node=>node.scrollWidth<=node.clientWidth)).toBe(true);
    }
    await expect(page.locator(".adhd-card .composer-model-controls")).toHaveCount(0);
    await expect(first.locator(".composer textarea")).toHaveValue("窗口自己的草稿");
    await first.locator(".composer").screenshot({path:info.outputPath("adhd-composer.png"),animations:"disabled"});
    await page.getByRole("button",{name:"返回聊天",exact:true}).click();
    await selectConversation(page,f.direct.title);
    await expect(modelTrigger(page).locator(".composer-model-name")).toHaveText("gpt-6.1-sol");
    await expectControlsBesideSend(page);
    await expect(page.getByLabel("消息",{exact:true})).toHaveValue("窗口自己的草稿");
    expect(f.calls()).toBe(0);
  }finally{await f.dispose();}
});


test("quick menus clamp to small windows, support keyboard and reset incompatible effort atomically when Global changes is enabled", async ({page}, info) => {
  const f=await fixture(page, {engine:"codex",model:"gpt-6-astra",effort:"ultra"});
  try {
    // Enable Settings -> Global changes so picking an incompatible model atomically resets Bot default effort across all conversations.
    await page.getByRole("button", { name: "设置", exact: true }).click();
    const settingsDialog = page.locator("dialog.preferences-dialog");
    await settingsDialog.getByRole("switch", { name: "Bot 全局修改", exact: true }).click();
    await settingsDialog.getByRole("button", { name: "关闭设置", exact: true }).click();

    await selectConversation(page,f.direct.title);
    await page.setViewportSize({width:900,height:500});
    const model=modelTrigger(page);
    const effort=model.locator(".composer-effort-value");
    await model.click();
    const menu=page.getByRole("group",{name:"选择模型（全局修改）",exact:true});
    await expect(menu.getByRole("button",{name:/^gpt-6-astra\b/})).toBeFocused();
    // ResizeObserver positions the populated menu after its layout changes.
    await expect.poll(async () => {
      const bounds = await menu.boundingBox();
      return !!bounds && bounds.x >= 8 && bounds.y >= 8 && bounds.x + bounds.width <= 892 && bounds.y + bounds.height <= 492;
    }).toBe(true);
    await page.keyboard.press("ArrowDown");
    await expect(menu.getByRole("button",{name:/^gpt-6-astra\b/})).not.toBeFocused();
    await expect(menu.locator("button:focus")).toHaveCount(1);
    await page.keyboard.press("Tab");await expect(menu).toHaveCount(0);
    await model.click();
    await menu.getByRole("button",{name:/^gpt-6-luna\b/}).click();
    await expect(menu).toBeVisible();await expect(model.locator(".composer-model-name")).toHaveText("gpt-6-luna");await expect(effort).toHaveText("跟随默认");
    expect(await f.config("alpha")).toMatchObject({model:"gpt-6-luna"});expect((await f.config("alpha")).effort).toBeUndefined();
    const levels=page.getByRole("group",{name:"思考强度（全局修改）",exact:true});
    await expectButtonNames(levels, ["low","medium","high","xhigh","max","跟随引擎默认"]);
    await levels.getByRole("button",{name:"max",exact:true}).focus();
    await expect(levels.getByRole("button",{name:"max",exact:true})).toBeFocused();
    await page.keyboard.press("Enter");await expect(levels).toBeVisible();await expect(effort).toHaveText("max");
    await page.keyboard.press("Escape");
    await page.setViewportSize({width:1200,height:820});
    for (const theme of ["light","dark","cli"]) {
      await page.evaluate(({theme,palette})=>{document.documentElement.dataset.theme=theme==="dark"?"dark":"light";document.documentElement.dataset.palette=theme==="cli"?theme:palette;},{theme,palette:DEFAULT_PALETTE});
      await model.click();await expect(levels.getByRole("button",{name:"max",exact:true})).toHaveAttribute("aria-pressed","true");
      await page.screenshot({path:info.outputPath(`quick-effort-${theme}.png`),animations:"disabled"});
      await page.keyboard.press("Escape");
    }
    await page.evaluate(({palette})=>{document.documentElement.dataset.theme="light";document.documentElement.dataset.palette=palette;},{palette:DEFAULT_PALETTE});
    await model.click();await expect(menu.getByRole("button",{name:/^gpt-6-luna\b/})).toBeFocused();
    await page.screenshot({path:info.outputPath("quick-model-light.png"),animations:"disabled"});
    await menu.getByRole("button",{name:/^gpt-6-luna\b/}).click();
    await expect(menu.getByRole("button",{name:/^gpt-6-luna\b/})).toHaveAttribute("aria-pressed","true");
    expect(await f.config("alpha")).toMatchObject({model:"gpt-6-luna",effort:"max"});
    expect((await f.hub.store.conversation("owner", f.direct.id)).effortOverrides).toBeUndefined();
  } finally {await f.dispose();}
});

test("the composer effort menu offers persistent after ultra on GPT-6.3-Astra only", async ({page}, info) => {
  const f=await fixture(page, {engine:"codex",model:"gpt-6.3-astra",effort:"ultra"});
  try {
    await selectConversation(page,f.direct.title);
    const model=modelTrigger(page);
    const effort=model.locator(".composer-effort-value");
    await model.click();
    const levels=page.getByRole("group",{name:"此对话思考强度",exact:true});
    await expectButtonNames(levels, ["low","medium","high","xhigh","max","ultra","使用 Bot 默认","持续模式"]);
    await page.keyboard.press("End");
    await expect(levels.getByRole("button",{name:"持续模式",exact:true})).toBeFocused();
    await page.mouse.move(0, 0);
    await levels.screenshot({path:info.outputPath("composer-effort-persistent-desktop.png"),animations:"disabled"});
    await page.keyboard.press("Enter");await expect(levels).toBeVisible();await expect(effort).toHaveText("persistent");
    await expect.poll(async()=>(await f.hub.store.conversation("owner", f.direct.id)).effortOverrides).toMatchObject({alpha:"persistent"});
    const composer=page.locator(".host-workspace:not([hidden]) .composer");
    await expect.poll(()=>effort.evaluate(node => node.scrollWidth <= node.clientWidth)).toBe(true);
    await composer.screenshot({path:info.outputPath("composer-persistent-desktop.png"),animations:"disabled"});
    const menu=page.getByRole("group",{name:"此对话模型",exact:true});
    await expect(menu.getByRole("button",{name:/^gpt-6\.3-astra\b/})).toBeVisible();
    await page.keyboard.press("Escape");
    // Phone: the same per-conversation levels live under the chat actions.
    await page.setViewportSize({width:390,height:844});
    await page.getByRole("button",{name:"更多聊天操作",exact:true}).click();
    const actions=page.getByRole("dialog",{name:"聊天操作",exact:true});
    await expect(actions.getByRole("button",{name:"此对话思考强度",exact:true})).toContainText("persistent");
    await actions.getByRole("button",{name:"此对话思考强度",exact:true}).click();
    const phoneLevels=page.getByRole("dialog",{name:"此对话思考强度",exact:true});
    await expect(phoneLevels.getByRole("button",{name:"persistent",exact:true})).toBeVisible();
    await expect(phoneLevels.getByRole("button",{name:"ultra",exact:true})).toBeVisible();
    await page.mouse.move(0, 0);
    await phoneLevels.screenshot({path:info.outputPath("conversation-effort-persistent-phone.png"),animations:"disabled"});
    expect(await f.config("alpha")).toMatchObject({model:"gpt-6.3-astra",effort:"ultra"});
    expect(f.calls()).toBe(0);
  } finally {await f.dispose();}
});

test("quick settings hold saves, block uncertain retries, and recover on reload", async ({page}) => {
  const f=await fixture(page);
  try {
    await selectConversation(page,f.direct.title);
    const model=modelTrigger(page);
    const menu=page.getByRole("group",{name:"此对话模型",exact:true});
    let writes=0, release: (()=>void)|undefined;
    const held=new Promise<void>(resolve=>{release=resolve;});
    await page.route(`**/api/conversations/${f.direct.id}/model*`,async route=>{
      if(route.request().method()==="PUT") {writes++;await held;await route.abort("failed");} else await route.continue();
    });
    await model.click();await menu.getByRole("button",{name:/^gpt-6-luna\b/}).click();
    await expect(menu.getByRole("status")).toHaveText("保存中…");await expect(model).toBeDisabled();
    await page.keyboard.press("Escape");await expect(menu).toBeVisible();
    release!();await expect(menu.getByRole("alert")).toContainText("未能保存模型设置");expect(writes).toBe(1);
    await expect(menu.getByRole("button",{name:/^gpt-6-luna\b/})).toBeDisabled();
    await expect(model.locator(".composer-model-name")).toHaveText("gpt-6.1-sol");
    await page.unroute(`**/api/conversations/${f.direct.id}/model*`);
    await menu.getByRole("button",{name:"重新读取",exact:true}).click();
    await menu.getByRole("button",{name:/^gpt-6-luna\b/}).click();
    await expect(menu.getByRole("button",{name:/^gpt-6-luna\b/})).toHaveAttribute("aria-pressed","true");
    expect((await f.hub.store.conversation("owner", f.direct.id)).modelOverrides).toEqual({alpha:"gpt-6-luna"});
    expect(await f.config("alpha")).toMatchObject({model:"gpt-6.1-sol",effort:"high"});
    await selectConversation(page,f.other.title);await expect(menu).toHaveCount(0);
    await expect(model.locator(".composer-model-name")).toHaveText("opus");expect(f.calls()).toBe(0);
  } finally {await f.dispose();}
});

test("a list that could not be read is not called a failed save", async ({page}) => {
  const f=await fixture(page,{engine:"claude",model:"opus",effort:"high"});
  try {
    // What the Hub answers when the Bot is still reading its first list.
    await page.route("**/api/bots/alpha/model*",route=>route.fulfill({status:504,json:{error:"bot_timeout"}}));
    await selectConversation(page,f.direct.title);
    await modelTrigger(page).click();
    const menu=page.getByRole("group",{name:"此对话模型",exact:true});
    await expect(menu.getByRole("alert")).toHaveText("暂时无法读取模型目录，请稍后重试。");
    await page.unroute("**/api/bots/alpha/model*");
    await menu.getByRole("button",{name:"重新读取",exact:true}).click();
    await expect(menu.getByRole("alert")).toHaveCount(0);
    await expect(menu.getByRole("button",{name:/^opus\b/}).first()).toBeVisible();
  } finally {await f.dispose();}
});

for (const spec of [
  {engine:"claude",model:"claude-opus-5-5[1m]",effort:"xhigh",levels:["low","medium","high","xhigh","max","使用 Bot 默认"]},
  {engine:"kimi",model:"kimi-for-coding",effort:"high",levels:["low","high","max","使用 Bot 默认"]},
  {engine:"deepseek",model:"fixture/deepseek-v4-pro",effort:"high",levels:["off","low","medium","high","使用 Bot 默认"]},
  {engine:"antigravity",model:"gemini-3.8-flash-high",effort:"",levels:["low","medium","high","使用 Bot 默认"]},
] as const) test(`quick effort uses ${spec.engine} model capabilities`,async({page})=>{
  const previous=process.env.ANTIGRAVITY_EXECUTABLE;
  if(spec.engine==="antigravity")process.env.ANTIGRAVITY_EXECUTABLE=path.resolve("../tests/fixtures/agy-models.mjs");
  const f=await fixture(page,spec);
  const deepSeekKeys = ["TAROBOT_MODEL_DISCOVERY", "DSH_EXECUTABLE", "DSH_HOME", "DSH_FIXTURE_CATALOG"] as const;
  const previousDeepSeek = deepSeekKeys.map(key => process.env[key]);
  try {
    if (spec.engine === "deepseek") {
      // Exercise native-shaped discovery through the real Gateway. The fixture
      // accepts only session/modelCatalog, so no model turn can be submitted.
      process.env.TAROBOT_MODEL_DISCOVERY = "1";
      process.env.DSH_EXECUTABLE = path.resolve("../tests/fixtures/deepseek-models.mjs");
      process.env.DSH_HOME = path.join(f.root, "dsh");
      process.env.DSH_FIXTURE_CATALOG = path.join(f.root, "catalog.json");
      await mkdir(process.env.DSH_HOME); await mkdir(path.join(f.root, "alpha", "workspace"), {recursive:true});
      await writeFile(process.env.DSH_FIXTURE_CATALOG, JSON.stringify({ default: { provider: "fixture", model: "deepseek-v4-pro", reasoningEffort: "high" }, groups: [{ id: "fixture", models: [{ id: "deepseek-v4-pro", name: "DeepSeek fixture", reasoning: { efforts: ["off", "low", "medium", "high"].map(id => ({ id })) } }] }], routableProviders: ["fixture"], failures: [] }));
    }
    await selectConversation(page,f.direct.title);
    const model=modelTrigger(page);await model.click();
    const menu=page.getByRole("group",{name:"此对话思考强度",exact:true});
    await expectButtonNames(menu, spec.levels);
    // Merely opening the preset does not turn its implicit effort into an override.
    expect((await f.config("alpha")).model).toBe(spec.model);expect((await f.config("alpha")).effort).toBe(spec.effort || undefined);
    if (spec.engine !== "antigravity") {
      await menu.getByRole("button",{name:"low",exact:true}).click();
      await expect(menu.getByRole("button",{name:"low",exact:true})).toHaveAttribute("aria-pressed","true");
      expect(await f.config("alpha")).toMatchObject({model:spec.model,effort:spec.effort});
      expect((await f.hub.store.conversation("owner", f.direct.id)).effortOverrides).toEqual({alpha:"low"});
    }
    await page.keyboard.press("Escape");
    if(spec.engine==="antigravity") {
      await modelTrigger(page).click();
      await page.getByRole("group",{name:"此对话模型",exact:true}).getByRole("button",{name:/^GPT-OSS 120B/}).click();
      await expect(modelTrigger(page).locator(".composer-model-name")).toHaveText("gpt-oss-120b");
      await expect(modelTrigger(page).locator(".composer-effort-value")).toHaveText("medium");
      await expect(menu).toContainText("当前模型不支持调节思考强度");
      expect((await f.hub.store.conversation("owner", f.direct.id)).modelOverrides).toEqual({alpha:"gpt-oss-120b-medium"});
      expect(await f.config("alpha")).toMatchObject({model:spec.model});
    }
    expect(f.calls()).toBe(0);expect(await readFile(path.join(f.root,"alpha/session.json"),"utf8")).toBe("preserved-session");
  } finally {await f.dispose();if(previous===undefined)delete process.env.ANTIGRAVITY_EXECUTABLE;else process.env.ANTIGRAVITY_EXECUTABLE=previous;deepSeekKeys.forEach((key, index) => { const value = previousDeepSeek[index]; if (value === undefined) delete process.env[key]; else process.env[key] = value; });}
});

test("Antigravity opens without flashing fallback choices while reading a conversation override", async ({ page }) => {
  const previous = process.env.ANTIGRAVITY_EXECUTABLE;
  process.env.ANTIGRAVITY_EXECUTABLE = path.resolve("../tests/fixtures/agy-models.mjs");
  const f = await fixture(page, { engine: "antigravity", model: "gemini-3.8-flash-high", effort: "high" });
  const release = Promise.withResolvers<void>();
  try {
    await f.hub.store.updateConversationModel("owner", f.direct.id, "alpha", "gemini-3.8-flash-high");
    await f.hub.store.updateConversationEffort("owner", f.direct.id, "alpha", "low");
    await page.reload();
    await waitForClientOnline(page);
    await selectConversation(page, f.direct.title);
    const trigger = modelTrigger(page);
    await expect(trigger.locator(".composer-effort-value")).toHaveText("low");
    await page.route("**/api/bots/alpha/model", async route => {
      await release.promise;
      await route.continue();
    });
    const menu = page.locator(".composer-settings-menu");
    await trigger.click();
    await expect(menu.getByRole("status")).toHaveText("正在读取…");
    await expect(menu.locator(".composer-effort-slider, .composer-model-list button")).toHaveCount(0);
    await expect(menu).not.toContainText("high");
    release.resolve();
    await expect(menu.getByRole("slider")).toHaveAttribute("aria-valuetext", "low");
    await expect(trigger).toHaveAccessibleName("此对话模型：gemini-3.8-flash · 思考强度：low");
    expect((await f.hub.store.conversation("owner", f.direct.id)).effortOverrides).toEqual({alpha:"low"});
  } finally {
    release.resolve();
    await f.dispose();
    if (previous === undefined) delete process.env.ANTIGRAVITY_EXECUTABLE;
    else process.env.ANTIGRAVITY_EXECUTABLE = previous;
  }
});

test("drag previews locally, saves on release and restores the last rank after reopening persistent mode", async ({ page }) => {
  const f = await fixture(page, { engine: "codex", model: "gpt-6.3-astra", effort: "high" });
  try {
    await selectConversation(page, f.direct.title);
    const button = modelTrigger(page);
    const slider = page.getByRole("slider", { name: "思考强度" });
    const persistent = page.getByRole("button", { name: "持续模式", exact: true });
    const saved = async () => (await f.hub.store.conversation("owner", f.direct.id)).effortOverrides?.alpha;
    await button.click();
    await expect(slider).toHaveAttribute("aria-valuetext", "high");
    const bounds = (await page.locator(".effort-rail").boundingBox())!;
    const move = (i: number) => page.mouse.move(bounds.x + bounds.width * i / 5, bounds.y + bounds.height / 2, { steps: 5 });
    await move(2);
    await page.mouse.down();
    await move(4.15);
    await expect(slider).toHaveAttribute("aria-valuetext", "max");
    expect(await saved()).toBeUndefined();
    await page.mouse.up();
    await expect.poll(saved).toBe("max");
    await persistent.click();
    await expect.poll(saved).toBe("persistent");
    await page.keyboard.press("Escape");
    await button.click();
    await expect(persistent).toHaveAttribute("aria-pressed", "true");
    await persistent.click();
    await expect.poll(saved).toBe("max");
    await slider.press("ArrowRight");
    await expect.poll(saved).toBe("ultra");
    await expect(slider).toBeFocused();
    await persistent.click();
    await expect.poll(saved).toBe("persistent");
    await page.locator(".composer-model-list").getByRole("button", { name: /^gpt-6-luna\b/ }).click();
    await expect(persistent).toHaveCount(0);
    await expect(slider).toHaveAttribute("max", "4");
    await expect(button.locator(".composer-effort-value")).toHaveText("high");
    expect(await saved()).toBeUndefined();
    expect(await f.config("alpha")).toMatchObject({ model: "gpt-6.3-astra", effort: "high" });
  } finally {
    await f.dispose();
  }
});
