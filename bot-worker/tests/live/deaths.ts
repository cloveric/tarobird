/** What is left behind when a worker or its Hub dies in the middle of a turn,
 * and whether the next worker finishes the work.
 *   WORKER=<binary> [KIND=native|node] tsx bot-worker/tests/live/deaths.ts [engine] */
import { execFileSync } from "node:child_process";
import { LiveBot, sleep, until } from "./live.js";
const engine = process.argv[2] ?? "codex", kinds = (process.env.KIND ? [process.env.KIND] : ["node", "native"]) as Array<"node" | "native">;
const processes = () => execFileSync("ps", ["-axo", "pid=,ppid=,command="], { encoding: "utf8" }).split("\n").map(line => /^\s*(\d+)\s+(\d+)\s+(.*)$/u.exec(line)).filter(match => match !== null).map(([, pid, parent, command]) => ({ pid: Number(pid), parent: Number(parent), command: command! }));
const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const words = (messages: unknown) => JSON.stringify(messages);
async function during(kind: "node" | "native", name: string, act: (bot: LiveBot) => void): Promise<void> {
  const bot = await LiveBot.start(kind, { engine, binary: process.env.WORKER ?? "" });
  try {
    await bot.ready();
    const chat = await bot.chat("Deaths");
    await bot.send(chat, "Take your time [[slow]]");
    await until("the turn", async () => words(await bot.messages(chat)).includes("Working on it"));
    const engines = processes().filter(entry => entry.command.includes(bot.root) && entry.pid !== bot.child.pid && !entry.command.includes("gateway run")).map(entry => entry.pid);
    const started = Date.now(); act(bot);
    await until("the exit", () => bot.exits.length > 0, 20_000).catch(() => undefined);
    const took = Date.now() - started;
    await sleep(2500);
    const left = engines.filter(alive);
    let after = "";
    if (bot.exits.length) {
      const exit = JSON.stringify(bot.exits); bot.exits.length = 0;
      bot.spawn(); await bot.ready();
      const answers = await bot.settled(chat, 1, 30_000).then(messages => messages.filter(message => message.authorType === "bot").map(message => message.status), error => String(error));
      await bot.send(chat, "Are you back?");
      const next = await until("the next answer", async () => words(await bot.messages(chat)).includes("Are you back?") && (await bot.messages(chat)).filter(message => message.authorType === "bot" && message.status !== "streaming").length >= 2, 30_000).then(() => "answers again", () => "NO ANSWER");
      after = `exit ${exit} after ${took} ms · first turn ${JSON.stringify(answers)} · ${next}`;
    } else after = "STILL RUNNING";
    console.log(`${kind.padEnd(6)} ${name}: ${after} · engine processes left ${left.length} of ${engines.length}`);
    for (const pid of left) try { process.kill(pid, "SIGKILL"); } catch { /* gone */ }
  } catch (error) { console.log(`${kind} ${name}: FAILED ${String(error).slice(0, 300)}`); }
  finally { await bot.stop(); }
}
await Promise.all(kinds.flatMap(kind => [
  during(kind, "killed", bot => { bot.child.kill("SIGKILL"); }),
  during(kind, "terminated", bot => { bot.child.kill("SIGTERM"); }),
  during(kind, "its Hub is gone", bot => { bot.child.stderr!.destroy(); bot.cut(); bot.child.disconnect(); }),
  during(kind, "told to stop", bot => { bot.child.send({ type: "shutdown.now" } as never); }),
]));
process.exit(0);
