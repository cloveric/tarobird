import { closeSync, constants, fstatSync, lstatSync, openSync, readSync, statSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { opencodeConfigDir } from "./opencode-executable.js";

export function stripJsonc(text: string): string {
  let withoutComments = "";
  let inString = false;
  let escape = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i]!;
    const next = text[i + 1];
    if (inString) {
      withoutComments += ch;
      if (escape) escape = false;
      else if (ch === "\\") escape = true;
      else if (ch === "\"") inString = false;
      continue;
    }
    if (ch === "\"") {
      inString = true;
      withoutComments += ch;
    } else if (ch === "/" && next === "/") {
      i += 2;
      while (i < text.length && text[i] !== "\n") i++;
      if (i < text.length) withoutComments += "\n";
    } else if (ch === "/" && next === "*") {
      i += 2;
      while (i < text.length && !(text[i] === "*" && text[i + 1] === "/")) i++;
      i++;
    } else {
      withoutComments += ch;
    }
  }

  let cleaned = "";
  inString = false;
  escape = false;
  for (let i = 0; i < withoutComments.length; i++) {
    const ch = withoutComments[i]!;
    if (inString) {
      cleaned += ch;
      if (escape) escape = false;
      else if (ch === "\\") escape = true;
      else if (ch === "\"") inString = false;
      continue;
    }
    if (ch === "\"") {
      inString = true;
      cleaned += ch;
    } else if (ch === ",") {
      let lookahead = i + 1;
      while (lookahead < withoutComments.length && /\s/.test(withoutComments[lookahead]!)) lookahead++;
      const nextToken = withoutComments[lookahead];
      if (nextToken === "}" || nextToken === "]") continue;
      cleaned += ch;
    } else {
      cleaned += ch;
    }
  }
  return cleaned;
}

/** An entry of OpenCode's `permissions`. Of the rules that match, the last one counts. */
export type OpenCodePermissionRule = { action: string; resource: string; effect: "allow" | "ask" | "deny" };

const EFFECTS = new Set<unknown>(["allow", "ask", "deny"]);
const RENAMED = new Map([["write", "edit"], ["patch", "edit"], ["apply_patch", "edit"], ["task", "subagent"], ["bash", "shell"]]);

/** The rules of one configuration, in the order in which OpenCode reads its older and its newer spellings. */
export function openCodeConfigRules(config: unknown): OpenCodePermissionRule[] {
  if (!config || typeof config !== "object" || Array.isArray(config)) return [];
  const { tools, permission, permissions } = config as Record<string, unknown>;
  const rules: Array<{ action: unknown; resource: unknown; effect: unknown }> = [];
  const add = (name: string, resource: string, effect: unknown) => rules.push({ action: RENAMED.get(name) ?? name, resource, effect });
  const entries = (value: unknown): Array<[string, unknown]> => value && typeof value === "object" && !Array.isArray(value) ? Object.entries(value) : [];
  for (const [name, on] of entries(tools)) if (typeof on === "boolean") add(name, "*", on ? "allow" : "deny");
  if (typeof permission === "string") add("*", "*", permission);
  for (const [name, value] of entries(permission)) {
    if (typeof value === "string") add(name, "*", value);
    for (const [resource, effect] of entries(value)) add(name, resource, effect);
  }
  for (const rule of Array.isArray(permissions) ? permissions : []) rules.push({ action: rule?.action, resource: rule?.resource, effect: rule?.effect });
  return rules.filter((rule): rule is OpenCodePermissionRule =>
    typeof rule.action === "string" && typeof rule.resource === "string" && EFFECTS.has(rule.effect));
}

const MAX_CONFIG_BYTES = 1024 * 1024;

/** Return undefined for an absent path. All other errors mean the rules are unknown. */
export function readOpenCodeConfigText(file: string): string | undefined {
  const check = (meta: import("node:fs").Stats) => {
    if (!meta.isFile() || meta.size > MAX_CONFIG_BYTES) throw new Error("Not a bounded regular config file");
    return meta.size;
  };
  const meta = statSync(file, { throwIfNoEntry: false });
  if (!meta) {
    if (lstatSync(file, { throwIfNoEntry: false })) throw new Error("Unresolved config path");
    return undefined;
  }
  check(meta);
  const fd = openSync(file, constants.O_RDONLY | (constants.O_NONBLOCK ?? 0));
  try {
    const size = check(fstatSync(fd));
    const bytes = Buffer.alloc(size + 1);
    let at = 0;
    while (at < bytes.length) {
      const read = readSync(fd, bytes, at, bytes.length - at, null);
      if (!read) break;
      at += read;
    }
    if (at !== size) throw new Error("Config changed during read");
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes.subarray(0, at));
  } finally { closeSync(fd); }
}

export function normalizeOpenCodeEnv(env: NodeJS.ProcessEnv, platform = process.platform): void {
  if (platform !== "win32") return;
  for (const key of ["USERPROFILE", "HOME", "XDG_CONFIG_HOME", "OPENCODE_CONFIG_DIR", "OPENCODE_CONFIG", "OPENCODE_CONFIG_CONTENT"]) {
    const names = Object.keys(env).filter(name => name.toUpperCase() === key);
    const value = env[key] ?? (names.length ? env[names[0]!] : undefined);
    for (const name of names) if (name !== key) delete env[name];
    if (value !== undefined) env[key] = value;
  }
}

/** The rules of the user's and the project's own files, in OpenCode's order: its configuration folder,
 * `OPENCODE_CONFIG`, every folder from the root down to the workspace, then each `.opencode` in them. */
export function openCodeFileRules(workspace: string, env: NodeJS.ProcessEnv, platform = process.platform): { rules: OpenCodePermissionRule[]; complete: boolean } {
  const folders = [path.resolve(workspace)];
  while (path.dirname(folders[0]!) !== folders[0]) folders.unshift(path.dirname(folders[0]!));
  const both = (folder: string) => ["opencode.json", "opencode.jsonc"].map((name) => path.join(folder, name));
  const home = (platform === "win32" && env.USERPROFILE) || env.HOME || os.homedir();
  let complete = true;
  const rules = [
    ...both(opencodeConfigDir(env, home, workspace)),
    ...(env.OPENCODE_CONFIG ? [path.resolve(workspace, env.OPENCODE_CONFIG)] : []),
    ...folders.flatMap(both),
    ...folders.flatMap((folder) => both(path.join(folder, ".opencode"))),
  ].flatMap((file) => {
    try {
      const text = readOpenCodeConfigText(file);
      if (text === undefined) return [];
      const config = JSON.parse(stripJsonc(text));
      if (!config || typeof config !== "object" || Array.isArray(config)) throw new Error("Invalid config");
      return openCodeConfigRules(config);
    } catch {
      complete = false;
      return [];
    }
  });
  return { rules, complete };
}
