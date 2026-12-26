import { mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';

const FILE = 'dist/src/google-client.json';
const MS_FILE = 'dist/src/microsoft-client.json';
const missing = 'No Google sign-in. Set TAROBIRD_GOOGLE_CLIENT_FILE to the external Google Desktop app JSON and rebuild.';

export function desktopClient(raw) {
  try {
    const { installed: { client_id, client_secret } } = JSON.parse(raw);
    if (typeof client_id === 'string' && /^[\w-]{1,256}\.apps\.googleusercontent\.com$/.test(client_id)
      && typeof client_secret === 'string' && /^[\w.-]{1,256}$/.test(client_secret)) return { client_id, client_secret };
  } catch { /* JSON parse errors can contain credentials. */ }
  throw new Error('Invalid Google Desktop app configuration. Check TAROBIRD_GOOGLE_CLIENT_FILE and rebuild.');
}
export function microsoftClient(id) {
  if (typeof id !== 'string' || !/^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i.test(id)) throw new Error('Invalid TAROBIRD_MICROSOFT_CLIENT_ID');
  return { client_id: id };
}
async function save(target, value) {
  await mkdir(path.dirname(target), { recursive: true });
  await writeFile(target, JSON.stringify(value) + '\n', { mode: 0o600, flag: 'wx' });
}
export async function addGoogleClient(source, target = FILE, required = false) {
  if (!source) {
    if (required) throw new Error(missing);
    console.warn(missing);
    return false;
  }
  const raw = await readFile(source, 'utf8').catch(() => { throw new Error('Cannot read TAROBIRD_GOOGLE_CLIENT_FILE'); });
  await save(target, { installed: desktopClient(raw) });
  return true;
}
export async function verifyGoogleClient(root, required = false) {
  const raw = await readFile(path.join(root, FILE), 'utf8').catch(error => {
    if (error.code !== 'ENOENT') throw new Error('Cannot read Google desktop client');
  });
  if (raw !== undefined) return desktopClient(raw);
  if (required) throw new Error(missing);
  console.warn(missing);
}
const missingMicrosoft = 'No Microsoft calendar sign-in. Set TAROBIRD_MICROSOFT_CLIENT_ID for a registered public desktop client.';
export async function addMicrosoftClient(id, target = MS_FILE, required = false) {
  if (id) await save(target, microsoftClient(id));
  else if (required) throw new Error(missingMicrosoft);
  else console.warn(missingMicrosoft);
}
export async function verifyCalendarClients(root, required = false) {
  const installed = await verifyGoogleClient(root, required);
  const microsoft = await readFile(path.join(root, MS_FILE), 'utf8').catch(error => {
    if (error.code !== 'ENOENT') throw new Error('Cannot read Microsoft desktop client');
  });
  let ms;
  if (microsoft !== undefined) {
    try { ms = microsoftClient(JSON.parse(microsoft).client_id); }
    catch { throw new Error('Invalid Microsoft desktop configuration'); }
  } else {
    if (required) throw new Error(missingMicrosoft);
    console.warn(missingMicrosoft);
  }
  return { google: installed, microsoft: ms };
}
export async function packCalendarClients(output, root = '.') {
  const { google, microsoft } = await verifyCalendarClients(root, process.env.TAROBIRD_REQUIRE_CALENDAR_CLIENTS === '1');
  if (google) await save(path.join(output, FILE), { installed: google });
  if (microsoft) await save(path.join(output, MS_FILE), microsoft);
}
