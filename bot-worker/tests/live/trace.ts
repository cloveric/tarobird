/** When each thing of one turn happened, in ms after the message was sent. */
import { LiveBot, sleep } from "./live.js";
const [kind, engine, text] = process.argv.slice(2);
const bot = await LiveBot.start(kind as "native" | "node", { engine, binary: process.env.WORKER!, env: JSON.parse(process.env.EXTRA ?? "{}") });
await bot.ready(); await sleep(1000);
const chat = await bot.chat("Trace");
for (let round = 1; round <= 3; round++) {
  const from = bot.frames.length, at = Date.now();
  await bot.send(chat, text ?? "Hello"); await bot.settled(chat, round);
  if (round === 2) continue;
  console.log(`${kind} round ${round}`);
  for (const frame of bot.frames.slice(from)) { const body = frame.body; if (body.type === "ping" || body.type === "pong") continue; console.log(`  ${String(frame.at - at).padStart(5)} ${frame.from === "worker" ? "→" : "←"} ${body.type} ${body.method ?? ""} ${body.id ? String(body.id).slice(-4) : ""} ${JSON.stringify(body.params ?? body.result ?? "").length}`); }
}
await bot.stop(); process.exit(0);
