/** Sends the given messages one after another to one worker and prints what comes back. */
import { readFileSync } from "node:fs";
import { LiveBot, sleep } from "./live.js";
const [kind, engine, ...texts] = process.argv.slice(2);
const bot = await LiveBot.start(kind as "native" | "node", { engine, binary: process.env.WORKER!, config: JSON.parse(process.env.CONFIG ?? "{}"), env: JSON.parse(process.env.EXTRA ?? "{}") });
try {
  await bot.ready();
  const chat = await bot.chat("Try"); let replies = 0;
  for (const text of texts) {
    const started = Date.now();
    await bot.send(chat, text);
    const messages = await bot.settled(chat, replies + 1, Number(process.env.WAIT ?? 8000)).catch(async error => { console.log("!!", String(error)); return bot.messages(chat); });
    const own = messages.filter(message => message.authorType === "bot");
    console.log(`--- ${text} (${Date.now() - started} ms)`); for (const message of own.slice(replies)) console.log(process.env.FULL ? JSON.stringify(message, null, 1) : JSON.stringify(message.blocks.map(block => (block as any).elements?.map((element: any) => element.text) ?? block)).slice(0, 900));
    replies = own.length;
  }
  await sleep(200);
  if (process.env.ENGINE) for (const entry of bot.engineLog(engine!)) console.log(JSON.stringify(entry).slice(0, Number(process.env.ENGINE)));
} catch (error) { console.log(String(error)); }
finally { if (process.env.LOG) console.log([...new Set(readFileSync(bot.output, "utf8").split("\n"))].slice(-30).join("\n")); await bot.stop(); }
process.exit(0);
