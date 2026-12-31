import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { rm } from "node:fs/promises";
import path from "node:path";
import { z } from "zod";
import { JsonStore } from "../state/json-store.js";

export interface SecretVault { read(): Promise<string | null>; write(value: string): Promise<void>; remove(): Promise<void> }
type Command = (file: string, args: string[], input?: string) => Promise<{ code: number; stdout: string }>;
function command(file: string, args: string[], input?: string): Promise<{ code: number; stdout: string }> {
  return new Promise((resolve, reject) => {
    const child = spawn(file, args, { stdio: ["pipe", "pipe", "ignore"], windowsHide: true }); let stdout = "";
    const timer = setTimeout(() => { child.kill(); reject(new Error("system_keychain_timeout")); }, 15_000);
    child.stdout.on("data", (chunk: Buffer) => { stdout += chunk.toString(); if (stdout.length > 65_536) child.kill(); });
    child.once("error", () => { clearTimeout(timer); reject(new Error("system_keychain_unavailable")); });
    child.once("close", (code) => { clearTimeout(timer); resolve({ code: code ?? 1, stdout: stdout.trim() }); });
    child.stdin.on("error", () => undefined); child.stdin.end(input);
  });
}
/** Known to `googleErrorCode` and `googleDocsErrorCode`. */
export const UNSUPPORTED = "Google Docs authorization requires macOS, Windows or Linux with Secret Service on the Hub";
const SERVICE = "com.tarocub.gdocs", UNREADABLE = 44;
/** Dedicated TaroCub item only. Secrets go through stdin, never argv or logs. */
export class SystemSecretVault implements SecretVault {
  private account: string;
  constructor(clientId: string, private readonly directory: string, private readonly platform = process.platform, private readonly run: Command = command) { this.account = createHash("sha256").update(clientId).digest("hex"); }
  async read(): Promise<string | null> {
    if (this.platform === "win32") return this.readWindows();
    const result = this.platform === "darwin"
      ? await this.run("/usr/bin/security", ["find-generic-password", "-s", SERVICE, "-a", this.account, "-w"])
      : this.platform === "linux" ? await this.run("secret-tool", ["lookup", "application", "tarocub-gdocs", "account", this.account]) : this.unsupported();
    if (result.code === 44 || this.platform === "linux" && result.code === 1 && !result.stdout) return null;
    if (result.code !== 0) throw new Error("system_keychain_read_failed");
    return Buffer.from(result.stdout, "base64").toString("utf8");
  }
  async write(value: string): Promise<void> {
    const encoded = Buffer.from(value).toString("base64");
    if (this.platform === "win32") return this.writeWindows(value, encoded);
    const result = this.platform === "darwin"
      ? await this.run("/usr/bin/security", ["-i"], `add-generic-password -U -s ${SERVICE} -a ${this.account} -w ${encoded}\n`)
      : this.platform === "linux" ? await this.run("secret-tool", ["store", "--label=TaroBird Google Docs", "application", "tarocub-gdocs", "account", this.account], encoded) : this.unsupported();
    // security -i may exit successfully after an individual command fails.
    if (result.code !== 0 || await this.read() !== value) throw new Error("system_keychain_write_failed");
  }
  async remove(): Promise<void> {
    if (this.platform === "win32") { this.opened = undefined; await rm(this.file, { force: true }).catch(() => { throw new Error("system_keychain_delete_failed"); }); return; }
    const result = this.platform === "darwin"
      ? await this.run("/usr/bin/security", ["delete-generic-password", "-s", SERVICE, "-a", this.account])
      : this.platform === "linux" ? await this.run("secret-tool", ["clear", "application", "tarocub-gdocs", "account", this.account]) : this.unsupported();
    if (![0, 44].includes(result.code)) throw new Error("system_keychain_delete_failed");
  }
  private unsupported(): never { throw new Error(UNSUPPORTED); }

  // Windows has no command that hands a stored secret back. Its data protection (DPAPI) encrypts for the signed-in
  // Windows user, so the file is of no use to another user or on another computer.
  private get file() { return path.join(this.directory, "gdocs", `sign-in-${this.account}.json`); }
  /** The last opened file: every decryption starts a PowerShell, and the App asks often. */
  private opened?: { sealed: string; value: Promise<string | null> };
  private protect(action: "Protect" | "Unprotect", data: string): Promise<{ code: number; stdout: string }> {
    // No cmdlets: a Host started from PowerShell 7 passes on a module path that Windows PowerShell cannot load them from.
    const script = `$ErrorActionPreference='Stop';[void][Reflection.Assembly]::LoadWithPartialName('System.Security');$scope=[Security.Cryptography.DataProtectionScope]::CurrentUser;$item=[Text.Encoding]::UTF8.GetBytes('${SERVICE}:${this.account}');$data=[Console]::In.ReadToEnd();try{$out=[Security.Cryptography.ProtectedData]::${action}([Convert]::FromBase64String($data),$item,$scope)}catch{exit ${UNREADABLE}};[Console]::Out.Write([Convert]::ToBase64String($out))`;
    const powershell = path.win32.join(process.env.SystemRoot ?? "C:\\Windows", "System32", "WindowsPowerShell", "v1.0", "powershell.exe");
    return this.run(powershell, ["-NoLogo", "-NoProfile", "-NonInteractive", "-EncodedCommand", Buffer.from(script, "utf16le").toString("base64")], data);
  }
  private async readWindows(): Promise<string | null> {
    const saved = await new JsonStore<unknown>(this.file).read(undefined).catch((error: NodeJS.ErrnoException) => {
      if (error.code) throw new Error("system_keychain_read_failed");
    });
    const { data } = z.object({ sealed: z.string().min(1) }).safeParse(saved);
    if (!data) return null;
    if (this.opened?.sealed !== data.sealed) {
      const opened = this.opened = { sealed: data.sealed, value: this.unprotect(data.sealed) };
      opened.value.catch(() => { if (this.opened === opened) this.opened = undefined; });
    }
    return this.opened.value;
  }
  private async unprotect(sealed: string): Promise<string | null> {
    const result = await this.protect("Unprotect", sealed);
    // Restored on another computer or damaged: no sign-in for this Windows user. The next one replaces it.
    if (result.code === UNREADABLE) return null;
    if (result.code !== 0) throw new Error("system_keychain_read_failed");
    return Buffer.from(result.stdout, "base64").toString("utf8");
  }
  private async writeWindows(value: string, encoded: string): Promise<void> {
    const { code, stdout: sealed } = await this.protect("Protect", encoded);
    // The second PowerShell can fail independently. Verify before replacing a working sign-in.
    if (code !== 0 || !sealed || await this.unprotect(sealed) !== value) throw new Error("system_keychain_write_failed");
    try { await new JsonStore(this.file).write({ sealed }); } catch { throw new Error("system_keychain_write_failed"); }
    this.opened = { sealed, value: Promise.resolve(value) };
  }
}
