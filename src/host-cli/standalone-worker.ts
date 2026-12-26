import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { accessSync, constants, lstatSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { workerManifestHash } from "./worker-distribution.js";

export const workerPolicyFile = "dist/src/host-cli/worker-distribution.js";
const workerTarget = (arch: string = process.arch) => `${process.platform}-${arch}`;
const tree = fileURLToPath(new URL("../../", import.meta.url));
const root = path.basename(tree) === "dist" ? path.dirname(tree) : tree;
const sha = (bytes: Buffer | string) => createHash("sha256").update(bytes).digest("hex");
const supported = new Set(["linux-x64", "linux-arm64", "darwin-x64", "darwin-arm64", "win32-x64"]);

// Check both declarations even if a damaged installation has replaced the
// generated module with the development default. Importing the manager or the
// gateway directly must enforce the same rule as running the CLI entrypoint.
function distributionPolicy(): boolean {
  const file = path.join(root, "package.json");
  const manifest = JSON.parse(readFileSync(file, "utf8"));
  if (!Object.hasOwn(manifest, "tarobirdWorker") && workerManifestHash === undefined) return false;
  const receipt = manifest.tarobirdWorker;
  if (!receipt || !workerManifestHash || !lstatSync(file).isFile()
    || !lstatSync(path.join(root, workerPolicyFile)).isFile()
    || receipt.product !== manifest.version || sha(JSON.stringify(receipt)) !== workerManifestHash) {
    throw new Error("standalone_worker_policy_mismatch");
  }
  return true;
}
export const standalonePackage = distributionPolicy();

export function workerMember(arch: string = process.arch): string {
  const target = workerTarget(arch);
  if (!supported.has(target)) throw new Error(`standalone_worker_unsupported: ${target}`);
  return `dist/native/${target}/tarobot-worker${process.platform === "win32" ? ".exe" : ""}`;
}

// A frozen package may be inspected under Rosetta. Check the architecture of
// its own Node, not that of the inspecting process. Reject scripts before spawn.
function matches(bytes: Buffer, arch: string) {
  if (bytes.length < 64) return false;
  if (process.platform === "linux") return bytes.readUInt32BE(0) === 0x7f454c46 && bytes[4] === 2 && bytes[5] === 1
    && bytes.readUInt16LE(18) === (arch === "arm64" ? 183 : 62);
  if (process.platform === "darwin") return bytes.readUInt32LE(0) === 0xfeedfacf
    && bytes.readUInt32LE(4) === (arch === "arm64" ? 0x0100000c : 0x01000007);
  const pe = bytes.readUInt32LE(60);
  return bytes.readUInt16LE(0) === 0x5a4d && pe >= 64 && pe + 26 <= bytes.length
    && bytes.readUInt32LE(pe) === 0x4550 && bytes.readUInt16LE(pe + 4) === 0x8664 && bytes.readUInt16LE(pe + 24) === 0x20b;
}

export function checkWorker(directory: string, arch: string = process.arch, probe = true, installedHash?: string): string {
  const member = workerMember(arch), target = workerTarget(arch);
  const { version, tarobirdWorker: receipt } = JSON.parse(readFileSync(path.join(directory, "package.json"), "utf8"));
  if (!receipt || receipt.product !== version || !/^\d+\.\d+\.\d+$/.test(receipt.version)
    || !/^[a-f0-9]{64}$/.test(receipt.targets?.[target])) throw new Error(`standalone_worker_receipt_invalid: ${target}`);
  const digest = sha(JSON.stringify(receipt));
  if ((installedHash !== undefined && digest !== installedHash) || readFileSync(path.join(directory, workerPolicyFile), "utf8") !== `export const workerManifestHash = "${digest}";\n`) {
    throw new Error("standalone_worker_policy_mismatch");
  }
  const file = path.join(directory, member);
  for (const folder of ["dist", "dist/native", `dist/native/${target}`]) {
    if (!lstatSync(path.join(directory, folder)).isDirectory()) throw new Error("standalone_worker_unsafe_directory");
  }
  const stat = lstatSync(file);
  if (!stat.isFile() || stat.size > 512 * 1024 ** 2) throw new Error("standalone_worker_invalid_file");
  accessSync(file, process.platform === "win32" ? constants.R_OK : constants.X_OK);
  const bytes = readFileSync(file);
  if (!matches(bytes, arch)) throw new Error(`standalone_worker_wrong_architecture: ${target}`);
  if (sha(bytes) !== receipt.targets[target]) throw new Error("standalone_worker_digest_mismatch");
  if (probe) {
    const version = execFileSync(file, ["--version"], { cwd: directory, encoding: "utf8", windowsHide: true,
      env: process.platform === "win32" ? { SystemRoot: process.env.SystemRoot } : {},
      stdio: ["ignore", "pipe", "pipe"], timeout: 5000, killSignal: "SIGKILL", maxBuffer: 4096 });
    if (version.trim() !== `tarobot-worker ${receipt.version}`) throw new Error("standalone_worker_version_mismatch");
  }
  return file;
}

// A fleet shares a single immutable package. Avoid re-reading and starting
// the same executable for every Bot. A replacement or chmod invalidates it.
let validated: { stamp: string; file: string } | undefined;
export function installedWorker(): string {
  if (!workerManifestHash) throw new Error("standalone_worker_policy_missing");
  const stamp = ["dist", "dist/native", `dist/native/${workerTarget()}`, workerMember(), "package.json", workerPolicyFile].map(member => {
    const info = lstatSync(path.join(root, member), { bigint: true });
    if (info.isSymbolicLink()) throw new Error("standalone_worker_symlink");
    return [info.dev, info.ino, info.size, info.ctimeNs, info.mtimeNs, info.mode].join("/");
  }).join(",");
  if (validated?.stamp === stamp) return validated.file;
  const file = checkWorker(root, process.arch, true, workerManifestHash);
  validated = { stamp, file };
  return file;
}
