// Produce one trusted native build per runner. The final packager reads only
// fixed local paths, never arbitrary executables, URLs or package scripts.
import { execFileSync } from 'node:child_process';
import { chmod, copyFile, lstat, mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { BOT_WORKER_TARGETS, buildBotWorker } from './build-bot-worker.mjs';
import { current, hash, policy, policyFile, regular, targets, verifyWorker, workerFile } from './verify-standalone-workers.mjs';

const cache = 'dist/standalone-workers';
export async function workerBuildMetadata(container = false) {
  const product = JSON.parse(await readFile('package.json', 'utf8')).version;
  const version = (await readFile('bot-worker/Cargo.toml', 'utf8')).match(/^version = "(\d+\.\d+\.\d+)"$/m)?.[1];
  if (!version || Object.keys(BOT_WORKER_TARGETS).sort().join() !== targets.join()) throw new Error('Update the standalone worker matrix or version');
  if (container) return { product, version };
  // prepare-standalone-validation creates a source snapshot without .git.
  if (!await lstat('.git').catch(error => { if (error.code !== 'ENOENT') throw error; })) {
    const commit = (await readFile(await regular('.', 'dist/standalone-source-commit'), 'utf8')).trim();
    if (!/^[a-f0-9]{40}$/.test(commit)) throw new Error('Invalid standalone validation snapshot');
    return { product, version, commit };
  }
  const git = (...args) => execFileSync('git', args, { encoding: 'utf8' }).trim();
  if (git('status', '--porcelain', '--', 'bot-worker/Cargo.lock', 'bot-worker/Cargo.toml', 'bot-worker/crates')) throw new Error('Build standalone workers from a clean worker source tree');
  return { product, version, commit: git('rev-parse', 'HEAD') };
}

export async function buildLocalWorker() {
  const info = await workerBuildMetadata();
  const { file } = await buildBotWorker({ output: cache });
  const sha256 = hash(await readFile(file));
  await verifyWorker(cache, current, info.version, sha256);
  await writeFile(path.join(cache, current + '.json'), JSON.stringify({ ...info, target: current, sha256 }) + '\n');
}

export async function assembleWorkers(root, { local = false, container = false } = {}) {
  const info = await workerBuildMetadata(container);
  const receipt = { ...info, targets: {} };
  if (container) {
    const { file } = await buildBotWorker({ output: root });
    const digest = hash(await readFile(file));
    await verifyWorker(root, current, info.version, digest);
    receipt.targets[current] = digest;
  } else {
    for (const target of local ? [current] : targets) {
      const record = JSON.parse(await readFile(await regular(cache, target + '.json'), 'utf8'));
      if (record.commit !== info.commit || record.product !== info.product || record.version !== info.version || record.target !== target) {
        throw new Error(`Stale standalone worker: ${target}`);
      }
      const relative = workerFile(target), file = path.join(root, relative);
      await mkdir(path.dirname(file), { recursive: true });
      await copyFile(await regular(cache, relative), file);
      // Actions artifacts do not retain Unix mode bits.
      if (target !== 'win32-x64') await chmod(file, 0o755);
      await verifyWorker(root, target, info.version, record.sha256);
      receipt.targets[target] = record.sha256;
    }
  }
  await copyFile('third-party/licenses/bot-worker-crates.txt', path.join(root, 'dist/licenses/bot-worker-crates.txt'));
  await writeFile(await regular(root, policyFile), policy(receipt));
  return receipt;
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
  if (process.argv[2] === '--container') {
    if (process.platform !== 'linux') throw new Error('Expected Linux container');
    const manifest = JSON.parse(await readFile('package.json', 'utf8'));
    manifest.tarobirdWorker = await assembleWorkers('.', { container: true });
    await writeFile('package.json', JSON.stringify(manifest, null, 2) + '\n');
  } else await buildLocalWorker();
}
