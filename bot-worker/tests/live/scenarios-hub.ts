/** What the Hub asks of a worker beyond one person talking to one Bot: groups,
 * Bots working with each other, schedules, side sessions, history, windows of
 * the App and the control messages of the Host. */
import { createHash } from "node:crypto";
import { cpSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import path from "node:path";
import { GROUP_REMOTE_SPEAKERS_CAPABILITY, CROSS_HOST_GROUPS_CAPABILITY } from "../../../src/client-protocol/group-members.js";
import { GROUP_PARALLEL_CAPABILITY } from "../../../src/client-protocol/group-discussion.js";
import { PROMPT_QUEUE_PULL_CAPABILITY } from "../../../src/client-protocol/prompt-queue.js";
import { WORKBENCH_CAPABILITY, WORKBENCH_MARKDOWN_CAPABILITY } from "../../../src/client-protocol/workbench.js";
import { AGENT_BUS_CAPABILITY } from "../../../src/client-protocol/agent-bus.js";
import { BOT_MESSAGE_MESH_KEY, newMessageMesh } from "../../../src/hub/bot-message-mesh.js";
import { messageHostId } from "../../../src/hub/bot-messages.js";
import { HOST_PROFILE_KEY } from "../../../src/hub/host-profile.js";
import { hashSecret } from "../../../src/hub/auth.js";
import { HubServer } from "../../../src/hub/server.js";
import { startHubControl } from "../../../src/hub/service.js";
import { NATIVE_WORKER_LOCKED } from "../../../src/hub/worker-process.js";
import { CronStore } from "../../../src/state/cron-store.js";
import { App } from "./app.js";
import { repository, sleep, until, type LiveBot, type Message, type ScriptRule } from "./live.js";
import { files, type Scenario } from "./scenarios.js";

const text = (message: Message | undefined) => JSON.stringify(message?.blocks ?? null);
const by = (messages: Message[], bot: LiveBot) => messages.filter(message => message.authorId === bot.id);
const said = (bot: LiveBot, chat: string, words: string, timeout?: number) => until(`${bot.id}: ${words}`, async () => by(await bot.messages(chat), bot).find(message => text(message).includes(words)), timeout);
const rows = (bot: LiveBot, sql: string, values: unknown[] = []) => bot.hub.store.db.all<Record<string, any>>(sql, values as never);
/** Calls that fail are results too. */
const call = async (bot: LiveBot, method: string, params: unknown = {}, timeout?: number) => { try { return { result: await bot.call(method, params, timeout) }; } catch (error) { return { error: String((error as Error).message ?? error) }; } };

/** Everybody's messages in a fixed order: who is first depends on the moment. */
const ordered = (messages: Message[]) => {
  const place = new Map(messages.map((message, index) => [message.id, index]));
  const key = (message: Message) => `${String(message.authorType === "user" ? place.get(message.id) : place.get(message.replyTo ?? "") ?? place.get(message.id)).padStart(5, "0")} ${message.authorType === "user" ? 0 : 1} ${message.authorId}`;
  return messages.map((message, index) => ({ message, key: `${key(message)} ${String(index).padStart(5, "0")}` })).toSorted((a, b) => a.key < b.key ? -1 : 1).map(entry => entry.message);
};
/** All inputs of every Bot are answered and handled. */
/** A worker joins the Bus after it is online; a slow computer shows the time between. */
const onBus = (bot: LiveBot, ...ids: string[]) => until("the Bots on the bus", () => {
  try { const { instances } = JSON.parse(readFileSync(path.join(path.dirname(bot.stateDir), ".bus-registry.json"), "utf8")); return ids.every(id => id in instances); } catch { return false; }
}, 30_000);
async function quiet(bot: LiveBot, timeout = 30_000): Promise<void> {
  const bots = [bot, ...bot.others];
  const busy = async () => {
    const waiting = (await rows(bot, "SELECT count(*) AS count FROM deliveries WHERE status='pending'"))[0]!.count > 0;
    const running = (await rows(bot, "SELECT count(*) AS count FROM messages WHERE author_type='bot' AND status='streaming'"))[0]!.count > 0;
    return waiting || running || bots.some(each => (each.hub as any).pendingRpc.size > 0);
  };
  for (let calm = 0, end = Date.now() + timeout; calm < 12;) {
    calm = await busy() ? 0 : calm + 1;
    if (Date.now() > end) throw new Error("still busy");
    await sleep(50);
  }
}
async function team(bot: LiveBot, ...ids: string[]): Promise<LiveBot[]> {
  const others = await Promise.all(ids.map(id => bot.join(id)));
  await Promise.all(others.map(other => other.ready()));
  return others;
}
/** Only these stand-ins play the turns a scenario writes; the others have the marks in the text. */
const scripts = (bot: LiveBot) => ["codex", "claude"].includes(bot.engine);
async function longWork(bot: LiveBot, chat: string): Promise<void> {
  await bot.send(chat, scripts(bot) ? "Do the long work" : "Do the long work [[slow]]"); await said(bot, chat, scripts(bot) ? "On it" : "Working on it");
}
const groupApp = (bot: LiveBot) => App.open(bot, "window", [GROUP_PARALLEL_CAPABILITY, CROSS_HOST_GROUPS_CAPABILITY, GROUP_REMOTE_SPEAKERS_CAPABILITY]);
async function groupMode(app: App, group: string, mode: string, maxRounds = 2): Promise<any> {
  const now = await app.api(`/api/groups/${group}/settings`);
  await app.api(`/api/groups/${group}/settings`, { title: now.group.title, botIds: now.group.botIds, expectedTitle: now.group.title, expectedBotIds: now.group.botIds, policy: { ...now.policy, mode, maxRounds }, expectedRevision: now.revision }, "PUT");
  return app.api(`/api/groups/${group}/settings`);
}
const stance = (value: object) => "\n\n```group_stance\n" + JSON.stringify(value) + "\n```";

const groups: Scenario[] = [
  { name: "group-mentions", async run(bot, note) {
    const [beta] = await team(bot, "beta"), chat = await bot.chat("Panel", beta!);
    await bot.send(chat, "A note for nobody");
    await sleep(300);
    note("nobody", await bot.messages(chat));
    await bot.send(chat, "@Alpha what do you think?", { mentions: ["alpha"] });
    await quiet(bot); note("one", ordered(await bot.messages(chat)));
    await bot.send(chat, "Both of you, please", { mentions: ["alpha", "beta"] });
    await quiet(bot); note("both", ordered(await bot.messages(chat)));
    await bot.send(chat, "@Beta /status", { mentions: ["beta"] });
    await quiet(bot); note("command", ordered(await bot.messages(chat)));
  } },
  { name: "group-parallel", async run(bot, note) {
    const [beta] = await team(bot, "beta"), chat = await bot.chat("Panel", beta!), app = await groupApp(bot);
    const settings = await groupMode(app, chat, "parallel");
    note("settings", settings);
    app.send({ type: "message.send", clientMsgId: "all_1", conversationId: chat, text: "Everybody, one line each", groupReplyGuard: { mode: "parallel", revision: settings.revision } });
    note("sent", await app.next("message.ack"));
    await quiet(bot); note("answers", ordered(await bot.messages(chat)));
    app.send({ type: "message.send", clientMsgId: "all_2", conversationId: chat, text: "Take your time [[slow]]", groupReplyGuard: { mode: "parallel", revision: settings.revision } });
    await Promise.all([bot, beta!].map(each => said(each, chat, "Working on it")));
    note("stop", await app.api(`/api/groups/${chat}/stop`, {}));
    await quiet(bot); note("stopped", ordered(await bot.messages(chat)));
  } },
  { name: "group-sequential", async run(bot, note) {
    const [beta, gamma] = await team(bot, "beta", "gamma"), chat = await bot.chat("Panel", beta!, gamma!), app = await groupApp(bot);
    bot.script([{ when: "Pick a database", steps: [{ say: "I would take SQLite." + stance({ stance: "propose", proposal: "Use SQLite", summary: "Simple" }) }] }]);
    beta!.script([{ when: "Pick a database", steps: [{ say: "Fine by me." + stance({ stance: "agree", proposalId: "P1", summary: "Small team" }) }] }]);
    gamma!.script([{ when: "Pick a database", once: true, steps: [{ say: stance({ stance: "disagree", summary: "Too small" }) }] }, { when: "Pick a database", steps: [{ say: "All right then." + stance({ stance: "agree", proposalId: "P1" }) }] }]);
    const settings = await groupMode(app, chat, "sequential");
    note("started", await app.api(`/api/conversations/${chat}/discussion`, { requestId: "talk_1", revision: settings.revision, text: "Pick a database for the notes" }));
    const run = async () => (await app.api(`/api/conversations/${chat}/discussion`)).run;
    await until("the end of the discussion", async () => ["completed", "ended", "failed", "interrupted"].includes((await run()).status), 60_000);
    await quiet(bot);
    note("run", await run()); note("messages", await bot.messages(chat));
  } },
  { name: "group-far", async run(bot, note) {
    // One member of the group lives on another Host.
    const folder = path.join(bot.root, "far-hub"); mkdirSync(folder); const far = await HubServer.start({ stateDir: folder }); bot.closers.push(() => far.close());
    const beta = await bot.join("beta", { hub: far }); await beta.ready();
    bot.hub.crossHostGroups.registerPeer({ hostId: "peer_far", hostName: "Far", publicKey: far.auth.publicKey, url: far.url }); far.crossHostGroups.registerPeer({ hostId: "peer_near", hostName: "Near", publicKey: bot.hub.auth.publicKey, url: bot.hub.url });
    await far.crossHostGroups.grantPeerBot(bot.hub.auth.publicKey, "beta");
    const group = await bot.hub.store.createConversation("owner", ["alpha"], "Panel", "panel_1", { type: "group" }), member = await bot.hub.crossHostGroups.addMember("owner", group.id, { hostId: "peer_far", botId: "beta", historyVisibility: { kind: "none" } });
    bot.script([{ when: "Pick a database", steps: [{ say: "I would take SQLite." + stance({ stance: "propose", proposal: "Use SQLite", summary: "Simple" }) }] }]);
    beta.script([{ when: "Pick a database", steps: [{ say: "Fine by me." + stance({ stance: "agree", proposalId: "P1", summary: "Small team" }) }] }, { when: "Good morning", steps: [{ say: "Good morning from afar." }] }]);
    const settings = await bot.hub.store.groupSettings("owner", group.id);
    await bot.hub.store.updateGroup("owner", group.id, { title: group.title, botIds: group.botIds, expectedTitle: group.title, expectedBotIds: group.botIds, expectedRevision: settings.revision, policy: { mode: "sequential", maxRounds: 1, botOrder: ["alpha", member.memberKey] } });
    const view = () => bot.hub.groupDiscussions.view("owner", group.id);
    await bot.hub.groupDiscussions.start("owner", group.id, { requestId: "talk_1", revision: (await view()).settings.revision, text: "Pick a database for the notes" });
    await until("the end of the discussion", async () => ["completed", "ended", "failed", "interrupted", "paused"].includes((await view()).run?.status ?? ""), 60_000); await quiet(bot);
    // How often this Host asked the other one is up to the moment.
    note("run", { ...(await view()).run, revision: undefined }); note("messages", await bot.messages(group.id));
    await bot.hub.store.sendMessage("owner", { conversationId: group.id, clientMsgId: "morning", text: "Good morning", attachments: [], mentions: [member.memberKey] });
    await until("the answer from afar", async () => (await bot.messages(group.id)).some(message => message.authorType === "bot" && text(message).includes("from afar")), 30_000); await quiet(bot);
    note("mentioned", (await bot.messages(group.id)).slice(-2)); note("there", await far.store.db.all("SELECT status, author_type FROM messages ORDER BY rowid"));
    note("asked", [...new Set(beta.frames.filter(frame => frame.from === "worker").map(frame => frame.body.method).filter(Boolean))].toSorted());
  } },
  { name: "group-independent", async run(bot, note) {
    const [beta] = await team(bot, "beta"), chat = await bot.chat("Panel", beta!), app = await groupApp(bot);
    const settings = await groupMode(app, chat, "independent", 1);
    bot.script([{ steps: [{ say: "First of all, tea." + "\n\n```group_stance\n{broken\n```" }] }]);
    beta!.script([{ once: true, steps: [{ say: "Give me a moment." }, { hold: "beta-goes-on" }, { say: "Coffee." }] }, { steps: [{ say: "Still coffee." + stance({ stance: "abstain", summary: "No view" }) }] }]);
    const started = await app.api(`/api/conversations/${chat}/discussion`, { requestId: "talk_1", revision: settings.revision, text: "Tea or coffee?" });
    const run = async () => (await app.api(`/api/conversations/${chat}/discussion`)).run;
    await said(beta!, chat, "Give me a moment");
    note("note", (await app.api(`/api/conversations/${chat}/discussion/${started.run.id}/notes`, { requestId: "note_1", text: "Think of the budget", attachments: [] })).run?.noteCount);
    const now = await run();
    note("pause", (await app.api(`/api/conversations/${chat}/discussion/${now.id}/control`, { requestId: "pause_1", revision: now.revision, action: "pause" })).run?.status);
    beta!.release("beta-goes-on");
    const paused = await until("a pause", async () => { const value = await run(); return value.status === "paused" && value; }, 30_000);
    // Two Bots answer at the same time: how many steps the count has seen by now depends on the moment.
    note("paused", { ...paused, revision: undefined });
    await app.api(`/api/conversations/${chat}/discussion/${paused.id}/control`, { requestId: "resume_1", revision: paused.revision, action: "resume" });
    await until("the end of the discussion", async () => ["completed", "ended", "failed", "interrupted"].includes((await run()).status), 60_000);
    await quiet(bot);
    note("run", { ...await run(), revision: undefined }); note("messages", ordered(await bot.messages(chat)));
  } },
  { name: "group-discussion-stop", async run(bot, note) {
    const [beta] = await team(bot, "beta"), chat = await bot.chat("Panel", beta!), app = await groupApp(bot);
    const settings = await groupMode(app, chat, "sequential");
    await app.api(`/api/conversations/${chat}/discussion`, { requestId: "talk_1", revision: settings.revision, text: "Take your time [[slow]]" });
    await said(bot, chat, "Working on it");
    const run = async () => (await app.api(`/api/conversations/${chat}/discussion`)).run, now = await run();
    note("end", (await app.api(`/api/conversations/${chat}/discussion/${now.id}/control`, { requestId: "end_1", revision: now.revision, action: "end" })).run?.status);
    note("stop", await app.api(`/api/groups/${chat}/stop`, {}));
    await until("the end of the discussion", async () => ["completed", "ended", "failed", "interrupted"].includes((await run()).status), 60_000);
    await quiet(bot);
    note("run", await run()); note("messages", ordered(await bot.messages(chat)));
  } },
  { name: "group-handoff", async run(bot, note) {
    const [beta, gamma] = await team(bot, "beta", "gamma"), chat = await bot.chat("Panel", beta!, gamma!);
    bot.script([{ when: "Beta answered the question", steps: [{ say: "Thanks, merged." }] }, { when: "draft the notes", steps: [{ say: "Draft ready.\n[ask] @Beta is section 2 correct?\n[FYI] @Gamma please wait." }] }]);
    beta!.script([{ steps: [{ say: "Section 2 is fine." }] }]);
    await bot.send(chat, "@Alpha draft the notes, then get a review", { mentions: ["alpha"] });
    await until("an answered question", async () => (await rows(bot, "SELECT status FROM group_handoffs WHERE kind='answer'"))[0]?.status === "answered", 40_000);
    await quiet(bot);
    note("handoffs", await rows(bot, "SELECT kind,from_key,to_key,status FROM group_handoffs ORDER BY created_at, rowid"));
    note("messages", await bot.messages(chat));
  } },
  { name: "group-tasks", loose: true, async run(bot, note) {
    const [beta, gamma] = await team(bot, "beta", "gamma"), chat = await bot.chat("Panel", beta!, gamma!);
    bot.script([
      { when: ["Review the submitted work", "The first version"], steps: [{ say: "[revise] Please add a date." }] },
      { when: "Review the submitted work", steps: [{ say: "Accepted." }] },
      { when: "release note", steps: [{ say: "Here is the plan.\n[task] @Beta Write the release note\n[task] @Gamma Check the links" }] },
    ]);
    // Beta takes longer, so that one review is over before the next begins.
    beta!.script([{ when: "Gamma answered", steps: [{ say: "The second version, with a date." }] }, { when: "add a date", steps: [{ say: "[ask] @Gamma which day is it?" }] }, { steps: [{ run: "date", output: "today\n" }, { sleep: 1500 }, { say: "The first version." }] }]);
    gamma!.script([{ when: "which day is it", steps: [{ say: "It is Friday." }] }, { steps: [{ say: "All links work." }] }]);
    await bot.send(chat, "@Alpha prepare the release note with the others", { mentions: ["alpha"] });
    await until("three reviews", async () => { const list = await rows(bot, "SELECT s.stage,h.status FROM group_project_task_steps s JOIN group_handoffs h ON h.id=s.handoff_id"); return list.filter(row => row.stage === "review").length === 3 && list.every(row => !["queued", "admitted"].includes(row.status)); }, 45_000);
    await quiet(bot);
    note("handoffs", (await rows(bot, "SELECT kind,from_key,to_key,status FROM group_handoffs")).map(row => JSON.stringify(row)).toSorted());
    note("messages", (await bot.messages(chat)).map(message => ({ from: message.authorId, blocks: message.blocks, status: message.status })).toSorted((a, b) => JSON.stringify(a) < JSON.stringify(b) ? -1 : 1));
  } },
  { name: "group-topic", async run(bot, note) {
    const [beta] = await team(bot, "beta"), chat = await bot.chat("Panel", beta!);
    await bot.send(chat, "@Alpha remember the colour is green", { mentions: ["alpha"] }); await quiet(bot);
    const topic = (await bot.hub.store.createConversation("owner", [], "Side topic", "topic_1", { parentId: chat })).id;
    await bot.send(topic, "@Alpha which colour?", { mentions: ["alpha"] }); await quiet(bot);
    note("topic", ordered(await bot.messages(topic)));
    await bot.send(topic, "/new", { mentions: ["alpha"] }); await quiet(bot);
    await bot.send(topic, "@Beta and you?", { mentions: ["beta"] }); await quiet(bot);
    note("after", ordered(await bot.messages(topic)));
    note("group", ordered(await bot.messages(chat)));
  } },
  { name: "group-folders", async run(bot, note) {
    const folders = ["main", "extra"].map(name => path.join(bot.root, name)); for (const folder of folders) mkdirSync(folder);
    writeFileSync(path.join(folders[1]!, "notes.txt"), "notes\n");
    const [beta] = await team(bot, "beta");
    const chat = (await bot.hub.store.createConversation("owner", ["alpha", "beta"], "Project", "folders_1", { workspacePath: folders[0], extraWorkspacePaths: [folders[1]!] } as never)).id;
    await bot.send(chat, "@Alpha look around", { mentions: ["alpha"] }); await quiet(bot);
    note("first", ordered(await bot.messages(chat)));
    rmSync(folders[1]!, { recursive: true });
    await bot.send(chat, "@Alpha and now?", { mentions: ["alpha"] }); await quiet(bot);
    note("without the second", ordered(await bot.messages(chat)));
    rmSync(folders[0]!, { recursive: true });
    await bot.send(chat, "@Alpha and now?", { mentions: ["alpha"] }); await quiet(bot);
    await bot.send(chat, "@Beta /compact", { mentions: ["beta"] }); await quiet(bot);
    await bot.send(chat, "@Beta /stop", { mentions: ["beta"] }); await quiet(bot);
    note("without the first", ordered(await bot.messages(chat)));
    const single = (await bot.hub.store.createConversation("owner", ["alpha"], "Gone", "folders_2", { workspacePath: folders[0] })).id;
    await bot.send(single, "Are you there?"); await quiet(bot);
    note("direct chat", await bot.messages(single));
  } },
];

/** What the command line of the Host needs to find this Hub. */
async function host(bot: LiveBot): Promise<string> {
  const { hub } = bot, directory = path.join(bot.root, "hub");
  await hub.store.db.run("INSERT OR REPLACE INTO meta(key,value) VALUES(?,?)", [HOST_PROFILE_KEY, JSON.stringify({ name: "Local", revision: 0 })]);
  await hub.store.db.run("INSERT OR REPLACE INTO meta(key,value) VALUES(?,?)", [BOT_MESSAGE_MESH_KEY, JSON.stringify(newMessageMesh(true))]);
  writeFileSync(path.join(directory, "config.json"), JSON.stringify({ host: "127.0.0.1", port: 8788, instancePort: 8789 }));
  bot.closers.push(await startHubControl(directory, { running: true, pid: process.pid, url: hub.url, instanceUrl: hub.instanceUrl, publicKey: hub.auth.publicKey }, () => {}, { enrollController: value => hub.enrollLocalController(value) }));
  return messageHostId(hub.auth.publicKey);
}
/** A message from one Bot to another as the Hub takes it from the command line. */
const relay = (from: LiveBot, to: LiveBot) => {
  const { hub } = from, hostId = messageHostId(hub.auth.publicKey); let number = 0;
  return async (operation: string, data: Record<string, unknown> = {}, conversation?: string): Promise<any> => {
    try { return await hub.botMessages.local({ operation, host: hostId, bot: to.id, requestId: `relay_${++number}`, data, ...(conversation ? { conversation } : {}) }, from.id, async () => undefined, true); }
    catch (error) { return { error: String((error as Error).message) }; }
  };
};
const cliAnswers = (bot: LiveBot) => bot.engineLog(bot.engine).filter(entry => entry.cli);
const steerable = (bot: LiveBot) => bot.engineLog(bot.engine).filter(entry => entry.method === "turn/steer" || entry.steered);
const busBots = { bus: { peers: "*", secret: "fixture-".repeat(4) } };

const together: Scenario[] = [
  { name: "bot-messages", async run(bot, note) {
    const [beta] = await team(bot, "beta"), chat = await bot.chat("Main"); await host(bot);
    bot.script([{ when: "Ask Beta", steps: [{ write: "question.txt", content: "How many files are there?" }, { say: "I will ask Beta." },
      { cli: ["messages", "send", "--to", "Local/Beta", "--text-file", "question.txt", "--context-message", "{message}", "--request-id", "ask_1", "--json"] },
      { cli: ["messages", "wait", "--to", "{last.hostId}/{last.botId}/{last.conversationId}", "--message", "{last.messageId}", "--timeout", "30", "--json"] },
      { say: "Beta counted them." }] }]);
    beta!.script([{ when: "How many files", steps: [{ run: "ls | wc -l", output: "3\n" }, { say: "There are three." }] }]);
    await bot.send(chat, "Ask Beta about the files");
    await quiet(bot, 60_000);
    note("asked", cliAnswers(bot).map(({ cli, code, stdout }) => ({ cli, code, stdout })));
    note("chat", await bot.messages(chat));
    const theirs = (await rows(bot, "SELECT id FROM conversations WHERE id<>? ORDER BY rowid", [chat])).map(row => row.id);
    for (const id of theirs) note("their chat", await bot.messages(id));
  } },
  { name: "bot-steer", async run(bot, note) {
    const [beta] = await team(bot, "beta"); await host(bot);
    const send = relay(bot, beta!), target = await send("resolve"), chat = target.conversationId;
    beta!.script([{ when: "A long task", steps: [{ say: "I am on it." }, { hold: "finish" }, { say: "Finished." }] }]);
    const task = await send("send", { text: "A long task", attachments: [] }, chat);
    await said(beta!, chat, "I am on it");
    note("steered", await send("send", { text: "Use metric units", attachments: [], delivery: "steer" }, chat));
    note("follow-up", await send("send", { text: "And round the numbers", attachments: [], delivery: "steer", followUpTo: task.messageId }, chat));
    note("queued", await send("send", { text: "One more thing for later", attachments: [], delivery: "queue" }, chat));
    note("status", await call(beta!, "botMessage.steer.status", { conversationId: chat }));
    note("pending", await send("wait", { messageId: task.messageId }, chat));
    beta!.release("finish");
    await quiet(bot);
    note("done", await send("wait", { messageId: task.messageId }, chat));
    note("too late", await send("send", { text: "Too late", attachments: [], delivery: "steer", followUpTo: task.messageId }, chat));
    note("nothing to steer", await send("send", { text: "A new task", attachments: [], delivery: "steer" }, chat));
    await quiet(bot);
    note("messages", await bot.messages(chat));
  } },
  { name: "bot-steer-lost", async run(bot, note) {
    const [beta] = await team(bot, "beta"); await host(bot);
    const send = relay(bot, beta!), chat = (await send("resolve")).conversationId;
    beta!.script([{ when: "A long task", steps: [{ say: "I am on it." }, { hold: "finish" }, { say: "Finished." }] }]);
    await send("send", { text: "A long task", attachments: [] }, chat);
    await said(beta!, chat, "I am on it");
    // The worker takes the message, but its answer never arrives.
    let lost: string | undefined;
    beta!.filter = (from, body) => {
      if (from === "hub" && body.type === "instance.call" && body.method === "botMessage.steer") lost = body.id;
      if (from !== "worker" || body.type !== "instance.result" || body.id !== lost) return body;
      setTimeout(() => beta!.cut(), 20); return undefined;
    };
    note("unknown", await send("send", { text: "Use metric units", attachments: [], delivery: "steer" }, chat));
    await until("a question about the lost answer", () => beta!.frames.find(frame => frame.from === "hub" && frame.body.method === "botMessage.steer.reconcile"), 30_000);
    beta!.release("finish");
    await quiet(bot);
    note("asked again", beta!.frames.filter(frame => frame.from === "hub" && frame.body.method === "botMessage.steer.reconcile").length > 0);
    note("messages", await bot.messages(chat));
  } },
  { name: "bus-commands", config: busBots, async run(bot, note) {
    const [beta, gamma] = await Promise.all([bot.join("beta", { config: busBots }), bot.join("gamma", { config: busBots })]);
    await beta!.ready(); await gamma!.ready(); await onBus(bot, "alpha", "beta", "gamma");
    beta!.script([{ when: "fails", steps: [{ act: "fail" }] }, { when: "slowly", steps: [{ hold: "never" }] }, { steps: [{ say: "Beta was here." }] }]);
    gamma!.script([{ when: "Beta was here", steps: [{ say: "Gamma agrees." }] }, { steps: [{ say: "Gamma was here." }] }]);
    const chat = await bot.chat("Main");
    const ask = async (words: string) => { await bot.send(chat, words); await quiet(bot); };
    await ask("/ask beta what is new?");
    await ask("/ask"); await ask("/ask nobody hello"); await ask("/ask alpha hello");
    await ask("/ask beta this fails");
    await ask("/fan say hello"); await ask("/chain say hello"); await ask("/verify say hello"); await ask("/crew research tea");
    await ask("/mini"); await ask("/board"); await ask("/board add Water the plants");  await ask("/board list");
    note("commands", ordered(await bot.messages(chat)));
    await bot.send(chat, "/ask beta slowly please"); await sleep(1200);
    await bot.send(chat, "/stop"); await quiet(bot);
    note("stopped", ordered(await bot.messages(chat)).slice(-4));
  } },
  { name: "bus-configured", config: { bus: { peers: ["beta", "gamma"], secret: "fixture-".repeat(4), parallel: ["beta", "gamma"], chain: ["beta", "gamma"], verifier: "gamma" } }, async run(bot, note) {
    const [beta, gamma] = await Promise.all([bot.join("beta", { config: busBots }), bot.join("gamma", { config: busBots })]);
    await beta!.ready(); await gamma!.ready(); await onBus(bot, "alpha", "beta", "gamma");
    beta!.script([{ steps: [{ say: "Beta was here." }] }]);
    gamma!.script([{ when: "Beta was here", steps: [{ say: "Gamma agrees." }] }, { steps: [{ say: "Gamma was here." }] }]);
    const chat = await bot.chat("Main");
    const ask = async (words: string) => { await bot.send(chat, words); await quiet(bot); };
    await ask("/fan say hello"); await ask("/chain say hello"); await ask("/verify say hello");
    await ask("/ask delta hello");
    note("commands", ordered(await bot.messages(chat)));
  } },
  { name: "agent-bus", config: busBots, loose: true, async run(bot, note) {
    const beta = await bot.join("beta", { config: busBots }), gamma = await bot.join("gamma", { config: busBots }); await beta.ready(); await gamma.ready();
    for (const id of ["alpha", "beta", "gamma"]) await bot.hub.store.db.run("INSERT INTO managed_bots VALUES(?,?,?,?)", [id, "owner", id, "{}"]);
    const app = await App.open(bot, "window", [AGENT_BUS_CAPABILITY]);
    beta.script([{ when: "slowly", steps: [{ say: "Starting." }, { hold: "never" }] }, { when: "fails", steps: [{ act: "fail" }] }, { steps: [{ say: "Beta was here." }] }]);
    gamma.script([{ when: "Beta was here", steps: [{ say: "Gamma agrees." }] }, { steps: [{ say: "Gamma was here." }] }]);
    const run = async (mode: string, members: object[], words: string, extra: object = {}) => {
      const bus = await app.api("/api/agent-buses", { requestId: `create_${mode}_${words.length}`, config: { name: `Bus ${mode} ${words.length}`, mode, coordinator: { botId: "alpha" }, members, ...extra } });
      const started = await app.api(`/api/agent-buses/${bus.id}/runs`, { requestId: `run_${mode}_${words.length}`, revision: bus.revision, text: words });
      const end = () => until(`the end of ${mode}`, async () => { const detail = await app.api(`/api/agent-buses/${bus.id}`); return ["completed", "failed", "cancelled", "interrupted"].includes(detail.runs?.[0]?.status) && detail; }, 40_000);
      return { bus, started, end };
    };
    const show = async (name: string, detail: any) => {
      note(name, { run: detail.runs[0], chats: await Promise.all([detail.workspace.coordinator, ...detail.workspace.members].map(async (member: any) => ordered(await bot.messages(member.conversationId)))) });
    };
    for (const [mode, members] of [["ask", [{ botId: "beta", instruction: "Answer briefly." }]], ["fan", [{ botId: "beta" }, { botId: "gamma" }, { botId: "alpha" }]], ["chain", [{ botId: "beta" }, { botId: "gamma" }]], ["verify", [{ botId: "gamma" }]]] as const) {
      const { started, end } = await run(mode, [...members], `Please say hello for ${mode}`);
      if (!started.id) note(`${mode} refused`, started);
      await show(mode, await end()); await quiet(bot);
    }
    await show("failed", await (await run("ask", [{ botId: "beta" }], "This one fails")).end());
    const slow = await run("ask", [{ botId: "beta" }], "This one goes slowly");
    await until("a running stage", async () => (await app.api(`/api/agent-buses/${slow.bus.id}`)).runs[0]?.stages?.[0]?.status === "running");
    // The stop must meet a running turn, not one that is being prepared.
    await until("the turn at the engine", () => JSON.stringify(beta.engineLog(beta.engine)).includes("goes slowly")); await sleep(300);
    note("stop", (await app.api(`/api/agent-buses/${slow.bus.id}/runs/${slow.started.id}/stop`, { requestId: "stop_1" })).status);
    await show("stopped", await slow.end()); await quiet(bot);
  } },
  { name: "agent-bus-crew", config: busBots, loose: true, async run(bot, note) {
    const beta = await bot.join("beta", { config: busBots }); await beta.ready();
    for (const id of ["alpha", "beta"]) await bot.hub.store.db.run("INSERT INTO managed_bots VALUES(?,?,?,?)", [id, "owner", id, "{}"]);
    const app = await App.open(bot, "window", [AGENT_BUS_CAPABILITY]);
    bot.script([{ when: "Question one", steps: [{ say: "Alpha looked at it." }] }, { steps: [{ say: "Question one\nQuestion two" }] }]);
    beta.script([{ when: "VERDICT", once: true, steps: [{ say: "VERDICT: REVISE\nISSUES: too short" }] }, { when: "VERDICT", steps: [{ say: "VERDICT: PASS\nISSUES: none" }] }, { steps: [{ say: "Tea comes from China." }] }]);
    const bus = await app.api("/api/agent-buses", { requestId: "create_1", config: { name: "Crew", mode: "crew", coordinator: { botId: "alpha" }, members: [{ botId: "beta" }, { botId: "alpha" }, { botId: "beta", instruction: "Write short sentences." }, { botId: "beta" }], maxResearchQuestions: 2, maxRevisionRounds: 1 } });
    const started = await app.api(`/api/agent-buses/${bus.id}/runs`, { requestId: "run_1", revision: bus.revision, text: "Write a report about tea" });
    if (!started.id) note("refused", { bus, started });
    const detail = await until("the end of the crew", async () => { const value = await app.api(`/api/agent-buses/${bus.id}`); return ["completed", "failed", "cancelled", "interrupted"].includes(value.runs?.[0]?.status) && value; }, 60_000);
    await quiet(bot);
    note("run", detail.runs[0]);
    note("chats", await Promise.all([detail.workspace.coordinator, ...detail.workspace.members].map(async (member: any) => ordered(await bot.messages(member.conversationId)))));
  } },
];

const button = (label: string) => (element: { type: string; text?: string; value?: unknown }) => element.type === "button" && ((element.value as { label?: string } | undefined)?.label === label || element.text === label);
const choice = (title: string, ...labels: string[]) => "```tool-call\n" + JSON.stringify({ name: "send.choice", payload: { title, prompt: "Choose what to do.", options: labels.map(label => ({ label, title: label, value: `value_${label}` })) } }) + "\n```";
/** A Teamwork flow of this Host with one Bot per node. */
async function workflow(bot: LiveBot, app: App, nodes: Array<[string, LiveBot, string]>, config: object = {}) {
  const { hub } = bot, hostPublicKey = hub.auth.publicKey;
  return app.api("/api/teamworks", { config: { name: "Release", nodes: nodes.map(([id, owner, conversationId]) => ({ id, kind: "bot", hostId: messageHostId(hostPublicKey), hostPublicKey, hostName: "Local", botId: owner.id, botName: owner.id, conversationId, x: 0, y: 0 })),
    edges: nodes.slice(1).map(([id], index) => ({ id: `edge_${index}`, fromNodeId: nodes[index]![0], toNodeId: id })), ...config } });
}
const nextMinute = () => sleep(60_000 - Date.now() % 60_000);

const flows: Scenario[] = [
  { name: "teamwork", async run(bot, note) {
    const [beta] = await team(bot, "beta"), app = await App.open(bot), draft = await bot.chat("Draft"), review = await beta!.chat("Review");
    await host(bot);
    bot.script([{ steps: [{ say: "The draft is ready." }] }]);
    // One word: after a choice the original writes its log before it shows the first piece of an answer, and the next pieces can overtake it.
    beta!.script([{ when: "value_Wait", steps: [{ say: "Understood." }] }, { steps: [{ say: "I read the draft.\n\n" + choice("[本人确认] Publish now?", "Publish", "Wait") }] }]);
    const flow = await workflow(bot, app, [["draft", bot, draft], ["review", beta!, review]], { questionPolicy: "pause_branch" });
    const run = await app.api(`/api/teamworks/${flow.id}/runs/start`, { goal: "Release the notes" });
    if (!run.id) note("refused", { flow, run });
    const now = async () => (await app.api(`/api/teamworks/${flow.id}`)).runs[0];
    const waiting = await until("a question for the owner", async () => { const value = await now(); return value.nodeStates.review?.pendingApproval && value; }, 40_000);
    note("waiting", waiting); await quiet(bot);
    const input = (await rows(bot, "SELECT id,client_msg_id FROM messages WHERE conversation_id=? AND author_type='user'", [review]))[0]!;
    note("input status", await app.api(`/api/teamworks/input-status?conversationId=${review}&botId=beta&clientMsgId=${input.client_msg_id}`));
    note("direct status", await call(beta!, "teamwork.inputStatus", { conversationId: review, messageId: input.id }));
    await beta!.press(review, button("Wait"));
    note("finished", await until("the end of the flow", async () => { const value = await now(); return value.status !== "running" && value; }, 40_000));
    await quiet(bot);
    note("draft", await bot.messages(draft)); note("review", await bot.messages(review));
  } },
  { name: "teamwork-stop", async run(bot, note) {
    writeFileSync(path.join(bot.bin, "native"), "");
    const app = await App.open(bot), draft = await bot.chat("Draft"), other = await bot.chat("Other");
    await host(bot);
    bot.script([{ steps: [{ say: "Working on the draft." }, { hold: "never" }] }]);
    const flow = await workflow(bot, app, [["draft", bot, draft], ["check", bot, other]]);
    const run = await app.api(`/api/teamworks/${flow.id}/runs/start`, { goal: "Release the notes" });
    await said(bot, draft, "Working on the draft");
    const input = (await rows(bot, "SELECT id,client_msg_id FROM messages WHERE conversation_id=? AND author_type='user'", [draft]))[0]!;
    note("busy", await app.api(`/api/teamworks/input-status?conversationId=${draft}&botId=alpha&clientMsgId=${input.client_msg_id}`));
    // Whether the engine's end is known when the Hub counts depends on the moment.
    const { cancellation: { cancelled, pending, ...counts }, ...stop } = await app.api(`/api/teamworks/${flow.id}/runs/${run.id}/stop`, { cancellationReceipt: true });
    note("stop", { ...stop, cancellation: { ...counts, "cancelled or pending": cancelled + pending } });
    await quiet(bot);
    note("idle", await app.api(`/api/teamworks/input-status?conversationId=${draft}&botId=alpha&clientMsgId=${input.client_msg_id}`));
    note("stopped", (await app.api(`/api/teamworks/${flow.id}`)).runs[0]);
    note("messages", await bot.messages(draft)); note("other", await bot.messages(other));
  } },
  { name: "teamwork-stop-old", engines: ["claude"], async run(bot, note) {
    // An engine that cannot end one turn without its other work: the stop is refused and the answer goes on.
    const app = await App.open(bot), draft = await bot.chat("Draft"); await host(bot);
    bot.script([{ steps: [{ say: "Working on the draft." }, { hold: "go-on" }, { say: "Draft done." }] }]);
    const flow = await workflow(bot, app, [["draft", bot, draft], ["check", bot, await bot.chat("Other")]]), run = await app.api(`/api/teamworks/${flow.id}/runs/start`, { goal: "Release the notes" });
    await said(bot, draft, "Working on the draft");
    note("stop", (await app.api(`/api/teamworks/${flow.id}/runs/${run.id}/stop`, { cancellationReceipt: true })).cancellation);
    bot.release("go-on"); await quiet(bot); note("messages", await bot.messages(draft));
    note("answers", [...new Set(bot.frames.filter(frame => frame.from === "hub" && frame.body.method === "teamwork.stopInput").map(call => { const answer = bot.frames.find(frame => frame.from === "worker" && frame.body.type === "instance.result" && frame.body.id === call.body.id)?.body; return JSON.stringify(answer?.error ?? answer?.result); }))]);
  } },
  { name: "dispatcher", loose: true, async run(bot, note) {
    const [beta] = await team(bot, "beta"), { hub } = bot; await host(bot);
    await hub.store.db.run("UPDATE bots SET role='dispatcher' WHERE id='alpha'"); await hub.store.db.run("UPDATE bots SET role='worker' WHERE id='beta'");
    hub.dispatch.workers = {
      catalog: async () => ({ engines: [{ id: bot.engine, available: true, models: [{ id: "", efforts: [""] }], defaultModel: "", defaultEffort: "" }] }),
      dispatchWorker: async () => "beta", ticketWorkspace: async (_bot: string, ticket: string) => { const folder = path.join(bot.root, "tickets", ticket); mkdirSync(folder, { recursive: true }); return folder; },
    } as never;
    const chat = await bot.chat("Main");
    bot.script([{ when: "Write the notes", steps: [
      { cli: ["tickets", "create", "--title", "Notes", "--text", "Write the release notes", "--context-message", "{message}", "--request-id", "make_1", "--json"] },
      { cli: ["tickets", "dispatch", "{last.id}", "--engine", bot.engine, "--context-message", "{message}", "--request-id", "go_1", "--json"] },
      { cli: ["tickets", "list", "--json"] }, { cli: ["tickets", "targets", "--json"] }, { say: "Handed over." }] },
      { steps: [{ say: "The ticket is done." }] }]);
    beta!.script([{ steps: [{ run: "ls", output: "notes.md\n" }, { hold: "handed-over" }, { say: "Notes written." }] }]);
    await bot.send(chat, "Write the notes, please");
    await said(bot, chat, "Handed over"); beta!.release("handed-over");
    await until("a finished ticket", async () => (await rows(bot, "SELECT status FROM dispatch_tickets"))[0]?.status === "needs_review", 40_000);
    await quiet(bot);
    note("answers", cliAnswers(bot).map(({ cli, code, stdout }) => ({ cli: cli.slice(0, 2), code, stdout })));
    note("tickets", (await rows(bot, "SELECT title,status FROM dispatch_tickets")));
    note("chat", await bot.messages(chat));
    const theirs = (await rows(bot, "SELECT id FROM conversations WHERE id<>? ORDER BY rowid", [chat])).map(row => row.id);
    for (const id of theirs) note("work chat", await bot.messages(id));
  } },
  { name: "schedules", async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Reminders"); let number = 0;
    const list = () => app.api("/api/bots/alpha/schedules"), change = (mutation: object) => app.api("/api/bots/alpha/schedules", { mutation: { requestId: `change_${++number}`, conversationId: chat, ...mutation }, locale: "en" });
    const settings = { title: "Daily news", prompt: "Tell me the news", timezone: "Europe/Berlin", timing: { kind: "cron", expression: "0 9 * * *" }, sessionMode: "new_per_run" };
    note("empty", await list());
    const created = await change({ action: "create", settings }); note("created", created);
    note("again", await app.api("/api/bots/alpha/schedules", { mutation: { requestId: "change_1", conversationId: chat, action: "create", settings }, locale: "en" }));
    note("wrong expression", await change({ action: "create", settings: { ...settings, timing: { kind: "cron", expression: "61 * * * *" } } }));
    note("wrong zone", await change({ action: "create", settings: { ...settings, timezone: "Mars/Base" } }));
    note("past", await change({ action: "create", settings: { ...settings, timing: { kind: "once", at: "2020-01-01T00:00:00.000Z" } } }));
    const job = async () => (await list()).jobs.find((entry: any) => entry.id === created.id);
    note("listed", await list());
    const first = await job(), base = { id: created.id, expectedUpdatedAt: first.updatedAt };
    await sleep(5);
    note("updated", await change({ ...base, action: "update", settings: { ...settings, title: "Weekly news", sessionMode: "reuse", timing: { kind: "cron", expression: "30 8 * * 1" } } }));
    note("stale", await change({ ...base, action: "enabled", enabled: false }));
    note("paused", await change({ ...base, expectedUpdatedAt: (await job()).updatedAt, action: "enabled", enabled: false }));
    note("listed paused", await list());
    note("resumed", await change({ ...base, expectedUpdatedAt: (await job()).updatedAt, action: "enabled", enabled: true }));
    // Comes due within the scenario.
    const at = new Date(Date.now() + 1500).toISOString();
    note("once", await change({ action: "create", settings: { ...settings, title: "Soon", prompt: "Stretch your legs", timing: { kind: "once", at } } }));
    await said(bot, chat, "Stretch your legs", 20_000); await quiet(bot);
    note("after the run", await list());
    await bot.send(chat, "/cron"); await quiet(bot);
    await bot.send(chat, `/cron run ${created.id}`); await said(bot, chat, "Tell me the news"); await quiet(bot);
    await bot.send(chat, "/cron run ffffffff"); await quiet(bot);
    await bot.send(chat, "/cron add */5 * * * * Drink water"); await quiet(bot);
    await bot.send(chat, "/cron add 10m Look up"); await quiet(bot);
    await bot.send(chat, `/cron toggle ${created.id}`); await quiet(bot);
    await bot.send(chat, `/cron mode ${created.id} new_per_run`); await quiet(bot);
    await bot.send(chat, "/cron"); await quiet(bot);
    note("removed", await change({ ...base, expectedUpdatedAt: (await job()).updatedAt, action: "remove" }));
    note("gone", await change({ ...base, action: "remove" }));
    await bot.send(chat, "/cron rm ffffffff"); await quiet(bot);
    await bot.send(chat, "/cron sing"); await quiet(bot);
    note("messages", await bot.messages(chat));
  } },
  { name: "schedule-attachment", engines: ["codex"], async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Scheduled reports"), store = new CronStore(bot.stateDir);
    // Exercise the scheduler installed by the Gateway, including its real delivery callback.
    for (const mute of [true, false]) {
      const title = mute ? "Local report" : "Shared report";
      const settings = { title, prompt: title + " [[file]]", timezone: "UTC", timing: { kind: "cron", expression: "0 0 1 1 *" }, sessionMode: "new_per_run" };
      const { id } = await app.api("/api/bots/alpha/schedules", { mutation: { requestId: "report_" + mute, conversationId: chat, action: "create", settings }, locale: "en" });
      if (mute) await store.update(id, { mute: true });
      await bot.send(chat, `/cron run ${id}`);
      const job = await until(title, async () => { const job = await store.get(id); return job?.lastRunAt ? job : undefined; }, 40_000);
      await quiet(bot);
      if (job.lastError || !bot.engineLog(bot.engine).some(e => e.method === "turn/start" && JSON.stringify(e.params.input).includes(settings.prompt))) throw new Error("scheduled turn did not complete");
      const replies = by(await bot.messages(chat), bot);
      const files = replies.flatMap(m => m.blocks).filter(b => b.type === "file");
      if (mute) {
        if (files.length || replies.some(m => text(m).includes("Here is the report")) || bot.requests.some(r => r.url.includes("/uploads"))) throw new Error("muted report escaped");
      } else {
        if (files.length !== 1 || files[0]!.name !== "report.txt") throw new Error("missing or duplicate scheduled report");
        const downloaded = await bot.hub.attachments.download({ userId: "owner" }, files[0]!.attachmentId);
        if (readFileSync(downloaded.path, "utf8") !== "report\n".repeat(40)) throw new Error("incorrect scheduled report");
      }
      note(title, files.length);
    }
  } },
  { name: "schedule-fails", async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Reminders");
    const change = (id: string, prompt: string, at: number) => app.api("/api/bots/alpha/schedules", { mutation: { requestId: id, conversationId: chat, action: "create", settings: { title: id, prompt, timezone: "UTC", timing: { kind: "once", at: new Date(Date.now() + at).toISOString() }, sessionMode: "reuse" } }, locale: "en" });
    await change("fails", "This goes wrong [[fail]]", 700);
    await until("a failed run", async () => (await app.api("/api/bots/alpha/schedules")).jobs[0]?.lastError, 20_000); await quiet(bot);
    note("failed", await app.api("/api/bots/alpha/schedules"));
    await change("slow", "Take your time [[slow]]", 700);
    await until("a running job", () => bot.engineLog(bot.engine).some(entry => JSON.stringify(entry).includes("[[slow]]")), 20_000);
    await sleep(300);
    await bot.send(chat, "/stop"); await quiet(bot);
    note("stopped", await app.api("/api/bots/alpha/schedules"));
    note("messages", await bot.messages(chat));
  } },
  { name: "schedule-restart", async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Reminders");
    const create = (id: string, prompt: string, timing: object) => app.api("/api/bots/alpha/schedules", { mutation: { requestId: id, conversationId: chat, action: "create", settings: { title: id, prompt, timezone: "UTC", timing, sessionMode: "new_per_run" } }, locale: "en" });
    // The job must not come due before the worker is told to stop.
    if (Date.now() % 60_000 > 50_000) await nextMinute();
    await create("minutely", "The minute is over", { kind: "cron", expression: "* * * * *" });
    await create("missed", "This was due while the Bot was off", { kind: "once", at: new Date(Date.now() + 1200).toISOString() });
    await create("later", "Much later", { kind: "once", at: new Date(Date.now() + 86_400_000).toISOString() });
    bot.child.send!({ type: "shutdown.now" } as never); await until("exit", () => bot.exits.length === 1); note("exit", bot.exits.splice(0));
    await sleep(1500);
    // Both workers have to see the same minute begin.
    if (Date.now() % 60_000 > 40_000) await nextMinute();
    bot.spawn(); await sleep(300); await bot.ready();
    await until("the missed job", async () => (await app.api("/api/bots/alpha/schedules")).jobs?.some((job: any) => job.lastRunAt && job.title === "missed"), 20_000);
    note("taken over", await app.api("/api/bots/alpha/schedules"));
    await said(bot, chat, "The minute is over", 70_000); await quiet(bot);
    note("after", await app.api("/api/bots/alpha/schedules"));
    note("messages", await bot.messages(chat));
  } },
  { name: "schedule-group", async run(bot, note) {
    const [beta, gamma] = await team(bot, "beta", "gamma"), app = await groupApp(bot), chat = await bot.chat("Panel", beta!, gamma!);
    const create = (id: string, prompt: string) => app.api("/api/bots/alpha/schedules", { mutation: { requestId: id, conversationId: chat, action: "create", settings: { title: id, prompt, timezone: "UTC", timing: { kind: "once", at: new Date(Date.now() + 700).toISOString() }, sessionMode: "new_per_run" } }, locale: "en" });
    note("created", await create("standup", "Time for the standup"));
    await said(bot, chat, "Time for the standup", 20_000); await quiet(bot);
    note("messages", ordered(await bot.messages(chat)));
    // The Bot is no longer in the room when the next one is due.
    note("second", await create("alone", "Is anybody here?"));
    note("removed", await bot.hub.store.updateGroup("owner", chat, { title: "Panel", expectedTitle: "Panel", botIds: ["beta", "gamma"], expectedBotIds: ["alpha", "beta", "gamma"] }).then(([group]) => group!.botIds, error => String(error)));
    await sleep(2500); await quiet(bot);
    note("list", await app.api("/api/bots/alpha/schedules"));
    note("room", ordered(await bot.messages(chat)));
  } },
];

const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");
const aside: Scenario[] = [
  { name: "side", engines: ["codex", "claude"], async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Main"), base = `/api/conversations/${chat}/side`;
    const view = (value: any) => value?.view ? { ...value, view: { ...value.view, revision: 0 } } : value?.revision ? { ...value, revision: 0 } : value;
    note("status", view(await app.api(`${base}?botId=alpha&attachments=1&tools=1&delivery=1`)));
    note("too early", view(await app.api(base, { botId: "alpha", requestId: "open_0" })));
    await bot.send(chat, "Remember the number seven"); await bot.settled(chat);
    const talk = async (name: string, open: object, questions: object[]) => {
      const opened = await app.api(base, { botId: "alpha", requestId: `open_${name}`, ...open }), id = opened.view?.id;
      if (!id) { note(`${name} refused`, opened); return ""; }
      const idle = () => until("an idle side session", async () => { const value = await app.api(`${base}/${id}?botId=alpha`); return !["preparing", "thinking", "stopping"].includes(value.view?.phase) && value; }, 20_000);
      note(`${name} open`, view(await idle())); let number = 0;
      for (const question of questions) {
        const asked = await app.api(`${base}/${id}`, { botId: "alpha", requestId: `ask_${name}_${++number}`, ...question });
        if (!asked.ok) note(`${name} question refused`, asked);
        note(`${name} answer`, view(await idle()));
      }
      return id;
    };
    const image = await bot.upload(chat, "dot.png", "image/png", png), notes = await bot.upload(chat, "notes.txt", "text/plain", Buffer.from("one\ntwo\n"));
    const first = await talk("plain", {}, [{ text: "Which number was it?" }, { text: "And doubled?" }, { text: "Look at these", attachments: [image, notes] }]);
    note("closed", await app.api(`${base}/${first}?botId=alpha`, undefined, "DELETE"));
    note("after closing", await app.api(`${base}/${first}?botId=alpha`));
    bot.script([{ when: "Send me the file", steps: [{ write: "answer.txt", content: "seven\n" }, { tool: "app_send_file", arguments: { path: path.join(bot.stateDir, "workspace", "answer.txt"), caption: "Here" } }, { say: "Sent." }] }, { when: "Think long", steps: [{ say: "Let me think." }, { hold: "never" }] }]);
    const second = await talk("tools", { tools: "inherited", delivery: true }, [{ text: "Send me the file" }]);
    if (second) {
      await app.api(`${base}/${second}`, { botId: "alpha", requestId: "ask_long", text: "Think long" });
      await until("a thinking side session", async () => (await app.api(`${base}/${second}?botId=alpha`)).view?.phase === "thinking"); await sleep(400);
      note("stop", view(await app.api(`${base}/${second}/stop`, { botId: "alpha" })));
      note("stopped", view(await until("the end", async () => { const value = await app.api(`${base}/${second}?botId=alpha`); return value.view?.phase !== "thinking" && value.view?.phase !== "stopping" && value; })));
    }
    // Closing the window closes what it opened.
    app.ws.terminate(); await sleep(500);
    note("chat", await bot.messages(chat));
  } },
  { name: "side-while-busy", engines: ["codex", "claude"], async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Main"), base = `/api/conversations/${chat}/side`;
    await bot.send(chat, "Hello"); await bot.settled(chat);
    bot.script([{ when: "long work", steps: [{ say: "On it." }, { hold: "go" }, { say: "Ready." }] }]);
    await bot.send(chat, "Do the long work"); await said(bot, chat, "On it");
    const opened = await app.api(base, { botId: "alpha", requestId: "open_1" }), id = opened.view?.id;
    if (!id) note("refused", opened);
    else {
      await until("an open side session", async () => (await app.api(`${base}/${id}?botId=alpha`)).view?.phase === "idle");
      await app.api(`${base}/${id}`, { botId: "alpha", requestId: "ask_1", text: "How far are you?" });
      note("aside", (await until("an answer", async () => { const value = await app.api(`${base}/${id}?botId=alpha`); return value.view?.phase !== "thinking" && value; }, 20_000)).view.exchanges);
    }
    bot.release("go"); note("chat", await bot.settled(chat, 2));
  } },
  { name: "titles", engines: ["codex", "claude"], async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Main");
    const again = async () => { const value = await app.api(`/api/conversations/${chat}/regenerate-title`, {}); return value.conversation?.title ?? value; };
    note("empty", await again());
    bot.script([{ when: ["title", "Compare tea"], steps: [{ say: '{"title":"Tea and coffee"}' }] }, { steps: [{ say: "Tea has less caffeine." }] }]);
    await bot.send(chat, "Compare tea and coffee for me"); await bot.settled(chat);
    note("title", await again());
    const ask = (extra: object = {}) => call(bot, "conversation.summarizeTitle", { conversationId: chat, userId: "owner", prompt: "Compare tea and coffee for me", reply: "Tea has less caffeine.", ...extra });
    note("direct", await ask());
    for (const [name, words] of [["not json", "Tea!"], ["too long", JSON.stringify({ title: "x".repeat(90) })], ["a path", JSON.stringify({ title: "Read /Users/tester/file" })], ["none", '{"title":null}'], ["fenced", '```json\n{"title":"Fenced"}\n```']] as const) {
      bot.script([{ steps: [{ say: words }] }]); note(name, await ask());
    }
    note("wrong user", await ask({ userId: "stranger" })); note("empty reply", await ask({ reply: " " }));
    bot.script([{ when: "long work", steps: [{ say: "On it." }, { hold: "go" }, { say: "Ready." }] }, { steps: [{ say: '{"title":"While busy"}' }] }]);
    await bot.send(chat, "Do the long work"); await said(bot, chat, "On it");
    note("busy", await ask()); bot.release("go"); await bot.settled(chat, 2);
    note("files", engineSessions(bot));
  } },
  { name: "history", engines: ["codex", "claude"], async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Main"), base = `/api/conversations/${chat}/history`;
    note("empty", await app.api(`${base}?botId=alpha&historyRead=prepare`));
    for (const words of ["The first question", "The second question", "The third question"]) { await bot.send(chat, words); await bot.settled(chat, ["first", "second", "third"].findIndex(word => words.includes(word)) + 1); }
    note("preview", await app.api(`${base}?botId=alpha&historyRead=preview&boundPreview=1`));
    const now = () => app.api(`${base}?botId=alpha`), change = async (requestId: string, action: object, revision?: string) => {
      const answer = await app.api(`${base}/operations`, { botId: "alpha", requestId, expectedRevision: revision ?? (await now()).revision, action });
      if (answer.state !== "pending") return answer;
      return until(`operation ${requestId}`, async () => { const value = await app.api(`${base}/operations/${requestId}?botId=alpha`); return value.state !== "pending" && value; }, 20_000);
    };
    note("snapshot", await now());
    // A page is ordered by a random identifier.
    const anchors = await app.api(`${base}/anchors?botId=alpha`), places = (await bot.messages(chat)).map(message => message.id);
    anchors.anchors?.sort((a: any, b: any) => places.indexOf(a.messageId) - places.indexOf(b.messageId)); note("anchors", anchors);
    const fork = await change("fork_all", { kind: "fork", scope: "whole", title: "A copy" }); note("fork", fork);
    if (fork.destinationConversationId) {
      await bot.send(fork.destinationConversationId, "In the copy"); await quiet(bot);
      note("copy", await bot.messages(fork.destinationConversationId));
    }
    const second = anchors.anchors?.[1];
    if (second) {
      const part = await change("fork_part", { kind: "fork", scope: "anchor", anchorId: second.id, title: "A part" }); note("part", part);
      if (part.destinationConversationId) { await bot.send(part.destinationConversationId, "In the part"); await quiet(bot); note("part chat", await bot.messages(part.destinationConversationId)); }
      note("stale", await change("rewind_stale", { kind: "rewind", anchorId: second.id }, "revision_of_yesterday"));
      // Every update of a card counts as an event, and their number depends on the moment.
      const uncounted = (value: any) => ({ ...value, sourceEventSeq: value.sourceEventSeq > 0 });
      note("rewind", uncounted(await change("rewind_1", { kind: "rewind", anchorId: second.id })));
      note("repeated", uncounted(await app.api(`${base}/operations/rewind_1?botId=alpha`)));
      await bot.send(chat, "After going back"); await quiet(bot);
    }
    note("chat", await bot.messages(chat)); note("snapshot after", await now());
    await bot.send(chat, "Take your time [[slow]]"); await said(bot, chat, "Working on it");
    note("busy", await now());
    note("busy fork", await change("fork_busy", { kind: "fork", scope: "whole", title: "Too soon" }, (await now()).revision ?? "none"));
    await call(bot, "stop", { conversationId: chat, userId: "owner" }); await quiet(bot);
  } },
  { name: "queue", async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Main"), route = `/api/conversations/${chat}/queue`; let number = 0;
    bot.script([{ when: "long work", steps: [{ say: "On it." }, { hold: "go" }, { say: "Ready." }] }]);
    await longWork(bot, chat);
    const ids = new Map<string, string>();
    for (const name of ["one", "two", "three", "four", "five"]) ids.set(name, (await bot.send(chat, `Prompt ${name}`)).id);
    const read = () => app.api(`${route}?botId=alpha`), change = async (action: object) => { const value = await app.api(route, { botId: "alpha", requestId: `queue_${++number}`, revision: (await read()).revision, action }); return value.items?.map((item: any) => [item.message.blocks[0]?.text, item.state, item.paused ?? false]) ?? value; };
    note("queue", await read());
    note("move", await change({ type: "move", messageId: ids.get("three"), beforeId: ids.get("one") }));
    note("edit", await change({ type: "edit", messageId: ids.get("two"), text: "Prompt two, but better" }));
    note("cancel", await change({ type: "cancel", messageId: ids.get("four") }));
    note("pause", await change({ type: "pause", messageId: ids.get("five") }));
    const target = (await app.api(`/api/conversations/${chat}/steer?botId=alpha`)); note("steer status", target);
    note("steer", await change({ type: "steer", messageId: ids.get("one"), targetId: target.targetId ?? "none" }));
    note("steer the wrong turn", await change({ type: "steer", messageId: ids.get("two"), targetId: "run_of_yesterday" }));
    bot.release("go");
    await until("the rest", async () => (await read()).items?.length === 1, 30_000); await sleep(800);
    note("paused", await read());
    note("resume", await change({ type: "resume", messageId: ids.get("five") }));
    await quiet(bot);
    note("messages", await bot.messages(chat));
  } },
  { name: "usage", async run(bot, note) {
    writeFileSync(path.join(bot.bin, "account.json"), JSON.stringify({ account: { account: { type: "chatgpt", email: "someone@example.com", planType: "plus" }, requiresOpenaiAuth: true, userId: "user-fixture", workspaceRouting: { chatgptAccountId: "account-fixture" } },
      limits: { ordinaryUsageAllowed: true, rateLimits: { primary: { usedPercent: 40, windowDurationMins: 300, resetsAt: 1900000000 }, secondary: { usedPercent: 95, windowDurationMins: 10080, resetsAt: 1900000000 } } } }));
    const app = await App.open(bot), chat = await bot.chat("Main");
    note("before", await app.api(`/api/conversations/${chat}/context-usage?botId=alpha`));
    await bot.send(chat, "Hello"); await bot.settled(chat);
    note("after", await app.api(`/api/conversations/${chat}/context-usage?botId=alpha`));
    note("quotas", await app.api("/api/engine-quotas")); await sleep(800);
    for (const refresh of [undefined, true]) note(`quota ${refresh ?? false}`, await call(bot, "quota.get", refresh ? { refresh } : {}));
    note("proof", await call(bot, "quota.accountProof", {}));
    note("proof for a challenge", await call(bot, "quota.accountProof", { challenge: "0123456789abcdef0123456789abcdef", engine: bot.engine }));
    for (const method of ["sessions", "status", "service.status", "dashboard", "capabilities", "files.root"]) note(method, await call(bot, method));
    for (const route of ["dashboard", "sessions", "status", "service-status", "capabilities"]) note(`app ${route}`, await app.api(`/api/bots/alpha/${route}`));
    // Two lines written at the same time may come in either order.
    const diagnostics = await app.api("/api/bots/alpha/diagnostics"), place = (event: any) => `${event.type} ${event.detail ?? ""}`; diagnostics.events?.sort((a: any, b: any) => place(a) < place(b) ? -1 : 1); note("app diagnostics", diagnostics);
  } },
  { name: "quota", engines: ["codex"], async run(bot, note) {
    // Two Bots signed in to one account, as far as each can prove it.
    const [beta] = await team(bot, "beta"), app = await App.open(bot), base = "/api/engine-quotas";
    const signIn = (each: LiveBot, user: string) => { mkdirSync(path.join(each.home, ".codex"), { recursive: true });
      const claims = Buffer.from(JSON.stringify({ iss: "https://auth.invalid", sub: user })).toString("base64url");
      writeFileSync(path.join(each.home, ".codex/auth.json"), JSON.stringify({ tokens: { access_token: "fixture", id_token: `e30.${claims}.e30`, account_id: `account-${user}` } })); };
    const answers = (each: LiveBot, user: string, limits: object) => writeFileSync(path.join(each.bin, "account.json"), JSON.stringify({ limits, account: { account: { type: "chatgpt", email: "someone@example.com", planType: "plus" }, requiresOpenaiAuth: true, userId: user, workspaceRouting: { chatgptAccountId: `account-${user}` } } }));
    const limits = { accountId: "account-one", ordinaryUsageAllowed: true, rateLimits: { primary: { usedPercent: 40, windowDurationMins: 300, resetsAt: 1900000000 }, secondary: { usedPercent: 95, windowDurationMins: 10080, resetsAt: 1900000000 }, credits: { hasCredits: true, unlimited: false, balance: "12.5" }, planType: "plus" } };
    for (const each of [bot, beta!]) { signIn(each, "one"); answers(each, "one", limits); }
    const chat = await bot.chat("Main"), second = await beta!.chat("Second"); await bot.send(chat, "Hello"); await beta!.send(second, "Hello"); await quiet(bot);
    const scope = async (id: string) => (await app.api(base)).scopes.find((entry: any) => entry.botIds?.includes(id) || entry.id === id), read = async (id: string) => app.api(`${base}/${id}?refresh=1&revision=${(await scope(id)).revision}`);
    note("not asked yet", await app.api(base)); note("asked", await read("alpha")); note("asked again at once", await read("alpha")); note("the other one", await read("beta")); note("one account", await app.api(base));
    note("an old question", await app.api(`${base}/alpha?refresh=1&revision=yesterday`)); note("no revision", await app.api(`${base}/alpha?refresh=1`));
    for (const request of [{}, { scopeId: "beta", refresh: false }, { scopeId: "alpha", refresh: true }, { scopeId: "alpha", refresh: false }]) note("direct", await call(bot, "quota.get", request));
    for (const request of [{}, { scopeId: "alpha", expectedRevision: "yesterday" }]) note("proof", await call(bot, "quota.accountProof", request));
    signIn(beta!, "two"); note("another login", await app.api(base)); note("the answer is for the old one", await read("beta"));
    // A running engine keeps the login it started with.
    const refused = (status: string) => ({ refused: { code: -32603, message: `failed to fetch codex rate limits: GET https://example.invalid/usage failed: ${status}; body` } });
    for (const [user, name, given] of [["three", "too many", refused("429 Too Many Requests")], ["four", "signed out", refused("401 Unauthorized")], ["five", "another failure", refused("500 Oops")], ["six", "nonsense", { rateLimits: { primary: { usedPercent: "many" } } }]] as const) {
      signIn(beta!, user); answers(beta!, user, given); await manual(beta!, "start", user, user); await ended(beta!); await again(beta!); note(name, await read("beta"));
    }
    rmSync(path.join(beta!.home, ".codex/auth.json")); note("no login", await read("beta")); note("in the end", await app.api(base));
  } },
  { name: "tasks", engines: ["claude"], async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Main"), base = `/api/conversations/${chat}/tasks`;
    bot.script([{ when: "two jobs", steps: [{ task: { id: "task_a", description: "npm test", until: "tests-done" } }, { task: { id: "task_b", description: "npm run watch", until: "never" } }, { say: "Both are running." }] }, { when: "task-notification", steps: [{ say: "The tests passed." }] }]);
    note("none", await app.api(`${base}?botId=alpha&taskDetails=1&swarmTasks=1`));
    await bot.send(chat, "Start two jobs"); await said(bot, chat, "Both are running"); await sleep(400);
    note("running", await app.api(`${base}?botId=alpha&taskDetails=1&swarmTasks=1`));
    const tasks = (await app.api(`${base}?botId=alpha`)).tasks ?? [];
    for (const task of tasks) note("detail", await app.api(`${base}/${task.id}?botId=alpha`));
    note("unknown detail", await app.api(`${base}/task_x?botId=alpha`));
    const watch = tasks.find((task: any) => JSON.stringify(task).includes("watch"));
    if (watch) { note("stop", await app.api(base, { botId: "alpha", taskId: watch.id, requestId: "stop_1" })); await sleep(300); note("stop again", await app.api(base, { botId: "alpha", taskId: watch.id, requestId: "stop_1" })); }
    note("stop unknown", await app.api(base, { botId: "alpha", taskId: "task_x", requestId: "stop_2" }));
    note("recover", await app.api(`${base}/recover`, { botId: "alpha", token: "token_x", requestId: "recover_1" }));
    bot.release("tests-done"); await said(bot, chat, "The tests passed"); await quiet(bot);
    note("ended", await app.api(`${base}?botId=alpha&taskDetails=1&swarmTasks=1`));
    note("messages", await bot.messages(chat));
  } },
  { name: "deaf-engine", engines: ["claude"], async run(bot, note) {
    // The engine does not answer a stop, so the owner is offered to end it by force.
    writeFileSync(path.join(bot.bin, "native"), ""); bot.release("deaf");
    const app = await App.open(bot), chat = await bot.chat("Main"), base = `/api/conversations/${chat}/tasks`, list = () => app.api(`${base}?botId=alpha&taskDetails=1&swarmTasks=1`);
    bot.script([{ when: "long work", steps: [{ task: { id: "task_a", description: "npm test", until: "never" } }, { say: "On it." }, { hold: "never" }] }]);
    await bot.send(chat, "Do the long work"); await said(bot, chat, "On it"); note("before", await list());
    note("stop", await call(bot, "stop", { conversationId: chat, userId: "owner" }, 20_000)); await bot.send(chat, "Are you there?"); await sleep(1_000); note("at once", await list());
    const token = (await until("the offer to end it", async () => { const value = await list(); return value.recovery && value; }, 25_000)); note("offered", token); note("so far", await bot.messages(chat));
    note("wrong token", await app.api(`${base}/recover`, { botId: "alpha", token: "11111111-0000-4000-8000-000000000001", requestId: "recover_1" }));
    rmSync(path.join(bot.bin, "deaf")); note("recover", await app.api(`${base}/recover`, { botId: "alpha", token: token.recovery.token, requestId: "recover_2" })); note("the same again", await app.api(`${base}/recover`, { botId: "alpha", token: token.recovery.token, requestId: "recover_2" }));
    await quiet(bot, 60_000); note("after", await list()); note("messages", await bot.messages(chat));
    await bot.send(chat, "And now?"); await quiet(bot); note("goes on", (await bot.messages(chat)).slice(-2));
  } },
  { name: "native-input", engines: ["claude"], async run(bot, note) {
    writeFileSync(path.join(bot.bin, "native"), "");
    const app = await App.open(bot), chat = await bot.chat("Main"), base = `/api/conversations/${chat}`;
    bot.script([{ when: "long work", steps: [{ say: "On it." }, { hold: "one" }, { take: true }, { say: "I saw that." }, { hold: "two" }, { take: true }, { say: "Ready." }] }]);
    await bot.send(chat, "Do the long work"); await said(bot, chat, "On it");
    const status = await app.api(`${base}/steer?botId=alpha&turnSource=1`); note("status", status);
    // How far the input has got by then depends on the moment.
    const add = async (requestId: string, words: string) => { const value = await app.api(`${base}/steer`, { botId: "alpha", requestId, targetId: status.targetId ?? "none", mode: "message", text: words }); return value.blocks?.map(({ nativeInput: _nativeInput, ...block }: any) => block) ?? value; };
    const first = await add("input_1", "Also check the links"); note("first", first);
    const mine = async (words: string) => (await bot.messages(chat)).find(message => message.authorType === "user" && text(message).includes(words))?.id;
    const control = async (words: string, action: string, requestId: string) => app.api(`${base}/inputs/${await mine(words)}`, { requestId, action });
    note("send now", await control("check the links", "send-now", "now_1"));
    bot.release("one"); await said(bot, chat, "I saw that");
    note("second", await add("input_2", "Forget this one")); note("cancel", await control("Forget this one", "cancel", "cancel_1")); note("cancel again", await control("Forget this one", "cancel", "cancel_1"));
    note("third", await add("input_3", "And the images")); bot.release("two");
    await said(bot, chat, "Ready"); await quiet(bot);
    note("too late", await add("input_4", "Too late")); await quiet(bot);
    // The answer to the withdrawal and the news of it are two messages of the worker; only the news gives a reason, and only when it is first.
    note("messages", (await bot.messages(chat)).map(message => JSON.parse(JSON.stringify(message).replaceAll(',"reason":"retracted"', ""))));
  } },
  { name: "owner-steer", async run(bot, note) {
    // Words of the owner for the answer being written, without a message of their own.
    writeFileSync(path.join(bot.bin, "native"), "");
    const app = await App.open(bot), chat = await bot.chat("Main"), route = `/api/conversations/${chat}/steer`;
    bot.script([{ when: "long work", steps: [{ say: "On it." }, { hold: "one" }, { take: true }, { say: "I saw that." }, { hold: "two" }, { say: "Ready." }] }]);
    note("idle", await app.api(`${route}?botId=alpha&turnSource=1`));
    await longWork(bot, chat); await sleep(200);
    const status = await app.api(`${route}?botId=alpha&turnSource=1`); note("status", status);
    const add = (requestId: string, words: string, targetId = status.targetId ?? "none") => app.api(route, { botId: "alpha", requestId, targetId, text: words });
    note("steer", await add("steer_1", "Also check the links")); note("the same again", await add("steer_1", "Also check the links"));
    note("another turn", await add("steer_2", "For yesterday", "run_of_yesterday"));
    if (scripts(bot)) { bot.release("one"); await said(bot, chat, "I saw that"); await sleep(300); note("meanwhile", await bot.messages(chat)); bot.release("two"); await said(bot, chat, "Ready"); }
    await quiet(bot);
    note("too late", await add("steer_3", "Too late")); await quiet(bot); note("messages", await bot.messages(chat));
    note("outcomes", bot.frames.filter(frame => frame.from === "worker" && frame.body.method === "steer.outcome").map(frame => frame.body.params));
  } },
  { name: "review-input", engines: ["claude"], async run(bot, note) {
    // The answer is long done; the engine looks at the result of a background
    // task by itself, and the owner says something in the meantime.
    writeFileSync(path.join(bot.bin, "native"), "");
    const app = await App.open(bot), chat = await bot.chat("Main"), route = `/api/conversations/${chat}/steer`, look = () => app.api(`${route}?botId=alpha&turnSource=1&review=1`);
    bot.script([{ when: "a job", steps: [{ task: { id: "task_a", description: "npm test", until: "tests-done" } }, { say: "It is running." }] },
      { when: "task-notification", steps: [{ say: "Looking at the result." }, { hold: "go-on" }, { say: "The tests passed." }] }, { when: "coverage", steps: [{ say: "Coverage is fine." }] }]);
    await bot.send(chat, "Start a job"); await said(bot, chat, "It is running"); await quiet(bot); note("before", await look());
    bot.release("tests-done"); await sleep(1_200); const status = await look(); note("status", status); note("without asking for it", await app.api(`${route}?botId=alpha`));
    const add = async (requestId: string, words: string, targetId = status.targetId ?? "none") => { const value = await app.api(route, { botId: "alpha", requestId, targetId, mode: "message", text: words }); return value.blocks?.map(({ nativeInput: _nativeInput, ...block }: any) => block) ?? value; };
    note("another review", await add("input_1", "For yesterday", "review_of_yesterday")); note("command", await add("input_2", "/status"));
    note("input", await add("input_3", "And the coverage?")); note("a second one", await add("input_4", "And the coverage of the rest?"));
    bot.release("go-on"); await said(bot, chat, "Coverage is fine"); await quiet(bot); note("messages", await bot.messages(chat));
    await bot.send(chat, "Thanks"); await quiet(bot); note("goes on", (await bot.messages(chat)).slice(-2));
    note("asked", [...new Set(bot.frames.filter(frame => frame.from === "worker" && /^(?:workbench\.turn|input\.)/u.test(frame.body.method ?? "")).map(frame => frame.body.method))].toSorted());
  } },
  { name: "history-lost", engines: ["codex"], async run(bot, note) {
    // The Hub never hears how the change went and asks after the next connection.
    const app = await App.open(bot), chat = await bot.chat("Main"), base = `/api/conversations/${chat}/history`, calls = new Set<string>(); let lost = 0, deaf = true;
    for (const [index, words] of ["First", "Second"].entries()) { await bot.send(chat, words); await bot.settled(chat, index + 1); }
    bot.filter = (from, body) => {
      if (from === "hub" && body.method === "history.apply") calls.add(body.id);
      if (!deaf || from === "hub" || body.method !== "history.result" && !(body.type === "instance.result" && calls.has(body.id))) return body;
      lost++; return undefined;
    };
    const { revision } = await app.api(`${base}?botId=alpha`); void app.api(`${base}/operations`, { botId: "alpha", requestId: "fork_1", expectedRevision: revision, action: { kind: "fork", scope: "whole", title: "A copy" } }).catch(() => undefined);
    await until("a lost answer", () => lost > 0, 20_000); await sleep(500); note("so far", (await app.api(`${base}/operations/fork_1?botId=alpha`)).state);
    bot.cut(); await sleep(300); await bot.ready(); await until("the question about it", () => bot.frames.some(frame => frame.from === "hub" && frame.body.method === "history.receipt"), 20_000); await sleep(500); deaf = false;
    const done = await until("the end of it", async () => { const value = await app.api(`${base}/operations/fork_1?botId=alpha`); return !["pending", "unknown"].includes(value.state) && value; }, 40_000); note("done", done);
    note("receipts", bot.frames.filter(frame => frame.from === "hub" && frame.body.method === "history.receipt").length > 0);
    if (done.destinationConversationId) { await bot.send(done.destinationConversationId, "In the copy"); await quiet(bot); note("copy", await bot.messages(done.destinationConversationId)); }
    await bot.send(chat, "Goes on"); await quiet(bot); note("chat", await bot.messages(chat));
  } },
  { name: "isolated-answers", engines: ["codex", "claude"], async run(bot, note) {
    let number = 0; const id = (value: number) => `7d9f3a52-1c44-4b6e-9a10-${String(value).padStart(12, "0")}`;
    const ask = (request: object, timeout?: number) => call(bot, "isolated.answer", { requestId: id(++number), message: "What is in the notes?", earlier: [], canSave: false, ...request }, timeout);
    note("plain", await ask({}));
    note("with files", await ask({ earlier: [{ message: "Hi", reply: "Hello" }], files: [{ id: "f1", name: "notes.txt", bytes: 10 }], canSave: true }));
    for (const [name, words] of [["open", '{"type":"open","files":["f1"]}'], ["open unknown", '{"type":"open","files":["f9"]}'], ["document", '{"type":"document","title":"Notes","summary":"Two things."}\n# Notes\n\nTea.'], ["outside", '{"type":"outside"}'], ["broken", '{"type":'], ["no header", "Just an answer"]] as const) {
      bot.script([{ steps: [{ say: words }] }]); note(name, await ask({ files: [{ id: "f1", name: "notes.txt", bytes: 10 }], canSave: name === "document" }));
    }
    bot.script([{ steps: [{ hold: "never" }, { say: "late" }] }]);
    const slow = ask({}); await sleep(1000);
    note("cancel", await call(bot, "isolated.cancel", { requestId: id(number) })); note("cancelled", await slow);
    note("cancel unknown", await call(bot, "isolated.cancel", { requestId: id(999) }));
  } },
];
/** How many native sessions the worker still knows. */

/** Windows of the App as Bots see them: a workbench, and plugins with tools of
 * their own. Each carries out what is asked of it as soon as it is asked. */
function serve(bot: LiveBot, app: App, type: string, answer: (frame: any) => Promise<void> | void): void {
  let open = true;
  bot.closers.unshift(async () => { open = false; });
  void (async () => {
    while (open) {
      const index = app.frames.findIndex(frame => frame.type === type);
      if (index < 0) await sleep(10); else await answer(app.frames.splice(index, 1)[0]);
    }
  })();
}
const workbenchApp = (bot: LiveBot) => App.open(bot, "window", [WORKBENCH_CAPABILITY, WORKBENCH_MARKDOWN_CAPABILITY]);
const workspace = (bot: LiveBot) => { const folder = path.join(bot.stateDir, "workspace"); mkdirSync(folder, { recursive: true }); return folder; };
/** Tells the Bot something and waits until it has answered. */
async function tell(bot: LiveBot, app: App, conversationId: string, words: string, extra: object = {}): Promise<void> {
  const id = `told_${words.replace(/\W/gu, "_")}`;
  app.send({ type: "message.send", conversationId, clientMsgId: id, text: words, attachments: [], ...extra });
  await app.next("message.ack", 15_000, frame => frame.clientMsgId === id);
  await quiet(bot);
}
const used = (bot: LiveBot) => bot.engineLog(bot.engine).filter(entry => entry.tool);
/** What people and projects declare for every engine: skills, MCP servers and
 * plugins, whole and broken, in the user's folders and in the workspace. */
function declare(bot: LiveBot): void {
  const folder = workspace(bot), write = (file: string, words: string | object) => { mkdirSync(path.dirname(file), { recursive: true }); writeFileSync(file, typeof words === "string" ? words : JSON.stringify(words, null, 2)); };
  const skill = (root: string, name: string, head: string, body = "Do it.\n") => write(path.join(root, name, "SKILL.md"), `---\n${head}\n---\n${body}`);
  const servers = {
    zebra: { command: "zebra", args: ["--token", "fixture"], env: { KEY: "value" } }, Apple: { type: "http", url: "https://example.invalid/mcp" }, "apple-2": { type: "sse", url: "https://example.invalid/sse", enabled: false },
    "10-ten": { type: "streamable-http", url: "https://example.invalid" }, "9-nine": { type: "remote", url: "https://example.invalid" }, 搜索: { type: "local", command: ["search"] }, éclair: { command: "e", disabled: true }, odd: { type: "pigeon" }, empty: {}, text: "no object", _under: { type: "ws", url: "wss://example.invalid" },
  };
  for (const root of [".codex/skills", ".agents/skills", ".claude/skills", ".kimi-code/skills", ".gemini/antigravity-cli/skills", ".pi/agent/skills", ".omp/agent/skills", ".config/opencode/skills"].map(name => path.join(bot.home, name))) {
    skill(root, "write-notes", "name: write-notes\ndescription: Writes notes. See https://example.invalid/notes for more");
    skill(root, "folded", "name: Folded words\ndescription: >-\n  One line\n  and the next,\n\n  then a new paragraph.\nextra: [1, 2]"); skill(root, "literal", 'name: "Quoted \\"name\\""\ndescription: |\n  First\n  Second\t tab');
    skill(root, "中文", "name: 写作\ndescription: '写得''好'' 🎉'"); skill(root, "number", "name: 42\ndescription: true"); skill(root, "broken", "name: [unclosed\ndescription: x"); skill(root, "twice", "name: twice\nname: again"); skill(root, "anchors", "name: &a anchored\ndescription: *a");
    skill(root, "long", `name: ${"n".repeat(230)}\ndescription: ${"words ".repeat(120)}`); write(path.join(root, "plain", "SKILL.md"), "No front matter.\n"); write(path.join(root, "windows", "SKILL.md"), "---\r\nname: windows\r\ndescription: Lines of Windows\r\n---\r\nBody\r\n");
    skill(path.join(root, ".system"), "inner", "name: inner\ndescription: Comes with the engine"); mkdirSync(path.join(root, "nothing-in-it"), { recursive: true }); write(path.join(root, "loose.md"), "---\nname: loose\ndescription: A file of its own\n---\n"); symlinkSync(path.join(root, "write-notes"), path.join(root, "a-link"));
  }
  write(path.join(bot.home, ".codex/config.toml"), `model = "fixture" # a comment\n[mcp_servers.zebra]\ncommand = "zebra"\nargs = ["a", 'b']\n[mcp_servers."With space"]\nurl = "https://example.invalid"\nenabled = false\n[mcp_servers.empty]\n[[skills.config]]\npath = "skills/folded/SKILL.md"\nenabled = false\n[[skills.config]]\npath = "skills/number"\nenabled = false\n[dates]\nsince = 2026-01-02T03:04:05Z\nhex = 0xff\nmany = """\nlines\n"""\n`);
  write(path.join(folder, ".codex/config.toml"), "[mcp_servers.project]\ncommand = \"p\"\n[broken");
  write(path.join(bot.home, ".claude/settings.json"), { enabledPlugins: { "off@market": false }, disabledMcpjsonServers: ["Apple"] }); write(path.join(folder, ".claude/settings.json"), { enabledPlugins: { "on@market": true } }); write(path.join(folder, ".claude/settings.local.json"), "{ not json");
  write(path.join(bot.home, ".claude.json"), { mcpServers: servers, projects: { [folder]: { mcpServers: { inside: { command: "x" }, hidden: { command: "y" } }, disabledMcpServers: ["hidden", "zebra"] }, "/elsewhere": { mcpServers: { other: { command: "z" } } } } });
  const plugin = (name: string) => path.join(bot.home, "plugins", name); for (const name of ["on", "off", "foreign"]) { skill(path.join(plugin(name), "skills"), "helper", `name: ${name}-helper\ndescription: From a plugin`); write(path.join(plugin(name), ".claude-plugin/plugin.json"), { name, mcpServers: { [`${name}-inline`]: { command: "i" } } }); write(path.join(plugin(name), ".mcp.json"), { [`${name}-server`]: { type: "http", url: "https://example.invalid" } }); }
  write(path.join(bot.home, ".claude/plugins/installed_plugins.json"), { version: 2, plugins: { "on@market": [{ scope: "user", installPath: plugin("on") }, { scope: "user", installPath: plugin("on") }], "off@market": [{ scope: "user", installPath: plugin("off") }], "foreign@market": [{ scope: "project", projectPath: "/elsewhere", installPath: plugin("foreign") }], "gone@market": [{ scope: "user", installPath: "/nowhere" }, { installPath: "relative" }] } });
  for (const file of [".mcp.json", ".kimi-code/mcp.json", ".agents/mcp_config.json", ".pi/mcp.json", ".omp/mcp.json"]) write(path.join(folder, file), { mcpServers: servers });
  for (const file of [".kimi-code/mcp.json", ".gemini/config/mcp_config.json", ".pi/agent/mcp.json", ".omp/agent/mcp.json"]) write(path.join(bot.home, file), { mcpServers: { ...servers, "only at home": { command: "h" } } });
  const commented = `{\n  // where "servers" are\n  "mcp": { "remote": { "type": "remote", "url": "https://example.invalid//x" }, /* off */ "off": { "type": "local", "enabled": false }, },\n}\n`;
  write(path.join(bot.home, ".config/opencode/opencode.jsonc"), commented); write(path.join(folder, "opencode.jsonc"), commented); write(path.join(folder, "opencode.json"), commented);
  for (const root of [".agents/skills", ".claude/skills", ".kimi-code/skills", ".pi/skills", ".omp/skills", ".opencode/skills", ".dsh/skills"]) skill(path.join(folder, root), "project", `name: Project ${root}\ndescription: Lives in the workspace`);
}
aside.push({ name: "declared", async run(bot, note) {
  declare(bot);
  const app = await App.open(bot); note("capabilities", await call(bot, "capabilities")); note("app", await app.api("/api/bots/alpha/capabilities"));
  // A file where a folder should be.
  rmSync(path.join(bot.home, ".agents"), { recursive: true }); writeFileSync(path.join(bot.home, ".agents"), ""); note("without the shared folder", await call(bot, "capabilities"));
} });

/** Claude's history is read and copied by a small program that only a built
 * Host has next to its sources: this gives the worker such a Host, and a CLI
 * that keeps its conversations. */
async function withClaudeHistory(bot: LiveBot): Promise<void> {
  const program = path.join(bot.root, "program"); mkdirSync(program);
  for (const name of readdirSync(repository)) if (!["src", "dist", ".git"].includes(name)) symlinkSync(path.join(repository, name), path.join(program, name));
  cpSync(path.join(repository, "src"), path.join(program, "src"), { recursive: true });
  const { buildClaudeHistoryHelper } = await import("../../../scripts/build-claude-history-helper.mjs" as string);
  await buildClaudeHistoryHelper({ directory: repository, output: path.join(program, "src/codex/claude-history-native-helper.js"), notices: path.join(bot.root, "notices") });
  for (const name of ["native", "transcripts"]) writeFileSync(path.join(bot.bin, name), "");
  bot.program = program; bot.spawn(); await bot.ready();
}
for (const name of ["history", "history-lost"]) {
  const { run } = aside.find(scenario => scenario.name === name)!;
  aside.push({ name: `${name}-claude`, engines: ["claude"], spawn: false, async run(bot, note) {
    await withClaudeHistory(bot); await run(bot, note);
    // Their names are random, so they are told apart by their age.
    const projects = path.join(bot.home, ".claude/projects"), kept = files(projects).map(name => path.join(projects, name)).toSorted((a, b) => statSync(a).birthtimeMs - statSync(b).birthtimeMs);
    note("transcripts", kept.map(file => readFileSync(file, "utf8").trim().split("\n").map(line => JSON.parse(line)))); rmSync(projects, { recursive: true });
  } });
}

const twoEngines = ["codex", "claude"];

const windows: Scenario[] = [
  { name: "workbench", engines: twoEngines, async run(bot, note) {
    const chat = await bot.chat("Board"), app = await workbenchApp(bot), asked: any[] = [], here = { deviceId: "window", windowId: "panel" };
    const register = (activeTabId?: string) => app.send({ type: "workbench.register", registration: { windowId: "panel", generation: "one", conversationId: chat, capabilities: ["whiteboard.v1", "markdown.v1", "charts.v1"],
      tabs: [{ id: "board", kind: "whiteboard", title: "Board", revision: 3 }, { id: "notes", kind: "markdown", title: "Notes", revision: 0 }], ...(activeTabId ? { activeTabId } : {}), visible: true } });
    register("board");
    await until("the window", async () => (await app.api(`/api/conversations/${chat}/workbench/targets`)).length === 1);
    serve(bot, app, "workbench.command", async ({ dispatchId, request, target, actor }) => {
      asked.push({ request, target, actor });
      if (request.payload?.wait) return;
      await app.api("/api/workbench/admit", { dispatchId });
      const saved = request.operation.endsWith(".read") || request.operation === "tabs.list" ? { status: "success", result: { text: "What it says" } } : request.payload?.conflict ? { status: "conflict", error: "revision_changed" } : { status: "applied", saved: true };
      app.send({ type: "workbench.receipt", dispatchId, receipt: { requestId: request.requestId, target, revision: 4, ...saved } });
    });
    writeFileSync(path.join(workspace(bot), "dot.png"), png);
    const ask = (operation: string, more: object = {}, requestId = operation.replace(".", "_")) => ({ tool: "app_workbench", arguments: { requestId, operation, ...more } });
    bot.script([
      { when: "Work on the board", steps: [
        { tool: "app_capability", arguments: { topic: "browser" } }, ask("tabs.list"), ask("whiteboard.read"), ask("whiteboard.patch", { expectedRevision: 3, payload: { ops: [] } }),
        ask("whiteboard.patch", { expectedRevision: 3, payload: { ops: [] } }), ask("whiteboard.patch", { expectedRevision: 3, payload: { ops: [], conflict: true } }, "second_patch"),
        ask("markdown.create", { payload: { title: "Plan", content: "# Plan" } }), ask("markdown.replace", { payload: { content: "x" } }), ask("markdown.replace", { target: { ...here, tabId: "notes" }, expectedRevision: 0, payload: { content: "x" } }, "replace_2"),
        ask("chart.open", { payload: {} }), ask("design.open", { payload: { format: "canvas" } }), ask("design.open", { payload: { format: "slides" } }, "slides"), ask("browser", { payload: { action: "open", url: "https://example.com" } }),
        ask("image.insert", { imagePath: path.join(workspace(bot), "dot.png"), payload: { x: 1, y: 2 } }), ask("image.insert", { imagePath: path.join(workspace(bot), "none.png") }, "no_image"), ask("whiteboard.read", { imagePath: "/x.png" }, "wrong_path"),
        ask("nothing.known"), { say: "The board is ready." }] },
      { when: "Chart on the board", steps: [
        { tool: "app_show_widget", arguments: { title: "Tea", summary: "Three cups", report: { version: 1, columns: ["Day", "Cups"], rows: [["Mon", 3], ["Tue", null]], chart: { kind: "bar", category: 0, values: [1] }, metrics: [{ label: "Total", column: 1, operation: "sum" }] } } },        ask("chart.open", { payload: { source: "{last.source}" } }), { say: "Here is the chart." }] },
      { when: "Wait for the board", steps: [{ say: "Asking the board." }, ask("whiteboard.read", { payload: { wait: true } }, "waiting"), { say: "Never said." }] },
      { when: "Closed", steps: [ask("whiteboard.read", {}, "closed_1"), ask("tabs.list", {}, "closed_2"), { say: "It is gone." }] },
    ]);
    const workbench = { target: { ...here, tabId: "board" }, kind: "whiteboard", revision: 3, selection: ["shape_1"] };
    await tell(bot, app, chat, "Work on the board", { workbench });
    note("tools", used(bot)); note("asked", asked.splice(0));
    await tell(bot, app, chat, "Chart on the board", { workbench });
    note("chart", await bot.messages(chat)); note("asked", asked.splice(0));
    app.send({ type: "message.send", conversationId: chat, clientMsgId: "waits", text: "Wait for the board", attachments: [], workbench });
    await until("the question to the board", () => asked.length > 0);
    await call(bot, "stop", { conversationId: chat, userId: "owner" });
    note("cancelled", (await app.next("workbench.cancel")).reason);
    await quiet(bot);
    app.send({ type: "workbench.unregister", windowId: "panel" });
    await until("no window", async () => (await app.api(`/api/conversations/${chat}/workbench/targets`)).length === 0);
    await tell(bot, app, chat, "Closed");
    note("messages", await bot.messages(chat));
  } },
  { name: "widgets", engines: twoEngines, async run(bot, note) {
    const chat = await bot.chat("Widgets"), app = await App.open(bot);
    const report = { version: 1, columns: [{ key: "day", label: "Day", type: "text" }, { key: "cups", label: "Cups", type: "number" }], rows: [{ day: "Monday", cups: 3 }, { day: "Tuesday", cups: 5 }], chart: { type: "bar", x: "day", y: ["cups"] }, metrics: [{ label: "Total", value: 8 }], source: "The kitchen", note: "Without guests" };
    const show = (values: object) => ({ tool: "app_show_widget", arguments: { title: "Tea 茶", summary: "Three cups a day", ...values } });
    const all: ScriptRule[] = [{ steps: [{ tool: "app_capability", arguments: { topic: "widgets" } }, show({ html: "<p>Three <b>cups</b></p><script>let n = 1</script>" }), show({ report }), show({}), show({ html: "<p>a</p>", report }), show({ title: " ", html: "<p>a</p>" }),
      show({ html: "é".repeat(66_000) }), show({ html: "<p>a</p>", extra: 1 }), show({ report: { ...report, rows: [{ day: "Monday", cups: "many" }] } }), show({ report: { ...report, columns: [] } }), { say: "Look at these." }] }];
    bot.script(all);
    await tell(bot, app, chat, "Show me the tea");
    note("shown", { tools: used(bot), messages: await bot.messages(chat) });
    note("off", await app.api("/api/settings/widgets", { requestId: "off_1", revision: "default", enabled: false }, "PUT"));
    note("setting", await app.api("/api/settings/widgets"));
    await tell(bot, app, chat, "Show me again");
    const fresh = await bot.chat("Without");
    await tell(bot, app, fresh, "And here");
    note("without", { tools: used(bot).slice(10), messages: await bot.messages(chat), fresh: await bot.messages(fresh) });
  } },
  { name: "send-files", engines: twoEngines, async run(bot, note) {
    const chat = await bot.chat("Files"), folder = workspace(bot), file = (name: string) => path.join(folder, name);
    mkdirSync(file("sub")); writeFileSync(file("dot.png"), png); writeFileSync(file("empty.txt"), ""); writeFileSync(path.join(bot.root, "outside.txt"), "outside\n"); symlinkSync(path.join(bot.root, "outside.txt"), file("link.txt"));
    writeFileSync(file("tone.wav"), Buffer.concat([Buffer.from("RIFF\x24\x00\x00\x00WAVEfmt ", "latin1"), Buffer.alloc(28)])); writeFileSync(file("page.html"), "<p>page</p>");
    const send = (name: string, kind = "file", more: object = {}) => ({ tool: "app_send_file", arguments: { path: path.isAbsolute(name) ? name : file(name), kind, ...more } });
    const item = (name: string, kind = "file", more: object = {}) => ({ path: file(name), kind, ...more }), batch = (artifacts: object[], more: object = {}) => ({ tool: "app_send_batch", arguments: { artifacts, ...more } });
    bot.script([
      { when: "One by one", steps: [{ write: "workspace.txt", content: "from the engine\n" }, send("dot.png", "image", { caption: "A **dot**" }), send("dot.png", "image", { caption: "A **dot**" }), send("dot.png", "file"), send("page.html", "image"), send("page.html"), send("tone.wav", "audio"),
        send("none.txt"), send("empty.txt"), send("sub"), send("link.txt"), send(path.join(bot.root, "outside.txt")), { tool: "app_send_file", arguments: { path: "relative.txt", kind: "file" } }, send("dot.png", "picture"), { tool: "app_unknown", arguments: {} }, { say: "All sent." }] },
      { when: "Together", steps: [batch([item("dot.png", "image", { caption: "First" }), item("page.html"), item("tone.wav", "audio")], { caption: "Three things" }), batch([item("dot.png", "image", { caption: "First" }), item("page.html"), item("tone.wav", "audio")], { caption: "Three things" }),
        batch([item("page.html"), item("none.txt")]), batch([item("empty.txt")]), batch([]), batch([item("dot.png", "image")]), { say: "And together." }] },
      { when: "Read the guides", steps: [...["files", "documents", "media", "browser", "schedules", "questions", "nonsense"].map(topic => ({ tool: "app_capability", arguments: { topic } })), { say: "Read." }] },
      { when: "Both ways", steps: [send("page.html", "file", { caption: "Again" }), { say: `Here it is.\n\n[send-file:${file("page.html")}]\n[send-file:${file("workspace.txt")}]` }] },
    ]);
    let replies = 0;
    for (const words of ["One by one", "Together", "Read the guides", "Both ways"]) { await bot.send(chat, words); await quiet(bot); note(words, { tools: used(bot).slice(replies), messages: await bot.messages(chat) }); replies = used(bot).length; }
  } },
  { name: "send-files-restricted", engines: twoEngines, config: { approvalMode: "normal" }, async run(bot, note) {
    const chat = await bot.chat("Files"); writeFileSync(path.join(workspace(bot), "inside.txt"), "inside\n"); writeFileSync(path.join(bot.root, "outside.txt"), "outside\n");
    bot.script([{ steps: [{ tool: "app_send_file", arguments: { path: path.join(workspace(bot), "inside.txt"), kind: "file" } }, { tool: "app_send_file", arguments: { path: path.join(bot.root, "outside.txt"), kind: "file" } },
      { tool: "app_send_batch", arguments: { artifacts: [{ path: path.join(bot.root, "outside.txt"), kind: "file" }] } }, { say: `Done.\n\n[send-file:${path.join(bot.root, "outside.txt")}]` }] }]);
    await bot.send(chat, "Send both"); await quiet(bot);
    note("done", { tools: used(bot), messages: await bot.messages(chat) });
  } },
  { name: "canvas-agent", engines: twoEngines, async run(bot, note) {
    const chat = await bot.chat("Canvas"), app = await App.open(bot), asked: any[] = [], client = { conversationId: chat, windowId: "panel", tabId: "canvas_tab", clientId: "canvas_1" };
    const use = (tool: string, input?: object, projectId?: string) => ({ tool: "app_canvas_agent", arguments: { tool, ...(input ? { arguments: input } : {}), ...(projectId ? { projectId } : {}) } });
    const steps = [use("canvas_list_tools"), use("canvas_get_state"), use("canvas_get_nodes", { ids: ["n1"] }), use("canvas_get_nodes", {}), use("canvas_apply_ops", { ops: [{ type: "add_node", nodeType: "text", title: "Tea", x: 1, y: 2 }] }), use("canvas_get_state", {}, "other_project"), use("canvas_unknown"), use("canvas_list_models"),
      { run: "canvas", output: "" }, { say: "The canvas is ready." }];
    bot.script([{ when: "Wait", steps: [{ say: "Asking." }, use("canvas_list_references"), { say: "Never said." }] }, { steps }]);
    await tell(bot, app, chat, "No canvas yet"); note("none", used(bot));
    const issued = await app.api("/api/canvas-agent/token", client), post = (command: string, body: unknown = {}) => fetch(`${bot.hub.url}/api/canvas-agent/${command}?clientId=canvas_1`, { method: "POST", headers: { Authorization: `CanvasAgent ${issued.token}`, "Content-Type": "application/json" }, body: JSON.stringify(body) });
    app.send({ type: "canvas.agent.attach", token: issued.token, clientId: "canvas_1" });
    await app.next("canvas.agent.event", 15_000, frame => frame.event === "hello");
    await post("state", { snapshot: { projectId: "project_1", title: "Tea room" } }); await post("activate");
    serve(bot, app, "canvas.agent.event", async ({ event, data }) => {
      asked.push({ event, ...data, requestId: undefined });
      if (event !== "tool_call" || data.name === "canvas_list_references") return;
      await post("result", { requestId: data.requestId, ...(data.name === "canvas_list_models" ? { error: { code: "no_models", message: "There are none" } } : { result: { nodes: [{ id: "n1", title: "Tea" }] } }) });
    });
    await tell(bot, app, chat, "Now there is one"); note("connected", { tools: used(bot).slice(steps.length - 2), asked: asked.splice(0) });
    app.send({ type: "message.send", conversationId: chat, clientMsgId: "waits", text: "Wait for the canvas", attachments: [] });
    await until("the question to the canvas", () => asked.length > 0);
    await call(bot, "stop", { conversationId: chat, userId: "owner" }); await quiet(bot); await sleep(300);
    note("stopped", asked.splice(0)); note("messages", await bot.messages(chat));
  } },
  { name: "plugin-agent", engines: twoEngines, async run(bot, note) {
    const chat = await bot.chat("Arcade"), app = await App.open(bot), asked: any[] = [];
    const tools = [{ name: "arcade.live_state", description: "What the game shows.", inputSchema: { type: "object", properties: {}, additionalProperties: false }, annotations: { readOnlyHint: true } }, { name: "arcade.apply", description: "Changes the game.", inputSchema: { type: "object", properties: { speed: { type: "number" } } } }];
    const use = (action: string, more: object = {}) => ({ tool: "app_plugin_agent", arguments: { action, ...more } });
    const steps = [use("list_sessions"), use("list_tools"), use("list_tools", { pluginId: "example.arcade", tabId: "game" }), use("call_tool", { tool: "arcade.live_state" }), use("call_tool", { tool: "arcade.apply", arguments: { speed: 2 }, pluginId: "example.arcade" }), use("call_tool"), use("call_tool", { tool: "arcade.none" }), use("list_tools", { pluginId: "example.none" }), use("dance"), { say: "The game is on." }];
    bot.script([{ when: "Wait", steps: [{ say: "Asking." }, use("call_tool", { tool: "arcade.apply", arguments: { wait: true } }), { say: "Never said." }] }, { steps }]);
    await tell(bot, app, chat, "No game yet"); note("none", used(bot));
    const issued = await app.api("/api/plugin-agent/token", { conversationId: chat, windowId: "panel", tabId: "game", pluginId: "example.arcade", pluginTitle: "Arcade", clientId: "arcade_1", tools, state: { level: 1 } });
    const post = (command: string, body: unknown = {}) => fetch(`${bot.hub.url}/api/plugin-agent/${command}?clientId=arcade_1`, { method: "POST", headers: { Authorization: `PluginAgent ${issued.token}`, "Content-Type": "application/json" }, body: JSON.stringify(body) });
    app.send({ type: "plugin.agent.attach", token: issued.token, clientId: "arcade_1" });
    await app.next("plugin.agent.event", 15_000, frame => frame.event === "hello");
    await post("activate");
    serve(bot, app, "plugin.agent.event", async ({ event, data }) => {
      asked.push({ event, ...data, requestId: undefined });
      if (event !== "tool_call" || (data.arguments ?? data.args)?.wait) return;
      await post("result", { requestId: data.requestId, result: { score: 12 } });
    });
    await tell(bot, app, chat, "Now there is one"); note("connected", { tools: used(bot).slice(steps.length - 1), asked: asked.splice(0) });
    app.send({ type: "message.send", conversationId: chat, clientMsgId: "waits", text: "Wait for the game", attachments: [] });
    await until("the question to the game", () => asked.length > 0);
    await call(bot, "stop", { conversationId: chat, userId: "owner" }); await quiet(bot); await sleep(300);
    note("stopped", asked.splice(0)); note("messages", await bot.messages(chat));
  } },
  { name: "audio", async run(bot, note) {
    const chat = await bot.chat("Audio"), wav = Buffer.concat([Buffer.from("RIFF\x24\x08\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x80\x3e\x00\x00\x00\x7d\x00\x00\x02\x00\x10\x00data\x00\x08\x00\x00", "latin1"), Buffer.alloc(2048)]);
    const voice = await bot.upload(chat, "voice-20250102-030405.wav", "audio/wav", wav), song = await bot.upload(chat, "song.mp3", "audio/mpeg", Buffer.alloc(4096, 1)), clip = await bot.upload(chat, "clip.mp4", "video/mp4", Buffer.alloc(4096, 2));
    await bot.send(chat, "", { attachments: [voice] }); note("voice", await bot.settled(chat));
    await bot.send(chat, "What does it say?", { attachments: [voice, song] }); note("both", await bot.settled(chat, 2));
    await bot.send(chat, "And the clip?", { attachments: [clip] }); note("clip", await bot.settled(chat, 3));
  } },
  { name: "spoken", env: { ASR_HTTP_RETRY_WINDOW_MS: "0" }, spawn: false, async run(bot, note) {
    // Spoken into the App: the words come from a speech service, here a stand-in.
    const heard: unknown[] = [], answers: [number, string][] = [];
    const service = createServer((req, res) => { let body = ""; req.on("data", chunk => { body += chunk; }).on("end", () => {
      const { path: file, ...more } = JSON.parse(body || "{}"); heard.push({ method: req.method, url: req.url, type: req.headers["content-type"], file: path.extname(file ?? ""), size: file && statSync(file).size, more });
      const [status, words] = answers.shift() ?? [200, "Buy two bags of tea."]; res.writeHead(status); res.end(words);
    }); });
    await new Promise<void>(resolve => service.listen(0, "127.0.0.1", resolve));
    try {
      Object.assign((bot as any).extraEnv, { ASR_HTTP_URL: `http://127.0.0.1:${(service.address() as { port: number }).port}/transcribe` }); bot.spawn(); await bot.ready();
      const chat = await bot.chat("Spoken"), wav = (seconds: number) => { const data = Buffer.alloc(seconds * 32_000, 3), head = Buffer.alloc(44); head.write("RIFF", 0); head.writeUInt32LE(36 + data.length, 4); head.write("WAVEfmt ", 8); head.writeUInt32LE(16, 16); head.writeUInt16LE(1, 20); head.writeUInt16LE(1, 22); head.writeUInt32LE(16_000, 24); head.writeUInt32LE(32_000, 28); head.writeUInt16LE(2, 32); head.writeUInt16LE(16, 34); head.write("data", 36); head.writeUInt32LE(data.length, 40); return Buffer.concat([head, data]); };
      const say = async (name: string, words: string, attachments: string[]) => { const replies = by(await bot.messages(chat), bot).length; await bot.send(chat, words, { attachments }); await until("an answer", async () => by(await bot.messages(chat), bot).length > replies, 40_000); await quiet(bot); note(name, (await bot.messages(chat)).slice(-2)); };
      const voice = (seconds: number, name = "voice.wav", mime = "audio/wav") => bot.upload(chat, name, mime, wav(seconds), { recording: true });
      await say("words", "", [await voice(1)]); await say("with a text", "Add this to the list", [await voice(2)]);
      await say("two", "", [await voice(1), await voice(3, "second.wav")]); await say("the same file again", "", [await bot.upload(chat, "voice.wav", "audio/wav", wav(1), { recording: true })]);
      await say("another kind", "", [await voice(1, "voice.webm", "audio/webm")]);
      answers.push([200, "  "]); await say("no words", "", [await voice(4)]);
      answers.push([422, "nothing"]); await say("not understood", "", [await voice(5)]);
      answers.push([503, "busy"], [503, "busy"]); await say("service busy", "Please listen", [await voice(6)]);
      await say("a song", "Listen", [await bot.upload(chat, "song.mp3", "audio/mpeg", Buffer.alloc(4096, 1))]);
      note("heard", heard.splice(0));
    } finally { service.closeAllConnections(); service.close(); }
    const chat = await bot.chat("Nobody listens"); await bot.send(chat, "", { attachments: [await bot.upload(chat, "voice.wav", "audio/wav", Buffer.from("RIFF"), { recording: true })] });
    await until("an answer", async () => by(await bot.messages(chat), bot).length > 0, 40_000); await quiet(bot); note("no service", await bot.messages(chat));
  } },
  { name: "big-files", engines: twoEngines, async run(bot, note) {
    const chat = await bot.chat("Big"), data = Buffer.alloc(20 * 1024 * 1024 + 7, "0123456789abcdef-"), folder = workspace(bot), hash = (bytes: Buffer) => createHash("sha256").update(bytes).digest("base64url");
    writeFileSync(path.join(folder, "big.bin"), data);
    bot.script([{ when: "Send it back", steps: [{ tool: "app_send_file", arguments: { path: path.join(folder, "big.bin"), kind: "file" } }, { say: "Sent." }] }]);
    await bot.send(chat, "Keep this", { attachments: [await bot.upload(chat, "big.bin", "application/octet-stream", data)] });
    note("kept", await bot.settled(chat, 1, 60_000));
    note("copies", files(bot.stateDir).filter(name => statSync(path.join(bot.stateDir, name)).size > 1_000_000).map(name => ({ name, same: hash(readFileSync(path.join(bot.stateDir, name))) === hash(data) })));
    await bot.send(chat, "Send it back"); note("sent", await bot.settled(chat, 3, 60_000)); note("tool", used(bot));
    note("stored", await rows(bot, "SELECT name,mime,size FROM attachments ORDER BY created_at, rowid"));
  } },
  { name: "attachment-gone", async run(bot, note) {
    const chat = await bot.chat("Gone"), first = await bot.upload(chat, "gone.txt", "text/plain", Buffer.from("soon gone\n")), kept = await bot.upload(chat, "kept.txt", "text/plain", Buffer.from("kept\n")), image = await bot.upload(chat, "gone.png", "image/png", png);
    const blobs = path.join(bot.root, "hub", "attachments");
    for (const name of files(blobs)) if (readFileSync(path.join(blobs, name)).toString().startsWith("soon") || readFileSync(path.join(blobs, name)).equals(png)) rmSync(path.join(blobs, name));
    await bot.send(chat, "Read both", { attachments: [first, kept] }); note("text", await bot.settled(chat));
    await bot.send(chat, "Look at it", { attachments: [image] }); note("image", await bot.settled(chat, 2));
    await bot.send(chat, "Still there?"); note("after", await bot.settled(chat, 3));
  } },
  { name: "quotes", async run(bot, note) {
    const chat = await bot.chat("Quotes"), file = await bot.upload(chat, "old.txt", "text/plain", Buffer.from("an old file\n"));
    const old = await bot.send(chat, "Remember the number seven", { attachments: [file] }), answer = (await bot.settled(chat)).at(-1)!;
    bot.child.send?.({ type: "shutdown.now" } as never); await until("an exit", () => bot.exits.length === 1); bot.exits.length = 0;
    bot.spawn(); await bot.ready();
    await bot.send(chat, "Which number?", { replyTo: old.id }); note("own", await bot.settled(chat, 2));
    await bot.send(chat, "Why?", { replyTo: answer.id }); note("answer", await bot.settled(chat, 3));
    note("asked", bot.frames.filter(frame => frame.from === "worker" && frame.body.method === "fetch").map(frame => frame.body.params));
    const other = await bot.chat("Elsewhere");
    const app = await App.open(bot);
    app.send({ type: "message.forward", clientMsgId: "forward_1", conversationId: other, sourceMessageId: old.id }); await app.next("message.ack");
    await quiet(bot); note("elsewhere", await bot.messages(other));
  } },
];

/** The Host's end of the channel between it and a worker. */
const order = (bot: LiveBot, message: unknown) => { bot.child.send!(message as never); };
async function request(bot: LiveBot, message: { type: string; requestId?: string; [key: string]: unknown }, type: string): Promise<any> {
  order(bot, message);
  return until(`${type} for ${message.requestId}`, () => bot.controls.find((entry: any) => entry.type === type && entry.requestId === message.requestId));
}
const manual = (bot: LiveBot, what: "start" | "status" | "cancel", generation: string, requestId: string) => request(bot, { type: `restart.manual.${what}`, generation, requestId }, "restart.manual.result");
/** Waits for the end of the worker and takes it off the list, so that the next one can start. */
async function ended(bot: LiveBot, timeout = 20_000): Promise<unknown> {
  await until("the end of the worker", () => bot.exits.length > 0, timeout);
  return bot.exits.splice(0);
}
async function again(bot: LiveBot): Promise<void> { bot.spawn(); await sleep(300); await bot.ready(); }
const paused = [{ when: "Long work", once: true, steps: [{ say: "Working on it." }, { hold: "go-on" }, { say: "Finished." }] }];
const lifecycle: Scenario[] = [
  { name: "control-idle", async run(bot, note) {
    const chat = await bot.chat("Control"); await sleep(1_000); // the recovery after a start counts as work
    for (const nonsense of [{ type: "nonsense" }, { type: "restart.manual.start" }, "words", 7, [], { type: "shutdown.now", extra: 1 }, { type: "drain.commit", drainId: "none" }]) order(bot, nonsense);
    note("absent", await manual(bot, "status", "one", "r1"));
    note("nothing to cancel", await manual(bot, "cancel", "one", "r2"));
    note("no drain", await request(bot, { type: "drain.status", requestId: "d0", drainId: "drain_1" }, "drain.status.result"));
    note("no drain to cancel", await request(bot, { type: "drain.cancel", requestId: "c0" }, "drain.cancelled"));
    note("drain", await request(bot, { type: "drain.whenIdle", requestId: "drain_1" }, "restart.queued"));
    note("idle", await request(bot, { type: "drain.status", requestId: "d1", drainId: "drain_1" }, "drain.status.result"));
    note("another drain", await request(bot, { type: "drain.status", requestId: "d2", drainId: "drain_2" }, "drain.status.result"));
    note("restart while draining", await manual(bot, "start", "one", "r3"));
    order(bot, { type: "drain.cancel" });
    note("cancelled", await request(bot, { type: "drain.cancel", requestId: "c1" }, "drain.cancelled"));
    await bot.send(chat, "Hello"); note("works", await bot.settled(chat));
    note("start", await manual(bot, "start", "one", "r4"));
    note("exit", await ended(bot));
    await again(bot); await bot.send(chat, "And now?"); note("after", await bot.settled(chat, 2));
    note("controls", bot.controls);
  } },
  { name: "control-busy", async run(bot, note) {
    const chat = await bot.chat("Control"), other = await bot.chat("Other"); bot.script(paused);
    await bot.send(chat, "Long work"); await said(bot, chat, "Working on it");
    note("start", await manual(bot, "start", "one", "r1")); note("again", await manual(bot, "start", "one", "r2")); note("someone else", await manual(bot, "start", "two", "r3"));
    note("cancel of someone else", await manual(bot, "cancel", "two", "r4")); note("status", await manual(bot, "status", "one", "r5"));
    await bot.send(chat, "Meanwhile"); await bot.send(other, "Elsewhere"); await sleep(700);
    note("waiting", [await bot.messages(chat), await bot.messages(other)]);
    note("put off", bot.frames.filter(frame => frame.from === "worker" && frame.body.method === "delivery.defer").map(frame => frame.body.params));
    note("cancel", await manual(bot, "cancel", "one", "r6")); note("cancelled", await manual(bot, "status", "one", "r7"));
    note("elsewhere", await bot.settled(other));
    note("start again", await manual(bot, "start", "two", "r8"));
    await sleep(300); note("still there", bot.exits.length);
    bot.release("go-on"); note("exit", await ended(bot));
    await again(bot); note("after", await bot.settled(chat, 2)); note("other", await bot.messages(other));
  } },
  { name: "control-drain", loose: true, async run(bot, note) {
    const chat = await bot.chat("Control"), other = await bot.chat("Other"); bot.script(paused);
    await bot.send(chat, "Long work"); await said(bot, chat, "Working on it");
    await bot.send(chat, "Second in the queue"); await sleep(300);
    note("drain", await request(bot, { type: "drain.whenIdle", requestId: "drain_1" }, "restart.queued"));
    note("busy", await request(bot, { type: "drain.status", requestId: "d1", drainId: "drain_1" }, "drain.status.result"));
    await bot.send(other, "Elsewhere"); await sleep(500); bot.release("go-on");
    await said(bot, chat, "Finished"); await sleep(700);
    note("drained", await request(bot, { type: "drain.status", requestId: "d2", drainId: "drain_1" }, "drain.status.result"));
    note("held back", [await bot.messages(chat), await bot.messages(other)]);
    note("cancel", await request(bot, { type: "drain.cancel", requestId: "c1" }, "drain.cancelled"));
    note("goes on", [await bot.settled(chat, 2), await bot.settled(other)]);
    await request(bot, { type: "drain.whenIdle", requestId: "drain_2" }, "restart.queued");
    order(bot, { type: "drain.commit", drainId: "drain_1" }); await sleep(400);
    note("not this one", bot.exits.length);
    await bot.send(chat, "Before the end"); await sleep(300);
    order(bot, { type: "drain.commit", drainId: "drain_2" }); note("exit", await ended(bot));
    await again(bot); note("after", await bot.settled(chat, 3));
  } },
  { name: "control-when-idle", async run(bot, note) {
    const chat = await bot.chat("Control"); bot.script(paused);
    await bot.send(chat, "Long work"); await said(bot, chat, "Working on it");
    note("queued", await request(bot, { type: "restart.whenIdle", requestId: "w1" }, "restart.queued"));
    order(bot, { type: "restart.whenIdle" });
    note("by hand too", await manual(bot, "start", "one", "r1")); note("no way back", await manual(bot, "cancel", "one", "r2"));
    note("cancel of a drain", await request(bot, { type: "drain.cancel", requestId: "c1" }, "drain.cancelled"));
    note("stop", await call(bot, "stop", { conversationId: chat, userId: "owner" }));
    note("exit", await ended(bot)); await again(bot); note("after", await bot.settled(chat));
  } },
  { name: "stop-while-busy", async run(bot, note) {
    const chat = await bot.chat("Control"); bot.script(paused);
    await bot.send(chat, "Long work"); await said(bot, chat, "Working on it");
    await bot.send(chat, "Second in the queue"); await sleep(300);
    order(bot, { type: "shutdown.now" }); note("exit", await ended(bot));
    note("left", await bot.messages(chat));
    await again(bot); await quiet(bot); note("after", await bot.messages(chat));
  } },
  { name: "parent-gone", async run(bot, note) {
    const chat = await bot.chat("Control"); bot.script(paused);
    await bot.send(chat, "Long work"); await said(bot, chat, "Working on it");
    bot.child.disconnect(); note("exit", await ended(bot));
    await again(bot); await quiet(bot); note("after", await bot.messages(chat));
  } },
  // A killed Hub also takes the reader of the log and the connection with it.
  { name: "hub-killed", async run(bot, note) {
    const chat = await bot.chat("Control"); bot.script(paused);
    await bot.send(chat, "Long work"); await said(bot, chat, "Working on it");
    bot.child.stderr!.destroy(); bot.child.stdout?.destroy(); bot.cut(); bot.child.disconnect(); note("exit", await ended(bot));
    await again(bot); await quiet(bot); note("after", await bot.messages(chat));
  } },
  { name: "signals", async run(bot, note) {
    const chat = await bot.chat("Control"); await bot.send(chat, "Hello"); await bot.settled(chat);
    for (const signal of ["SIGTERM", "SIGINT"] as const) { bot.child.kill(signal); note(signal, await ended(bot)); await again(bot); await sleep(700); }
    await bot.send(chat, "Still there?"); note("after", await bot.settled(chat, 2));
  } },
  { name: "killed-often", async run(bot, note) {
    const chat = await bot.chat("Control");
    for (let time = 1; time < 5; time++) {
      bot.script(paused.map(rule => ({ ...rule, when: `Long work ${time}` })));
      await bot.send(chat, `Long work ${time}`); await until("the work", async () => by(await bot.messages(chat), bot).some(message => message.status === "streaming" && text(message).includes("Working on it")));
      await sleep(400); bot.child.kill("SIGKILL"); note(`killed ${time}`, await ended(bot));
      await again(bot); await sleep(1_000); note(`after ${time}`, await bot.messages(chat));
    }
    await bot.send(chat, "Still there?"); await said(bot, chat, "Echo: Still there?"); await sleep(500); note("after", await bot.messages(chat));
  } },
  { name: "hub-restarts", async run(bot, note) {
    const chat = await bot.chat("Hub"); bot.script(paused);
    await bot.send(chat, "Long work"); await said(bot, chat, "Working on it");
    await bot.hub.close(); await sleep(200); bot.release("go-on"); await sleep(700);
    bot.hub = await HubServer.start({ stateDir: path.join(bot.root, "hub") });
    await bot.ready(); note("finished", await bot.settled(chat, 1, 30_000));
    await bot.send(chat, "Still there?"); note("after", await bot.settled(chat, 2)); note("exits", bot.exits.length);
  } },
  { name: "wrong-secret", secret: "not-the-secret-of-this-bot-".repeat(2), async run(bot, note) {
    await until("refusals", () => bot.frames.filter(frame => frame.body.type === "instance.hello").length > 1, 30_000);
    note("refused", bot.frames.slice(0, 2).map(frame => frame.from)); note("still trying", bot.exits.length);
    await bot.hub.store.db.run("UPDATE bots SET secret_hash=? WHERE id='alpha'", [hashSecret(readFileSync(path.join(bot.stateDir, "gateway.key"), "utf8"))]);
    await bot.ready(); const chat = await bot.chat("Secret"); await bot.send(chat, "Hello"); note("accepted", await bot.settled(chat));
  } },
  { name: "second-worker", async run(bot, note) {
    const chat = await bot.chat("Two"), first = bot.child;
    // The native worker has a code of its own for this, so that the Hub tries again instead of counting a crash.
    bot.spawn(); note("second", (await ended(bot, 60_000) as typeof bot.exits).map(exit => exit.code === NATIVE_WORKER_LOCKED ? { ...exit, code: 1 } : exit)); bot.child = first;
    await bot.send(chat, "Hello"); note("first", await bot.settled(chat));
  } },
  { name: "damaged-files", spawn: false, async run(bot, note) {
    const chat = await bot.chat("Damaged"), file = (name: string) => path.join(bot.stateDir, name);
    const config = readFileSync(file("config.json")), key = readFileSync(file("gateway.key"));
    const attempt = async (name: string) => {
      bot.spawn(); await sleep(300);
      const online = await until("an end or a connection", () => bot.exits.length ? "ended" : (bot.hub as any).bots.get("alpha")?.ready === true ? "ready" : false, 40_000);
      if (online === "ended") { note(name, bot.exits.splice(0)); return; }
      // Without a reply the message waits until the file is whole again.
      const sent = await bot.send(chat, `Hello after ${name}`), before = (await bot.messages(chat)).length;
      await until("a reply", async () => (await bot.messages(chat)).some(message => message.replyTo === sent.id), 5_000).then(() => quiet(bot), () => undefined);
      note(name, (await bot.messages(chat)).slice(before - 1));
      await bot.hub.store.db.run("DELETE FROM deliveries WHERE status='pending'");
      order(bot, { type: "shutdown.now" }); await ended(bot);
    };
    await attempt("nothing");
    for (const [name, content] of [["config.json", "{broken"], ["config.json", "[]"], ["config.json", JSON.stringify({ engine: "nonsense" })], ["config.json", JSON.stringify({ ...JSON.parse(String(config)), locale: 5, timezone: "Nowhere/None", idleTimeoutMs: "x" })]] as const) { writeFileSync(file(name), content); await attempt(`${name} ${content.slice(0, 20)}`); }
    writeFileSync(file("config.json"), config);
    for (const name of ["session.json", "chat-id-map.json", "gateway-outbox.json", "delivery-obligations.json", "cron-jobs.json", "known-chats.json", "usage.json", "restart-loop.json", "file-workflow.json"]) { writeFileSync(file(name), "{broken"); await attempt(name); rmSync(file(name), { force: true }); }
    // Whether it had already connected when it gave up on its jobs depends on the moment.
    writeFileSync(bot.output, readFileSync(bot.output, "utf8").replace(/.*gateway_connection_failed\n/gu, ""));
    for (const name of ["session.json", "gateway-outbox.json"]) { writeFileSync(file(name), JSON.stringify({ surprise: true })); await attempt(`${name} of another kind`); rmSync(file(name), { force: true }); }
    rmSync(file("gateway.key")); await attempt("no key"); writeFileSync(file("gateway.key"), "", { mode: 0o600 }); await attempt("empty key"); writeFileSync(file("gateway.key"), key, { mode: 0o600 });
    rmSync(file("config.json")); await attempt("no config"); writeFileSync(file("config.json"), config); await attempt("whole again");
  } },
  { name: "older-hub", spawn: false, async run(bot, note) {
    // Neither side offers the other anything that came after the first version.
    bot.filter = (_, body) => ["instance.hello", "instance.ready"].includes(body.type) ? { ...body, capabilities: [] } : body;
    bot.spawn(); await bot.ready(); const chat = await bot.chat("Older");
    bot.script([...paused, { when: "Tools please", steps: [{ run: "ls", output: "notes.md\n" }, { tool: "app_capability", arguments: { topic: "browser" } }, { tool: "app_canvas_agent", arguments: { tool: "canvas_list_tools" } }, { tool: "app_plugin_agent", arguments: { action: "list_sessions" } },
      { tool: "app_workbench", arguments: { requestId: "list", operation: "tabs.list" } }, { tool: "app_show_widget", arguments: { title: "Tea", summary: "Cups", html: "<p>3</p>" } }, { say: "Used them." }] }]);
    await bot.send(chat, "Hello"); note("plain", await bot.settled(chat));
    await bot.send(chat, "Tools please"); await quiet(bot); note("tools", await bot.messages(chat)); note("answers", used(bot));
    await bot.send(chat, "Long work"); await until("the work", async () => by(await bot.messages(chat), bot).some(message => message.status === "streaming" && text(message).includes("Working on it")));
    await bot.send(chat, "Second in the queue"); await sleep(300);
    note("restart", await manual(bot, "start", "one", "r1")); await bot.send(chat, "Third"); await sleep(300); note("cancel", await manual(bot, "cancel", "one", "r2"));
    bot.release("go-on"); await said(bot, chat, "Finished"); await sleep(1_500); note("queue", await bot.messages(chat));
    // Without a word about the message it put off, such a Hub sends it again only after a new connection.
    bot.cut(); await sleep(300); await bot.ready(); await quiet(bot); note("after a new connection", await bot.messages(chat));
    note("side", await call(bot, "side.status", { conversationId: chat })); note("title", await call(bot, "conversation.summarizeTitle", { conversationId: chat }));
    note("methods", [...new Set(bot.frames.filter(frame => frame.from === "worker" && frame.body.type === "instance.request").map(frame => frame.body.method))].toSorted());
  } },
  { name: "push-hub", loose: true, spawn: false, async run(bot, note) {
    // A Hub that sends every message at once instead of letting the worker fetch it: what
    // arrives during a pause is handed back (delivery.defer) and sent again afterwards.
    bot.filter = (_, body) => ["instance.hello", "instance.ready"].includes(body.type) ? { ...body, capabilities: body.capabilities.filter((name: string) => name !== PROMPT_QUEUE_PULL_CAPABILITY) } : body;
    const put = () => bot.frames.filter(frame => frame.from === "worker" && frame.body.method === "delivery.defer").map(frame => frame.body.params);
    bot.spawn(); await bot.ready(); const chat = await bot.chat("Pushed"), other = await bot.chat("Other"); bot.script(paused);
    await bot.send(chat, "Long work"); await said(bot, chat, "Working on it"); await bot.send(chat, "Second in the queue"); await sleep(300);
    note("start", await manual(bot, "start", "one", "r1"));
    await bot.send(other, "Elsewhere"); await bot.send(chat, "Third"); await sleep(700);
    note("put off", put().toSorted((a: any, b: any) => JSON.stringify(a) < JSON.stringify(b) ? -1 : 1)); note("waiting", [await bot.messages(chat), await bot.messages(other)]);
    note("cancel", await manual(bot, "cancel", "one", "r2")); await sleep(300);
    bot.release("go-on"); await quiet(bot); note("answered", [await bot.messages(chat), await bot.messages(other)]);
    note("start again", await manual(bot, "start", "two", "r3")); note("exit", await ended(bot)); await again(bot);
    await bot.send(chat, "After the restart"); await quiet(bot); note("after", await bot.messages(chat));
  } },
  { name: "cli-not-ready", engines: ["codex", "claude"], env: { TAROBOT_REQUIRE_CLI_READY: "1" }, spawn: false, async run(bot, note) {
    const program = path.join(bot.bin, bot.engine), content = readFileSync(program), chat = await bot.chat("Program");
    rmSync(program); bot.spawn(); note("missing", await ended(bot)); note("told", bot.controls.splice(0));
    writeFileSync(program, content, { mode: 0o755 }); await again(bot); note("found", bot.controls.splice(0));
    await bot.send(chat, "Hello"); note("works", await bot.settled(chat));
    // Once a message was taken, a new version of the program is the Host's concern.
    writeFileSync(program, `${content}# changed\n`); await sleep(300); await bot.send(chat, "Still there?"); note("the same process", await bot.settled(chat, 2)); note("exits", bot.exits.length);
    order(bot, { type: "shutdown.now" }); note("stopped", await ended(bot)); await again(bot); bot.controls.length = 0;
    const second = await bot.chat("Second"); writeFileSync(program, `${content}# changed again\n`); await bot.send(second, "And now?");
    note("changed before the first message", await ended(bot)); note("told", bot.controls.splice(0)); note("untouched", await bot.messages(second)); await again(bot);
    note("in the end", await bot.settled(second)); await quiet(bot); note("restart", await manual(bot, "start", "one", "r1")); note("exit", await ended(bot));
  } },
  { name: "restart-by-hub", async run(bot, note) {
    const chat = await bot.chat("Restart"); await bot.send(chat, "Hello"); await bot.settled(chat);
    for (const method of ["status", "service.status", "sessions", "restart"]) note(method, await call(bot, method));
    await sleep(1_000); note("exits", bot.exits.length);
    await bot.send(chat, "/restart"); await sleep(1_500); note("by command", { exits: bot.exits.length, messages: await bot.messages(chat) });
  } },
];

const answered = (value: any) => value?.result?.settings ?? value?.settings ?? value;
const choices: Scenario[] = [
  { name: "settings-write", async run(bot, note) {
    const chat = await bot.chat("Settings"), app = await App.open(bot), at = async (method: string, params: object = {}) => answered(await call(bot, method, params));
    const persona = await at("persona.get");
    note("persona", await call(bot, "persona.set", { revision: persona.revision, text: "Be **brief**.\n说中文。" })); note("persona again", await call(bot, "persona.set", { revision: persona.revision, text: "x" })); note("persona now", await at("persona.get"));
    await bot.send(chat, "Hello"); note("with a persona", await bot.settled(chat));
    note("no persona", await call(bot, "persona.set", { revision: (await at("persona.get")).revision, text: "" }));
    const folder = path.join(bot.root, "project"); mkdirSync(folder);
    for (const workspacePath of [folder, path.join(bot.root, "none"), "relative", ""]) note(`workspace ${path.basename(workspacePath)}`, await call(bot, "workspace.set", { revision: (await at("workspace.get")).revision, workspacePath }));
    const chrome = await at("chrome.get"); note("chrome", chrome);
    if (chrome.revision) for (const enabled of [true, true, false]) note(`chrome ${enabled}`, await call(bot, "chrome.set", { revision: (await at("chrome.get")).revision, enabled }));
    for (const tier of ["fast", "priority", "nonsense", ""]) note(`speed ${tier}`, await call(bot, "speed.set", { revision: (await at("speed.get")).revision, tier }));
    note("speed of a chat", await call(bot, "speed.set", { revision: (await at("speed.get", { conversationId: chat })).revision, tier: "fast", conversationId: chat })); note("speed now", await at("speed.get", { conversationId: chat }));
    bot.script(paused); await bot.send(chat, "Long work"); await said(bot, chat, "Working on it");
    for (const [method, value] of [["persona", { text: "Busy" }], ["workspace", { workspacePath: folder }], ["permissions", { choice: "normal" }], ["model", { model: "" }], ["effort", { effort: "" }], ["speed", { tier: "" }], ["speed", { tier: "fast", conversationId: chat }]] as const)
      note(`${method} while busy`, await call(bot, `${method}.set`, { revision: (await at(`${method}.get`, "conversationId" in value ? { conversationId: chat } : {})).revision, ...value }));
    bot.release("go-on"); note("done", await bot.settled(chat, 2));
    note("alert", await call(bot, "route.alert", { id: "alert_1", route: "lan", since: 1, text: "Not reachable" }));
    for (const query of [{ limit: 5 }, { type: "turn.completed" }, { outcome: "success", limit: 2 }, { search: "nothing like this" }, { source: "audit" }, { channel: "gateway", limit: 1 }, { channel: "nonsense" }, { before: "0".repeat(32) }]) {
      const page = await call(bot, "diagnostics", query) as any;
      note(`diagnostics ${JSON.stringify(query)}`, page.result ? { ...page.result, events: page.result.events.map((event: any) => ({ ...event, id: "" })), next: !!page.result.next } : page);
    }
    note("diagnostics in the App", Object.keys(await app.api("/api/bots/alpha/diagnostics?limit=3")));
  } },
  { name: "chat-model", async run(bot, note) {
    const chat = await bot.chat("Model"), app = await App.open(bot), base = `/api/conversations/${chat}`;
    const listed = answered(await call(bot, "model.get", { refresh: true })), choice = (listed.choices ?? []).filter((entry: any) => entry.id).at(-1)?.id ?? "fixture/other";
    await bot.send(chat, "Hello"); await bot.settled(chat);
    note("model", await app.api(`${base}/model`, { botId: "alpha", model: choice }, "PUT")); note("effort", await app.api(`${base}/effort`, { botId: "alpha", effort: "high" }, "PUT"));
    await bot.send(chat, "And with this one?"); note("with it", await bot.settled(chat, 2)); await bot.send(chat, "/status"); note("status", await bot.settled(chat, 3));
    note("back", await app.api(`${base}/model`, { botId: "alpha", model: "" }, "PUT")); await bot.send(chat, "And now?"); note("without", await bot.settled(chat, 4));
  } },
  { name: "codex-catalog", engines: ["codex"], async run(bot, note) {
    const app = await App.open(bot), chat = await bot.chat("Catalog"), view = "33333333-0000-4000-8000-000000000001", route = `/api/bots/alpha/codex-model?view=${view}`;
    note("first", await app.api(route)); note("refreshed", await app.api(`${route}&refresh=1`)); const seen = await app.api(route); note("then", seen);
    note("another view", await app.api("/api/bots/alpha/codex-model"));
    note("set", await app.api(route, { revision: seen.revision, model: "gpt-6.3", effort: "high" }, "PUT")); note("stale", await app.api(route, { revision: seen.revision, model: "" }, "PUT"));
    const now = await app.api(route); note("unknown", await app.api(route, { revision: now.revision ?? seen.revision, model: "gpt-none" }, "PUT"));
    await bot.send(chat, "Hello"); note("used", await bot.settled(chat));
    note("direct", await call(bot, "model.codexCatalog.set", { owner: "owner" }));
    // The program was replaced: what was read from the old one is no longer valid.
    await app.api(route); await sleep(300); const changed = () => bot.frames.filter(frame => frame.from === "worker" && frame.body.method === "model.codexCatalogChanged").length; note("unchanged", changed());
    app.frames.length = 0; const program = path.join(bot.bin, "codex"); writeFileSync(program, `${readFileSync(program, "utf8")}\n// newer\n`); await sleep(800);
    note("changed", changed()); note("the App hears", app.frames.filter((frame: any) => /model|settings|codex/u.test(frame.type ?? ""))); note("read again", await app.api(route));
  } },
  { name: "session-choice", engines: twoEngines, async run(bot, note) {
    const app = await App.open(bot), first = await bot.chat("First"), second = await bot.chat("Second");
    await bot.send(first, "Remember the number seven"); await bot.settled(first); await bot.send(second, "Remember the number nine"); await bot.settled(second);
    const sessions = await app.api("/api/bots/alpha/sessions"), of = (chat: string) => sessions.find((entry: any) => entry.title.includes(chat))?.id;
    const choose = async (conversationId: string, sessionId: string | null) => { app.frames.length = 0; app.send({ type: "conversation.bind", conversationId, sessionId, expectedBindingId: (await bot.hub.store.conversationForUser("owner", conversationId))?.bindingId ?? null }); await sleep(300); return app.frames.filter(frame => frame.type === "error").map(frame => frame.code); };
    note("unknown", await choose(second, "nonsense")); note("chosen", await choose(second, of(first)));
    await bot.send(second, "Which number?"); note("continued", await bot.settled(second, 2)); await bot.send(second, "Are you sure?"); await bot.settled(second, 3);
    await bot.send(second, "/detach"); note("detached", await bot.settled(second, 4)); await bot.send(second, "And now?"); note("own again", await bot.settled(second, 5));
    note("cleared", await choose(second, null)); await bot.send(second, "Still yours?"); note("after", await bot.settled(second, 6));
    // Choices that were not finished, not readable, or whose session is gone.
    const id = await choose(second, of(first)).then(() => bot.hub.store.conversationForUser("owner", second)).then(chat => chat!.bindingId);
    const receipts = path.join(bot.stateDir, "gateway-bindings"), [receipt] = files(receipts).filter(name => name.endsWith(".json"));
    for (const [name, content] of [["interrupted", JSON.stringify({ bindingId: id, state: "applying" })], ["damaged", "{broken"]] as const) { writeFileSync(path.join(receipts, receipt!), content); const replies = by(await bot.messages(second), bot).length; await bot.send(second, `After ${name}`); note(name, await bot.settled(second, replies + 1)); }
    rmSync(path.join(receipts, receipt!)); await bot.hub.store.db.run("UPDATE conversations SET session_id='gone' WHERE id=?", [second]); const replies = by(await bot.messages(second), bot).length;
    await bot.send(second, "After it is gone"); note("gone", await bot.settled(second, replies + 1));
  } },
  // Claude finishes a job after the discussion stopped waiting for it, which takes two minutes.
  { name: "group-late-reply", engines: ["claude"], async run(bot, note) {
    const [beta] = await team(bot, "beta"), chat = await bot.chat("Panel", beta!), app = await groupApp(bot), settings = await groupMode(app, chat, "sequential", 1);
    bot.script([{ steps: [{ say: "I am for tea." + stance({ stance: "abstain", summary: "No view" }) }] }]);
    beta!.script([{ when: "task-notification", steps: [{ say: "The numbers say coffee." }] }, { steps: [{ task: { id: "task_a", description: "npm run count", until: "counted" } }, { say: "Counting first." }] }]);
    await app.api(`/api/conversations/${chat}/discussion`, { requestId: "talk_1", revision: settings.revision, text: "Tea or coffee?" });
    const run = async () => (await app.api(`/api/conversations/${chat}/discussion`)).run;
    note("over", (await until("the end of the wait", async () => { const value = await run(); return ["completed", "ended", "failed", "interrupted", "paused"].includes(value.status) && value; }, 200_000)));
    beta!.release("counted"); await sleep(3_000); note("run", await run()); note("messages", ordered(await bot.messages(chat)));
  } },
];

const engineSessions = (bot: LiveBot) => bot.engineLog(bot.engine).filter(entry => entry.spawn).length;

export const hubScenarios: Scenario[] = [...groups, ...together, ...flows, ...aside, ...windows, ...lifecycle, ...choices];
