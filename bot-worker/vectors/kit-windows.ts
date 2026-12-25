// What the original starts on Windows, for crates/engine-kit/tests/windows.rs.
// Run: npx tsx bot-worker/vectors/kit-windows.ts
// It loads spawnEngine and cross-spawn with process.platform "win32", then
// gives them Windows paths, a made-up disk and a spawn that only records.
import childProcess from "node:child_process";
import { EventEmitter } from "node:events";
import fs from "node:fs";
import { syncBuiltinESMExports } from "node:module";
import path from "node:path";

const define = (target: object, name: string, value: unknown) => Object.defineProperty(target, name, { value, configurable: true, writable: true, enumerable: true });
const output = path.resolve("bot-worker/vectors/kit-windows.json");
const real = { platform: process.platform, writeFileSync: fs.writeFileSync };
define(process, "platform", "win32");
const { spawnEngine } = await import("../../src/runtime/engine-process.ts");

let state = 1214;
const random = (below: number) => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return Math.floor(state / 2 ** 32 * below); };
const pick = <T>(list: readonly T[]) => list[random(list.length)]!;

const npm = (entry: string) => `@ECHO off\r\nGOTO start\r\n:start\r\n"%_prog%"  "%dp0%\\${entry}" %*\r\n`;
const desktopShim = ["@echo off", "setlocal DisableDelayedExpansion", 'set "ELECTRON_RUN_AS_NODE=1"',
  '"%~dp0..\\..\\..\\..\\DeepSeek Harness.exe" --expose-internals "%~dp0..\\..\\..\\app.asar\\dsh\\node_modules\\@deepseek-ai\\dsh-desktop-host\\lib\\cli.js" %*', "exit /b %errorlevel%", ""].join("\r\n");
/** `null` is a directory. */
const disk: Record<string, string | null> = {
  "C:\\work": null, "C:\\work\\sub dir": null, "C:\\work\\only-here.exe": "", "C:\\work\\sub dir\\inner.cmd": "@echo off", "C:\\work\\plain.bat": "",
  "C:\\npm\\tool": "#!/bin/sh\nexec node\n", "C:\\npm\\tool.cmd": npm("node_modules\\tool\\cli.js"), "C:\\npm\\tool.ps1": "", "C:\\npm\\node_modules\\tool\\cli.js": "",
  "C:\\npm\\gone.cmd": npm("node_modules\\gone\\cli.js"), "C:\\npm\\big.cmd": npm("node_modules\\tool\\cli.js") + " ".repeat(16384),
  "C:\\npm\\up.cmd": '"%~dp0/../npm/node_modules/tool/cli.js" %*',
  "C:\\bin dir\\plain.exe": "", "C:\\bin dir\\batch.bat": "@echo off", "C:\\bin dir\\own launcher.cmd": "@echo off\r\nstart", "C:\\bin dir\\script.ps1": "", "C:\\bin dir\\a.b.exe": "",
  "C:\\bin dir\\com.com": "", "C:\\bin dir\\100%PATH%.cmd": "", "C:\\bin dir\\R&D(1)^.cmd": "", "C:\\bin dir\\directory.exe": null,
  "C:\\scripts\\envjs": "#!/usr/bin/env node\nconsole.log(1)\n", "C:\\scripts\\envjs.js": "#!/usr/bin/env node\nconsole.log(1)\n", "C:\\scripts\\bash.sh": "#! /bin/bash -e -u\n", "C:\\scripts\\py.py": "#!/usr/bin/python3\r\n",
  "C:\\scripts\\envonly.x": "#!/usr/bin/env\n", "C:\\scripts\\text.txt": "no shebang", "C:\\scripts\\batch.x": "#!/bin/own launcher\n", "C:\\scripts\\toolrun.x": "#!/usr/bin/tool\n",
  "C:\\node\\node.exe": "", "C:\\git\\bash.exe": "", "C:\\odd.;x\\semi.cmd": "",
  "C:\\DS\\DeepSeek Harness.exe": "", "C:\\DS\\resources\\app.asar": "", "C:\\DS\\resources\\dsh\\x\\bin\\dsh.cmd": desktopShim, "C:\\other\\dsh.cmd": desktopShim, "C:\\DS\\resources\\dsh\\x\\bin\\other.cmd": desktopShim,
};
const files = new Map(Object.entries(disk).map(([name, body]) => [name.toLowerCase(), body]));
for (const name of [...files.keys()]) for (let dir = path.win32.dirname(name); !files.has(dir); dir = path.win32.dirname(dir)) files.set(dir, null);
let cwd = "C:\\work";
const find = (file: unknown) => {
  const name = path.win32.resolve(cwd, String(file)).toLowerCase();
  if (!files.has(name)) throw Object.assign(new Error("ENOENT"), { code: "ENOENT" });
  return files.get(name)!;
};
const stat = (file: unknown) => { const body = find(file); return { isFile: () => body !== null, isDirectory: () => body === null, isSymbolicLink: () => false, size: body === null ? 0 : Buffer.byteLength(body) }; };
let opened: string;
let started: { program: string; args: string[]; options: any } | undefined;
const { win32 } = path;
Object.assign(path, win32);
Object.assign(fs, {
  statSync: stat, accessSync: (file: unknown) => { find(file); },
  readFileSync: (file: unknown) => { const body = find(file); if (body === null) throw new Error("EISDIR"); return body; },
  openSync: (file: unknown) => { opened = find(file) ?? ""; return 99; }, closeSync: () => {},
  readSync: (_: number, buffer: Buffer) => buffer.write(opened),
});
define(childProcess, "spawn", (program: string, args: string[], options: any) => { started = { program, args, options }; return new EventEmitter(); });
syncBuiltinESMExports();
define(process, "cwd", () => cwd);
define(process, "chdir", (dir: string) => { if (stat(dir).isFile()) throw new Error("ENOTDIR"); cwd = win32.resolve(cwd, dir); });
define(process, "execPath", "C:\\node\\node.exe");

const PATH = 'C:\\npm;"C:\\bin dir";;C:\\scripts;sub dir;C:\\git;C:\\node;C:\\missing';
const envs: Array<Record<string, string> | null> = [
  { PATH }, { Path: PATH, PATHEXT: ".COM;.EXE;.BAT;.CMD;.JS" }, { path: "C:\\bin dir;C:\\npm", pathext: ".cmd;.exe" }, { Path: "C:\\npm", PATH: "C:\\bin dir;C:\\scripts" },
  { PATH, PATHEXT: ".PS1;.CMD" }, { PATH, PATHEXT: ";.EXE" }, { PATH, PATHEXT: "" }, { PATH: "" }, {}, null,
];
const commands = [
  "tool", "tool.cmd", "TOOL.CMD", "C:\\npm\\tool", "C:\\npm\\tool.cmd", "C:/npm/tool.cmd", "gone", "big", "up", "plain", "plain.exe", "plain.bat", "batch", "batch.bat", "batch.bat. ", "batch.", "own launcher",
  "C:\\bin dir\\own launcher.cmd", '"own launcher.cmd"', '"C:\\bin dir\\own launcher.cmd"', "C:\\bin dir\\own launcher.cmd ", "script", "script.ps1", "C:\\npm\\tool.ps1", "a.b", "a.b.exe", "com", "100%PATH%", "R&D(1)^.cmd", "directory", "directory.exe",
  "envjs", "envjs.js", "C:\\scripts\\envjs", "C:\\scripts\\envjs.js", "bash.sh", "py.py", "envonly.x", "text.txt", "batch.x", "toolrun.x", "only-here", "only-here.exe", "inner", "sub dir\\inner", "./only-here.exe", ".\\sub dir\\inner.cmd", "sub dir/inner.cmd", "..\\npm\\tool.cmd",
  "dsh", "C:\\DS\\resources\\dsh\\x\\bin\\dsh.cmd", "c:\\ds\\resources\\DSH\\x\\bin\\DSH.CMD", "C:\\other\\dsh.cmd", "C:\\DS\\resources\\dsh\\x\\bin\\other.cmd",
  "missing", "missing.cmd", "missing.exe", "C:\\missing\\x.exe", "C:\\missing\\x.cmd ", "", " ", " tool ", "no\nline", "node", "ünï", "semi",
];
const pieces = ["a", "word", " ", "  ", '"', "\\", "\\\\", "%", "%PATH%", "^", "&", "|", "<", ">", "(", ")", "!", "*", "?", ",", ";", "=", "'", "`", "[", "]", "/", "-", "--x", "\t", "汉🙂", "C:\\a b\\", "$HOME", "~", "{}", "#", "@", ":", "."];
const argument = () => Array.from({ length: random(6) }, () => pick(pieces)).join("");
const cases: unknown[] = [];
let electron = false;
function record(command: string, env: Record<string, string> | null, directory: string | null, own: Record<string, string>, args: string[]) {
  started = undefined;
  define(process, "env", { ...own });
  define(process, "versions", electron ? { ...process.versions, electron: "39" } : { node: "24" });
  let result: unknown;
  try {
    const child = spawnEngine(command, args, { cwd: directory ?? undefined, env: env ?? undefined });
    const { program, args: line, options } = started!;
    const asNode = options.env !== undefined && options.env.ELECTRON_RUN_AS_NODE === "1";
    if (options.shell !== false || options.windowsHide !== true) throw new Error("unexpected options");
    let failure: any;
    child.on("error", error => { failure = error; });
    child.emit("exit", 1, null);
    result = { program, args: line, verbatim: options.windowsVerbatimArguments === true, asNode, missing: failure ? [failure.message, failure.path, failure.spawnargs] : null };
  } catch (error) { result = { failed: (error as Error).message, type: (error as Error).name }; }
  cases.push([command, env, directory, own, electron, args, result]);
}
const owns = [{ comspec: "C:\\Windows\\cmd.exe", PATH, PATHEXT: ".COM;.EXE;.BAT;.CMD" }, { PATH: "C:\\git" }];
for (const command of commands) for (const env of envs) record(command, env, pick([null, null, "C:\\work\\sub dir", "sub dir", "C:\\none"]), pick(owns), pick([[], ["a b"], ["--x", "50%", 'q"q']]));
for (const command of commands) { electron = true; record(command, envs[0]!, null, owns[0]!, ["x"]); electron = false; }
for (let count = 0; count < 700; count++) record(pick(["batch", "own launcher", "text.txt", "envjs", "missing", "plain", "script", "R&D(1)^.cmd"]), envs[0]!, null, owns[0]!, Array.from({ length: 1 + random(3) }, argument));
for (const args of [["a\nb"], ["a\r"], ["ok", "\n"]]) for (const command of ["batch", "missing", "plain", "tool", "script"]) record(command, envs[0]!, null, owns[0]!, args);

define(process, "platform", real.platform);
real.writeFileSync(output, `${JSON.stringify({ disk: Object.fromEntries(files), cases })}\n`);
process.stdout.write(`${cases.length} cases\n`);
