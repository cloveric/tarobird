// Builds the native Bot worker for one desktop target and puts it where the
// Hub looks for it: <output>/dist/native/<platform>-<arch>/tarobot-worker.
import { execFileSync } from 'node:child_process';
import { chmod, cp, mkdir } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import { stripMacBinary } from '../client/scripts/macos-macho-linkedit.mjs';
import { macosBuildEnvironment, physicalPath } from './macos-artifact-paths.mjs';
import { assertDarwinArch, assertLinuxArch, assertWindowsX64 } from './prepare-desktop-pty.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
export const BOT_WORKER_TARGETS = Object.freeze({
  'darwin-arm64': 'aarch64-apple-darwin',
  'darwin-x64': 'x86_64-apple-darwin',
  'win32-x64': 'x86_64-pc-windows-msvc',
  'linux-x64': 'x86_64-unknown-linux-gnu',
  'linux-arm64': 'aarch64-unknown-linux-gnu',
});

export function botWorkerBuildPlan({ platform, arch, hostPlatform = process.platform }) {
  const triple = BOT_WORKER_TARGETS[`${platform}-${arch}`];
  if (!triple) throw new Error(`Unsupported Bot worker target: ${platform}-${arch}`);
  const name = platform === 'win32' ? 'tarobot-worker.exe' : 'tarobot-worker';
  return {
    platform, arch, triple, name,
    relative: path.posix.join('dist/native', `${platform}-${arch}`, name),
    args: [...(platform === 'win32' && hostPlatform !== 'win32' ? ['xwin'] : []), 'build', '--manifest-path', 'bot-worker/Cargo.toml', '-p', 'tb-worker', '--bin', 'tarobot-worker', '--release', '--locked', '--target', triple],
    env: platform === 'darwin'
      // Apple's strip replaces rustc's, whose string table some dyld refuse (#15).
      ? { CARGO_PROFILE_RELEASE_STRIP: 'false', MACOSX_DEPLOYMENT_TARGET: '13.0' }
      : {},
  };
}

// Panic locations in dependencies survive release stripping. Cargo's encoded
// form keeps a path with spaces in one rustc argument. Later remaps win.
export function workerRustFlags(plan, env) {
  const targetFlags = `CARGO_TARGET_${plan.triple.toUpperCase().replaceAll('-', '_')}_RUSTFLAGS`;
  const flags = env.CARGO_ENCODED_RUSTFLAGS !== undefined
    ? env.CARGO_ENCODED_RUSTFLAGS.split('\x1f').filter(Boolean)
    : (env.RUSTFLAGS ?? env[targetFlags] ?? env.CARGO_BUILD_RUSTFLAGS ?? '').split(/\s+/).filter(Boolean);
  // Apply the Windows runtime requirement after selecting the caller's flags.
  if (plan.platform === 'win32' && flags.at(-1) !== 'target-feature=+crt-static') {
    flags.push('-C', 'target-feature=+crt-static');
  }
  const roots = new Map();
  for (const [folder, label] of [
    [env.USERPROFILE, 'home'], [env.HOME, 'home'], [os.homedir(), 'home'],
    [env.CARGO_HOME, 'cargo'], [env.RUSTUP_HOME, 'rustup'], [root, 'source'], [env.CARGO_TARGET_DIR, 'target'],
  ]) {
    if (!folder) continue;
    const absolute = path.resolve(root, folder);
    for (const source of [absolute, physicalPath(absolute)]) {
      if (source !== path.parse(source).root) roots.set(source, label);
    }
  }
  for (const [source, label] of [...roots].sort(([a], [b]) => a.length - b.length)) {
    flags.push(`--remap-path-prefix=${source}=/rust/${label}`);
  }
  return flags.join('\x1f');
}

export function workerBuildEnvironment(plan, env) {
  const buildEnv = { ...macosBuildEnvironment(root, env), ...plan.env };
  buildEnv.CARGO_ENCODED_RUSTFLAGS = workerRustFlags(plan, buildEnv);
  return buildEnv;
}

export async function buildBotWorker({ platform = process.platform, arch = process.arch, output, env = process.env }) {
  const plan = botWorkerBuildPlan({ platform, arch });
  const buildEnv = workerBuildEnvironment(plan, env);
  execFileSync(env.CARGO || 'cargo', plan.args, { cwd: root, stdio: 'inherit', shell: false, env: buildEnv });
  const target = buildEnv.CARGO_TARGET_DIR ? path.resolve(root, buildEnv.CARGO_TARGET_DIR) : path.join(root, 'bot-worker/target');
  const file = path.join(output, plan.relative);
  await mkdir(path.dirname(file), { recursive: true });
  await cp(path.join(target, plan.triple, 'release', plan.name), file);
  if (platform === 'win32') await assertWindowsX64(file);
  else {
    await chmod(file, 0o755);
    if (platform === 'linux') await assertLinuxArch(file, arch);
    else { stripMacBinary(file); await assertDarwinArch(file, arch); }
  }
  if (platform === process.platform && arch === process.arch) execFileSync(file, ['--version'], { stdio: 'inherit' });
  return { file, relative: plan.relative };
}

if (process.argv[1] && pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url) {
  const { values } = parseArgs({ options: { platform: { type: 'string', default: process.platform }, arch: { type: 'string', default: process.arch }, output: { type: 'string', default: root } } });
  const { file } = await buildBotWorker({ platform: values.platform, arch: values.arch, output: path.resolve(values.output) });
  console.log(`Native Bot worker ready: ${file}`);
}
