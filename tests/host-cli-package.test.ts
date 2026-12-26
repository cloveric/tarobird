import { execFile } from "node:child_process";
import { cp, mkdtemp, mkdir, readFile, rm, stat, symlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";
import { afterEach, expect, it } from "vitest";
import { verifyHostLauncher, verifyWindowsRuntime } from "../scripts/verify-host-launcher.mjs";
import { hostUpdateCompatibilitySchema } from "../src/host-cli/update.js";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const temporary: string[] = [];
afterEach(async () => { for (const folder of temporary.splice(0)) await rm(folder, { recursive: true, force: true }); });
async function fixture() { const folder = await mkdtemp(path.join(os.tmpdir(), "host-package-")); temporary.push(folder); await mkdir(path.join(folder, "bin")); return folder; }

function peFixture(library = "KERNEL32.dll", delayed = false) {
  const bytes = Buffer.alloc(1024);
  bytes.write("MZ"); bytes.writeUInt32LE(128, 60); bytes.write("PE\0\0", 128);
  bytes.writeUInt16LE(0x8664, 132); bytes.writeUInt16LE(1, 134); bytes.writeUInt16LE(240, 148);
  bytes.writeUInt16LE(0x20b, 152); bytes.writeUInt16LE(2, 220); bytes.writeUInt32LE(16, 260);
  // A single section at RVA 0x1000 / file offset 512 with a terminated import table.
  bytes.writeUInt32LE(0x1000, 404); bytes.writeUInt32LE(512, 408); bytes.writeUInt32LE(512, 412);
  const directory = 264 + (delayed ? 13 : 1) * 8;
  bytes.writeUInt32LE(0x1000, directory); bytes.writeUInt32LE(delayed ? 64 : 40, directory + 4);
  if (delayed) bytes.writeUInt32LE(1, 512);
  bytes.writeUInt32LE(0x1080, 512 + (delayed ? 4 : 12)); bytes.write(library, 640);
  bytes.write("TAROBOT_WINDOWS_STATE_PROBE_V1", 768);
  return bytes;
}

it("rejects missing, console and linked launchers before a package can be verified", async () => {
  const folder = await fixture(), launcher = path.join(folder, "bin/tarobot-host-launcher.exe");
  await expect(verifyHostLauncher(folder)).rejects.toThrow("host_package_windows_launcher_missing");
  const bytes = peFixture(); bytes.writeUInt16LE(3, 220);
  await writeFile(launcher, bytes); await expect(verifyHostLauncher(folder)).rejects.toThrow("host_package_windows_launcher_invalid");
  bytes.writeUInt16LE(2, 220); await writeFile(launcher, bytes); await expect(verifyHostLauncher(folder)).resolves.toBeUndefined();
  await rm(launcher); await writeFile(path.join(folder, "external.exe"), bytes); await symlink(path.join(folder, "external.exe"), launcher);
  await expect(verifyHostLauncher(folder)).rejects.toThrow("host_package_windows_launcher_unsafe");
});

it.each([false, true])("rejects unbundled VC runtimes including delayed imports (%s)", async delayed => {
  const folder = await fixture(), launcher = path.join(folder, "bin/tarobot-host-launcher.exe");
  for (const name of ["VCRUNTIME140.dll", "vcruntime140_1.dll", "MSVCP140.dll", "CONCRT140.dll"]) {
    await writeFile(launcher, peFixture(name, delayed));
    await expect(verifyHostLauncher(folder)).rejects.toThrow("windows_runtime_requires_vc_redist");
  }
  expect(verifyWindowsRuntime(peFixture("api-ms-win-crt-runtime-l1-1-0.dll", delayed))).toEqual(["api-ms-win-crt-runtime-l1-1-0.dll"]);
});

it("rejects an old launcher without the read-only Windows state probe", async () => {
  const folder = await fixture(), bytes = peFixture();
  bytes.fill(0, 768);
  await writeFile(path.join(folder, "bin/tarobot-host-launcher.exe"), bytes);
  await expect(verifyHostLauncher(folder)).rejects.toThrow("host_package_windows_launcher_probe_missing");
});

it("rejects corrupt import tables instead of silently skipping dependency checks", () => {
  const bytes = peFixture(); bytes.writeUInt32LE(0xffffff00, 524);
  expect(() => verifyWindowsRuntime(bytes)).toThrow("windows_runtime_invalid_pe");
  expect(() => verifyWindowsRuntime(peFixture().subarray(0, 600))).toThrow("windows_runtime_invalid_pe");
});

it("requires the extracted App and host payload rather than accepting just an installer shell", async () => {
  const folder = await fixture();
  const run = () => promisify(execFile)(process.execPath, [path.join(root, "scripts/verify-windows-runtime.mjs"), folder]);
  await writeFile(path.join(folder, "setup.exe"), peFixture());
  await expect(run()).rejects.toMatchObject({ code: 1, stderr: expect.stringContaining("windows_runtime_incomplete_installer: tarocub-client.exe") });
  for (const file of ["tarocub-client.exe", "host/node.exe", "host/node_modules/sqlite3/build/Release/node_sqlite3.node"]) {
    await mkdir(path.dirname(path.join(folder, file)), { recursive: true });
    await writeFile(path.join(folder, file), peFixture());
  }
  await expect(run()).rejects.toMatchObject({ code: 1, stderr: expect.stringContaining("windows_runtime_incomplete_installer: host/bin/tarobot-host-launcher.exe") });
  await mkdir(path.join(folder, "host/bin"));
  await writeFile(path.join(folder, "host/bin/tarobot-host-launcher.exe"), peFixture());
  await expect(run()).rejects.toMatchObject({ code: 1, stderr: expect.stringContaining("windows_runtime_incomplete_installer: host/dist/native/win32-x64/tarobot-worker.exe") });
  await mkdir(path.join(folder, "host/dist/native/win32-x64"), { recursive: true });
  await writeFile(path.join(folder, "host/dist/native/win32-x64/tarobot-worker.exe"), peFixture());
  await expect(run()).resolves.toMatchObject({ stderr: "" });
});

it("checks Electron resources/host and all native helpers in the extracted installer", async () => {
  const folder = await fixture();
  const files = ["tarocub-client.exe", "resources/app.asar", "resources/host/node.exe", "resources/host/bin/tarobot-host-launcher.exe", "resources/host/dist/native/win32-x64/tarobot-worker.exe", "resources/host/node_modules/sqlite3/build/Release/node_sqlite3.node", "resources/native/tarobot-desktop-core.exe", "resources/native/tarobot-desktop-native.node", "resources/native/tarobot-desktop-updater.exe"];
  for (const file of files) { await mkdir(path.dirname(path.join(folder, file)), { recursive: true }); await writeFile(path.join(folder, file), peFixture()); }
  const run = () => promisify(execFile)(process.execPath, [path.join(root, "scripts/verify-windows-runtime.mjs"), folder]);
  await expect(run()).rejects.toMatchObject({ code: 1, stderr: expect.stringContaining("windows_runtime_incomplete_installer: resources/native/tarobot-migration-exporter.exe") });
  await writeFile(path.join(folder, "resources/native/tarobot-migration-exporter.exe"), peFixture());
  await expect(run()).resolves.toMatchObject({ stderr: "" });
});

it.skipIf(process.platform === "win32")("fails standalone packaging on macOS/Linux when no Windows cross-builder is available", async () => {
  const folder = await fixture();
  for (const directory of ["scripts", "client/dist", "dist/licenses/claude-agent-sdk"]) await mkdir(path.join(folder, directory), { recursive: true });
  for (const script of ["build-host-launcher.mjs", "macos-artifact-paths.mjs"]) await cp(path.join(root, "scripts", script), path.join(folder, "scripts", script));
  await writeFile(path.join(folder, "dist/standalone-graph.json"), '{"inputs":{}}');
  await writeFile(path.join(folder, "dist/relay-runtime.mjs"), "export {};");
  await expect(promisify(execFile)(process.execPath, [path.join(root, "scripts/package-standalone.mjs")], {
    cwd: folder, env: { ...process.env, CARGO: path.join(folder, "no-cross-builder"), CARGO_TARGET_DIR: path.join(folder, "target") },
  })).rejects.toMatchObject({ code: 1, stderr: expect.stringContaining("no-cross-builder") });
  await expect(stat(path.join(folder, "dist/standalone-package/package.json"))).rejects.toMatchObject({ code: "ENOENT" });
});

it("makes direct npm pack and installed-package verification enforce the same launcher guard", async () => {
  const manifest = JSON.parse(await readFile(path.join(root, "package.json"), "utf8"));
  expect(hostUpdateCompatibilitySchema.safeParse(manifest.tarobotHostUpdate).success).toBe(true);
  expect(manifest.tarobotHostCapabilities).toContain("windows-state-admission-v1");
  expect(manifest.scripts.prepack).toBe("node scripts/verify-host-launcher.mjs && node scripts/verify-standalone-workers.mjs");
  expect(manifest.files).toContain("scripts/verify-host-launcher.mjs");
  const folder = await fixture();
  await expect(promisify(execFile)(process.execPath, [path.join(root, "scripts/verify-standalone-package.mjs"), folder])).rejects.toMatchObject({ code: 1, stderr: expect.stringContaining("host_package_windows_launcher_missing") });
});

it("never ships a locally built Infinite Canvas bundle in the Host package", async () => {
  // The extension is installed on demand; without dist/plugins the Host downloads the pinned release asset.
  const manifest = JSON.parse(await readFile(path.join(root, "package.json"), "utf8"));
  const covers = (entry: string) => ["dist/plugins/tarobird.infinite-canvas/1.0.0/bundle.html"].some(file => file === entry || file.startsWith(`${entry.replace(/\/$/, "")}/`));
  expect((manifest.files as string[]).filter(covers)).toEqual([]);
  expect(await readFile(path.join(root, "scripts/package-standalone.mjs"), "utf8")).not.toMatch(/dist\/plugins|\.\/dist['"]|cp\(['"]dist['"]/);
});

it("requires all five native workers in the universal CLI, even on another build platform", async () => {
  const { targets, workerFile, verifyStandaloneWorkers, hash, policy, policyFile } = await import("../scripts/verify-standalone-workers.mjs");
  const { BOT_WORKER_TARGETS, botWorkerBuildPlan } = await import("../scripts/build-bot-worker.mjs");
  const folder = await fixture();
  expect(targets).toEqual(Object.keys(BOT_WORKER_TARGETS).sort());
  const receipt = { version: "0.1.0", product: "1.0.0", commit: "a".repeat(40), targets: {} as Record<string, string> };
  async function put(name: string, data: Buffer | string) {
    const file = path.join(folder, name);
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, data, { mode: 0o755 });
  }
  const verify = () => verifyStandaloneWorkers(folder, { probe: false });
  for (const target of targets) {
    const [platform, arch] = target.split("-");
    expect(workerFile(target)).toBe(botWorkerBuildPlan({ platform, arch }).relative);
    const bytes = platform === "win32" ? peFixture() : Buffer.alloc(128);
    if (platform === "darwin") {
      bytes.writeUInt32LE(0xfeedfacf); bytes.writeUInt32LE(arch === "x64" ? 0x01000007 : 0x0100000c, 4);
    } else if (platform === "linux") {
      bytes.writeUInt32BE(0x7f454c46); bytes[4] = 2; bytes[5] = 1;
      bytes.writeUInt16LE(arch === "x64" ? 62 : 183, 18);
    }
    await put(workerFile(target), bytes);
    receipt.targets[target] = hash(bytes);
  }
  const seal = async () => {
    await put("package.json", JSON.stringify({ version: receipt.product, tarobirdWorker: receipt }));
    await put(policyFile, policy(receipt));
  };
  await put("dist/licenses/bot-worker-crates.txt", "fixture");
  await seal();
  await expect(verify()).resolves.toEqual(receipt);
  await expect(verifyStandaloneWorkers(folder, { probe: false, commit: "b".repeat(40) })).rejects.toThrow("Incomplete");
  const file = workerFile("linux-arm64");
  await rm(path.join(folder, file));
  await expect(verify()).rejects.toThrow("ENOENT");
  const swapped = await readFile(path.join(folder, workerFile("linux-x64")));
  await put(file, swapped);
  await expect(verify()).rejects.toThrow("digest");
  receipt.targets["linux-arm64"] = hash(swapped);
  await seal();
  await expect(verify()).rejects.toThrow("Wrong Linux arm64");
});

it("rejects either half of a broken standalone declaration before worker selection", async () => {
  const { transformSync } = await import("esbuild");
  const { current, policy } = await import("../scripts/verify-standalone-workers.mjs");
  const folder = await fixture(), cli = path.join(folder, "dist/src/host-cli");
  await mkdir(cli, { recursive: true });
  const compile = async (name: string) => transformSync(await readFile(path.join(root, "src/host-cli", name + ".ts"), "utf8"),
    { loader: "ts", format: "esm", target: "es2022" }).code;
  const entry = path.join(cli, "standalone-worker.js");
  await writeFile(entry, await compile("standalone-worker"));
  const probe = () => promisify(execFile)(process.execPath, [entry], { cwd: folder });
  const receipt = { product: "1.2.3", version: "0.1.0", targets: { [current]: "1".repeat(64) } };
  const set = async (marker: string, value?: typeof receipt) => {
    await writeFile(path.join(folder, "package.json"), JSON.stringify({ type: "module", version: "1.2.3", tarobirdWorker: value }));
    await writeFile(path.join(cli, "worker-distribution.js"), marker);
  };
  const source = await compile("worker-distribution");
  const mismatch = { code: 1, stderr: expect.stringContaining("standalone_worker_policy_mismatch") };
  await set(source);
  await probe(); // desktop / checkout
  await set(source, receipt);
  await expect(probe()).rejects.toMatchObject(mismatch);
  await set(policy(receipt));
  await expect(probe()).rejects.toMatchObject(mismatch);
  await set(policy(receipt), { ...receipt, version: "0.1.1" });
  await expect(probe()).rejects.toMatchObject(mismatch);
  await set(policy(receipt), receipt);
  await probe();
}, 20000);

it("remaps native worker source paths without splitting spaces or dropping target flags", async () => {
  const { botWorkerBuildPlan, workerRustFlags } = await import("../scripts/build-bot-worker.mjs");
  const home = path.join(await fixture(), "builder home");
  const cache = path.join(home, "cargo cache");
  const darwin = botWorkerBuildPlan({ platform: "darwin", arch: "arm64" });
  const encoded = workerRustFlags(darwin, { HOME: home, CARGO_HOME: cache, CARGO_ENCODED_RUSTFLAGS: "--cfg\x1ffeature=\"two words\"" }).split("\x1f");
  expect(encoded.slice(0, 2)).toEqual(["--cfg", 'feature="two words"']);
  const parent = encoded.indexOf(`--remap-path-prefix=${home}=/rust/home`);
  expect(parent).toBeGreaterThan(0);
  expect(encoded.indexOf(`--remap-path-prefix=${cache}=/rust/cargo`)).toBeGreaterThan(parent);
  const windows = botWorkerBuildPlan({ platform: "win32", arch: "x64" });
  const flags = workerRustFlags(windows, { ...windows.env, RUSTFLAGS: "-C opt-level=2" }).split("\x1f");
  expect(flags.slice(0, 4)).toEqual(["-C", "opt-level=2", "-C", "target-feature=+crt-static"]);
  const linux = botWorkerBuildPlan({ platform: "linux", arch: "arm64" });
  expect(workerRustFlags(linux, { CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS: "--cfg local" }).split("\x1f").slice(0, 2)).toEqual(["--cfg", "local"]);
});

it("selects Windows worker flags in the merged Cargo environment before adding static CRT and path remaps", async () => {
  const { botWorkerBuildPlan, workerBuildEnvironment } = await import("../scripts/build-bot-worker.mjs");
  const windows = botWorkerBuildPlan({ platform: "win32", arch: "x64" });
  const target = "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS";
  const base = { CARGO_BUILD_RUSTFLAGS: "--cfg build", CARGO_TARGET_DIR: await fixture() };
  const flags = (env: Record<string, string>) => {
    const merged = workerBuildEnvironment(windows, { ...base, ...env });
    const args = merged.CARGO_ENCODED_RUSTFLAGS.split("\x1f");
    expect(args).toContainEqual(expect.stringMatching(/^--remap-path-prefix=.+=\/rust\/source$/));
    return args.filter((arg: string) => !arg.startsWith("--remap-path-prefix="));
  };
  const crt = ["-C", "target-feature=+crt-static"];
  const custom = { [target]: "--cfg custom_target" };
  expect(flags(custom)).toEqual(["--cfg", "custom_target", ...crt]);
  expect(flags({ ...custom, RUSTFLAGS: "--cfg global" })).toEqual(["--cfg", "global", ...crt]);
  expect(flags({ ...custom, RUSTFLAGS: "--cfg global", CARGO_ENCODED_RUSTFLAGS: "--cfg\x1fencoded" })).toEqual(["--cfg", "encoded", ...crt]);
  expect(flags({ ...custom, RUSTFLAGS: "" })).toEqual(crt);
  expect(flags({})).toEqual(["--cfg", "build", ...crt]);
  expect(flags({ [target]: "-C target-feature=+crt-static -C target-feature=-crt-static" })).toEqual([...crt, "-C", "target-feature=-crt-static", ...crt]);
});
