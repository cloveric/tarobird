import { parseArgs } from 'node:util';
import { assembleWorkers } from './standalone-workers.mjs';
import { verifyStandaloneWorkers } from './verify-standalone-workers.mjs';
import { cp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { packCalendarClients } from './google-client.mjs';
import { copyIntegrationAssets, integrationAssets } from './integration-assets.mjs';
import { verifyHostLauncher } from './verify-host-launcher.mjs';
import { verifyWebGuideLinks } from './verify-web-guide-links.mjs';

const packagedDocs = [
 'README.zh-CN.md',
 'docs/host-cli.md',
 'docs/host-cli-update.md',
 'docs/client/web-client.md',
 'docs/client/web-client.zh-CN.md',
 'docs/client/host-deployment.md',
 'docs/client/vps-relay-manual.md',
 'docs/client/vps-relay-manual.zh-CN.md',
];
const { values: { desktop, local } } = parseArgs({ options: { desktop: { type: 'boolean' }, local: { type: 'boolean' } } });
if (desktop && local) throw new Error('Choose a desktop base or local CLI');
const output = path.resolve(desktop ? 'dist/desktop-host-base' : local ? 'dist/standalone-local' : 'dist/standalone-package');
await rm(output, { recursive: true, force: true }); await mkdir(output, { recursive: true });
const graph = JSON.parse(await readFile('dist/standalone-graph.json', 'utf8'));
for (const source of Object.keys(graph.inputs)) {
 const compiled = source.replace(/\.ts$/, '.js');
 const from = path.join('dist', compiled), to = path.join(output, 'dist', compiled);
 await mkdir(path.dirname(to), { recursive: true }); await cp(from, to);
}
await packCalendarClients(output);
await cp('dist/relay-runtime.mjs', path.join(output, 'dist/relay-runtime.mjs'));
await cp('dist/licenses/claude-agent-sdk', path.join(output, 'dist/licenses/claude-agent-sdk'), { recursive: true });
await cp('dist/standalone-graph.json', path.join(output, 'standalone-graph.json'));
await cp('client/dist', path.join(output, 'client/dist'), { recursive: true });
await cp('bin', path.join(output, 'bin'), { recursive: true });
// cargo-xwin builds the same x64 GUI launcher on macOS/Linux. Failure must stop
// packaging; a platform-independent npm archive may be installed on Windows.
if (!local) execFileSync(process.execPath, ['scripts/build-host-launcher.mjs', '--output', path.join(output, 'bin')], { stdio: 'inherit' });
await verifyHostLauncher(output);
for (const name of ['README.md', 'LICENSE', 'LICENSING.md', 'deepseek-harness-plugin/LICENSE', 'third-party/licenses/microsoft-conpty-mit.txt', ...packagedDocs]) {
 const destination = path.join(output, name);
 await mkdir(path.dirname(destination), { recursive: true });
 await cp(name, destination);
}
await copyIntegrationAssets(process.cwd(), output);
const scripts = ['verify-host-launcher.mjs', 'verify-standalone-pty.mjs'];
if (!desktop) scripts.push('verify-standalone-workers.mjs', 'prepare-desktop-pty.mjs');
for (const script of scripts) {
 await cp(path.join('scripts', script), path.join(output, 'scripts', script));
}
const source = JSON.parse(await readFile('package.json', 'utf8'));
const manifest = { name: source.name, version: source.version, license: source.license, private: true, type: 'module', bin: source.bin, tarobotHostUpdate: source.tarobotHostUpdate, tarobotHubSchema: source.tarobotHubSchema, tarobotHostCapabilities: source.tarobotHostCapabilities, engines: source.engines, description: source.description, dependencies: source.dependencies, optionalDependencies: source.optionalDependencies, overrides: Object.fromEntries(Object.entries(source.overrides ?? {}).filter(([key]) => key !== 'vite')), files: ['bin', 'dist', 'client/dist', 'standalone-graph.json', 'npm-shrinkwrap.json', 'LICENSING.md', 'deepseek-harness-plugin/LICENSE', 'third-party/licenses/microsoft-conpty-mit.txt', ...packagedDocs, ...scripts.map(name => 'scripts/' + name), ...integrationAssets], scripts: { start: 'node dist/src/index.js', prepack: desktop ? 'node scripts/verify-host-launcher.mjs' : source.scripts.prepack } };
if (!desktop) {
 manifest.tarobirdWorker = await assembleWorkers(output, { local });
 if (!local) manifest.scripts.preinstall = source.scripts.prepack;
}
await writeFile(path.join(output, 'package.json'), JSON.stringify(manifest, null, 2)+'\n');
const lock = JSON.parse(await readFile('package-lock.json', 'utf8'));
lock.name = manifest.name;
lock.packages[''] = { name: manifest.name, version: manifest.version, license: manifest.license, dependencies: manifest.dependencies, optionalDependencies: manifest.optionalDependencies, engines: manifest.engines, bin: manifest.bin };
await writeFile(path.join(output, 'npm-shrinkwrap.json'), JSON.stringify(lock, null, 2)+'\n');
await verifyWebGuideLinks(output);
if (!desktop) await verifyStandaloneWorkers(output, { local });
console.log(`Host package directory: ${output}`);
