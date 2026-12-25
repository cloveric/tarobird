// Records what the TypeScript sources answer, for the tests of the native Bot
// worker (bot-worker/crates). The records are not committed: a test run always
// compares with the sources of the same checkout.
//
//   npm run bot-worker:record                 all of them
//   npm run bot-worker:record -- board bus    only these
import { spawn } from 'node:child_process';
import { mkdir, mkdtemp, readdir, rm } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { isolatedEnvironment } from './bot-worker-environment.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const directory = path.join(root, 'bot-worker/vectors');
const tsx = [path.join(root, 'node_modules/tsx/dist/cli.mjs')];
const vitest = [path.join(root, 'node_modules/vitest/vitest.mjs'), 'run', '--config'];
const file = (name) => path.join('bot-worker/vectors', name);

// Imported by a generator, or started by a test.
const PARTS = new Set([
  'antigravity-adapters-recorder.ts', 'board-cross.ts', 'board-lib.ts', 'bus-cross.ts', 'card-actions-cases.ts', 'cards-lib.ts',
  'claude-adapter-recorder.ts', 'claude-adapter.vitest.ts', 'commands-lib.ts', 'config-cross.ts', 'config-engine.mjs', 'config-lib.ts',
  'config-plans.ts', 'core-turn-cases.ts', 'deepseek-adapter-recorder.ts', 'deepseek-adapter-scripts.ts', 'deepseek-office-cases.ts',
  'kimi-acp-recorder.ts', 'kit-live.ts', 'omp-scenarios.ts', 'opencode-lib.ts', 'pi-bridge-peer.ts', 'pi-calls.ts', 'protocol-cases.ts',
  'rtparts-live.ts', 'run-card-lib.ts', 'widget-cases.ts',
]);
// Records made by running the original's own tests. Some of those tests fail
// under a recorder, which counts as listener too; their records are complete.
const SUITES = {
  'antigravity-tasks-tests.ts': (run) => run([...vitest, file('antigravity-tasks-tests.ts'), 'tests/antigravity-tasks.test.ts']),
  'deepseek-adapter.config.ts': (run) => run([...vitest, file('deepseek-adapter.config.ts')], { mayFail: true }),
  'pi-calls.config.ts': async (run, temporary) => {
    const env = { PI_CALLS_DIR: temporary };
    await run([...vitest, file('pi-calls.config.ts')], { env, mayFail: true });
    await run([...tsx, file('pi-calls-join.ts')], { env });
  },
  // Expressions without a zone use that of the computer.
  'media-cron.ts': (run) => run([...tsx, file('media-cron.ts')], { env: { TZ: 'UTC' } }),
  'engine-codex': async (run, temporary) => {
    const env = { TB_RECORD_DIR: path.join(temporary, 'runs') };
    await mkdir(env.TB_RECORD_DIR);
    await run([...vitest, file('engine-codex/record.config.ts')], { env, mayFail: true });
    await run([file('engine-codex/pack.mjs'), env.TB_RECORD_DIR]);
    await run([...tsx, file('engine-codex/values.ts')]);
  },
};

const environment = isolatedEnvironment();

function start(args, { env = {}, mayFail = false } = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, args, { cwd: root, stdio: ['ignore', 'pipe', 'pipe'], env: { ...environment, ...env } });
    let output = '';
    for (const stream of [child.stdout, child.stderr]) stream.setEncoding('utf8').on('data', (chunk) => { output = (output + chunk).slice(-20_000); });
    child.once('error', reject);
    child.once('close', (code) => code === 0 || mayFail ? resolve() : reject(new Error(`${args.at(-1)} exited ${code}\n${output}`)));
  });
}

async function record(name) {
  const started = Date.now();
  const suite = SUITES[name];
  if (suite) {
    const temporary = await mkdtemp(path.join(os.tmpdir(), 'tb-record-'));
    try { await suite(start, temporary); } finally { await rm(temporary, { recursive: true, force: true }); }
  } else await start(name.endsWith('.mjs') ? [file(name)] : [...tsx, file(name)]);
  console.log(`${name} ${((Date.now() - started) / 1000).toFixed(1)} s`);
}

const title = (name) => name.replace(/(?:\.config)?\.\w+$/, '');
const wanted = process.argv.slice(2);
const names = (await readdir(directory)).sort()
  .filter((name) => name in SUITES || (/\.(?:ts|mjs)$/.test(name) && !PARTS.has(name) && name !== 'pi-calls-join.ts'))
  .filter((name) => !wanted.length || wanted.includes(title(name)));
const unknown = wanted.filter((one) => !names.some((name) => title(name) === one));
if (unknown.length) throw new Error(`No such record: ${unknown.join(', ')}`);
const queue = [...names];
const failures = [];
await Promise.all(Array.from({ length: Math.min(queue.length, Math.max(2, Math.floor(os.availableParallelism() / 3))) }, async () => {
  for (let name = queue.shift(); name; name = queue.shift()) await record(name).catch((error) => failures.push(error));
}));
for (const error of failures) console.error(error.message);
if (failures.length) process.exitCode = 1;
