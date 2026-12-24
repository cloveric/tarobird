import { access, cp, mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';

/** TaroBird's own Google sign-in client. It comes from outside the repository and is only in release packages. */
const FILE = 'dist/src/google-client.json';
/** `source` is the file Google offers for a "Desktop app" client. Only what a sign-in needs is kept. */
export async function addGoogleClient(source, target = FILE) {
  if (!source) return false;
  const { installed } = JSON.parse(await readFile(source, 'utf8'));
  if (typeof installed?.client_id !== 'string' || !installed.client_id.endsWith('.apps.googleusercontent.com')) throw new Error('TAROBIRD_GOOGLE_CLIENT_FILE is not a Google "Desktop app" client');
  const { client_id, client_secret } = installed;
  await mkdir(path.dirname(target), { recursive: true });
  await writeFile(target, `${JSON.stringify({ installed: { client_id, client_secret } })}\n`);
  return true;
}
export async function packGoogleClient(output) {
  if (!await access(FILE).then(() => true, () => false)) { console.warn('No Google sign-in in this package: TAROBIRD_GOOGLE_CLIENT_FILE was not set for the build.'); return; }
  await cp(FILE, path.join(output, FILE));
}
