/**
 * The real bridge extension on a stand-in for Pi's extension API, driven by a test of
 * `tb-engine-pi` (`tests/pi/bridge.rs`, `the_real_extension_works_with_this_host`) through
 * lines of JSON on stdin and stdout. The endpoint and token come from the environment, as in Pi.
 *   node --import tsx bot-worker/vectors/pi-bridge-peer.ts
 */
import readline from "node:readline";

import tarobirdPiBridge from "../../src/codex/pi-bridge-extension.js";

type Any = any;
const EXTENSION_PATH = "/srv/tarobird/dist/pi-bridge-extension.js";
const builtin = (name: string) => ({ path: `builtin:${name}`, source: "builtin", scope: "temporary", origin: "top-level" });
const extension = (file: string) => ({ path: file, source: "cli", scope: "temporary", origin: "top-level" });

function fakePi() {
  const handlers = new Map<string, Any>(), tools = new Map<string, Any>(), commands = new Map<string, Any>(), mcp = new Map<string, Any>();
  const seen = { labels: [] as Any[], registrations: [] as string[], mcpLog: [] as string[], controls: [] as Any[] };
  let active = ["read", "bash"];
  const foreign = new Map<string, Any>(["read", "bash", "grep"].map(name => [name, { name, description: `Pi's ${name}`, exposure: "direct", sourceInfo: builtin(name) }]));
  const api = {
    on(event: string, handler: Any) { handlers.set(event, handler); },
    registerTool(definition: Any) { seen.registrations.push(definition.name); if (!tools.has(definition.name)) active.push(definition.name); tools.set(definition.name, definition); },
    registerCommand(name: string, definition: Any) { commands.set(name, definition); },
    getAllTools: () => {
      const merged = new Map(foreign);
      for (const tool of tools.values()) {
        const existing = merged.get(tool.name);
        if (!existing || existing.sourceInfo?.source === "builtin") merged.set(tool.name, { name: tool.name, description: tool.description, exposure: "direct", sourceInfo: extension(EXTENSION_PATH) });
      }
      return [...merged.values()];
    },
    getCommands: () => [...commands.keys()].map(name => ({ name, source: "extension", sourceInfo: extension(EXTENSION_PATH) })),
    getActiveTools: () => [...active],
    setActiveTools(names: string[]) { active = [...names]; },
    setLabel(entryId: string, label: string | undefined) { seen.labels.push([entryId, label ?? null]); },
    getSettings: () => ({ defaultProvider: "synthetic", compaction: { enabled: true } }),
    registerMcpServer(name: string, config: Any) {
      if (typeof config.command !== "string" && typeof config.url !== "string") throw new Error(`Invalid MCP server "${name}"`);
      mcp.set(name, config); seen.mcpLog.push(`+${name}`);
    },
    unregisterMcpServer(name: string) { if (mcp.delete(name)) seen.mcpLog.push(`-${name}`); },
  };
  const context = {
    navigateTree: async (id: string, options: Any) => { seen.controls.push(["navigate", id, options]); if (id === "refused") throw new Error("Cannot navigate while streaming"); return { cancelled: false }; },
    reload: async () => { seen.controls.push(["reload"]); },
    fork: async (id: string, options: Any) => { seen.controls.push(["fork", id, options]); return { cancelled: true }; },
  };
  return { api, handlers, tools, commands, foreign, seen, context, active: () => active, mcp: () => Object.fromEntries(mcp) };
}

let pi = fakePi();
await tarobirdPiBridge(pi.api as Any);

const operations: Record<string, (input: Any) => unknown> = {
  tool_call: ({ toolName, input, abortAfterMs }) => {
    const controller = new AbortController();
    if (abortAfterMs) setTimeout(() => controller.abort(), abortAfterMs);
    return pi.handlers.get("tool_call")({ toolName, toolCallId: `call-${toolName}`, input }, { signal: controller.signal });
  },
  execute: ({ name, id, params }) => pi.tools.get(name).execute(id, params),
  event: ({ event, payload, trusted }) => pi.handlers.get(event)(payload, { isProjectTrusted: () => trusted }),
  foreign: ({ tool }) => { pi.foreign.set(tool.name, tool); },
  command: ({ text }) => { const [name, id] = text.slice(1).split(" "); return pi.commands.get(name).handler(id, pi.context); },
  reload: async () => { pi = fakePi(); await tarobirdPiBridge(pi.api as Any); },
  state: () => ({ ...pi.seen, active: pi.active(), mcp: pi.mcp(), handlers: [...pi.handlers.keys()].sort(), environment: Object.keys(process.env).filter(name => name.startsWith("TAROBIRD_PI_")) }),
};

process.stdout.write("ready\n");
for await (const line of readline.createInterface({ input: process.stdin })) {
  const { n, op, ...input } = JSON.parse(line);
  void Promise.resolve().then(() => operations[op]!(input))
    .then(ok => ({ n, ok: ok ?? null }), error => ({ n, error: String(error?.message ?? error) }))
    .then(answer => process.stdout.write(`${JSON.stringify(answer)}\n`));
}
process.exit(0);
