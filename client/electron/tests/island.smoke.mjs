// Real Electron smoke for the island window, page and menu (macOS).
//   node electron/tests/island.smoke.mjs --lab <absolute .noindex dir> [--no-focus] [--frames] [--notch | --screen <w>x<h>x<menu bar>] [--pictures <json>]
// --screen plays the built-in screen of another Mac, for example 1728x1117x37
// (16-inch, notch) or 1512x993x38 (14-inch with Dynamic Island).
// Shows a click-through panel at the top edge for about a minute. Input goes to
// that page only: no OS pointer or key event is posted and no Host is used.
// Use --no-focus on a shared Mac. It checks the focus requests and page input
// without activating the App or delivering keystrokes to the desktop.
// Without --no-focus, the quick reply check takes the keyboard for two seconds.
import { spawn } from 'node:child_process';
import { mkdir, mkdtemp, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
import { isolatedRoot } from '../isolation.mjs';
import { helperEnvironment } from '../helper-rpc.mjs';
import { electronRuntime } from '../../scripts/electron-runtime.mjs';
import { buildIsland } from '../../scripts/electron-island.mjs';

const args = process.argv.slice(2), value = name => args.includes(name) ? args[args.indexOf(name) + 1] : undefined;
if (process.platform !== 'darwin' || !value('--lab')) throw new Error('usage (macOS): island.smoke.mjs --lab <absolute .noindex directory>');
const root = await isolatedRoot(value('--lab')), run = await mkdtemp(path.join(root, 'island-')), app = path.join(run, 'app'), result = path.join(run, 'result.json');
await mkdir(app); await buildIsland(app);
await build({ entryPoints: [fileURLToPath(new URL('./island-smoke-main.mjs', import.meta.url))], outfile: path.join(app, 'main.mjs'), bundle: true, format: 'esm', platform: 'node', target: 'node24', external: ['electron'],
  banner: { js: "import { createRequire as __r } from 'node:module'; const require = __r(import.meta.url);" } });
await writeFile(path.join(app, 'package.json'), JSON.stringify({ name: 'tarobird-island-smoke', main: 'main.mjs', type: 'module' }));
const binary = await electronRuntime(process.env.TAROBOT_ELECTRON_CACHE ?? path.join(root, 'electron-runtime.noindex'));
const code = await new Promise(resolve => {
  const child = spawn(binary, [app, `--smoke-result=${result}`, `--smoke-profile=${path.join(run, 'profile')}`, ...(args.includes('--no-focus') ? ['--smoke-no-focus'] : []), ...(args.includes('--frames') ? [`--smoke-frames=${path.join(run, 'frames')}`] : []),
    ...(args.includes('--notch') || value('--screen') ? [`--smoke-screen=${value('--screen') ?? '1512x982x33'}`] : []), ...(value('--pictures') ? [`--smoke-pictures=${value('--pictures')}`] : [])], { env: helperEnvironment(), stdio: ['ignore', 'inherit', 'inherit'] });
  const timer = setTimeout(() => child.kill('SIGKILL'), 180000); child.on('exit', value => { clearTimeout(timer); resolve(value); });
});
const report = JSON.parse(await readFile(result, 'utf8')); console.log(JSON.stringify(report, null, 1));
if (code !== 0 || report.failures.length) { console.error(`island smoke FAILED (exit ${code}): ${report.failures.join(', ')}`); process.exit(1); }
console.log(`island smoke passed: ${run}`);
