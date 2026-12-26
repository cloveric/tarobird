import type { Block } from "../../src/client-protocol/index.js";
import { nativeRun } from "../../src/client-protocol/run.js";
import { runToolAction } from "../../src/client-protocol/run-tools.js";
import { runInput } from "./run-presentation.js";

/** What a working Bot holds beside its reply avatar. */
export type AvatarPropKind = "read" | "write" | "run" | "web" | "paint";

const IMAGE_TOOL = /image[_-]?(?:gen|edit|creat)|(?:generate|create|edit)[_-]?image|whiteboard[_-]?draw/i;
const WEB_TOOL = /web|browser|chrome|fetch[_-]?url|url[_-]?fetch/i;

/** The step the run names in its own status line right now, never a guess from
 * the reply's text. Steps without a clear prop (plans, helpers, waits) hold nothing. */
export function avatarPropKind(blocks: readonly Block[]): AvatarPropKind | undefined {
  for (const block of blocks) {
    if (block.type !== "card") continue;
    const run = nativeRun(block);
    if (!run) continue;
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
  return undefined;
}
