import { readFileSync } from "node:fs";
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

/** The rules of the user's and the project's own files, in OpenCode's order: its configuration folder,
 * `OPENCODE_CONFIG`, every folder from the root down to the workspace, then each `.opencode` in them. */
export function openCodeFileRules(workspace: string, env: NodeJS.ProcessEnv): OpenCodePermissionRule[] {
  const folders = [path.resolve(workspace)];
  while (path.dirname(folders[0]!) !== folders[0]) folders.unshift(path.dirname(folders[0]!));
  const both = (folder: string) => ["opencode.json", "opencode.jsonc"].map((name) => path.join(folder, name));
  return [
    ...both(opencodeConfigDir(env, env.HOME || os.homedir(), workspace)),
    ...(env.OPENCODE_CONFIG ? [path.resolve(workspace, env.OPENCODE_CONFIG)] : []),
    ...folders.flatMap(both),
    ...folders.flatMap((folder) => both(path.join(folder, ".opencode"))),
  ].flatMap((file) => {
    try {
      return openCodeConfigRules(JSON.parse(stripJsonc(readFileSync(file, "utf8"))));
    } catch {
      // Missing, or OpenCode cannot read it either.
      return [];
    }
  });
}
