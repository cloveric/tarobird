import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createHash } from "node:crypto";
import { copyFile, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { GoogleAuthorization, GOOGLE_SCOPES } from "../src/gdocs/auth.js";
import { SystemSecretVault } from "../src/gdocs/keychain.js";
import { GoogleCalendar } from "../src/google/calendar.js";
import { HubGoogleAccount } from "../src/hub/google-account.js";
import { DESKTOP_CLIENT, FakeGoogle } from "./fixtures/fake-google.js";

type Run = NonNullable<ConstructorParameters<typeof SystemSecretVault>[3]>;
const calls: { file: string; script: string; input?: string }[] = [];
let user = "one";
/** Stands in for Windows data protection elsewhere: a value opens only for the same user and the same item. */
const model: Run = async (file, args, input) => {
  const script = Buffer.from(args.at(-1)!, "base64").toString("utf16le"), lock = createHash("sha256").update(user + /GetBytes\('([^']+)'\)/.exec(script)![1]).digest("hex");
  calls.push({ file, script, input });
  if (script.includes("::Protect(")) return { code: 0, stdout: Buffer.from(lock + input).toString("base64") };
  const opened = Buffer.from(input!, "base64").toString();
  return opened.startsWith(lock) ? { code: 0, stdout: opened.slice(lock.length) } : { code: 44, stdout: "" };
};
const real = process.platform === "win32";
let root: string;
const vault = (id = "calendar", run: Run | undefined = real ? undefined : model) => new SystemSecretVault(id, root, "win32", run);
const files = async () => (await readdir(path.join(root, "gdocs")).catch(() => [])).filter(name => name.startsWith("sign-in-"));
beforeEach(async () => { user = "one"; calls.length = 0; root = await mkdtemp(path.join(os.tmpdir(), "tb-google-win-")); });
afterEach(async () => { await rm(root, { recursive: true, force: true }); });

// On Windows these run against the real system, each decryption in its own PowerShell.
describe(`a Google sign-in on a Windows Host (${real ? "Windows" : "modelled"})`, { timeout: 60_000 }, () => {
  const secret = JSON.stringify({ refreshToken: "refresh-登录-\"$`'", scopes: [GOOGLE_SCOPES.calendar] });

  it("is encrypted in the Host's directory and opens again after a restart", async () => {
    expect(await vault().read()).toBeNull();
    await vault().write(secret);
    const [file] = await files(), saved = await readFile(path.join(root, "gdocs", file!), "utf8"), { sealed } = JSON.parse(saved);
    expect(await files()).toHaveLength(1);
    for (const readable of [saved, Buffer.from(sealed, "base64").toString("latin1"), Buffer.from(sealed, "base64").toString("utf16le")]) expect(readable).not.toContain("refreshToken");
    expect(await vault().read()).toBe(secret);
    await vault().write("second");
    expect(await vault().read()).toBe("second");
    await vault().remove(); await vault().remove();
    expect(await files()).toEqual([]);
    expect(await vault().read()).toBeNull();
  });

  it("belongs to one item, and a damaged or foreign file counts as signed out until the next sign-in", async () => {
    await vault("calendar").write(secret); const [calendar] = await files();
    await vault("docs").write("docs"); const docs = (await files()).find(name => name !== calendar)!;
    expect(await vault("calendar").read()).toBe(secret);
    await copyFile(path.join(root, "gdocs", calendar!), path.join(root, "gdocs", docs));
    expect(await vault("docs").read()).toBeNull();
    for (const damaged of ["", "{", "{}", '{"sealed":"not base64!"}', '{"sealed":"AAAA"}']) {
      await writeFile(path.join(root, "gdocs", calendar!), damaged);
      expect(await vault("calendar").read()).toBeNull();
    }
    await vault("calendar").write(secret);
    expect(await vault("calendar").read()).toBe(secret);
  });

  it("signs in, survives a restart and signs out like on a Mac", async () => {
    const google = new FakeGoogle(root), client = { ...DESKTOP_CLIENT.installed, scopes: [GOOGLE_SCOPES.calendar] };
    const host = () => { const changed = vi.fn(); return { changed, account: new HubGoogleAccount(async () => new GoogleCalendar(new GoogleAuthorization(client, vault(), google.fetch), google.fetch), changed) }; };
    const first = host();
    expect(await first.account.status()).toMatchObject({ configured: true, calendar: false });
    expect(await google.consent((await first.account.connect()).url)).toBe(200);
    await vi.waitFor(() => expect(first.changed).toHaveBeenCalled());
    expect(await first.account.status()).toMatchObject({ configured: true, calendar: true, connecting: false });
    expect((await first.account.status()).error).toBeUndefined();
    const second = host();
    expect(await second.account.status()).toMatchObject({ calendar: true });
    await second.account.disconnect();
    expect(await files()).toEqual([]);
    expect(await host().account.status()).toMatchObject({ configured: true, calendar: false });
  });
});

describe("the Windows sign-in file", () => {
  it("passes secrets through stdin only and starts PowerShell once for the same file", async () => {
    const kept = vault("calendar", model);
    await kept.write("the-secret");
    calls.length = 0;
    const host = vault("calendar", model);
    expect(await Promise.all([host.read(), host.read(), host.read()])).toEqual(["the-secret", "the-secret", "the-secret"]);
    expect(await host.read()).toBe("the-secret");
    expect(calls).toHaveLength(1);
    expect(calls[0]!.file).toMatch(/\\System32\\WindowsPowerShell\\v1\.0\\powershell\.exe$/);
    // Another process replaced it.
    await kept.write("newer");
    expect(await host.read()).toBe("newer");
    for (const { script } of calls) expect(script).not.toMatch(/the-secret|newer|dGhlLXNlY3JldA|bmV3ZXI/);
  });

  it("is signed out for another Windows user, whose own sign-in replaces it", async () => {
    await vault("calendar", model).write("one");
    user = "two";
    expect(await vault("calendar", model).read()).toBeNull();
    await vault("calendar", model).write("two");
    expect(await vault("calendar", model).read()).toBe("two");
  });

  it("keeps the previous sign-in if Windows cannot reopen a newly protected value", async () => {
    const blockedRead: Run = async (file, args, input) => {
      const script = Buffer.from(args.at(-1)!, "base64").toString("utf16le");
      return script.includes("::Unprotect(") ? { code: 1, stdout: "" } : model(file, args, input);
    };
    await vault("calendar", model).write("previous");
    await expect(vault("calendar", blockedRead).write("replacement")).rejects.toThrow("system_keychain_");
    expect(await vault("calendar", model).read()).toBe("previous");
    await expect(vault("docs", blockedRead).write("first")).rejects.toThrow("system_keychain_");
    expect(await vault("docs", model).read()).toBeNull();
    expect(await files()).toHaveLength(1);
  });

  it("says that the computer could not keep the sign-in, not that Google refused", async () => {
    const blocked: Run = async () => ({ code: 1, stdout: "" }), google = new FakeGoogle(root), changed = vi.fn();
    const account = new HubGoogleAccount(async () => new GoogleCalendar(new GoogleAuthorization(DESKTOP_CLIENT.installed, vault("calendar", blocked), google.fetch), google.fetch), changed);
    expect(await google.consent((await account.connect()).url)).toBe(500);
    await vi.waitFor(() => expect(changed).toHaveBeenCalled());
    expect(await account.status()).toMatchObject({ calendar: false, error: "google_keychain_unavailable" });
    expect(await files()).toEqual([]);
    // A sign-in that is there but cannot be opened right now is kept.
    await vault("calendar", model).write("kept");
    await expect(vault("calendar", blocked).read()).rejects.toThrow("system_keychain_read_failed");
    expect(await vault("calendar", model).read()).toBe("kept");
  });
});
