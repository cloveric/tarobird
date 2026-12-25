import { closeSync, openSync } from "node:fs";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { rename } from "../src/state/rename.js";

let root: string;
beforeEach(async () => { root = await mkdtemp(path.join(os.tmpdir(), "rename-")); });
afterEach(async () => { await rm(root, { recursive: true, force: true }); });

describe("replacing a file", () => {
  const failing = (times: number, code: string) => { let calls = 0; return { attempt: async () => { if (++calls <= times) throw Object.assign(new Error(code), { code }); }, calls: () => calls }; };
  it("waits on Windows until nobody has the file open", async () => {
    for (const code of ["EPERM", "EACCES", "EBUSY"]) {
      const busy = failing(3, code);
      await rename("a", "b", busy.attempt, "win32");
      expect(busy.calls()).toBe(4);
    }
  });
  it("gives up after a while, and at once for anything else", async () => {
    const stuck = failing(100, "EPERM"), missing = failing(1, "ENOENT"), elsewhere = failing(1, "EPERM");
    await expect(rename("a", "b", stuck.attempt, "win32")).rejects.toMatchObject({ code: "EPERM" });
    await expect(rename("a", "b", missing.attempt, "win32")).rejects.toMatchObject({ code: "ENOENT" });
    await expect(rename("a", "b", elsewhere.attempt, "linux")).rejects.toMatchObject({ code: "EPERM" });
    expect([stuck.calls(), missing.calls(), elsewhere.calls()]).toEqual([8, 1, 1]);
  });
  it("replaces a file that somebody is still reading", async () => {
    const from = path.join(root, "new"), to = path.join(root, "state.json");
    await writeFile(from, "new"); await writeFile(to, "old");
    const reader = openSync(to, "r"), closing = setTimeout(() => closeSync(reader), 100);
    await rename(from, to);
    expect(await readFile(to, "utf8")).toBe("new");
    if (closing.hasRef()) await new Promise(resolve => setTimeout(resolve, 120));
  });
});
