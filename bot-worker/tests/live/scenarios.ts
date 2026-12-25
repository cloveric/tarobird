import { existsSync, lstatSync, readFileSync, readdirSync, readlinkSync } from "node:fs";
import path from "node:path";
import type { HubServerOptions } from "../../../src/hub/server.js";
import { LiveBot, flat, sleep, until, type Message } from "./live.js";

export interface Scenario { name: string; engines?: string[]; /** Engines that cannot do it. */ without?: string[]; config?: Record<string, unknown>; env?: NodeJS.ProcessEnv; locale?: string; secret?: string; spawn?: boolean; hub?: Partial<HubServerOptions>; /** Several things happen at once, so the order of what a worker says and writes has no meaning. */ loose?: boolean; run(bot: LiveBot, note: (name: string, value: unknown) => void): Promise<void> }

const text = (message: Message | undefined) => JSON.stringify(message?.blocks ?? null);
const has = (bot: LiveBot, chat: string, words: string) => until(`text ${words}`, async () => (await bot.messages(chat)).find(message => message.authorType === "bot" && text(message).includes(words)));
const label = (words: string) => (element: { text?: string; name?: string; type: string }) => element.type === "button" && (element.text ?? "").includes(words);
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64");
/** Calls that fail are results too. */
export const call = async (bot: LiveBot, method: string, params: unknown = {}) => { try { return { result: await bot.call(method, params) }; } catch (error) { return { error: String((error as Error).message ?? error) }; } };

export function files(folder: string, at = ""): string[] {
  if (!existsSync(folder)) return [];
  return readdirSync(path.join(folder, at)).sort().flatMap(name => {
    const file = path.join(at, name);
    return lstatSync(path.join(folder, file)).isDirectory() ? files(folder, file) : [file.replaceAll("\\", "/")];
  });
}

const commands = ["/help", "/status", "/model", "/model gpt-6.3", "/effort", "/effort high", "/effort nonsense", "/new", "/reset", "/sessions", "/resume", "/context", "/usage", "/cost", "/account", "/quota", "/locale zh", "/status", "/locale en", "/mode", "/queue", "/stop", "/btw what is this", "/goal", "/goal status", "/cron list", "/cron add 0 9 * * * | Say hello", "/cron list", "/board list", "/board add Try it | It works", "/board list", "/memory", "/persona", "/workspace", "/tools", "/skills", "/fast", "/speed", "/compact", "/doctor", "/engine", "/verbosity 1", "/verbosity", "/whoami", "/unknown-command", "/tasks", "/bus", "/ask beta hello", "/team", "/export", "/retry", "/undo", "/diff", "/permissions", "/approve", "/timezone Europe/London", "/chrome", "/search", "/restart-nothing"];

export const scenarios: Scenario[] = [
  { name: "plain", async run(bot, note) {
    const chat = await bot.chat("Plain");
    await bot.send(chat, "Hello there");
    note("first", await bot.settled(chat));
    await bot.send(chat, "And again, with 中文 and **marks**");
    note("second", await bot.settled(chat, 2));
  } },
  { name: "tools", async run(bot, note) {
    const chat = await bot.chat("Tools");
    await bot.send(chat, "Do the work [[tools]]");
    note("done", await bot.settled(chat));
    // What the card showed of the first command: all of its output, while it was still at work and then.
    const shown = new Set<string>(), collect = (value: unknown): void => { if (typeof value === "string") { if (value.includes("total 0") && value.includes("notes.md")) shown.add(value); } else if (value && typeof value === "object") Object.values(value).forEach(collect); };
    for (const { from, body } of bot.frames) if (from === "worker" && body.method === "publish") collect(body.params);
    note("output", [...shown]);
  } },
  { name: "approve", config: { approvalMode: "normal" }, async run(bot, note) {
    const chat = await bot.chat("Approve");
    await bot.send(chat, "Clean up [[approve]]");
    const card = await until("an approval", async () => (await bot.messages(chat)).find(message => message.authorType === "bot" && message.blocks.some(block => block.type === "card" && flat(block.elements).some(element => element.type === "button" && element.actionId))));
    note("card", card);
    await bot.press(chat, element => element.type === "button" && /allow/iu.test(element.text ?? ""));
    await has(bot, chat, "Build folder");
    note("allowed", await bot.settled(chat));
    await bot.send(chat, "Clean up again [[approve]]");
    await until("a second approval", async () => (await bot.messages(chat)).filter(message => text(message).includes("rm -rf build") && text(message).includes("allow_once")).length > 0);
    await sleep(300);
    note("second", (await bot.messages(chat)).filter(message => message.authorType === "bot").slice(-2));
    await bot.press(chat, element => element.type === "button" && /deny|reject|decline/iu.test(element.text ?? "")).catch(error => note("no second card", String(error)));
    note("denied", await bot.settled(chat, 2));
  } },
  { name: "approve-by-text", without: ["antigravity"], config: { approvalMode: "normal" }, async run(bot, note) {
    const chat = await bot.chat("Text approval");
    await bot.send(chat, "Clean up [[approve]]");
    await has(bot, chat, "rm -rf build");
    await sleep(200);
    await bot.send(chat, "/approve");
    await has(bot, chat, "Build folder");
    note("done", await bot.settled(chat));
  } },
  { name: "ask", without: ["antigravity"], async run(bot, note) {
    const chat = await bot.chat("Ask");
    await bot.send(chat, "Ask me [[ask]]");
    await has(bot, chat, "Which colour?");
    // The question and the run's own card are updated one after the other.
    await has(bot, chat, '"phase":"waiting_answer"').catch(() => undefined);
    await sleep(200);
    note("card", (await bot.messages(chat)).filter(message => message.authorType === "bot"));
    await bot.press(chat, element => element.type === "button" && /askq_submit|submit/iu.test(element.name ?? element.text ?? ""), { q0: "1", q0_other: "" });
    await has(bot, chat, "You chose");
    note("done", await bot.settled(chat));
  } },
  { name: "ask-by-text", without: ["antigravity"], async run(bot, note) {
    const chat = await bot.chat("Ask by text");
    await bot.send(chat, "Ask me [[ask]]");
    await has(bot, chat, "Which colour?");
    await sleep(200);
    const question = (await bot.messages(chat)).find(message => message.authorType === "bot" && text(message).includes("askq_submit"))!;
    await bot.send(chat, "Green please", { replyTo: question.id });
    await has(bot, chat, "You chose");
    note("done", await bot.settled(chat));
  } },
  { name: "stop", async run(bot, note) {
    const chat = await bot.chat("Stop");
    await bot.send(chat, "Take your time [[slow]]");
    await has(bot, chat, "Working on it");
    note("stopped", await call(bot, "stop", { conversationId: chat, userId: "owner" }));
    note("done", await bot.settled(chat));
    note("again", await call(bot, "stop", { conversationId: chat, userId: "owner" }));
    await bot.send(chat, "Still there?");
    note("after", await bot.settled(chat, 2));
  } },
  { name: "queue-and-steer", async run(bot, note) {
    const chat = await bot.chat("Queue");
    const first = await bot.send(chat, "Take your time [[slow]]");
    await has(bot, chat, "Working on it");
    note("status", await call(bot, "steer.status", { conversationId: chat }));
    await bot.send(chat, "Second in the queue");
    await bot.send(chat, "Third in the queue");
    await sleep(300);
    note("queued", await bot.messages(chat));
    note("steer", await call(bot, "steer", { conversationId: chat, requestId: "steer_1", targetId: first.id, text: "Hurry up" }));
    note("done", await bot.settled(chat, 3));
  } },
  { name: "failures", async run(bot, note) {
    const chat = await bot.chat("Failures");
    await bot.send(chat, "Please [[fail]]");
    note("failed", await bot.settled(chat));
    await bot.send(chat, "Please [[crash]]");
    note("crashed", await bot.settled(chat, 2));
    await bot.send(chat, "Are you back?");
    note("back", await bot.settled(chat, 3));
  } },
  { name: "long", async run(bot, note) {
    const chat = await bot.chat("Long");
    await bot.send(chat, "A long one [[long]]");
    note("done", await bot.settled(chat));
  } },
  { name: "attachments", async run(bot, note) {
    const chat = await bot.chat("Attachments");
    const image = await bot.upload(chat, "dot.png", "image/png", png), notes = await bot.upload(chat, "备注 notes.txt", "text/plain", Buffer.from("alpha\nbeta\n"));
    await bot.send(chat, "Look at these", { attachments: [image, notes] });
    note("done", await bot.settled(chat));
    const quoted = (await bot.messages(chat)).at(-1)!;
    await bot.send(chat, "What did you mean?", { replyTo: quoted.id });
    note("quoted", await bot.settled(chat, 2));
  } },
  { name: "deliveries", async run(bot, note) {
    const chat = await bot.chat("Deliveries");
    await bot.send(chat, "Send the report [[file]]"); note("file", await bot.settled(chat));
    await bot.send(chat, "Send a dot [[image]]"); await sleep(600); note("image", await bot.settled(chat, 2));
    await bot.send(chat, "Offer a choice [[choice]]"); await sleep(600); note("choice", await bot.settled(chat, 3));
    await bot.press(chat, label("Second")).catch(error => note("press", String(error)));
    await sleep(800); note("chosen", await bot.settled(chat, 4));
    await bot.send(chat, "Use a tool [[tool-call]]"); await sleep(600); note("tool", await bot.settled(chat, 5));
  } },
  ...Array.from({ length: Math.ceil(commands.length / 12) }, (_, part): Scenario => ({ name: `commands-${part + 1}`, async run(bot, note) {
    const chat = await bot.chat("Commands");
    let replies = 0;
    await bot.send(chat, "Hello"); replies = (await bot.settled(chat)).filter(message => message.authorType === "bot").length;
    for (const command of commands.slice(part * 12, part * 12 + 12)) {
      await bot.send(chat, command);
      await bot.settled(chat, replies + 1, 6_000).catch(() => undefined);
      const messages = (await bot.messages(chat)).filter(message => message.authorType === "bot");
      note(command, messages.slice(replies)); replies = messages.length;
    }
  } })),
  { name: "settings", async run(bot, note) {
    for (const method of ["model.get", "effort.get", "speed.get", "permissions.get", "persona.get", "workspace.get", "chrome.get", "schedules.list", "capabilities", "files.root", "deepseekSource.get", "model.codexCatalog.get", "context.usage", "quota.get", "tasks.list", "dashboard", "diagnostics"]) note(method, await call(bot, method));
    note("commands", await call(bot, "commands", { query: "" }));
    note("commands mo", await call(bot, "commands", { query: "mo" }));
    const chat = await bot.chat("Settings");
    await bot.send(chat, "Hello"); await bot.settled(chat);
    note("context", await call(bot, "context.usage", { conversationId: chat }));
    note("tasks", await call(bot, "tasks.list", { conversationId: chat }));
    const permissions = await call(bot, "permissions.get") as any;
    note("permissions.set", await call(bot, "permissions.set", { revision: permissions.result?.revision, mode: "normal" }));
    note("permissions.set wrong", await call(bot, "permissions.set", { revision: "nonsense", mode: "bypass" }));
    const persona = await call(bot, "persona.get") as any;
    note("persona.set", await call(bot, "persona.set", { ...persona.result, revision: persona.result?.revision, content: "Be brief.\n" }));
    note("unknown", await call(bot, "no.such.method"));
    note("schedule", await call(bot, "schedules.mutate", { action: "create", conversationId: chat }));
  } },
  { name: "reconnect", async run(bot, note) {
    const chat = await bot.chat("Reconnect");
    await bot.send(chat, "Take your time [[slow]]");
    await has(bot, chat, "Working on it");
    bot.cut();
    await sleep(100);
    await bot.send(chat, "Sent while the line was cut");
    await bot.ready();
    await until("a new connection", () => bot.frames.filter(frame => frame.body.type === "instance.hello").length >= 2);
    await sleep(500);
    note("stop", await call(bot, "stop", { conversationId: chat, userId: "owner" }));
    note("done", await bot.settled(chat, 2, 30_000));
  } },
  { name: "restart", async run(bot, note) {
    const chat = await bot.chat("Restart");
    await bot.send(chat, "Remember this"); await bot.settled(chat);
    bot.child.send!({ type: "shutdown.now" } as never);
    await until("exit", () => bot.exits.length === 1);
    note("exit", bot.exits.splice(0));
    await bot.send(chat, "Sent while it was off");
    bot.spawn(); await sleep(300); await bot.ready();
    note("after", await bot.settled(chat, 2, 30_000));
    await bot.send(chat, "Take your time [[slow]]");
    await until("working", async () => (await bot.messages(chat)).filter(message => text(message).includes("Working on it")).length > 0);
    bot.child.kill("SIGKILL");
    await until("killed", () => bot.exits.length === 1); bot.exits.splice(0);
    bot.spawn(); await sleep(300); await bot.ready();
    await sleep(1500);
    note("recovered", await bot.messages(chat));
  } },
];

export function engineFiles(bot: LiveBot, folder = bot.stateDir): Record<string, unknown> {
  const kept: Record<string, unknown> = {};
  for (const file of files(folder)) {
    // A program killed in the middle of a write leaves one, now and then.
    if (file.endsWith(".tmp")) continue;
    const about = lstatSync(path.join(folder, file), { throwIfNoEntry: false });
    if (!about?.isFile()) { kept[file] = about?.isSymbolicLink() ? `-> ${readlinkSync(path.join(folder, file))}` : "(not a file)"; continue; }
    if (/(?:\.key|\.lock|\.log|\.db(?:-\w+)?|\.pid)$|^logs\//u.test(file)) { kept[file] = "(present)"; continue; }
    const data = readFileSync(path.join(folder, file));
    if (/^workspace\/(?:report\.txt|dot\.png)$/u.test(file)) { kept[file] = `(${data.length} bytes)`; continue; }
    if (data.length > 2_000_000 || data.includes(0)) { kept[file] = `(${data.length} bytes)`; continue; }
    const text = data.toString("utf8");
    try { kept[file] = file.endsWith(".jsonl") ? text.trim().split("\n").map(line => JSON.parse(line)) : file.endsWith(".json") ? JSON.parse(text) : text; } catch { kept[file] = text; }
  }
  return kept;
}
