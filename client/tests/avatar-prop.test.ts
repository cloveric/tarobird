import { describe, expect, it } from "vitest";
import type { Block } from "../../src/client-protocol/index.js";
import { avatarPropKind } from "../src/avatar-prop.js";

const card = (name: string, options: { input?: unknown; phase?: string; status?: string; kind?: string; scoped?: boolean } = {}): Block[] => [{
  type: "card", elements: [], extra: { [options.scoped ? "scopedRun" : "nativeRun"]: {
    version: 1, id: "run_1", revision: 1, phase: options.phase ?? "working", startedAt: 1, updatedAt: 2, count: 1, completed: 0, failed: 0, truncated: false,
    current: { seq: 1, revision: 1, kind: options.kind ?? "tool", status: options.status ?? "running", at: 1, name, input: JSON.stringify(options.input ?? {}) },
  } },
}];

describe("avatarPropKind", () => {
  it.each([
    ["Read", "read"], ["Grep", "read"], ["Glob", "read"], ["view_file", "read"], ["ReadFile", "read"],
    ["Edit", "write"], ["Write", "write"], ["fileChange", "write"], ["apply_patch", "write"],
    ["Bash", "run"], ["commandExecution", "run"], ["run_command", "run"],
    ["WebSearch", "web"], ["WebFetch", "web"], ["mcp__web-search__web_search", "web"], ["search_web", "web"], ["FetchURL", "web"], ["mcp__claude-in-chrome__navigate", "web"],
    ["generate_image", "paint"], ["image_generation", "paint"], ["whiteboard_draw", "paint"],
  ] as const)("%s holds %s", (name, prop) => { expect(avatarPropKind(card(name))).toBe(prop); });

  it.each(["Agent", "Task", "TodoWrite", "mcp__calendar__create_event", ""])("%s holds nothing", name => {
    expect(avatarPropKind(card(name))).toBeUndefined();
  });

  it("follows what Codex says a command does, not the command's text", () => {
    expect(avatarPropKind(card("commandExecution", { input: { commandActions: [{ type: "read", path: "a.ts" }] } }))).toBe("read");
    expect(avatarPropKind(card("commandExecution", { input: { description: "read the web page" } }))).toBe("run");
  });

  it("needs a running foreground step", () => {
    expect(avatarPropKind(card("Read", { phase: "thinking" }))).toBeUndefined();
    expect(avatarPropKind(card("Read", { phase: "waiting_approval", status: "waiting" }))).toBeUndefined();
    expect(avatarPropKind(card("engine_retry", { kind: "text" }))).toBeUndefined();
    expect(avatarPropKind(card("Read", { scoped: true }))).toBeUndefined();
    expect(avatarPropKind([{ type: "text", text: "reading a file" }])).toBeUndefined();
  });
});
