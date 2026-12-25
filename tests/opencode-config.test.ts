import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, expect, it } from "vitest";
import { openCodeFileRules } from "../src/runtime/opencode-config.js";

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
  const names = (env: NodeJS.ProcessEnv) => openCodeFileRules(workspace, env).map((rule) => rule.action);
  const project = ["parent", "workspace", "workspace-c", "parent-folder", "workspace-folder"];
  expect(names({ HOME: path.join(root, "home"), OPENCODE_CONFIG: path.join(root, "own.json") })).toEqual(["global", "global-c", "explicit", ...project]);
  expect(names({ HOME: root })).toEqual(project);
});
