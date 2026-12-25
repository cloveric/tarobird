import { cp, mkdir } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';

const electron = path.join(path.dirname(path.dirname(fileURLToPath(import.meta.url))), 'electron');
/** The island page and its preload, for the package and its native smoke test.
 * The stylesheet reuses the App's own Bot avatar motion. */
export async function buildIsland(application) {
  const out = path.join(application, 'island');
  await mkdir(out, { recursive: true });
  await Promise.all([
    build({ entryPoints: [path.join(electron, 'island-preload.mjs')], outfile: path.join(application, 'island-preload.cjs'), bundle: true, format: 'cjs', platform: 'node', target: 'node24', external: ['electron'] }),
    build({ entryPoints: [path.join(electron, 'island-page.mjs')], outfile: path.join(out, 'island.js'), bundle: true, format: 'iife', platform: 'browser', target: 'chrome140' }),
    build({ entryPoints: [path.join(electron, 'island.css')], outfile: path.join(out, 'island.css'), bundle: true, target: 'chrome140' }),
    cp(path.join(electron, 'island.html'), path.join(out, 'island.html')),
  ]);
}
