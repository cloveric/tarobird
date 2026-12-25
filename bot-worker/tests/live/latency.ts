/** Answer times of both workers, turn by turn in alternation, so that the load
 * of the computer hits both alike.
 *   WORKER=<binary> [PACKAGED_HOST=<dir>] tsx bot-worker/tests/live/latency.ts [engine] [rounds] */
import { LiveBot, sleep } from "./live.js";
const engine = process.argv[2] ?? "codex", rounds = Number(process.argv[3] ?? 15);
const bots = await Promise.all((["node", "native"] as const).map(kind => LiveBot.start(kind, { engine, binary: process.env.WORKER! })));
await Promise.all(bots.map(bot => bot.ready()));
const at = (values: number[], share: number) => values.toSorted((a, b) => a - b)[Math.min(values.length - 1, Math.floor(values.length * share))]!;
for (const [name, text] of [["plain", "Hello there"], ["tools", "Do the work [[tools]]"]] as const) {
  const times = bots.map(() => ({ first: [] as number[], total: [] as number[] }));
  const chats = await Promise.all(bots.map(bot => bot.chat(`Latency ${name}`)));
  for (let round = 0; round <= rounds; round++) for (const index of round % 2 ? [0, 1] : [1, 0]) {
    const bot = bots[index]!, from = bot.frames.length, start = Date.now();
    await bot.send(chats[index]!, text); await bot.settled(chats[index]!, round + 1);
    const own = bot.frames.slice(from).filter(frame => frame.from === "worker" && frame.body.method);
    // The first turn starts the engine.
    if (round) { times[index]!.first.push(own.find(frame => frame.body.method === "publish")!.at - start); times[index]!.total.push(own.find(frame => frame.body.method === "ack")!.at - start); }
    await sleep(50);
  }
  for (const [index, { first, total }] of times.entries()) console.log(`${engine} ${name} ${bots[index]!.kind.padEnd(6)}: first card ${at(first, .5)} ms (90 % ${at(first, .9)}) · whole turn ${at(total, .5)} ms (90 % ${at(total, .9)})`);
}
await Promise.all(bots.map(bot => bot.stop()));
process.exit(0);
