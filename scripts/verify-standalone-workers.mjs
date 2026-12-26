import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { constants } from 'node:fs';
import { access, lstat, readFile, realpath } from 'node:fs/promises';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { assertDarwinArch, assertLinuxArch, assertWindowsX64 } from './prepare-desktop-pty.mjs';
import { verifyWindowsRuntime } from './verify-host-launcher.mjs';

export const targets = ['darwin-arm64', 'darwin-x64', 'linux-arm64', 'linux-x64', 'win32-x64'];
export const current = `${process.platform}-${process.arch}`;
export const hash = bytes => createHash('sha256').update(bytes).digest('hex');
export const policyFile = 'dist/src/host-cli/worker-distribution.js';
export const policy = receipt => `export const workerManifestHash = "${hash(JSON.stringify(receipt))}";\n`;
export const workerFile = target => `dist/native/${target}/tarobot-worker${target === 'win32-x64' ? '.exe' : ''}`;

export async function regular(root, member) {
  const file = path.resolve(root, member);
  if (!(await lstat(file)).isFile() || await realpath(file) !== path.join(await realpath(root), member)) {
    throw new Error(`Unsafe standalone member: ${member}`);
  }
  return file;
}

export async function verifyWorker(root, target, version, expected, probe = true) {
  if (!targets.includes(target)) throw new Error(`Unsupported standalone worker: ${target}`);
  const file = await regular(root, workerFile(target));
  const [platform, arch] = target.split('-');
  const bytes = await readFile(file);
  if (hash(bytes) !== expected) throw new Error(`Wrong standalone worker digest: ${target}`);
  if (platform === 'win32') {
    await assertWindowsX64(file);
    verifyWindowsRuntime(bytes);
  } else {
    if (process.platform !== 'win32') await access(file, constants.X_OK);
    if (platform === 'darwin') await assertDarwinArch(file, arch);
    else await assertLinuxArch(file, arch);
  }
  if (target === current && probe) {
    const output = execFileSync(file, ['--version'], { cwd: root, encoding: 'utf8', windowsHide: true,
      env: process.platform === 'win32' ? { SystemRoot: process.env.SystemRoot } : {},
      timeout: 5000, killSignal: 'SIGKILL', maxBuffer: 4096 });
    if (output.trim() !== `tarobot-worker ${version}`) throw new Error('Wrong standalone worker version');
  }
}

// Only an explicitly local validation directory or container can omit foreign
// targets. The npm prepack hook always requires the full release matrix.
export async function verifyStandaloneWorkers(root, { local = false, probe = true, commit } = {}) {
  const { version, tarobirdWorker: receipt } = JSON.parse(await readFile(await regular(root, 'package.json'), 'utf8'));
  const required = local ? [current] : targets;
  if (!targets.includes(current) || !receipt || receipt.product !== version || !/^\d+\.\d+\.\d+$/.test(receipt.version)
    || !/^[a-f0-9]{40}$/.test(receipt.commit) || (commit && receipt.commit !== commit)
    || Object.keys(receipt.targets).sort().join() !== required.join()
    || await readFile(await regular(root, policyFile), 'utf8') !== policy(receipt)) {
    throw new Error('Incomplete standalone worker distribution. Use npm run pack:standalone and pack the resulting directory.');
  }
  await regular(root, 'dist/licenses/bot-worker-crates.txt');
  for (const target of required) await verifyWorker(root, target, receipt.version, receipt.targets[target], probe);
  return receipt;
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
  await verifyStandaloneWorkers(process.cwd());
}
