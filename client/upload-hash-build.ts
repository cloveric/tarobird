import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

// Opt in on builders with a provisioned offline Cargo cache and wasm32 std.
// A requested build must either compile the locked source or fail explicitly.
export function uploadHashModule(): string {
  if (process.env.TAROBIRD_UPLOAD_WASM !== "1") return "";
  const root = new URL("./upload-hash-wasm/", import.meta.url);
  execFileSync("cargo", ["build", "--locked", "--offline", "--release", "--target", "wasm32-unknown-unknown", "--target-dir", "target"],
    { cwd: fileURLToPath(root), stdio: "inherit" });
  return readFileSync(new URL("target/wasm32-unknown-unknown/release/tarobird_upload_hash.wasm", root), "base64");
}
