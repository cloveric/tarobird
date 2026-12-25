// Expected results of paths and executable discovery on every platform, for
// crates/engine-kit/tests/programs.rs. Run: npx tsx bot-worker/vectors/kit-programs.ts
import fs, { writeFileSync } from "node:fs";
import { syncBuiltinESMExports } from "node:module";
import path from "node:path";

const undef = (value: unknown) => value === undefined ? { $undefined: true } : value;
let state = 77001;
const random = (below: number) => { state = (Math.imul(state, 1664525) + 1013904223) >>> 0; return Math.floor(state / 2 ** 32 * below); };
const pick = <T>(list: readonly T[]) => list[random(list.length)]!;

// Files that exist are listed; everything else is missing.
const files = new Set<string>();
const { accessSync, statSync } = fs;
const missing = () => { throw Object.assign(new Error("ENOENT"), { code: "ENOENT" }); };
const ours = (file: unknown) => typeof file === "string" && !file.includes("tb-rust");
fs.accessSync = ((file: string, mode?: number) => ours(file) ? files.has(file) || missing() : accessSync(file, mode)) as never;
fs.statSync = ((file: string, options?: never) => ours(file) ? files.has(file) ? { isFile: () => true } : missing() : statSync(file, options)) as never;
syncBuiltinESMExports();
const { executableCandidates, resolveEngineExecutable } = await import("../../src/runtime/engine-process.ts");
const { resolvePiExecutable, resolvePiLaunchCommand } = await import("../../src/runtime/pi-executable.ts");
const { ompAgentDir, ompNativeSessionsDir, resolveOmpExecutable } = await import("../../src/runtime/omp-executable.ts");
const { opencodeConfigDir, resolveOpenCodeExecutable } = await import("../../src/runtime/opencode-executable.ts");
const { resolveDeepSeekExecutable } = await import("../../src/runtime/deepseek-executable.ts");
const { expandPiPath } = await import("../../src/codex/pi-session-store.ts");

const pieces = ["", ".", "..", "/", "//", "a", "b.c", ".hidden", "..x", "a.", "汉字", "C:", "c:\\", "\\", "\\\\", "\\\\server\\share", "//srv/share/x", "D:x", "x/../..", "./a//b/", "file.tar.gz", "a\\..\\b", "Z:/q"];
const paths: unknown[] = [];
// Results for a drive without a root contain the working directory.
const started = process.cwd();
process.chdir("/");
for (const [name, p] of [["posix", path.posix], ["win32", path.win32]] as const) {
  const texts = new Set(pieces);
  while (texts.size < 400) texts.add(Array.from({ length: 1 + random(4) }, () => pick(pieces)).join(pick(["", "/", "\\"])));
  for (const text of texts) {
    const other = pick([...texts]);
    paths.push({ name, text, other, normalize: p.normalize(text), dirname: p.dirname(text), basename: p.basename(text), extname: p.extname(text), absolute: p.isAbsolute(text), join: p.join(text, other), join3: p.join("root", text, "", other),
      // From a fixed place, so that the result does not depend on this process.
      resolve: name === "posix" ? p.resolve("/base/dir", text, other) : p.resolve("C:\\base\\dir", text, other), relative: name === "posix" ? p.relative(p.resolve("/base", text), p.resolve("/base", other)) : p.relative(p.resolve("C:\\base", text), p.resolve("C:\\base", other)) });
  }
}

process.chdir(started);

const posixPlaces = ["/usr/bin", "/bin", "/opt/homebrew/bin", "/usr/local/bin", path.posix.join("/", "home", "linuxbrew", ".linuxbrew", "bin"), "/snap/bin", "/var/lib/snapd/snap/bin", "/h/u/.opencode/bin", "/h/u/.bun/bin", "/h/u/.local/bin", "/h/u/.omp/bin", "/h/u/.pi/agent/bin", "/bun/bin", "/agent/bin", "/p one", "rel/bin"];
const posixFiles = [...posixPlaces.flatMap(dir => ["pi", "omp", "opencode", "dsh"].map(name => `${dir}/${name}`)), "/usr/share/opencode/opencode-cli", "/opt/OpenCode/resources/opencode-cli", "/Applications/OpenCode.app/Contents/Resources/opencode-cli", "/h/u/Applications/OpenCode.app/Contents/Resources/opencode-cli"];
const winPlaces = ["C:\\bin", "C:\\Users\\a\\AppData\\Roaming\\npm", "D:\\Roam\\npm", "C:\\Users\\a\\.bun\\bin", "C:\\Users\\a\\.local\\bin", "C:\\Users\\a\\.omp\\bin", "C:\\Users\\a\\.opencode\\bin", "C:\\Users\\a\\.pi\\agent\\bin", "C:\\Users\\a\\scoop\\shims", "C:\\Users\\a\\AppData\\Local\\opencode\\bin", "C:\\Users\\a\\AppData\\Local\\Programs\\OpenCode", "E:\\Apps\\oc", "rel", "\\rooted", "\\\\srv\\share\\bin"];
const winFiles = [...winPlaces.flatMap(dir => ["pi.cmd", "pi.exe", "omp.exe", "omp.cmd", "omp.ps1", "opencode.exe", "opencode.cmd", "opencode.EXE", "opencode.ps1", "dsh.cmd", "dsh.CMD", "resources\\opencode-cli.exe", "opencode-cli.exe"].map(name => `${dir}\\${name}`)),
  ...["ai.opencode.desktop", "@opencodedesktop", "OpenCode"].flatMap(folder => ["opencode-cli.exe", "resources\\opencode-cli.exe"].map(file => `C:\\Users\\a\\AppData\\Local\\Programs\\${folder}\\${file}`)), "C:\\Users\\a\\AppData\\Local\\Programs\\DeepSeek Harness\\resources\\runtime\\cli\\bin\\dsh.cmd"];
const programs: unknown[] = [];
for (let round = 0; round < 1500; round++) {
  const platform = pick(["darwin", "linux", "win32", "win32", "freebsd"] as const), windows = platform === "win32";
  files.clear();
  const known = windows ? winFiles : posixFiles;
  for (let count = pick([0, 1, 1, 2, 3, 6, 12, 25]); count > 0; count--) files.add(pick(known));
  const env: Record<string, string> = {};
  const set = (name: string, values: string[], chance = 2) => { if (random(chance) === 0) env[windows && random(4) === 0 ? pick([name.toLowerCase(), name[0] + name.slice(1).toLowerCase()]) : name] = pick(values); };
  const listed = () => Array.from({ length: random(5) }, () => pick([...(windows ? winPlaces : posixPlaces), "", windows ? '"C:\\bin"' : '"/p one"'])).join(windows ? ";" : ":");
  if (random(6)) env[windows && random(2) ? "Path" : "PATH"] = listed();
  if (windows) { set("PATHEXT", [".COM;.EXE;.BAT;.CMD", ".exe;.cmd;.ps1;bad;.x-y", "", ".CMD"]); if (random(5)) env.USERPROFILE = pick(["C:\\Users\\a", "C:\\Users\\a", "C:\\Users\\a", "\\u", "u", "C:\\bad\npath", ""]); set("APPDATA", ["D:\\Roam", "C:\\Users\\a\\AppData\\Roaming", "", "\\x"]); set("LOCALAPPDATA", ["C:\\Users\\a\\AppData\\Local", "", "rel"]); }
  else if (random(5)) env.HOME = pick(["/h/u", "/h/u", "/h/u", "h", "", "/bad\npath"]);
  set("BUN_INSTALL", windows ? ["C:\\Users\\a\\.bun", "bun"] : ["/bun", "bun"], 4);
  set("PI_CODING_AGENT_DIR", windows ? ["C:\\Users\\a\\.pi\\agent", "x"] : ["/agent", "rel"], 4);
  for (const name of ["PI_EXECUTABLE", "OMP_EXECUTABLE", "OPENCODE_EXECUTABLE", "DSH_EXECUTABLE"]) set(name, [' "C:\\my files\\x.cmd" ', "/opt/x", "", " ", '"', '""'], 12);
  const command = pick(["pi", "omp", "opencode", "dsh", '"pi"', " omp ", "", "a/b", "a\\b", "C:\\bin\\pi.cmd", "/usr/bin/pi", "bad\nname", "pi.exe"]);
  programs.push({ platform, env, files: [...files], command, pi: resolvePiExecutable(env, platform), omp: resolveOmpExecutable(env, platform), opencode: resolveOpenCodeExecutable(env, platform), deepseek: resolveDeepSeekExecutable(env, platform),
    launch: undef(resolvePiLaunchCommand(command, env, platform)), found: undef(resolveEngineExecutable(command, env, platform)), candidates: executableCandidates(command, env, platform) });
}

const expansions: unknown[] = [];
const values = ["~", "~/", "~/a/../b", "~\\x\\y", "~user", "/c/x/y", "/C", "/c", "/mnt/d/a b", "/MNT/d", "/cygdrive/e/", "/cygdrive/e", "/mnt/", "/mnt", "/m/nt", "/tmp/x", "//c/x", "/c\\x", "/c/x\ny", "file:///tmp/a%20b", "file:///C:/a/b", "file:///c%3A/a", "file://localhost/x", "file://host/share/x", "file:///a%2Fb", "file:///a%5Cb", "file:///%E6%B1%89", "file:///%zz", "file:///%ff", "file://", "file:///", "FILE:///x", "file:/x", "rel/a", "", "./x", "file:///a/../b?x#y", "file:///汉"];
const realPlatform = process.platform;
for (const platform of ["darwin", "win32"]) {
  Object.defineProperty(process, "platform", { value: platform });
  // On a real Windows `node:path` is `path.win32`.
  const join = path.join; if (platform === "win32") path.join = path.win32.join;
  for (const value of values) {
    // fileURLToPath asks for the real platform; only the plain forms are comparable here.
    if (platform === "win32" && value.startsWith("file:///") && realPlatform !== "win32") continue;
    if (platform === "win32" && value.startsWith("file://") && realPlatform !== "win32") continue;
    expansions.push({ platform, value, home: platform === "win32" ? "C:\\Users\\a" : "/h/u", out: expandPiPath(value, platform === "win32" ? "C:\\Users\\a" : "/h/u") });
  }
  path.join = join;
}
Object.defineProperty(process, "platform", { value: realPlatform });

const dirs: unknown[] = [];
for (let round = 0; round < 250; round++) {
  const env: Record<string, string> = {};
  for (const [name, list] of [["PI_CONFIG_DIR", ["/cfg", "~/cfg", " ", "rel"]], ["OMP_CONFIG_DIR", ["/omp", " ~ "]], ["OMP_PROFILE", ["work", "a..b", "bad name", "x".repeat(65), " p1 "]], ["PI_CODING_AGENT_DIR", ["/agent/", "~/agent", "file:///agent%20x", "sub/dir"]], ["OPENCODE_CONFIG_DIR", ["/oc", "", "oc"]], ["XDG_CONFIG_HOME", ["/xdg", "~/x", "x"]]] as const) if (random(3) === 0) env[name] = pick(list);
  const cwd = pick(["/work/space", "/work/space/../x"]);
  dirs.push({ env, cwd, agent: ompAgentDir(env, "/h/u", cwd), sessions: ompNativeSessionsDir(env, "/h/u", cwd), opencode: opencodeConfigDir(env, "/h/u", cwd) });
}
writeFileSync(new URL("./kit-programs.json", import.meta.url), JSON.stringify({ paths, programs, expansions, dirs }).replaceAll("/home/", "/home\\/") + "\n");
console.log(paths.length, programs.length, expansions.length, dirs.length);
