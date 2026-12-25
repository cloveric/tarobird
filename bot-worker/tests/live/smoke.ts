import { LiveBot } from "./live.js";
const kind = process.argv[2] as "native" | "node", engine = process.argv[3] ?? "codex";
const bot = await LiveBot.start(kind, { engine, binary: process.env.WORKER! });
try {
  const started = Date.now(); await bot.ready(); console.log(kind, "ready", Date.now() - started, "ms");
  const chat = await bot.chat("First");
  await bot.send(chat, process.argv[4] ?? "Hello there");
  const messages = await bot.settled(chat);
  console.log(JSON.stringify(messages.at(-1), null, 1).slice(0, 5000));
} catch (error) { console.log(String(error)); console.log((await import("node:fs")).readFileSync(bot.output, "utf8").slice(-3000)); console.log(JSON.stringify(bot.frames.slice(-12)).slice(0, 4000)); }
finally { await bot.stop(); }
process.exit(0);
