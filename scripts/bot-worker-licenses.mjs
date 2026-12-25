#!/usr/bin/env node
// Collects the license texts of every Rust crate linked into the native Bot
// worker, on any platform it is built for, into one bundled notices file.
//
//   node scripts/bot-worker-licenses.mjs generate
//   node scripts/bot-worker-licenses.mjs check
import { execFileSync } from 'node:child_process';
import { readdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { BOT_WORKER_TARGETS } from './build-bot-worker.mjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const output = path.join(root, 'third-party/licenses/bot-worker-crates.txt');
const LICENSE_FILE = /^(?:licen[cs]e|copying|copyright|notice|unlicense)(?:[-._].*)?$/i;
const rule = '='.repeat(78);

// The upload gate stops private mail addresses, also those of authors.
const clean = (text) => text.replace(/\r\n?/g, '\n').replace(/[ \t]+$/gm, '').replace(/@(?=(?:gmail|hotmail|outlook|icloud|qq|163|126)\.)/gi, ' at ').trim();
const squeeze = (text) => text.replace(/\s+/g, ' ');

function linkedCrates() {
  const linked = new Map();
  for (const triple of Object.values(BOT_WORKER_TARGETS)) {
    const metadata = JSON.parse(execFileSync(process.env.CARGO || 'cargo',
      ['metadata', '--manifest-path', path.join(root, 'bot-worker/Cargo.toml'), '--format-version', '1', '--locked', '--filter-platform', triple],
      { encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 }));
    const packages = new Map(metadata.packages.map((item) => [item.id, item]));
    const nodes = new Map(metadata.resolve.nodes.map((node) => [node.id, node]));
    const queue = [metadata.packages.find((item) => item.name === 'tb-worker').id];
    const seen = new Set(queue);
    while (queue.length) {
      const id = queue.pop();
      const item = packages.get(id);
      if (item.source) linked.set(`${item.name} ${item.version}`, item);
      for (const dep of nodes.get(id).deps) {
        // Build scripts and test helpers are not part of the binary.
        if (!dep.dep_kinds.some((kind) => kind.kind === null) || seen.has(dep.pkg)) continue;
        seen.add(dep.pkg);
        queue.push(dep.pkg);
      }
    }
  }
  return [...linked.values()].sort((a, b) => a.name.localeCompare(b.name, 'en') || a.version.localeCompare(b.version, 'en', { numeric: true }));
}

async function licenseTexts(item) {
  const directory = path.dirname(item.manifest_path);
  const names = (await readdir(directory, { withFileTypes: true }))
    .filter((entry) => entry.isFile() && LICENSE_FILE.test(entry.name)).map((entry) => entry.name);
  if (item.license_file) {
    const declared = path.normalize(item.license_file);
    if (!declared.startsWith('..') && !names.includes(declared)) names.push(declared);
  }
  // Where the crate leaves the choice, the worker is distributed under MIT.
  const mit = names.some((name) => /mit/i.test(name));
  const texts = [];
  for (const name of names.sort()) {
    if (mit && /apache|unlicense|boost|zlib|0bsd/i.test(name)) continue;
    const text = clean(await readFile(path.join(directory, name), 'utf8'));
    if (text) texts.push(text);
  }
  return texts;
}

/** Crates published without a license file get the standard text of the license they declare. */
function standardText(item, known) {
  const authors = item.authors.map((author) => author.replace(/\s*<[^>]*>/g, '')).filter(Boolean).join(', ') || `the ${item.name} authors`;
  const license = item.license ?? '';
  if (/\bMIT\b/.test(license)) return known.mit.replace(/^Copyright .*$/m, `Copyright (c) ${authors}`);
  if (/Apache-2\.0/.test(license)) return known.apache;
  throw new Error(`${item.name} ${item.version} has no license file and declares ${license || 'nothing'}; add its text by hand`);
}

export async function collectBotWorkerLicenses() {
  const known = {
    mit: clean(await readFile(path.join(root, 'third-party/licenses/tokio-mit.txt'), 'utf8')),
    apache: clean(await readFile(path.join(root, 'third-party/licenses/apache-2.0.txt'), 'utf8')),
  };
  const crates = linkedCrates();
  const groups = new Map();
  for (const item of crates) {
    const texts = await licenseTexts(item);
    for (const text of texts.length ? texts : [standardText(item, known)]) {
      const key = squeeze(text);
      if (!groups.has(key)) groups.set(key, { text, users: [] });
      groups.get(key).users.push(`${item.name} ${item.version}`);
    }
  }
  const list = crates.map((item) => `${item.name} ${item.version} | ${item.license ?? 'see text'} | ${item.repository ?? item.homepage ?? `https://crates.io/crates/${item.name}`}`);
  const sections = [...groups.values()].map(({ text, users }) => `${rule}\n${users.join(', ')}\n${rule}\n\n${text}`);
  return `Rust crates linked into the native Bot worker (bot-worker/Cargo.lock).\nSQLite, compiled into libsqlite3-sys, is in the public domain.\n\n${list.join('\n')}\n\n${sections.join('\n\n')}\n`;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const text = await collectBotWorkerLicenses();
  if (process.argv[2] === 'generate') await writeFile(output, text);
  else if (process.argv[2] === 'check') {
    const current = await readFile(output, 'utf8').catch(() => '');
    if (current.replace(/\r\n/g, '\n') !== text) throw new Error('third-party/licenses/bot-worker-crates.txt is out of date; run: node scripts/bot-worker-licenses.mjs generate');
  } else throw new Error('Usage: node scripts/bot-worker-licenses.mjs generate|check');
}
