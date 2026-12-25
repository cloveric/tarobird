/** Memory at rest and answer times of both workers, side by side with the same stand-in engine. */
import { execFileSync } from "node:child_process";
import { LiveBot, sleep } from "./live.js";
const engine = process.argv[2] ?? "codex", rounds = Number(process.argv[3] ?? 5);
const rss = (pid: number) => Number(execFileSync("ps", ["-o", "rss=", "-p", String(pid)], { encoding: "utf8" })) / 1024;
const footprint = (pid: number) => { try { return /phys_footprint: ([\d.]+) (\w+)/u.exec(execFileSync("footprint", ["-p", String(pid)], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] })) ?? /Footprint: ([\d.]+) (\w+)/u.exec(execFileSync("footprint", ["-p", String(pid)], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] })); } catch { return null; } };
const cpu = (pid: number) => { const [minutes, seconds] = execFileSync("ps", ["-o", "time=", "-p", String(pid)], { encoding: "utf8" }).trim().split(":"); return Number(minutes) * 60 + Number(seconds); };
const middle = (values: number[]) => values.toSorted((a, b) => a - b)[Math.floor(values.length / 2)]!;
for (const kind of (process.env.KINDS ?? "node,native").split(",") as Array<"node" | "native">) {
  const bot = await LiveBot.start(kind, { engine, binary: process.env.WORKER!, env: kind === "node" ? { NODE_OPTIONS: "" } : {} });
  try {
    const started = Date.now(); await bot.ready(); const online = Date.now() - started;
    await sleep(1500); const pid = bot.child.pid!;
    const idle = rss(pid), idleFootprint = footprint(pid);
    const chat = await bot.chat("Measure"), first: number[] = [], total: number[] = [];
    let replies = 0;
    for (let round = 0; round < rounds; round++) {
      const from = bot.frames.length, at = Date.now();
      await bot.send(chat, "Do the work [[tools]]");
      await bot.settled(chat, ++replies);
      const own = bot.frames.slice(from).filter(frame => frame.from === "worker" && frame.body.method);
      first.push(own.find(frame => frame.body.method === "publish")!.at - at);
      total.push(own.find(frame => frame.body.method === "ack")!.at - at);
    }
    const before = cpu(pid), at = Date.now(), from = bot.frames.length;
    await bot.send(chat, "A long one [[long]]"); await bot.settled(chat, ++replies, 60_000);
    const long = bot.frames.slice(from).find(frame => frame.from === "worker" && frame.body.method === "ack")!.at - at, spent = cpu(pid) - before;
    await sleep(3000);
    console.log(`${engine} ${kind}: online ${online} ms · at rest ${idle.toFixed(0)} MB (footprint ${idleFootprint?.[1]} ${idleFootprint?.[2]}) · after work ${rss(pid).toFixed(0)} MB (footprint ${footprint(pid)?.slice(1).join(" ")}) · first card ${middle(first)} ms · tools turn ${middle(total)} ms · long answer ${long} ms, ${spent.toFixed(2)} s CPU`);
  } finally { await bot.stop(); }
}
process.exit(0);
