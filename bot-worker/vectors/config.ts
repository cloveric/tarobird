// Expected results from the original settings file code, for
// crates/config/src/vectors_tests.rs. Run: node_modules/.bin/tsx bot-worker/vectors/config.ts
import { EFFORTS, ENGINES, EXTRA, FIELDS, MODELS, config, emptyHome, logged, outcome, random, save } from "./config-lib.js";
import fs, { mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { syncBuiltinESMExports } from "node:module";
import path from "node:path";

const instance = await import("../../src/state/instance-config.js");
const { ConfigFileSchema } = await import("../../src/state/config-file-schema.js");
const settings = await import("../../src/config.js");
const filePaths = await import("../../src/runtime/file-paths.js");
const { resolvePiExecutable, resolvePiLaunchCommand } = await import("../../src/runtime/pi-executable.js");
const { resolveOmpExecutable, resolveOmpLaunchCommand, ompAgentDir, ompNativeSessionsDir } = await import("../../src/runtime/omp-executable.js");
const { resolveOpenCodeExecutable, resolveOpenCodeLaunchCommand, opencodeConfigDir } = await import("../../src/runtime/opencode-executable.js");
const { resolveDeepSeekExecutable } = await import("../../src/runtime/deepseek-executable.js");

type Json = any;
const root = path.join(emptyHome, "bot");
mkdirSync(root);
const file = path.join(root, "config.json");
const hide = (text: string) => text.replaceAll(file, "$P");

// ---- reading ------------------------------------------------------------
const rng = random(20261225);
const texts: string[] = [
  "", " ", "null", "[]", "3", "\"text\"", "true", "{", "{bad", "{}", "{\"a\":1,}", "\ufeff{}", "{\"engine\":\"claude\",\"engine\":\"kimi\",\"model\":\"m\"}",
  "{\"budgetUsd\":1e400,\"x\":[1e400,-1e400],\"model\":\"m\"}", "{\"big\":12345678901234567890,\"neg\":-9007199254740993,\"model\":\"m\",\"f\":1.50,\"e\":1E3,\"z\":-0.0}", "{\"steerWindowSeconds\":3.0,\"verbosity\":2.0,\"groupMode\":{\"allowedChatIds\":[4.0]}}",
  "{\"engine\":\"pi\",\"role\":\"dispatcher\"}", "{\"engine\":\"omp\",\"role\":\"dispatcher\"}", "{\"engine\":\"custom-acp\",\"role\":\"dispatcher\"}", "{\"engine\":\"opencode\",\"role\":\"dispatcher\"}",
  "{\"larkElementStream\":false,\"elementStream\":true,\"a\":1}", "{\"larkSteerEnabled\":false,\"b\":1,\"larkSteerWindowSeconds\":9}",
];
for (const [key, values] of Object.entries(FIELDS)) for (const value of values) texts.push(JSON.stringify({ [key]: value, keep: 1 }));
for (const engine of ENGINES) for (const effort of EFFORTS) texts.push(JSON.stringify({ engine, effort, model: rng.pick(MODELS) }));
for (const extra of EXTRA) texts.push(JSON.stringify({ model: "m", [extra[0]]: extra[1], engine: "codex" }));
for (let index = 0; index < 400; index += 1) {
  const text = JSON.stringify(config(rng), null, rng.pick([0, 2]));
  // Now and then a file that was cut off or has a byte too many.
  texts.push(rng.chance(0.06) ? text.slice(0, Math.floor(rng.next() * text.length)) : rng.chance(0.03) ? `${text}}` : text);
}
const defaults = JSON.parse(JSON.stringify(instance.DEFAULT_INSTANCE_CONFIG));
const read: Json[] = [];
for (const text of texts) {
  writeFileSync(file, text);
  const plain = await logged(() => instance.readValidatedConfigFile(file));
  const loaded = JSON.parse(JSON.stringify((await logged(() => instance.loadInstanceConfig(root))).value));
  delete loaded.meeting;
  for (const key of Object.keys(loaded)) if (JSON.stringify(loaded[key]) === JSON.stringify(defaults[key])) delete loaded[key];
  const strict = await outcome(async () => (await logged(() => instance.readValidatedConfigFile(file, { forExecution: true }))).value);
  const budget = await outcome(async () => (await logged(() => instance.readValidatedConfigFile(file, { forExecution: true, requireValidBudget: true }))).value);
  const budgetOnly = await outcome(async () => (await logged(() => instance.readValidatedConfigFile(file, { requireValidBudget: true }))).value);
  const result = JSON.stringify(plain.value);
  const short = (entry: Json) => "error" in entry ? (/^EngineConfigError: engine_config_unreadable: Bot (configuration is unreadable|budget)/.exec(entry.error)?.[1] ?? entry.error) : JSON.stringify(entry.ok) === result ? 1 : JSON.stringify(entry.ok);
  read.push([text, result, plain.log.map(hide), loaded, short(strict), short(budget), short(budgetOnly)]);
}

// ---- changing -----------------------------------------------------------
const write: Json[] = [];
const change = (from: ReturnType<typeof random>): Json => {
  const kind = from.next();
  if (kind < 0.5) return ["engine", from.pick(ENGINES)];
  if (kind < 0.7) return ["approval", from.pick(["normal", "full-auto", "bypass"])];
  const key = from.pick([...Object.keys(FIELDS), "5", "note"]);
  return kind < 0.85 ? ["set", key, FIELDS[key] ? from.pick(FIELDS[key]!) : from.pick([1, "t", { 2: 1, 1: 2 }])] : ["delete", key];
};
const starts = [undefined, ...texts.filter((_, index) => index < 22 || index % 5 === 0)];
for (const text of starts) {
  rmSync(root, { recursive: true, force: true });
  mkdirSync(root);
  if (text !== undefined) writeFileSync(file, text);
  const steps: Json[] = [];
  for (let count = 0; count < 3; count += 1) {
    const step = change(rng);
    const { value, log } = await logged(() => outcome(() => step[0] === "approval" ? instance.updateInstanceApprovalMode(root, step[1]) : instance.updateInstanceConfig(root, (current): Json => {
      if (step[0] === "engine") return instance.applyEngineSelection(current, step[1]).clearedModel;
      if (step[0] === "set") current[step[1]] = step[2];
      else delete current[step[1]];
    })));
    const backups = readdirSync(root).filter(name => name.endsWith(".bak")).map(name => readFileSync(path.join(root, name), "utf8"));
    steps.push([...step.slice(0, 1), step.slice(1), "error" in value ? value.error : [value.ok ?? null], fs.existsSync(file) ? readFileSync(file, "utf8") : null, backups.length, log.map(hide)]);
  }
  write.push([text ?? null, steps]);
}

// ---- efforts ------------------------------------------------------------
const models = [undefined, ...MODELS, "claude-haiku-4-5-20251001", "us.anthropic.claude-haiku-4-5-20251001-v1:0", "claude-3-5-haiku-20241022", "claude-3-haiku-20240307", "claude-haiku-3-5", "haiku[1m]", "claude-haiku-5-5", "claude-sonnet-4-5", "claude-sonnet-4-6", "claude-opus-4-20250514", "claude-opus-4-0", "claude-opus-4", "claude-opus-4-1", "claude-opus-5-5[1m]", "claude-3-opus-20240229", "claude-opus-3", "x[1M]"];
const effort: Json[] = [], overrides: Json[] = [];
for (const engine of ENGINES) for (const model of models) {
  effort.push([engine, model ?? null, EFFORTS.map(level => instance.getEngineEffortValidationError(engine, level, model) ?? null), (["max", "x"] as const).map(level => instance.unsupportedEngineEffortError(engine, level, model).message)]);
  if (model && !MODELS.slice(0, 8).includes(model)) continue;
  for (const requested of [undefined, {}, { model: "" }, { model: rng.pick(MODELS) }, { effort: rng.pick(EFFORTS) }, { model: rng.pick(MODELS), effort: rng.pick(EFFORTS) }]) {
    const configured = { model, effort: rng.pick([undefined, "", "weird", ...EFFORTS]) };
    overrides.push([engine, configured, requested ?? null, await outcome(() => instance.resolveEngineOverride(engine, configured, requested as Json))]);
  }
}
const inputs = [undefined, ...ENGINES].flatMap(engine => [" opus [1M] ", "opus  [1m]", "a b [1m]", "opus[1m]", " gpt x "].map(model => [engine ?? null, model, instance.normalizeModelCommandInput(engine, model)]));

// ---- programs, with a made-up disk --------------------------------------
const disk = new Set<string>();
const real = { accessSync: fs.accessSync, statSync: fs.statSync, existsSync: fs.existsSync };
const pretend = (on: boolean) => {
  Object.assign(fs, on ? {
    accessSync: (name: string) => { if (!disk.has(String(name))) throw Object.assign(new Error("ENOENT"), { code: "ENOENT" }); },
    statSync: () => ({ isFile: () => true }), existsSync: (name: string) => disk.has(String(name)),
  } : real);
  syncBuiltinESMExports();
};
const programs: Json[] = [], launches: Json[] = [];
const place: Record<string, { env: Record<string, string>[]; files: string[] }> = {
  win32: {
    env: [
      { USERPROFILE: "C:\\Users\\a", APPDATA: "C:\\Users\\a\\AppData\\Roaming", LOCALAPPDATA: "C:\\Users\\a\\AppData\\Local", PATH: "D:\\tools;C:\\Users\\a\\AppData\\Local\\Programs\\OpenCode;\"E:\\q x\";rel" },
      { UserProfile: "C:\\Users\\a", Path: "C:\\bin", PATHEXT: ".EXE;.CMD;bad;.ps1", BUN_INSTALL: "D:\\bun" }, { USERPROFILE: "\\Users\\a", APPDATA: "\\rooted", LOCALAPPDATA: "relative" }, { USERPROFILE: "C:\\Users\\a", APPDATA: "", LOCALAPPDATA: "\\\\server\\share\\local" },
      { PI_CODING_AGENT_DIR: "D:\\agent", USERPROFILE: "C:\\Users\\a", PATH: "" }, {},
    ],
    files: [
      "D:\\tools\\pi.CMD", "D:\\tools\\omp.EXE", "D:\\tools\\opencode.CMD", "D:\\tools\\dsh.CMD", "rel\\pi.EXE", "rel\\dsh.EXE", "rel\\opencode.EXE", "E:\\q x\\omp.BAT", "C:\\bin\\opencode.EXE", "C:\\bin\\resources\\opencode-cli.exe",
      "C:\\Users\\a\\AppData\\Roaming\\npm\\pi.cmd", "C:\\Users\\a\\AppData\\Roaming\\npm\\omp.cmd", "C:\\Users\\a\\AppData\\Roaming\\npm\\dsh.cmd", "C:\\Users\\a\\AppData\\Roaming\\npm\\opencode.cmd", "C:\\Users\\a\\.pi\\agent\\bin\\pi.cmd", "D:\\agent\\bin\\pi.cmd",
      "D:\\bun\\bin\\omp.exe", "D:\\bun\\bin\\opencode.exe", "C:\\Users\\a\\.bun\\bin\\omp.exe", "C:\\Users\\a\\.local\\bin\\omp.ps1", "C:\\Users\\a\\.omp\\bin\\omp.cmd", "C:\\Users\\a\\.opencode\\bin\\opencode.exe",
      "C:\\Users\\a\\AppData\\Local\\Programs\\OpenCode\\opencode.EXE", "C:\\Users\\a\\AppData\\Local\\Programs\\OpenCode\\opencode.exe", "C:\\Users\\a\\AppData\\Local\\Programs\\OpenCode\\resources\\opencode-cli.exe", "C:\\Users\\a\\AppData\\Local\\Programs\\ai.opencode.desktop\\opencode-cli.exe",
      "C:\\Users\\a\\AppData\\Local\\opencode\\bin\\opencode.exe", "C:\\Users\\a\\scoop\\shims\\opencode.cmd", "C:\\Users\\a\\AppData\\Local\\Programs\\@opencodedesktop\\resources\\opencode-cli.exe",
      "C:\\Users\\a\\AppData\\Local\\Programs\\DeepSeek Harness\\resources\\runtime\\cli\\bin\\dsh.cmd", "\\\\server\\share\\local\\Programs\\DeepSeek Harness\\resources\\runtime\\cli\\bin\\dsh.cmd",
    ],
  },
};
const unix = {
  env: [{ HOME: "/home/a", PATH: "/usr/bin:/home/a/tools:rel::" }, { HOME: "/home/a", PATH: "/usr/bin", BUN_INSTALL: "/opt/bun", PI_CODING_AGENT_DIR: "/srv/agent" }, { HOME: "relative", PATH: "rel" }, { HOME: "/home/a\u0001" }, { USERPROFILE: "/home/a" }, {}],
  files: ["pi", "omp", "opencode"].flatMap(name => ["/usr/bin/", "/home/a/tools/", "rel/", "/opt/bun/bin/", "/home/a/.bun/bin/", "/home/a/.local/bin/", "/home/a/.omp/bin/", "/home/a/.pi/agent/bin/", "/srv/agent/bin/", "/home/a/.opencode/bin/", "/opt/homebrew/bin/", "/usr/local/bin/", `${"/home"}/linuxbrew/.linuxbrew/bin/`, "/snap/bin/", "/var/lib/snapd/snap/bin/"].map(dir => dir + name))
    .concat("/usr/share/opencode/opencode-cli", "/opt/OpenCode/resources/opencode-cli", "/Applications/OpenCode.app/Contents/Resources/opencode-cli", "/home/a/Applications/OpenCode.app/Contents/Resources/opencode-cli"),
};
place.darwin = place.linux = place.freebsd = unix;
pretend(true);
for (const [platform, { env, files }] of Object.entries(place) as [NodeJS.Platform, (typeof place)[string]][]) {
  for (let index = 0; index < 160; index += 1) {
    disk.clear();
    // One file at a time first, then growing crowds.
    if (index < files.length) disk.add(files[index]!);
    else for (const name of files) if (rng.chance([0.06, 0.15, 0.4][index % 3]!)) disk.add(name);
    const variables = { ...rng.pick(env) } as Record<string, string>;
    if (rng.chance(0.08)) variables[rng.pick(["PI_EXECUTABLE", "OMP_EXECUTABLE", "OPENCODE_EXECUTABLE", "DSH_EXECUTABLE", "opencode_executable"])] = rng.pick([" \"C:\\My Tools\\x.exe\" ", "", "x", " "]);
    programs.push([platform, variables, [...disk], [resolvePiExecutable, resolveOmpExecutable, resolveOpenCodeExecutable, resolveDeepSeekExecutable].map(resolve => resolve(variables as Json, platform))]);
    const command = rng.pick(["pi", "omp", "opencode", " \"pi\" ", "", "rel/pi", "C:\\x\\pi.exe", "dir\\omp", "/usr/bin/pi", "nothing"]);
    launches.push([platform, variables, [...disk], command, [resolvePiLaunchCommand, resolveOmpLaunchCommand, resolveOpenCodeLaunchCommand].map(resolve => resolve(command, variables, platform) ?? null)]);
  }
}

// ---- places and names ----------------------------------------------------
const apps: Json[] = [];
const environment: Record<string, string[]> = {
  HOME: ["/home/a", ""], USERPROFILE: ["/users/b", ""], DSH_HOME: ["/dsh", " \"/quoted dsh\" ", "  "], TAROBOT_INSTANCE: [" bot-1 ", "bad name", ""], TAROCUB_INSTANCE: ["cub", "x".repeat(64), "x".repeat(65)], CODEX_TELEGRAM_INSTANCE: ["old"],
  TAROBOT_STATE_DIR: ["/state/x/", ""], CODEX_TELEGRAM_STATE_DIR: ["/legacy/../state"], TELEGRAM_BOT_TOKEN: ["token", ""], CODEX_EXECUTABLE: ["codex.exe", " \"/a b/codex\" ", "\"", ""], KIMI_EXECUTABLE: ["kimi-x", ""], ANTIGRAVITY_EXECUTABLE: ["\"agy x\""],
  APPDATA: ["/appdata"], PI_EXECUTABLE: ["pi-x"], OPENCODE_EXECUTABLE: ["\"/o c\""],
};
for (let index = 0; index < 150; index += 1) {
  const env = Object.fromEntries(Object.entries(environment).filter(([key]) => rng.chance(key === "HOME" ? 0.8 : 0.25)).map(([key, values]) => [key, rng.pick([values[0]!, ...values])]));
  disk.clear();
  if (rng.chance(0.4)) disk.add("/home/a/.kimi-code/bin/kimi");
  // Without a home variable the original asks the operating system.
  if (env.HOME === undefined && env.USERPROFILE === undefined && !env.DSH_HOME?.trim()) env.DSH_HOME = "/dsh";
  apps.push([env, disk.size, await outcome(() => settings.resolveConfig(env)), await outcome(() => settings.resolveBridgeConfig(env))]);
}
pretend(false);
const dirs: Json[] = [];
for (const env of [{}, { OMP_PROFILE: "work" }, { OMP_PROFILE: "../x", PI_CODING_AGENT_DIR: "~/agent" }, { OMP_PROFILE: "a..b" }, { PI_CONFIG_DIR: "conf", OMP_CONFIG_DIR: "/omp" }, { OMP_CONFIG_DIR: " ~ ", OMP_PROFILE: "p.1" }, { PI_CODING_AGENT_DIR: "file:///tmp/a%20b" }, { PI_CODING_AGENT_DIR: "file:///tmp/a%2Fb" },
  { OPENCODE_CONFIG_DIR: "rel/../oc" }, { XDG_CONFIG_HOME: "~/xdg" }, { XDG_CONFIG_HOME: " " }, { OPENCODE_CONFIG_DIR: "/abs", XDG_CONFIG_HOME: "/xdg" }] as Json[]) {
  for (const cwd of ["/work/dir", "/"]) dirs.push([env, cwd, ompAgentDir(env, "/home/a", cwd), ompNativeSessionsDir(env, "/home/a", cwd), opencodeConfigDir(env, "/home/a", cwd)]);
}
const names = ["/tmp/a", "C:\\x", "c:/x", "rel", "/absolute/file.png", "/abs", "/example.png", "/path/to/file", "/path/", "/Users/bob/.cctb/example/x", "/users/bob/.cctb/examples", "/tmp/example.png", "/private/tmp/sample-1.png", "/var/folders/x/placeholder", "/tmp/exampled.png", "/tmp/dir/path_1", "/home/bob/example.png", "\\tmp\\Example.PNG", "/tmp/example.png//", "", "/"].map(name => [name, filePaths.isAbsoluteFilePath(name), filePaths.isStaticPlaceholderFilePath(name), filePaths.isLikelyCopiedPlaceholderFilePath(name)]);

save("config.json", { read, write, effort, overrides, inputs, programs, launches, apps, dirs, names, keys: Object.keys(ConfigFileSchema.shape) });
rmSync(emptyHome, { recursive: true, force: true });
