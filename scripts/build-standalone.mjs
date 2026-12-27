import { rm } from 'node:fs/promises';
import { addGoogleClient, addMicrosoftClient, calendarClientRequirements } from './google-client.mjs';
import { execFileSync } from 'node:child_process';
// Remove stale legacy outputs before compiling the standalone dependency closure.
for (const directory of ['dist/src', 'dist/deepseek-harness-plugin']) await rm(directory, { recursive: true, force: true });
execFileSync(process.execPath, ['node_modules/typescript/bin/tsc', '-p', 'tsconfig.app.json'], { stdio: 'inherit' });
const requireClients = calendarClientRequirements();
await addGoogleClient(process.env.TAROBIRD_GOOGLE_CLIENT_FILE, undefined, requireClients.google);
await addMicrosoftClient(process.env.TAROBIRD_MICROSOFT_CLIENT_ID, undefined, requireClients.microsoft);
await import('./build-relay.mjs');
await (await import('./build-claude-history-helper.mjs')).buildClaudeHistoryHelper();
await import('./check-standalone-graph.mjs');
