/** Lets one worker answer many messages in many conversations and watches what
 * it holds: memory, open files, threads and child processes must level off.
 *   WORKER=<binary> [KIND=native|node] [SECONDS=60] tsx bot-worker/tests/live/soak.ts [engine] */
import { execFileSync } from "node:child_process";
import { LiveBot } from "./live.js";

const engine = process.argv[2] ?? "codex", seconds = Number(process.env.SECONDS ?? 60), kind = process.env.KIND === "node" ? "node" : "native";
const bot = await LiveBot.start(kind, { engine, binary: process.env.WORKER ?? "" });
await bot.ready();
const pid = bot.child.pid!;
const run = (command: string, args: string[]) => { try { return execFileSync(command, args, { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }); } catch { return ""; } };
function held(): string {
  const [rss, threads] = [Number(run("ps", ["-o", "rss=", "-p", String(pid)])) / 1024, run("ps", ["-M", "-p", String(pid)]).trim().split("\n").length - 1];
  const footprint = /phys_footprint:\s+([\d.]+ \w+)/u.exec(run("footprint", ["-p", String(pid)]))?.[1] ?? run("footprint", [String(pid)]).match(/Footprint: ([\d.]+ \w+)/u)?.[1] ?? "?";
  return `rss ${rss.toFixed(1)} MB, footprint ${footprint}, files ${run("lsof", ["-p", String(pid)]).trim().split("\n").length - 1}, threads ${threads}, children ${run("pgrep", ["-P", String(pid)]).trim().split("\n").filter(Boolean).length}`;
}
const lines = ["Hello there", "Do the work [[tools]]", "And 中文 **marks**", "Please [[fail]]"];
const chats = await Promise.all(Array.from({ length: 8 }, (_, index) => bot.chat(`Soak ${index}`)));
console.log(`start   0 turns  ${held()}`);
const end = Date.now() + seconds * 1000;
let turns = 0, next = Date.now() + seconds * 1000 / 6;
await Promise.all(chats.map(async chat => {
  for (let count = 1; Date.now() < end; count++) {
    await bot.send(chat, lines[count % lines.length]!);
    await bot.settled(chat, count, 60_000);
    turns++;
    if (Date.now() > next) { next += seconds * 1000 / 6; console.log(`${String(Math.round(seconds - (end - Date.now()) / 1000)).padStart(4)} s ${String(turns).padStart(5)} turns  ${held()}`); }
  }
}));
console.log(`end  ${String(turns).padStart(5)} turns  ${held()}`);
await bot.stop();
process.exit(0);
