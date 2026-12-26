import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, it } from "vitest";
import { normalizeOpenCodeEnv, openCodeFileRules, readOpenCodeConfigText } from "../src/runtime/opencode-config.js";

let root = "";
afterEach(() => rm(root, { recursive: true, force: true }));

it("reads the rules of the user's and the project's files in OpenCode's order", async () => {
  root = await mkdtemp(path.join(os.tmpdir(), "opencode-config-"));
  const workspace = path.join(root, "project", "part");
  const put = async (file: string, text: string) => {
    await mkdir(path.dirname(path.join(root, file)), { recursive: true });
    await writeFile(path.join(root, file), text);
  };
  await mkdir(workspace, { recursive: true });
  const denies = (name: string) => JSON.stringify({ permission: { [name]: "deny" } });
  await put("home/.config/opencode/opencode.json", denies("global"));
  await put("home/.config/opencode/opencode.jsonc", '{\n  // Not here\n  "permission": { "global-c": "deny", /* no */ },\n}');
  await put("own.json", denies("explicit"));
  await put("project/opencode.json", denies("parent"));
  await put("project/.opencode/opencode.json", denies("parent-folder"));
  await put("project/part/opencode.json", denies("workspace"));
  await put("project/part/opencode.jsonc", denies("workspace-c"));
  await put("project/part/.opencode/opencode.jsonc", denies("workspace-folder"));
  await put("opencode.json", "{ broken");
  const names = (env: NodeJS.ProcessEnv) => openCodeFileRules(workspace, env).rules.map((rule) => rule.action);
  const project = ["parent", "workspace", "workspace-c", "parent-folder", "workspace-folder"];
  expect(names({ HOME: path.join(root, "home"), OPENCODE_CONFIG: path.join(root, "own.json") })).toEqual(["global", "global-c", "explicit", ...project]);
  expect(names({ HOME: root })).toEqual(project);
  expect(openCodeFileRules(workspace, { HOME: root }).complete).toBe(false);
});

it("distinguishes missing, non-file and oversized configs and reads the Windows profile", async () => {
  root = await mkdtemp(path.join(os.tmpdir(), "opencode-files-"));
  const dir = path.join(root, "profile", ".config", "opencode");
  await mkdir(dir, { recursive: true });
  const file = path.join(dir, "opencode.json");
  expect(readOpenCodeConfigText(file)).toBeUndefined();
  expect(() => readOpenCodeConfigText(dir)).toThrow();
  const env = { HOME: root, UserProfile: path.join(root, "profile"), OpenCode_Config_Content: "{}" };
  normalizeOpenCodeEnv(env, "win32");
  expect(env).toMatchObject({ OPENCODE_CONFIG_CONTENT: "{}" });
  expect(env).not.toHaveProperty("OpenCode_Config_Content");
  await writeFile(file, " ".repeat(1024 * 1024 + 1));
  expect(openCodeFileRules(root, env, "win32").complete).toBe(false);
  await writeFile(file, JSON.stringify({ permission: { edit: "deny" } }));
  expect(openCodeFileRules(root, env, "win32")).toEqual({ complete: true, rules: [{ action: "edit", resource: "*", effect: "deny" }] });
});
