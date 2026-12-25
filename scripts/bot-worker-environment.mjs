// Settings of the Bot a developer works in, and programs and settings in their
// home, stay out of the records of the TypeScript sources and of the Rust tests
// that are compared with them.
import { mkdtempSync, rmSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const PRIVATE = /^(?:TAROBOT|TAROCUB|CLAUDE|ANTHROPIC|OPENAI|CODEX|GEMINI|KIMI|DEEPSEEK|PI|ASR)_/i;

export function isolatedEnvironment() {
  const home = mkdtempSync(path.join(os.tmpdir(), 'tb-worker-home-'));
  process.once('exit', () => rmSync(home, { recursive: true, force: true }));
  const inherited = Object.fromEntries(Object.entries(process.env).filter(([name]) => !PRIVATE.test(name)));
  return {
    CARGO_HOME: path.join(os.homedir(), '.cargo'),
    RUSTUP_HOME: path.join(os.homedir(), '.rustup'),
    // Texts and schedules name the zone of the computer.
    ...inherited, TZ: 'Asia/Shanghai', HOME: home, USERPROFILE: home,
  };
}
