// The tests of the native Bot worker: `npm run bot-worker:test -- -p tb-core`.
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { isolatedEnvironment } from './bot-worker-environment.mjs';

const manifest = path.join(path.dirname(fileURLToPath(import.meta.url)), '../bot-worker/Cargo.toml');
const wanted = process.argv.slice(2);
const args = ['test', '--manifest-path', manifest, '--locked', ...(wanted.some((one) => /^(?:-p|--package|--workspace)/.test(one)) ? [] : ['--workspace']), ...wanted];
const { status, error } = spawnSync('cargo', args, { stdio: 'inherit', env: isolatedEnvironment() });
if (error) throw error;
process.exitCode = status ?? 1;
