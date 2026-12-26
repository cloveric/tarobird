// Only a previously verified local Host can get here. No renderer text is ever
// used in a command, path, terminal session or environment variable.
import { execFile } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { homedir, tmpdir } from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';

const args = 'auth login --hostname github.com --web --skip-ssh-key';
const winGh = 'C:\\Program Files\\GitHub CLI\\gh.exe';
const userGh = path.join(homedir(), '.local', 'bin', 'gh');
const macPaths = ['/opt/homebrew/bin/gh', '/usr/local/bin/gh', userGh];

// Opening a private .command gives Terminal a new session. No Apple Events,
// keystrokes, or access to an existing tab. The file contains only fixed text.
async function openTerminal(gh, execute, options, active) {
  const dir = await mkdtemp(path.join(tmpdir(), 'tarobird-gh-'));
  const file = path.join(dir, 'GitHub.command');
  const remove = () => rm(dir, { recursive: true, force: true }).catch(() => {});
  try {
    const program = gh === userGh ? '"$HOME/.local/bin/gh"' : gh;
    await writeFile(file, '#!/bin/sh\nunset GH_TOKEN GITHUB_TOKEN GH_CONFIG_DIR GH_DEBUG GH_HOST GH_PROMPT_DISABLED\nexec ' + program + ' ' + args + '\n',
      { flag: 'wx', mode: 0o700 });
    if (!active()) { await remove(); return 'unavailable'; }
    await execute('/usr/bin/open', ['-b', 'com.apple.Terminal', file], options);
    setTimeout(remove, 60_000).unref();
    return 'opened';
  } catch (error) { await remove(); throw error; }
}

export function projectLoginService({ platform = process.platform, exists = existsSync, execute = promisify(execFile) } = {}) {
  let busy = false;
  return async (active, signal) => {
    if (busy) return 'busy';
    busy = true;
    try {
      const gh = (platform === 'darwin' ? macPaths : platform === 'win32' ? [winGh] : []).find(file => exists(file));
      if (!gh || !active()) return 'unavailable';
      const env = { GH_NO_UPDATE_NOTIFIER: '1', GH_NO_EXTENSION_UPDATE_NOTIFIER: '1', GH_TELEMETRY: '0', GH_PAGER: '' };
      for (const key of ['HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'SystemRoot', 'TEMP', 'TMP']) {
        if (process.env[key]) env[key] = process.env[key];
      }
      const options = { cwd: homedir(), env, windowsHide: true, timeout: 10000, maxBuffer: 8192, shell: false };
      // The Host's last response can be stale or refer to an expired account.
      // Ask gh only for a count. Never re-authorize over any configured account.
      // Only the read-only check can be aborted. Never send a signal to a
      // terminal session already handed to the operating system.
      const { stdout } = await execute(gh, ['auth', 'status', '--hostname', 'github.com', '--json', 'hosts', '--jq', '.hosts["github.com"] | length'], { ...options, signal });
      if (!active()) return 'unavailable';
      if (/^[1-9]\d*$/.test(stdout.trim())) return 'configured';
      if (stdout.trim() !== '0') return 'unavailable';
      if (platform === 'darwin') return await openTerminal(gh, execute, options, active);
      await execute('C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe',
        ['-NoLogo', '-NonInteractive', '-NoProfile', '-Command', "Start-Process -FilePath '" + winGh + "' -ArgumentList '" + args + "'"], options);
      return 'opened';
    } catch { return 'unavailable'; }
    finally { busy = false; }
  };
}
