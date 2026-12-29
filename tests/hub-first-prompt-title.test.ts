import { createHash } from "node:crypto";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ConversationTitles } from "../src/hub/conversation-titles.js";
import { HubServer } from "../src/hub/server.js";
import { HubError } from "../src/hub/errors.js";
import { HostCliError, LocalHostClient } from "../src/host-cli/client.js";
import { runConversationsCommand } from "../src/host-cli/conversations.js";
import { startHubControl } from "../src/hub/service.js";
import { firstPromptTitle } from "../src/client-protocol/first-prompt-title.js";

let root: string, hub: HubServer, client: LocalHostClient, stopControl: () => Promise<void>;
beforeEach(async () => {
  root = await mkdtemp(path.join(os.tmpdir(), "first-prompt-title-"));
  hub = await HubServer.start({ stateDir: root });
  await hub.store.db.run("INSERT INTO bots(id,name,secret_hash) VALUES('bot','Sol','fixture')");
  stopControl = await startHubControl(root, {
    running: true, pid: process.pid, url: hub.url, instanceUrl: hub.instanceUrl, publicKey: hub.auth.publicKey,
  }, () => {}, { enrollController: value => hub.enrollLocalController(value) });
  client = await LocalHostClient.connect(root, { enroll: true });
});
afterEach(async () => {
  client?.close();
  await stopControl?.();
  await hub?.close();
  await rm(root, { recursive: true, force: true });
});

const placeholder = "与 Sol 的新对话";
const create = async (id: string, fields: Record<string, unknown> = {}) =>
  client.request<{ id: string; title: string }>("/api/conversations", "POST", {
    v: 1, type: "conversation.create", conversationType: "direct", botIds: ["bot"], title: placeholder,
    clientActionId: id, ...fields,
  });
const title = async (id: string) => (await hub.store.conversations("owner")).find(chat => chat.id === id)?.title;
const send = (conversationId: string, clientMsgId: string, text: string) =>
  hub.store.sendMessage("owner", { conversationId, clientMsgId, text, attachments: [] });

async function completeExchange(conversationId: string, key: string, prompt: string, reply: string) {
  const { message } = await send(conversationId, key, prompt);
  const answer = await hub.store.publishBotMessage("bot", {
    conversationId, replyTo: message.id, status: "complete", blocks: [{ type: "text", text: reply }],
  });
  await hub.store.acknowledgeDelivery("bot", message.id, { outcome: "completed" });
  return { message, answer };
}

it("seeds a CLI-created chat once and keeps the durable title after create and send retries", async () => {
  const flags = { bot: "bot", requestId: "cli_unnamed" };
  const result = await runConversationsCommand(client, "create", flags);
  if (!("conversation" in result)) throw new Error("expected CLI creation receipt");
  const chat = result.conversation;
  expect(chat.title).toBe(placeholder);
  const text = "帮我修 Windows 对话列表跳动。再补测试";
  const [first] = await Promise.all([
    send(chat.id, "first", text),
    send(chat.id, "second", "Another message"),
  ]);
  expect(await title(chat.id)).toBe("帮我修 Windows 对话列表跳动");
  const retry = await send(chat.id, "first", text);
  expect(retry.duplicate).toBe(true);
  expect(retry.message.id).toBe(first.message.id);
  expect(await runConversationsCommand(client, "create", flags)).toMatchObject({
    conversation: { id: chat.id, title: "帮我修 Windows 对话列表跳动" },
  });
});

it("preserves explicit, pre-send manual, legacy and group titles", async () => {
  const named = await runConversationsCommand(client, "create", { bot: "bot", title: placeholder });
  if (!("conversation" in named)) throw new Error("expected CLI creation receipt");
  const renamed = await create("renamed", { titleFromFirstPrompt: true });
  // Even renaming to the original placeholder records an explicit choice.
  await hub.store.updateConversation("owner", renamed.id, { title: placeholder });
  const legacy = await create("legacy");
  const group = await create("group", { titleFromFirstPrompt: true, conversationType: "group" });
  for (const [index, chat] of [named.conversation, renamed, legacy, group].entries()) {
    await send(chat.id, `message_${index}`, "Should never become the title");
    expect(await title(chat.id)).toBe(placeholder);
  }
});

it("a manual rename wins in either order against the first prompt", async () => {
  for (const renameFirst of [true, false]) {
    const chat = await create(`race_${renameFirst}`, { titleFromFirstPrompt: true });
    const rename = () => hub.store.updateConversation("owner", chat.id, { title: "Chosen name" });
    const prompt = () => send(chat.id, `prompt_${renameFirst}`, "Suggested title");
    await Promise.all(renameFirst ? [rename(), prompt()] : [prompt(), rename()]);
    expect(await title(chat.id)).toBe("Chosen name");
  }
});

it("clears the pending flag on the published update even if the suggested title matches", async () => {
  const chat = await create("matching", { titleFromFirstPrompt: true });
  expect(chat).toHaveProperty("titleFromFirstPrompt", true);
  const first = await send(chat.id, "matching_message", placeholder);
  expect(first.titledConversation).toMatchObject({ id: chat.id, title: placeholder });
  expect(first.titledConversation).not.toHaveProperty("titleFromFirstPrompt");
  await send(chat.id, "next_message", "Another suggestion");
  expect(await title(chat.id)).toBe(placeholder);
});

it("waits for usable human text and never seeds from Bot-authored inputs", async () => {
  const chat = await create("unnamed", { titleFromFirstPrompt: true });
  await hub.store.publishBotMessage("bot", { conversationId: chat.id, blocks: [{ type: "text", text: "Bot hello" }] });
  await hub.store.db.transaction(() => hub.store.historyNoticeInTransaction(chat.id, "fixture", "System notice"));
  await hub.store.sendMessage("owner", {
    conversationId: chat.id, clientMsgId: "delegated", text: "Bot task", attachments: [],
    botSource: { hostId: "fixture_host", hostName: "Fixture", botId: "sender", botName: "Sender", requestId: "delegate", hops: 1 },
  });
  await send(chat.id, "command", " /help ");
  expect(await title(chat.id)).toBe(placeholder);
  await expect(hub.store.sendMessage("owner", {
    conversationId: chat.id, clientMsgId: "rejected", text: "Invalid upload", attachments: ["missing"],
  })).rejects.toThrow("attachment_not_found");
  await send(chat.id, "ordinary", "  /review   Check the queue.  Then test upgrades.");
  expect(await title(chat.id)).toBe("Check the queue");
  await hub.store.updateConversation("owner", chat.id, { title: "My title" });
  await send(chat.id, "later", "Another message");
  expect(await title(chat.id)).toBe("My title");
});

it("keeps pre-upgrade data intact and persists pending and assigned titles across Host restarts", async () => {
  const old = await create("pre_upgrade");
  await hub.store.db.exec("ALTER TABLE conversations DROP COLUMN title_pending");
  await hub.close();
  hub = await HubServer.start({ stateDir: root });
  await send(old.id, "old_message", "Prompt in an existing conversation");
  expect(await title(old.id)).toBe(placeholder);
  const pending = await hub.store.createConversation("owner", ["bot"], placeholder, "pending", { titleFromFirstPrompt: true });
  await hub.close();
  hub = await HubServer.start({ stateDir: root });
  await send(pending.id, "after_start", "Name after restart");
  await hub.close();
  hub = await HubServer.start({ stateDir: root });
  await send(pending.id, "another_start", "Keep prior title");
  expect(await title(pending.id)).toBe("Name after restart");
});

it.each([
  ["\n \t 修复　对话列表！然后检查同步。", "修复 对话列表"],
  ["  /review@bot  Check   the queue,\nMore details", "Check the queue"],
  ["/help", ""],
  ["  \n  ", ""],
  ["！…", ""],
  ["Fix the recurring Windows conversation jitter after refresh", "Fix the recurring Windows conversation"],
  ["中".repeat(25), "中".repeat(20)],
  ["x".repeat(41), "x".repeat(40)],
  ["𠮷".repeat(21), "𠮷".repeat(20)],
  ["👩🏽‍💻".repeat(41), "👩🏽‍💻".repeat(36)],
  ["e\u0301".repeat(41), "e\u0301".repeat(40)],
])("derives a bounded title from %s", (prompt, expected) => {
  expect(firstPromptTitle(prompt)).toBe(expected);
});

it("waits for a topic, generates once on the responding Bot, and only regenerates explicitly", async () => {
  const chat = await create("new_topic", { titleFromFirstPrompt: true });
  const requests: { prompt: string; reply: string }[] = [];
  const api = hub as unknown as { callBot: (id:string, method:string, params:{prompt:string;reply:string})=>Promise<unknown>; instanceRequest:(botId:string, method:string, params:unknown)=>Promise<unknown> };
  api.callBot = async (botId, method, params) => {
    if (method !== "conversation.summarizeTitle") return null;
    expect(botId).toBe("bot"); requests.push(params);
    return { title: requests.length === 1 ? "外接盘备份失败" : "云端备份" };
  };
  const exchange = async (key: string, text: string, response: string) => {
    const { message } = await send(chat.id, key, text);
    await api.instanceRequest("bot","publish",{conversationId:chat.id,replyTo:message.id,status:"complete",blocks:[{type:"text",text:response}]});
    await api.instanceRequest("bot","ack",{messageId:message.id,turnOutcome:{outcome:"completed"}});
  };
  await exchange("one","Hi!","你好！");
  expect(await title(chat.id)).toEqual("Hi");
  expect(requests).toHaveLength(0);
  await exchange("two","为什么我的外接盘断开后备份失败？","因为目标盘不在线。");
  await expect.poll(() => title(chat.id)).toEqual("外接盘备份失败");
  expect(requests[0]).toMatchObject({prompt:"为什么我的外接盘断开后备份失败？",reply:"因为目标盘不在线。"});
  await exchange("three","用云存储呢？","检查云端空间。");
  expect(await title(chat.id)).toEqual("外接盘备份失败");
  expect(requests).toHaveLength(1);
  const result = await client.request<{conversation:{title:string}}>(`/api/conversations/${chat.id}/regenerate-title`,"POST",{});
  expect(result.conversation.title).toEqual("云端备份");
  expect(requests[1]?.reply).toContain("检查云端空间");
  expect(await hub.store.db.get("SELECT count(*) n FROM messages WHERE conversation_id=?",[chat.id])).toMatchObject({n:6});
});

it("rejects late titles after an identical rename and never reclaims on restart",async()=>{
  const chat=await create("claim",{titleFromFirstPrompt:true});
  const {message}=await send(chat.id,"a","排查备份失败");
  await hub.store.publishBotMessage("bot",{conversationId:chat.id,replyTo:message.id,blocks:[{type:"text",text:"外接盘已断开"}],status:"complete"});
  let release!: (v:unknown)=>void;
  let calls=0;
  const titles=new ConversationTitles(hub.store,async()=>{calls++; return new Promise(r=>{release=r})},async()=>{});
  await hub.store.acknowledgeDelivery("bot",message.id,{outcome:"completed"});
  const job=titles.onCompletedTurn("bot",message.id);
  await expect.poll(()=>calls).toBe(1);
  await expect(titles.summarize(chat.id,{userId:"owner",validate:async()=>{}})).rejects.toThrow("conversation_title_busy");
  await client.request(`/api/conversations/${chat.id}/title`,"PUT",{title:"排查备份失败"});
  release({title:"不允许覆盖"});
  await expect(job).rejects.toThrow("conversation_title_stale");
  expect(await title(chat.id)).toBe("排查备份失败");
  await hub.close();
  hub=await HubServer.start({stateDir:root});
  const again=new ConversationTitles(hub.store,async()=>{calls++;return {title:"late"}},async()=>{});
  await again.onCompletedTurn("bot",message.id);
  expect(calls).toBe(1);
});

it("leaves named and group conversations alone and consumes an unsuccessful attempt",async()=>{
  let calls=0;
  const titles=new ConversationTitles(hub.store,async()=>{calls++;throw new Error("offline")},async()=>{});
  for(const [i,opts] of [{},{titleFromFirstPrompt:true,conversationType:"group"},{titleFromFirstPrompt:true}].entries()){
    const chat=await create("failure_"+i,opts);
    const {message}=await send(chat.id,"msg_"+i,"排查备份失败");
    await hub.store.publishBotMessage("bot",{conversationId:chat.id,replyTo:message.id,blocks:[{type:"text",text:"外接盘已断开"}],status:"complete"});
    await hub.store.acknowledgeDelivery("bot",message.id,{outcome:"completed"});
    if(i===2)await expect(titles.onCompletedTurn("bot",message.id)).rejects.toThrow("conversation_title_unavailable");
    await titles.onCompletedTurn("bot",message.id);
    expect(await title(chat.id)).toBe(i===2?"排查备份失败":placeholder);
  }
  expect(calls).toBe(1);
});

it("waits for a completed exchange and excludes standalone file captions and intermediate replies", async () => {
  const chat = await create("artifact_caption", { titleFromFirstPrompt: true });
  const { message } = await send(chat.id, "artifact_request", "排查每日备份失败");
  const bytes = Buffer.from("backup history");
  const name = "backup.txt", mime = "text/plain";
  const attachmentId = await hub.attachments.importForBot("bot", {
    conversationId: chat.id, name, mime, size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex"),
  }, bytes);
  await hub.store.publishBotMessage("bot", {
    conversationId: chat.id, replyTo: message.id, status: "complete", blocks: [
      { type: "text", text: "已附上日志" }, { type: "file", attachmentId, name, mime, size: bytes.length },
    ],
  });
  await hub.store.publishBotMessage("bot", {
    conversationId: chat.id, replyTo: message.id, status: "streaming", blocks: [{ type: "text", text: "正在分析日志" }],
  });
  const generate = vi.fn(async () => ({ title: "备份目标卷离线" }));
  const titles = new ConversationTitles(hub.store, generate, async () => {});
  await titles.onCompletedTurn("bot", message.id);
  expect(generate).not.toHaveBeenCalled();

  await hub.store.acknowledgeDelivery("bot", message.id, { outcome: "completed" });
  await titles.onCompletedTurn("bot", message.id);
  expect(generate).not.toHaveBeenCalled();
  expect(await title(chat.id)).toBe("排查每日备份失败");

  const { message: next } = await completeExchange(chat.id, "diagnosis", "备份程序为什么退出？", "目标卷已经卸载。");
  await titles.onCompletedTurn("bot", next.id);
  expect(generate).toHaveBeenCalledExactlyOnceWith("bot", {
    conversationId: chat.id, userId: "owner", prompt: "备份程序为什么退出？", reply: "目标卷已经卸载。",
  });
  expect(await title(chat.id)).toBe("备份目标卷离线");
});

it.each(["message", "answer"] as const)("discards a late title when the source %s is deleted", async source => {
  const chat = await create(`deleted_${source}`, { titleFromFirstPrompt: true });
  const exchange = await completeExchange(chat.id, "delete_source", "排查备份失败", "目标卷已经卸载。");
  const result = Promise.withResolvers<{ title: string }>();
  const generate = vi.fn(() => result.promise);
  const updated = vi.fn(async () => {});
  const titles = new ConversationTitles(hub.store, generate, updated);
  const job = titles.onCompletedTurn("bot", exchange.message.id);
  await expect.poll(() => generate.mock.calls.length).toBe(1);
  const messageId = exchange[source].id;
  await expect(hub.store.deleteMessages("owner", chat.id, { messageIds: [messageId] })).resolves.toEqual({ deletedIds: [messageId] });
  result.resolve({ title: "备份目标卷离线" });
  await expect(job).rejects.toThrow("conversation_title_stale");
  expect(await title(chat.id)).toBe("排查备份失败");
  expect(updated).not.toHaveBeenCalled();
});

it("preserves the title through metadata updates during and after generation", async () => {
  const chat = await create("title_metadata", { titleFromFirstPrompt: true });
  const { message } = await completeExchange(chat.id, "metadata_prompt", "排查备份失败", "目标卷已经卸载。");
  const result = Promise.withResolvers<{ title: string }>();
  const generate = vi.fn(() => result.promise);
  const titles = new ConversationTitles(hub.store, generate, async () => {});
  const job = titles.onCompletedTurn("bot", message.id);
  await expect.poll(() => generate.mock.calls.length).toBe(1);
  await expect(hub.store.updateConversation("owner", chat.id, { archived: false })).resolves.toMatchObject({ title: "排查备份失败" });
  result.resolve({ title: "备份目标卷离线" });
  await expect(job).resolves.toBeUndefined();
  expect(await title(chat.id)).toBe("备份目标卷离线");
  for (const archived of [true, false]) {
    await expect(hub.store.updateConversation("owner", chat.id, { archived })).resolves.toMatchObject({
      archived, title: "备份目标卷离线",
    });
  }
  expect(await title(chat.id)).toBe("备份目标卷离线");
});

it("permits another completed exchange after generation defers before invoking the model", async () => {
  const chat = await create("title_deferred", { titleFromFirstPrompt: true });
  const first = await completeExchange(chat.id, "deferred_prompt", "排查备份失败", "正在检查目标卷。");
  const result = Promise.withResolvers<{ title: null; deferred: true }>();
  const generate = vi.fn<() => Promise<{ title: string } | { title: null; deferred: true }>>()
    .mockImplementationOnce(() => result.promise)
    .mockResolvedValueOnce({ title: "备份目标卷离线" });
  const titles = new ConversationTitles(hub.store, generate, async () => {});
  const job = titles.onCompletedTurn("bot", first.message.id);
  await expect.poll(() => generate.mock.calls.length).toBe(1);
  await expect(titles.summarize(chat.id, { userId: "owner", validate: async () => {} })).rejects.toThrow("conversation_title_busy");
  result.resolve({ title: null, deferred: true });
  await job;
  expect(await title(chat.id)).toBe("排查备份失败");

  const next = await completeExchange(chat.id, "retry_after_defer", "目标卷是什么状态？", "目标卷已经卸载。");
  await titles.onCompletedTurn("bot", next.message.id);
  expect(generate).toHaveBeenCalledTimes(2);
  expect(generate).toHaveBeenLastCalledWith("bot", {
    conversationId: chat.id, userId: "owner", prompt: "目标卷是什么状态？", reply: "目标卷已经卸载。",
  });
  expect(await title(chat.id)).toBe("备份目标卷离线");
});

it("keeps a newer completion that arrives while the previous title attempt defers", async () => {
  const chat = await create("overlapping_titles", { titleFromFirstPrompt: true });
  const first = await completeExchange(chat.id, "first_backup_prompt", "排查备份失败", "正在检查目标卷。");
  const result = Promise.withResolvers<{ title: null; deferred: true }>();
  const generate = vi.fn<(botId: string, input: unknown) => Promise<unknown>>()
    .mockImplementationOnce(() => result.promise)
    .mockResolvedValueOnce({ title: "备份目标卷离线" });
  const titles = new ConversationTitles(hub.store, generate, async () => {});
  const original = titles.onCompletedTurn("bot", first.message.id);
  await vi.waitFor(() => expect(generate).toHaveBeenCalledOnce());

  const next = await completeExchange(chat.id, "next_backup_prompt", "目标卷是什么状态？", "目标卷已经卸载。");
  const overlapping = [
    titles.onCompletedTurn("bot", first.message.id),
    titles.onCompletedTurn("bot", next.message.id),
  ];
  // Drain both notification lookups before releasing the first title call.
  await hub.store.db.serial(async () => {});
  expect(generate).toHaveBeenCalledOnce();

  result.resolve({ title: null, deferred: true });
  await Promise.all([original, ...overlapping]);
  expect(generate).toHaveBeenCalledTimes(2);
  expect(generate).toHaveBeenLastCalledWith("bot", {
    conversationId: chat.id, userId: "owner", prompt: "目标卷是什么状态？", reply: "目标卷已经卸载。",
  });
  expect(await title(chat.id)).toBe("备份目标卷离线");
});

it.each(["teamworkBackground", "teamworkHandoff"] as const)("excludes %s from automatic title generation", async marker => {
  const chat = await create(marker, { titleFromFirstPrompt: true });
  const { message } = await hub.store.sendMessage("owner", {
    conversationId: chat.id, clientMsgId: "teamwork", text: "整理团队发布计划", attachments: [], [marker]: true,
  });
  const saved = await hub.store.db.get("SELECT teamwork_background,teamwork_handoff FROM messages WHERE id=?", [message.id]);
  expect(saved).toHaveProperty(marker === "teamworkBackground" ? "teamwork_background" : "teamwork_handoff", 1);
  await hub.store.publishBotMessage("bot", {
    conversationId: chat.id, replyTo: message.id, status: "complete", blocks: [{ type: "text", text: "计划已发给团队。" }],
  });
  await hub.store.acknowledgeDelivery("bot", message.id, { outcome: "completed" });

  const generate = vi.fn(async () => ({ title: "备份目标卷离线" }));
  const titles = new ConversationTitles(hub.store, generate, async () => {});
  await titles.onCompletedTurn("bot", message.id);
  expect(generate).not.toHaveBeenCalled();

  const { message: next } = await completeExchange(chat.id, "ordinary", "排查每日备份失败", "目标卷已经卸载。");
  await titles.onCompletedTurn("bot", next.id);
  expect(generate).toHaveBeenCalledExactlyOnceWith("bot", {
    conversationId: chat.id, userId: "owner", prompt: "排查每日备份失败", reply: "目标卷已经卸载。",
  });
  expect(await title(chat.id)).toBe("备份目标卷离线");
});

it("summarizes only successful exchanges on explicit regeneration", async () => {
  const chat = await create("manual_completed_only");
  await completeExchange(chat.id, "successful", "排查每日备份失败", "目标卷已经卸载。");
  const { message: failed } = await send(chat.id, "failed", "对比压缩算法");
  await hub.store.publishBotMessage("bot", {
    conversationId: chat.id, replyTo: failed.id, status: "complete", blocks: [{ type: "text", text: "写出了部分结果。" }],
  });
  await hub.store.acknowledgeDelivery("bot", failed.id, { outcome: "failed" });
  const { message: pending } = await send(chat.id, "pending", "检查网络连接");
  await hub.store.publishBotMessage("bot", {
    conversationId: chat.id, replyTo: pending.id, status: "complete", blocks: [{ type: "text", text: "探测已开始。" }],
  });

  const api = hub as unknown as { callBot: (botId: string, method: string, input: unknown, timeout: number) => Promise<unknown> };
  const generate = vi.spyOn(api, "callBot").mockResolvedValue({ title: "备份目标卷离线" });
  const result = await client.request<{ conversation: { title: string } }>(`/api/conversations/${chat.id}/regenerate-title`, "POST", {});
  expect(generate).toHaveBeenCalledExactlyOnceWith("bot", "conversation.summarizeTitle", {
    conversationId: chat.id, userId: "owner", prompt: "排查每日备份失败", reply: "目标卷已经卸载。",
  }, expect.any(Number));
  expect(result.conversation.title).toBe("备份目标卷离线");
});

it("accepts the final reply after its completion receipt and ignores duplicate notifications", async () => {
  const chat = await create("late_card", { titleFromFirstPrompt: true });
  const { message } = await send(chat.id, "late_answer", "Identify the backup failure");
  const api = hub as unknown as {
    callBot: (id: string, method: string, params: unknown) => Promise<unknown>;
    instanceRequest: (id: string, method: string, params: unknown) => Promise<unknown>;
    titles: ConversationTitles;
  };
  const attempts: unknown[] = [];
  api.callBot = async (_id, method, params) => {
    if (method !== "conversation.summarizeTitle") return null;
    attempts.push(params);
    return { title: "Backup volume offline" };
  };
  const settled = vi.spyOn(api.titles, "onCompletedTurn");
  await api.instanceRequest("bot", "ack", { messageId: message.id, turnOutcome: { outcome: "completed" } });
  await settled.mock.results[0]!.value;
  expect(attempts).toHaveLength(0);
  await api.instanceRequest("bot", "publish", { conversationId: chat.id, replyTo: message.id,
    status: "complete", blocks: [{ type: "text", text: "The drive was ejected." }] });
  await expect.poll(() => title(chat.id), { timeout: 1750 }).toBe("Backup volume offline");
  await api.titles.onCompletedTurn("bot", message.id);
  expect(attempts).toHaveLength(1);
});

const regenerate = (id: string) => client.request(`/api/conversations/${id}/regenerate-title`, "POST", {})
  .then(() => "saved", (error: HostCliError) => ({ code: error.code, status: error.status, detail: error.detail }));

it("tells the owner why an explicit title request saved nothing", async () => {
  const chat = await create("manual_reasons");
  await expect(regenerate(chat.id)).resolves.toEqual({ code: "conversation_title_unavailable", status: 409, detail: { reason: "no_content" } });
  await completeExchange(chat.id, "reasons", "排查每日备份失败", "目标卷已经卸载。");
  const api = hub as unknown as { callBot: (botId: string, method: string, input: unknown, timeout: number) => Promise<unknown> };
  const generate = vi.spyOn(api, "callBot");
  for (const reason of ["engine_unsupported", "budget", "turn_limit", "no_session", "no_title", "failed"]) {
    generate.mockResolvedValueOnce({ title: null, reason });
    await expect(regenerate(chat.id)).resolves.toEqual({ code: "conversation_title_unavailable", status: 409, detail: { reason } });
  }
  generate.mockRejectedValueOnce(new HubError("bot_offline", 503));
  await expect(regenerate(chat.id)).resolves.toEqual({ code: "conversation_title_unavailable", status: 409, detail: { reason: "bot_offline" } });
  generate.mockRejectedValueOnce(new HubError("bot_timeout", 504));
  await expect(regenerate(chat.id)).resolves.toEqual({ code: "conversation_title_unavailable", status: 409, detail: { reason: "failed" } });
  generate.mockResolvedValueOnce({ title: "Line one\nLine two" });
  await expect(regenerate(chat.id)).resolves.toEqual({ code: "conversation_title_unavailable", status: 409, detail: { reason: "no_title" } });
  // A worker's free text never reaches the App: only the fixed codes do.
  for (const result of [{ title: null }, null, { title: null, reason: "/private/path is missing" }, { title: null, reason: 7 }]) {
    generate.mockResolvedValueOnce(result);
    await expect(regenerate(chat.id)).resolves.toEqual({ code: "conversation_title_unavailable", status: 409 });
  }
  expect(await title(chat.id)).toBe(placeholder);
});

it("answers an explicit request with busy, not unavailable, when the worker defers before the model", async () => {
  const chat = await create("manual_deferred");
  await completeExchange(chat.id, "deferred_manual", "排查每日备份失败", "目标卷已经卸载。");
  const api = hub as unknown as { callBot: (botId: string, method: string, input: unknown, timeout: number) => Promise<unknown> };
  const generate = vi.spyOn(api, "callBot").mockResolvedValueOnce({ title: null, deferred: true }).mockResolvedValueOnce({ title: "备份目标卷离线" });
  await expect(regenerate(chat.id)).resolves.toEqual({ code: "conversation_title_busy", status: 409 });
  expect(await title(chat.id)).toBe(placeholder);
  await expect(regenerate(chat.id)).resolves.toBe("saved");
  expect(generate).toHaveBeenCalledTimes(2);
  expect(await title(chat.id)).toBe("备份目标卷离线");
});

it("keeps the next automatic attempt when a manual title request was deferred before invocation", async () => {
  const chat = await create("manual_before_auto", { titleFromFirstPrompt: true });
  await completeExchange(chat.id, "pre_auto", "排查备份失败", "目标卷离线。");
  const generate = vi.fn<() => Promise<{ title: string } | { title: null; deferred: true }>>()
    .mockResolvedValueOnce({ title: null, deferred: true }).mockResolvedValue({ title: "修复备份" });
  const titles = new ConversationTitles(hub.store, generate, async () => {});
  await expect(titles.summarize(chat.id, { userId: "owner", validate: async () => {} })).rejects.toThrow("conversation_title_busy");
  const next = await completeExchange(chat.id, "after_manual", "重新备份照片", "备份完成。");
  await titles.onCompletedTurn("bot", next.message.id);
  expect(generate).toHaveBeenCalledTimes(2);
  expect(await title(chat.id)).toBe("修复备份");
});
