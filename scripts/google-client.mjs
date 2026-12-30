import { mkdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';

const FILE = 'dist/src/google-client.json';
const MS_FILE = 'dist/src/microsoft-client.json';
const missing = 'No Google Calendar sign-in. Set TAROBIRD_GOOGLE_CLIENT_FILE to the external Google Desktop app JSON and rebuild.';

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
  if (source === undefined) {
    if (required) throw new Error(missing);
    return false;
  }
  const raw = await readFile(source, 'utf8').catch(() => { throw new Error('Cannot read TAROBIRD_GOOGLE_CLIENT_FILE'); });
  await save(target, { installed: desktopClient(raw) });
  return true;
}
async function readOptional(file, label) {
  return readFile(file, 'utf8').catch(error => {
    if (error.code !== 'ENOENT') throw new Error('Cannot read ' + label);
  });
}
export async function verifyGoogleClient(root, required = false) {
  const raw = await readOptional(path.join(root, FILE), 'Google desktop client');
  if (raw !== undefined) return desktopClient(raw);
  if (required) throw new Error(missing);
}
const missingMicrosoft = 'No Microsoft calendar sign-in. Set TAROBIRD_MICROSOFT_CLIENT_ID for a registered public desktop client.';
export async function addMicrosoftClient(id, target = MS_FILE, required = false) {
  if (id !== undefined) await save(target, microsoftClient(id));
  else if (required) throw new Error(missingMicrosoft);
}

// Production status is independent of which calendar consent flows are enabled.
export function calendarClientRequirements(requireBoth = false) {
  const both = requireBoth || process.env.TAROBIRD_REQUIRE_CALENDAR_CLIENTS === '1';
  return {
    google: both || process.env.VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN === '1',
    microsoft: both || process.env.VITE_TAROBIRD_MICROSOFT_CALENDAR_LOGIN === '1',
  };
}

/** Google Calendar sign-in is part of a released package, so a release without the client must not get out unnoticed. */
export function requireReleaseGoogleClient(client, env = process.env) {
  if (!client && env.VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN !== '0')
    throw new Error(missing + ' Set VITE_TAROBIRD_GOOGLE_CALENDAR_LOGIN=0 for a package without it.');
}

export async function verifyCalendarClients(root, requireBoth = false, renderer) {
  const required = calendarClientRequirements(requireBoth);
  // The Host and Electron can ship independently built renderers.
  for (const dir of [path.join(root, 'client/dist'), ...(renderer ? [renderer] : [])]) {
    const raw = await readOptional(path.join(dir, 'calendar-login.json'), 'calendar login requirements');
    if (raw === undefined) continue;
    let flags;
    try { flags = JSON.parse(raw); } catch { /* Never include raw configuration in errors. */ }
    if (typeof flags?.google !== 'boolean' || typeof flags.microsoft !== 'boolean')
      throw new Error('Invalid calendar login requirements');
    required.google ||= flags.google;
    required.microsoft ||= flags.microsoft;
  }
  const installed = await verifyGoogleClient(root, required.google);
  const microsoft = await readOptional(path.join(root, MS_FILE), 'Microsoft desktop client');
  let ms;
  if (microsoft !== undefined) {
    try { ms = microsoftClient(JSON.parse(microsoft).client_id); }
    catch { throw new Error('Invalid Microsoft desktop configuration'); }
  } else if (required.microsoft) throw new Error(missingMicrosoft);
  return { google: installed, microsoft: ms };
}
export async function packCalendarClients(output, root = '.') {
  const { google, microsoft } = await verifyCalendarClients(root);
  if (google) await save(path.join(output, FILE), { installed: google });
  if (microsoft) await save(path.join(output, MS_FILE), microsoft);
}
