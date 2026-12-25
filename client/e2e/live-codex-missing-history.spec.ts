import { preparePairing } from "./fixtures/pairing-invite.js";
import { selectConversation, waitForClientOnline } from "./fixtures/mobile.js";
import { clickAppAction } from "./fixtures/desktop-actions.js";
import { test, expect, type Page } from "@playwright/test";
import { execFileSync } from "node:child_process";
import { mkdir, mkdtemp, readdir, rename, rm, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import os from "node:os";
import path from "node:path";
import { HubServer } from "../../src/hub/server.js";
import { SessionStore } from "../../src/state/session-store.js";
import { buildCoreConversationKey } from "../../src/core/message-normalizer.js";
import { blocksText, type Message } from "../../src/client-protocol/index.js";
import { isRunActive, nativeRun } from "../../src/client-protocol/run.js";

/** The real Codex CLI with its own CODEX_HOME and a loopback provider: no account, no quota, no daily Host. */
async function loopbackCodex(root: string) {
  const home = path.join(root, "codex-home"); await mkdir(home);
  const inputs: string[] = [];
  const server = createServer(async (request, response) => {
    let raw = ""; for await (const chunk of request) raw += chunk;
    if (!request.url?.includes("responses")) { response.writeHead(404).end(); return; }
    const input = JSON.stringify(JSON.parse(raw).input); inputs.push(input);
    const asked = [...new Set(input.match(/QUESTION_[A-Z]+/g) ?? [])], id = `r${inputs.length}`;
    const item = { type: "message", id: `m${inputs.length}`, role: "assistant", status: "completed", content: [{ type: "output_text", text: `CONTEXT ${asked.join(" ")}`, annotations: [] }] };
    let sequence = 0; const push = (type: string, data: object) => response.write(`event: ${type}\ndata: ${JSON.stringify({ type, sequence_number: sequence++, ...data })}\n\n`);
    response.writeHead(200, { "content-type": "text/event-stream" });
    push("response.created", { response: { id, object: "response", status: "in_progress", output: [] } });
    push("response.output_item.done", { output_index: 0, item });
    push("response.completed", { response: { id, object: "response", status: "completed", output: [item], usage: { input_tokens: 10, output_tokens: 5, total_tokens: 15 } } });
    response.end();
  });
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  await writeFile(path.join(home, "config.toml"), `model = "gpt-5.4"\nmodel_provider = "loopback"\n[model_providers.loopback]\nname = "Loopback"\nwire_api = "responses"\nbase_url = "http://127.0.0.1:${(server.address() as AddressInfo).port}/v1"\nsupports_websockets = false\nrequest_max_retries = 0\nstream_max_retries = 0\n`);
  const historyFile = async (thread: string) => {
    const found = (await readdir(path.join(home, "sessions"), { recursive: true, withFileTypes: true })).find(entry => entry.isFile() && entry.name.includes(thread));
    if (!found) throw new Error("Codex wrote no history"); return path.join(found.parentPath, found.name);
  };
  return { home, inputs, historyFile, close: () => { server.closeAllConnections(); server.close(); } };
}

/** End only the Codex processes below this test, as an update or a crash would. */
function endOwnCodex(): number {
  const rows = execFileSync("ps", ["-axo", "pid=,ppid=,command="], { encoding: "utf8" }).split("\n").flatMap(line => { const m = line.match(/^\s*(\d+)\s+(\d+)\s+(.*)$/); return m ? [{ pid: +m[1]!, ppid: +m[2]!, command: m[3]! }] : []; });
  const mine = new Set([process.pid]); for (let size = 0; size !== mine.size;) { size = mine.size; for (const row of rows) if (mine.has(row.ppid)) mine.add(row.pid); }
  const found = rows.filter(row => row.pid !== process.pid && mine.has(row.pid) && /codex\b.*\bapp-server\b/.test(row.command));
  for (const row of found) try { process.kill(row.pid, "SIGTERM"); } catch { /* already gone */ }
  return found.length;
}

test("a chat whose Codex history is gone asks the user instead of silently starting over", async ({ page, browser }, info) => {
  test.skip(process.env.TAROCUB_LIVE_CODEX_MISSING_HISTORY !== "1", "requires an installed Codex CLI"); test.setTimeout(120_000); page.setDefaultTimeout(10_000);
  const root = await mkdtemp(path.join(os.tmpdir(), "live-codex-missing-")), workspace = path.join(root, "project"); await mkdir(workspace);
  const codex = await loopbackCodex(root);
  const env = { ...process.env, CODEX_HOME: codex.home, HOME: root, NO_PROXY: "127.0.0.1,localhost" };
  const hub = await HubServer.start({ stateDir: path.join(root, "hub"), clientDir: path.resolve("dist"), managedBots: { entrypoint: path.resolve("../dist/src/index.js"), env } });
  const phoneContext = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true }), phone = await phoneContext.newPage();
  const pair = async (device: Page) => { await device.goto(hub.url); await preparePairing(device, hub); await device.getByRole("button", { name: "配对此设备", exact: true }).click(); await hub.auth.approve(await device.getByLabel("配对码", { exact: true }).innerText(), "local-owner"); await device.getByLabel("配对码", { exact: true }).waitFor({ state: "hidden" }); await waitForClientOnline(device); };
  const send = async (text: string) => { await page.getByRole("textbox", { name: "消息", exact: true }).fill(text); await page.getByRole("button", { name: "发送消息", exact: true }).click(); await expect(page.getByRole("textbox", { name: "消息", exact: true })).toHaveValue(""); };
  try {
    const bot = await hub.botManager!.create("owner", { requestId: "missing_history_bot", name: "项目助手", engine: "codex", model: "gpt-5.4", effort: "low", workspace });
    const sessions = new SessionStore(path.join(root, "hub", "bots", bot.id, "session.json"));
    await expect.poll(async () => (await hub.store.bots("owner"))[0]?.online, { timeout: 30_000 }).toBe(1); await pair(page);
    await page.getByRole("button", { name: "打开 项目助手", exact: true }).click(); await page.getByPlaceholder("为这段对话起个名字").fill("项目讨论"); await page.getByRole("button", { name: "创建对话", exact: true }).click();
    await expect(page.getByRole("heading", { name: "项目讨论", exact: true })).toBeVisible();
    const chat = (await hub.store.conversations("owner"))[0]!;
    // A message status only says the card was delivered; its run says how the turn ended.
    const outcome = (message: Message) => message.blocks.map(block => block.type === "card" ? nativeRun(block)?.phase : undefined).find(Boolean);
    const replies = async (): Promise<Message[]> => (await hub.store.snapshot("owner", chat.id)).messages.filter(m => { const phase = m.authorType === "bot" && outcome(m); return phase && !isRunActive(phase); });
    const shown = (message: Message) => JSON.stringify(message.blocks);
    const bound = async () => (await sessions.findByConversationKey(buildCoreConversationKey(chat.id)))?.codexSessionId;

    await send("QUESTION_ONE"); await expect.poll(async () => (await replies()).length, { timeout: 30_000 }).toBe(1);
    await send("QUESTION_TWO"); await expect.poll(async () => (await replies()).length, { timeout: 30_000 }).toBe(2);
    expect(shown((await replies())[1]!)).toContain("CONTEXT QUESTION_ONE QUESTION_TWO");
    const original = (await bound())!, file = await codex.historyFile(original), saved = path.join(root, "saved.jsonl");

    await rename(file, saved); expect(endOwnCodex()).toBeGreaterThan(0);
    await send("QUESTION_THREE"); await expect.poll(async () => (await replies()).length, { timeout: 30_000 }).toBe(3);
    await send("QUESTION_FOUR");
    await expect.poll(async () => (await replies()).length, { timeout: 30_000 }).toBe(4);
    for (const reply of (await replies()).slice(2)) { expect(outcome(reply)).toBe("error"); expect(shown(reply)).toContain("找不到对应的 Codex 原生会话"); }
    expect(codex.inputs.some(input => /QUESTION_(THREE|FOUR)/.test(input))).toBe(false); expect(await bound()).toBe(original);
    await expect(page.locator("li code", { hasText: "/reset" }).last()).toBeVisible(); await page.screenshot({ path: info.outputPath("desktop-missing.png") });
    await pair(phone); await selectConversation(phone, chat.title); await expect(phone.locator("li code", { hasText: "/reset" }).last()).toBeVisible(); await phone.screenshot({ path: info.outputPath("phone-missing.png") });

    // Way 1: the history is back. The failed message is resent by the user and has its context.
    await rename(saved, file);
    const userRow = (text: string) => page.locator("[data-message-id]").filter({ hasText: text }).first();
    const resend = async (text: string) => { const row = userRow(text); await row.hover(); await row.getByRole("button", { name: "重新发送消息", exact: true }).click(); };
    await resend("QUESTION_THREE"); await expect.poll(async () => (await replies()).length, { timeout: 30_000 }).toBe(5);
    expect(shown((await replies())[4]!)).toContain("CONTEXT QUESTION_ONE QUESTION_TWO QUESTION_THREE"); expect(await bound()).toBe(original);

    // Way 2: the user starts over with the control the text names.
    await rename(file, saved); endOwnCodex();
    await send("QUESTION_FIVE"); await expect.poll(async () => (await replies()).length, { timeout: 30_000 }).toBe(6); expect(outcome((await replies())[5]!)).toBe("error");
    await clickAppAction(page, "对话设置", page.getByRole("button", { name: "对话设置", exact: true })); await page.getByRole("button", { name: "高级对话管理", exact: true }).click(); await page.getByRole("button", { name: "重新开始上下文", exact: true }).click();
    await page.getByRole("dialog", { name: "重新开始上下文", exact: true }).getByRole("button", { name: "确认", exact: true }).click();
    await expect.poll(bound, { timeout: 30_000 }).toBeUndefined(); expect(codex.inputs.some(input => input.includes("QUESTION_FIVE"))).toBe(false);
    const before = (await replies()).length;
    await resend("QUESTION_FIVE"); await expect.poll(async () => (await replies()).length, { timeout: 30_000 }).toBeGreaterThan(before);
    await expect.poll(async () => shown((await replies()).at(-1)!), { timeout: 30_000 }).toContain("CONTEXT QUESTION_FIVE"); expect(await bound()).not.toBe(original);
    expect((await hub.store.snapshot("owner", chat.id)).messages.filter(m => m.authorType === "user" && blocksText(m.blocks) === "QUESTION_FOUR").length).toBe(1);
    await page.screenshot({ path: info.outputPath("desktop-restarted.png") });
  } finally { await phoneContext.close(); await hub.close(); codex.close(); await rm(root, { recursive: true, force: true }); }
});
