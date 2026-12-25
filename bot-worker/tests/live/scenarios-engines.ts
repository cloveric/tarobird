/** What the engines have settings, sessions and commands of their own for. */
import { readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { programOf } from "./engines.js";
import { flat, sleep, until, type LiveBot, type Message } from "./live.js";
import { call, type Scenario } from "./scenarios.js";

type Settings = Record<string, any>;
/** What the Bot wrote and did not take back, as `settled` counts it. */
const written = async (bot: LiveBot, chat: string) => (await bot.messages(chat)).filter(message => message.authorType === "bot" && message.status !== "deleted");
const replies = async (bot: LiveBot, chat: string) => (await written(bot, chat)).length;
const text = (message: Message) => JSON.stringify(message.blocks);
/** Sends one message and returns what the Bot answered to it. */
async function turn(bot: LiveBot, chat: string, words: string, timeout = 10_000): Promise<unknown> {
  const before = await replies(bot, chat);
  await bot.send(chat, words);
  await bot.settled(chat, before + 1, timeout).catch(() => undefined);
  return (await written(bot, chat)).slice(before);
}
const settings = async (bot: LiveBot, method: string, params: unknown = {}): Promise<Settings> => ((await call(bot, method, params)) as Settings).result?.settings ?? {};
const restart = async (bot: LiveBot) => {
  bot.child.send!({ type: "shutdown.now" } as never);
  await until("exit", () => bot.exits.length === 1);
  bot.exits.splice(0);
  bot.spawn(); await sleep(300); await bot.ready();
};

export const engineScenarios: Scenario[] = [
  // Every choice the App offers, as it applies to a talk that goes on, to a new one and after a restart.
  { name: "own-model", async run(bot, note) {
    const chat = await bot.chat("Model"), other = await bot.chat("Another");
    await turn(bot, chat, "Hello");
    const first = await settings(bot, "model.get", { refresh: true });
    note("model.get", first);
    const choice = (first.choices ?? []).filter((entry: Settings) => entry.id).at(-1);
    note("model.set", await call(bot, "model.set", { revision: first.revision, model: choice?.id ?? "fixture/other" }));
    note("model.set again", await call(bot, "model.set", { revision: first.revision, model: "" }));
    note("with the model", await turn(bot, chat, "What now?"));
    for (const effort of ["high", "low", "", "max"]) {
      // Longer than an answer about the engine's models is kept, so that both workers ask again.
      await sleep(1100);
      const at = await settings(bot, "effort.get");
      note(`effort ${effort}`, await call(bot, "effort.set", { revision: at.revision, effort }));
      note(`with effort ${effort}`, await turn(bot, chat, `Then with ${effort || "none"}`));
    }
    await sleep(1100);
    note("a new talk", await turn(bot, other, "Hello from here"));
    const speed = await settings(bot, "speed.get", { conversationId: chat });
    note("speed.get", speed);
    note("speed.set", await call(bot, "speed.set", { revision: speed.revision, tier: "fast", conversationId: chat }));
    for (const method of ["context.usage", "tasks.list"]) note(method, await call(bot, method, { conversationId: chat }));
    await restart(bot);
    note("after a restart", await turn(bot, chat, "Still the same?"));
    note("status", await turn(bot, chat, "/status"));
  } },
  { name: "own-permissions", async run(bot, note) {
    const chat = await bot.chat("Permissions");
    const { choices = [] } = await settings(bot, "permissions.get");
    note("choices", choices);
    for (const { id } of choices as Array<{ id: string }>) {
      const { revision } = await settings(bot, "permissions.get");
      note(id, await call(bot, "permissions.set", { revision, choice: id }));
      const before = await replies(bot, chat);
      await bot.send(chat, `Clean up as ${id} [[approve]]`);
      const button = (words: RegExp) => (element: Settings) => element.type === "button" && words.test(element.text ?? "");
      const asked = await until("an answer or a question", async () => {
        const messages = (await written(bot, chat)).slice(before);
        if (messages.some(message => message.blocks.some(block => block.type === "card" && flat(block.elements).some(element => element.actionId && button(/allow|approve/iu)(element))))) return "asked";
        return messages.some(message => /Build folder|Left the build/u.test(text(message))) ? "answered" : undefined;
      }, 8_000).catch(() => "neither");
      await sleep(300);
      note(`${id} ${asked}`, asked === "asked" ? (await written(bot, chat)).slice(before) : null);
      if (asked === "asked") await bot.press(chat, button(/deny|reject|decline/iu)).catch(error => note("no button", String(error)));
      await bot.settled(chat, before + 1).catch(error => note(`${id} unsettled`, String(error)));
      note(`${id} done`, (await written(bot, chat)).slice(before));
    }
  } },
  { name: "own-sessions", async run(bot, note) {
    const chat = await bot.chat("Sessions");
    await turn(bot, chat, "Remember this");
    // A session is listed by the second in which it was last used.
    await sleep(1100);
    for (const command of ["/new", "Another one", "/resume", "/resume 1", "What was it?", "/status", "/detach", "And now?", "/detach", "/resume nonsense", "/resume session 22222222-0000-4000-8000-000000000001", "Who are you?", "/resume session 33333333-0000-4000-8000-000000000001", "/compact", "/context", "/reset", "From the start"]) note(command, await turn(bot, chat, command));
  } },
  // Engines that are given the App's tools without an MCP server.
  { name: "own-app-tools", engines: ["pi", "omp", "deepseek"], async run(bot, note) {
    const chat = await bot.chat("App tools");
    note("used", await turn(bot, chat, "Send me the report [[app-tool]]"));
    note("again", await turn(bot, chat, "And once more [[app-tool]]"));
  } },
  { name: "own-workspace", async run(bot, note) {
    const chat = await bot.chat("Folder");
    await turn(bot, chat, "Hello");
    const at = await settings(bot, "workspace.get");
    note("workspace.set", await call(bot, "workspace.set", { revision: at.revision, workspacePath: path.join(bot.root, "home") }));
    note("there", await turn(bot, chat, "Where are you? [[file]]"));
    note("a new talk", await turn(bot, await bot.chat("Another"), "And here? [[tools]]"));
  } },
  { name: "own-tasks", async run(bot, note) {
    const chat = await bot.chat("Tasks");
    await bot.send(chat, "Take your time [[slow]]");
    await until("the work", async () => (await bot.messages(chat)).find(message => message.authorType === "bot" && text(message).includes("Working on it")));
    note("while it works", await call(bot, "tasks.list", { conversationId: chat }));
    note("context", await call(bot, "context.usage", { conversationId: chat }));
    note("busy", await settings(bot, "model.get"));
    for (const taskId of ["swarm", "no-such-task"]) {
      note(`detail ${taskId}`, await call(bot, "tasks.detail", { conversationId: chat, taskId }));
      note(`stop ${taskId}`, await call(bot, "tasks.stop", { conversationId: chat, userId: "owner", taskId, requestId: `stop_${taskId}` }));
    }
    note("recover", await call(bot, "tasks.recover", { conversationId: chat, userId: "owner", token: "no-such-token", requestId: "recover_1" }));
    note("stop", await call(bot, "stop", { conversationId: chat, userId: "owner" }));
    note("done", await bot.settled(chat));
    note("quota", await call(bot, "quota.get", { scopeId: bot.id, refresh: false }));
  }, without: ["codex", "claude"] },
  { name: "own-commands", engines: ["pi", "omp", "opencode", "deepseek", "kimi", "antigravity", "antigravity-acp"], async run(bot, note) {
    const chat = await bot.chat("Commands");
    await turn(bot, chat, "Hello");
    for (const command of ["/model fixture/two", "Hello again", "/model off", "/effort low", "And now", "/effort off", "/name A new name", "/session", "/export", "/copy", "/tree", "/fork", "/clone", "/import", "/settings", "/thinking high", "/goal Finish the work", "/goal pause", "/goal resume", "/goal clear", "/goal", "/plan", "/approve", "/yolo", "/yolo off", "/timeout off", "/engine codex"]) {
      const before = await replies(bot, chat), open = async () => (await bot.messages(chat)).slice(-3).some(message => message.authorType === "bot" && message.blocks.some(block => block.type === "card" && flat(block.elements).some(element => element.actionId === "askq_submit" && !element.disabled)));
      await bot.send(chat, command);
      // Some commands ask something first, and nothing else of the talk goes on until they are answered.
      const asked = await until("an answer or a question", async () => await open() ? "asked" : await bot.settled(chat, before + 1, 200).then(() => "answered", () => undefined), 8_000).catch(() => "neither");
      for (let question = 1; question < 5 && await open(); question++) {
        await sleep(300);
        note(`${command} asks ${question}`, (await written(bot, chat)).slice(before));
        await bot.press(chat, element => element.actionId === "askq_submit", { q0: "0" });
        await until("the end of the question", async () => !await open(), 5_000).catch(() => undefined);
        await until("the next question or the end", async () => await open() || await bot.settled(chat, before + 1, 200).then(() => true, () => false), 5_000).catch(() => undefined);
      }
      note(`${command} ${asked}`, (await written(bot, chat)).slice(before));
    }
  } },
  // The program is not there: at the first message, not at the start.
  { name: "no-program", async run(bot, note) {
    const chat = await bot.chat("Nobody");
    for (const suffix of ["", ".mjs"]) rmSync(path.join(bot.bin, programOf(bot.engine) + suffix));
    note("settings", await settings(bot, "model.get", { refresh: true }));
    note("message", await turn(bot, chat, "Is anybody there?"));
    note("command", await turn(bot, chat, "/compact"));
    note("status", await turn(bot, chat, "/status"));
  } },
  // A Bot of the App from before `agy acp` moves to it by itself at a start.
  { name: "own-migration", engines: ["antigravity"], async run(bot, note) {
    const chat = await bot.chat("Migration"), config = path.join(bot.stateDir, "config.json"), saved = JSON.parse(readFileSync(config, "utf8"));
    await turn(bot, chat, "Hello");
    for (const [name, role, more] of [["a dispatcher", "dispatcher", {}], ["asking", undefined, {}], ["not asking", undefined, { approvalMode: "full-auto" }], ["a wrong mode", undefined, { approvalMode: "nonsense" }]] as const) {
      writeFileSync(path.join(bot.stateDir, "managed-bot-spec.json"), JSON.stringify({ requestId: "create_1", name: "Fixture", engine: "antigravity", model: "", effort: "", workspace: "", ...(role ? { role } : {}) }));
      writeFileSync(config, JSON.stringify({ ...saved, ...more }));
      await restart(bot);
      note(name, await turn(bot, chat, `Still there, ${name}?`));
      note(`${name}, approval`, await turn(bot, chat, "Clean up [[approve]]", 4000));
      note(`${name}, config`, JSON.parse(readFileSync(config, "utf8")));
      // Whoever was asked gets an answer, so that no request is open at the next start.
      if (name === "asking" || name === "not asking") await bot.press(chat, element => element.type === "button" && /allow|approve/iu.test(element.text ?? "")).catch(error => note("no button", String(error)));
      note(`${name}, done`, await bot.settled(chat, 1));
    }
  } },
  { name: "own-session-controls", engines: ["pi"], async run(bot, note) {
    const chat = await bot.chat("Controls"), who = { conversationId: chat, userId: "owner", botId: bot.id };
    note("before", await call(bot, "pi.session.get", who));
    await turn(bot, chat, "Hello");
    const read = await call(bot, "pi.session.get", who) as Settings;
    note("after", read);
    const expectedSession = read.result?.session?.id ?? "none"; let n = 0;
    for (const [action, value] of [["model", "fixture/two"], ["thinking", "low"], ["thinking", "nonsense"], ["model", "fixture/none"], ["model", "none/two"], ["model", null], ["thinking", null]] as const) {
      note(`${action} ${value}`, await call(bot, "pi.session.set", { ...who, requestId: `change_${++n}`, expectedSession, action, value }));
      note(`after ${action} ${value}`, await call(bot, "pi.session.get", who));
    }
    note("another session", await call(bot, "pi.session.set", { ...who, requestId: "change_x", expectedSession: "nonsense", action: "model", value: "fixture/two" }));
    note("a turn", await turn(bot, chat, "And now?"));
  } },
  { name: "own-source", engines: ["deepseek"], async run(bot, note) {
    const chat = await bot.chat("Source");
    await turn(bot, chat, "Hello");
    const read = await settings(bot, "deepseekSource.get");
    note("source", read);
    note("desktop", await call(bot, "deepseekSource.set", { revision: read.revision, source: "desktop" }));
    note("a turn", await turn(bot, chat, "And now?"));
    note("prepare", await call(bot, "model.deepseek.prepare", {}));
  } },
];
