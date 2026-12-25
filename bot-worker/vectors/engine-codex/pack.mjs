/**
 * Puts the recordings of one run into `vectors/engine-codex.jsonl`, one test a
 * line. To record again, from the root of the repository:
 *
 *   rm -rf /tmp/tb-codex && mkdir -p /tmp/tb-codex/home /tmp/tb-codex/runs
 *   env -i PATH="$PATH" HOME=/tmp/tb-codex/home TB_RECORD_DIR=/tmp/tb-codex/runs \
 *     node node_modules/vitest/vitest.mjs run --config bot-worker/vectors/engine-codex/record.config.ts
 *   node bot-worker/vectors/engine-codex/pack.mjs /tmp/tb-codex/runs
 *
 * The configuration closes PATH, so no real engine can start.
 *
 * Tests that reach into the adapter cannot be played and are left out; the
 * Rust tests have them by hand.
 */
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";

const [runs] = process.argv.slice(2);
const lines = [];
for (const folder of readdirSync(runs).sort()) {
  for (const file of readdirSync(path.join(runs, folder)).sort()) {
    const recording = JSON.parse(readFileSync(path.join(runs, folder, file), "utf8"));
    if (recording.items.some(item => item.in === "private")) continue;
    lines.push(JSON.stringify(recording));
  }
}
writeFileSync(path.join(import.meta.dirname, "../engine-codex.jsonl"), `${lines.join("\n")}\n`);
console.log(`${lines.length} recordings`);
