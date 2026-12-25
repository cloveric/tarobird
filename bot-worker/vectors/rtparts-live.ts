// The original as a second process for crates/runtime/tests/{cron,pages}_live.rs.
// It says READY, holds what it was asked for and ends with its input; the mode
// "pages" prints what the owner sees of a Bot and the milliseconds it took.
import { appendFile } from "node:fs/promises";
import path from "node:path";

import { recoverInterruptedCoreTurns } from "../../src/core/recovery.js";
import { readBotDashboard } from "../../src/runtime/bot-dashboard.js";
import { CronScheduler } from "../../src/runtime/cron-scheduler.js";
import { readBotDiagnostics } from "../../src/runtime/diagnostics.js";
import { withBridgeTurnLock } from "../../src/runtime/turn-lock.js";
import { CronStore } from "../../src/state/cron-store.js";
import { withFileMutex } from "../../src/state/file-mutex.js";

const [mode, target, job] = process.argv.slice(2) as [string, string, string];
const ready = () => process.stdout.write("READY\n");
const ended = new Promise<void>(resolve => { process.stdin.resume(); process.stdin.on("end", resolve); });
const effect = (id: string) => appendFile(path.join(target, "effects.txt"), `original ${id}\n`);
const scheduler = (executor: (id: string) => Promise<void>) =>
  new CronScheduler({ store: new CronStore(target), stateDir: target, executor: record => executor(record.id) });

switch (mode) {
  case "run-job":
    await scheduler(async id => { await effect(id); ready(); await new Promise(() => {}); }).runJobNow(job);
    break;
  case "schedule": {
    const jobs = scheduler(effect);
    await jobs.start();
    ready();
    await ended;
    await jobs.stop();
    break;
  }
  case "turn-lock":
    await withBridgeTurnLock(target, async () => { ready(); await ended; });
    break;
  case "file-mutex":
    await withFileMutex(target, async () => { ready(); await ended; });
    break;
  case "pages": {
    const timed = async <T>(work: () => Promise<T>): Promise<[number, T]> => { const start = performance.now(); const value = await work(); return [performance.now() - start, value]; };
    const [first, newest] = await timed(() => readBotDiagnostics(target, { limit: 50 }));
    const [second, older] = await timed(() => readBotDiagnostics(target, { limit: 50, before: newest.next }));
    const [third, found] = await timed(() => readBotDiagnostics(target, { search: "needle" }));
    const [fourth, dashboard] = await timed(() => readBotDashboard(target));
    const [fifth, recovered] = await timed(() => recoverInterruptedCoreTurns(job, "fixture"));
    process.stdout.write(JSON.stringify({ pages: [newest, older, found, dashboard], recovered, times: [first, second, third, fourth, fifth] }), () => process.exit(0));
    await new Promise(() => {});
    break;
  }
  default:
    throw new Error(`unknown mode ${mode}`);
}
process.exit(0);
