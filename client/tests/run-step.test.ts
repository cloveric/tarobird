import { describe, expect, it } from "vitest";
import type { RunSummary } from "../../src/client-protocol/run.js";
import { runStep } from "../src/run-step.js";

const run = (name?: string, options: { input?: unknown; phase?: RunSummary["phase"]; status?: "running" | "waiting" | "done"; kind?: "tool" | "text" } = {}): RunSummary => ({
  version: 1, id: "run_1", revision: 1, phase: options.phase ?? "working", startedAt: 1, updatedAt: 2, count: 1, completed: 0, failed: 0, truncated: false,
  ...(name === undefined ? {} : { current: { seq: 1, revision: 1, kind: options.kind ?? "tool", status: options.status ?? "running", at: 1, name, input: JSON.stringify(options.input ?? {}) } }),
});

describe("runStep", () => {
  it.each([
    ["Read", "read"], ["Grep", "read"], ["Glob", "read"], ["view_file", "read"], ["ReadFile", "read"],
    ["Edit", "write"], ["Write", "write"], ["fileChange", "write"], ["apply_patch", "write"],
    ["Bash", "run"], ["commandExecution", "run"], ["run_command", "run"],
    ["WebSearch", "web"], ["WebFetch", "web"], ["mcp__web-search__web_search", "web"], ["search_web", "web"], ["FetchURL", "web"], ["mcp__claude-in-chrome__navigate", "web"],
    ["generate_image", "paint"], ["image_generation", "paint"], ["whiteboard_draw", "paint"],
  ] as const)("%s shows %s", (name, prop) => { expect(runStep(run(name))).toBe(prop); });

  it.each(["Agent", "Task", "TodoWrite", "mcp__calendar__create_event", ""])("%s shows the sweets", name => {
    expect(runStep(run(name))).toBeUndefined();
  });

  it("follows what Codex says a command does, not the command's text", () => {
    expect(runStep(run("commandExecution", { input: { commandActions: [{ type: "read", path: "a.ts" }] } }))).toBe("read");
    expect(runStep(run("commandExecution", { input: { description: "read the web page" } }))).toBe("run");
  });

  it("needs a step that is running", () => {
    expect(runStep(run("Read", { phase: "thinking" }))).toBeUndefined();
    expect(runStep(run("Read", { phase: "waiting_approval", status: "waiting" }))).toBeUndefined();
    expect(runStep(run("engine_retry", { kind: "text" }))).toBeUndefined();
  });

  it("writes while the answer is being written, whatever ran last", () => {
    expect(runStep(run(undefined, { phase: "answering" }))).toBe("write");
    expect(runStep(run("Bash", { phase: "answering", status: "done" }))).toBe("write");
    expect(runStep(run())).toBeUndefined();
  });
});
