import { runToolAction } from "../../src/client-protocol/run-tools.js";
import type { RunSummary } from "../../src/client-protocol/run.js";
import { runInput } from "./run-presentation.js";

/** The steps that have a drawing of their own in a reply's status line. */
export type RunStep = "read" | "web" | "write" | "run" | "paint";

const IMAGE_TOOL = /image[_-]?(?:gen|edit|creat)|(?:generate|create|edit)[_-]?image|whiteboard[_-]?draw/i;
const WEB_TOOL = /web|browser|chrome|fetch[_-]?url|url[_-]?fetch/i;

/** What the run is doing right now, from the same step its status text names.
 * Thinking, plans, helpers and waits have no drawing. */
export function runStep(run: RunSummary): RunStep | undefined {
  if (run.phase === "answering") return "write";
  const step = run.current;
  if (run.phase !== "working" || step?.kind !== "tool" || step.status !== "running") return undefined;
  const name = step.name ?? "", input = runInput(step), action = runToolAction(name, input);
  if (IMAGE_TOOL.test(name)) return "paint";
  if (action === "read") return "read";
  if (action === "edit") return "write";
  if (action === "delegate" || action === "plan") return undefined;
  if (action === "execute") {
    // Codex names the reading commands it runs; every other command is a command.
    const actions = input.commandActions;
    return Array.isArray(actions) && actions.length === 1 && ["read", "search", "listFiles"].includes(actions[0]?.type) ? "read" : "run";
  }
  if (WEB_TOOL.test(name)) return "web";
  return action === "search" ? "read" : undefined;
}
