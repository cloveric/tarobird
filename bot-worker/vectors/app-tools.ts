// Results of src/gateway/app-tools.ts, app-batch.ts and app-widget.ts for
// bot-worker/crates/gateway/tests/app_tools_recorded.rs.
// Run: npx tsx bot-worker/vectors/app-tools.ts
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, symlinkSync, truncateSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { createAppPlatformTools } from "../../src/gateway/app-tools.js";
import { appToolRegistration } from "../../src/gateway/app-tool-registration.js";
import { isCoreSendToolName, normalizeCoreSendTool, preflightCoreDeliveryPath, resolveCoreDeliveryRoots, resolveReplyArtifactPath, type CoreSendToolName } from "../../src/core/delivery-preflight.js";
import { withChannelProfile } from "../../src/gateway/platform-profile.js";
import { stripAlreadyDeliveredAppArtifacts } from "../../src/gateway/app-delivery.js";
import { GatewayArtifactUploadError } from "../../src/gateway/channel.js";
import { GatewayReceipts } from "../../src/gateway/receipts.js";
import { CANVAS_TOOL_NAMES } from "../../src/client-protocol/infinite-canvas.js";
import { workbenchOperations } from "../../src/client-protocol/workbench.js";

const sha = (value: string) => createHash("sha256").update(value).digest("hex");
for (const name of Object.keys(process.env)) if (/^(?:ASR_|TINGWU|TAROBOT)/u.test(name)) delete process.env[name];
process.env.HOME = "/nonexistent";

// --- Every tool set a session may be registered with -----------------------
// The module exports only the newest ones, so read the rest from a copy.
const names = ["legacyDefinitions", "batchDefinitions", "permissionDefinitions", "widgetDefinitions", "definitions", "workbenchDefinitions", "minimalWorkbenchDefinitions",
  "workbenchDefinitionsV7", "minimalWorkbenchDefinitionsV7", "workbenchDefinitionsV8", ...[9, 10, 11, 12, 13].flatMap(version => [`workbenchDefinitionsV${version}`, `minimalWorkbenchDefinitionsV${version}`]),
  "workbenchDefinitionsV14", "workbenchDefinitionsV15", "minimalWorkbenchDefinitionsV15", "workbenchDefinitionsV16", "minimalWorkbenchDefinitionsV16"];
const versionOf = (name: string) => Number(/V(\d+)$/u.exec(name)?.[1] ?? { legacyDefinitions: 1, batchDefinitions: 2, permissionDefinitions: 3, widgetDefinitions: 4, definitions: 5 }[name] ?? 6);
const copy = new URL("./.app-tools-copy.ts", import.meta.url);
const text = readFileSync(new URL("../../src/gateway/app-tools.ts", import.meta.url), "utf8");
writeFileSync(copy, text.replace(/from "\.\.\//gu, 'from "../../src/').replace(/from "\.\//gu, 'from "../../src/gateway/') + `\nexport { ${names.join(", ")} };\n`);
let internals: Record<string, Array<{ name: string }>>;
try { internals = await import(copy.href); } finally { rmSync(copy); }
const tools: string[] = [];
const contracts = names.map(name => ({
  version: versionOf(name), minimal: name.startsWith("minimal"), digest: sha(JSON.stringify(internals[name])),
  tools: internals[name]!.map(tool => { const json = JSON.stringify(tool); if (!tools.includes(json)) tools.push(json); return tools.indexOf(json); }),
}));

// --- Calls ------------------------------------------------------------------
// `$D` is the directory of a case. The channel records what reaches it and
// fails on request: "fail:CODE" or "refuse:CODE:STATUS:INDEX" in a caption or id.
type Log = unknown[];
const complain = (value: unknown) => {
  const [, kind, code, status, index] = /(fail|refuse):([^:]*)(?::(\d*))?(?::(\d*))?/u.exec(String(value ?? "")) ?? [];
  if (kind === "fail") throw new Error(code);
  if (kind === "refuse") throw new GatewayArtifactUploadError(code as "upload_failed", status ? Number(status) : undefined, index ? Number(index) : undefined);
};
const artifact = ({ bytes, ...rest }: { bytes: Buffer }) => ({ ...rest, size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") });
interface Setup {
  live?: "plugin" | "canvas" | "old"; omitted?: string; context?: unknown; contextError?: string; options?: Record<string, unknown>;
  replyTo?: string; turnInstructions?: string; turnText?: string; executionInstructions?: string; suppressDelivery?: boolean; ephemeral?: boolean; output?: false; session?: string; ended?: boolean; config?: Record<string, unknown>; botEnv?: string; workbenchError?: string;
}
const channelOf = (setup: Setup, log: Log) => ({
  sendArtifact: async ({ abortSignal, onActivity, bytes, name, mime, kind, caption, conversationId, messageId, replyTo }: any) => { log.push(["artifact", { conversationId, messageId, replyTo, artifacts: [artifact({ bytes, name, mime, kind } as never)], caption }]); complain(caption); return { messageId }; },
  sendArtifactBatch: async ({ abortSignal, onActivity, artifacts, conversationId, messageId, replyTo, caption }: any) => { log.push(["batch", { conversationId, messageId, replyTo, artifacts: artifacts.map(artifact), caption }]); complain(caption); return { messageId }; },
  ...(setup.live ? {
    sendWidget: async ({ widget, conversationId, messageId, replyTo }: any) => { log.push(["widget", { conversationId, messageId, replyTo, widget }]); complain(widget.title); return { messageId, ...(widget.title === "source" ? { source: { messageId, blockIndex: 0, version: 1 } } : {}) }; },
    workbenchContextOmitted: () => setup.omitted,
    workbenchContext: async () => { if (setup.contextError) throw new Error(setup.contextError); return setup.context; },
    workbench: async (request: any) => {
      log.push(["workbench", request]); if (setup.workbenchError) throw new Error(setup.workbenchError); complain(request.payload?.fail);
      return { requestId: request.requestId, status: request.payload?.status ?? "success", ...(request.payload?.shot ? { result: { screenshot: request.payload.shot } } : {}) };
    },
    workbenchImage: async ({ bytes, mime, name }: any) => { log.push(["image", { mime, name, size: bytes.length }]); return "att_image"; },
    workbenchScreenshot: async (requestId: string, attachmentId: string) => { log.push(["screenshot", requestId, attachmentId]); complain(attachmentId); return Buffer.from("shot"); },
    canvasAgentTools: async () => { log.push(["canvas tools"]); return [{ name: "canvas_get_state" }]; },
    canvasAgentCall: async (tool: string, args: any, projectId?: string) => { log.push(["canvas", tool, args, projectId ?? null]); complain(projectId); return { tool }; },
    pluginAgentSessions: async () => { log.push(["plugin sessions"]); return []; },
    pluginAgentTools: async ({ pluginId, tabId }: any) => { log.push(["plugin tools", pluginId ?? null, tabId ?? null]); complain(tabId && `fail:${tabId}`); return [{ name: "tool" }]; },
    pluginAgentCall: async ({ tool, arguments: args, pluginId, tabId }: any) => { log.push(["plugin", tool, args, pluginId ?? null, tabId ?? null]); complain(tool); return { ok: tool }; },
    supportsCanvasAgent: () => setup.live !== "old", supportsPluginAgent: () => setup.live === "plugin",
  } : {}),
});
const files: Record<string, string> = {
  "workspace/a.txt": "hello", "workspace/b.txt": "second", "workspace/same.txt": "hello", "workspace/empty.txt": "", "workspace/pic.png": "\u0089PNG\r\n\u001a\n", "workspace/报告 1.pdf": "%PDF-", "workspace/pic.svg": "<svg/>",
  "workspace/sub/deep.MP4": "video", "workspace/image.heic": "h", "out/made.webp": "RIFF1234WEBPVP8 ", "workspace/photo.jpg": "\u00ff\u00d8\u00ff\u00e0 jpeg", "workspace/long.txt": "a longer text", "outside/secret.txt": "outside", "state/config.json": "{}",
};
const sparse: Record<string, number> = { "workspace/half.bin": 300 * 1024 * 1024, "workspace/other.bin": 300 * 1024 * 1024, "workspace/huge.bin": 512 * 1024 * 1024 + 1 };
const base = realpathSync(mkdtempSync(path.join(os.tmpdir(), "tb-vectors-")));
let made = 0;
interface Call { name: string; arguments?: unknown; id?: string; session?: string; aborted?: boolean; change?: Record<string, string> }
const run = async (setup: Setup, calls: Call[]) => {
  const directory = path.join(base, `case${made++}`), log: Log = [], delivered: unknown[] = [];
  for (const [name, content] of Object.entries(files)) { mkdirSync(path.dirname(path.join(directory, name)), { recursive: true }); writeFileSync(path.join(directory, name), content, "latin1"); }
  for (const [name, size] of Object.entries(sparse)) { writeFileSync(path.join(directory, name), ""); truncateSync(path.join(directory, name), size); }
  const stateDir = path.join(directory, "state");
  if (setup.config) writeFileSync(path.join(stateDir, "config.json"), JSON.stringify(setup.config));
  if (setup.botEnv) writeFileSync(path.join(stateDir, "bot.env"), setup.botEnv);
  if (setup.session) await appToolRegistration(stateDir, "session").write({ toolVersion: setup.session });
  const controller = new AbortController(), stopped = new AbortController(); stopped.abort();
  let tools = createAppPlatformTools({
    channel: channelOf(setup, log) as never, stateDir, conversationId: "conv", replyTo: setup.replyTo, requestOutputDir: setup.output === false ? undefined : path.join(directory, "out"), workspaceOverride: path.join(directory, "workspace"),
    options: setup.options as never, turnInstructions: setup.turnInstructions, turnText: setup.turnText, executionInstructions: setup.executionInstructions, suppressDelivery: setup.suppressDelivery, ephemeral: setup.ephemeral,
    onDelivered: file => delivered.push(file), receipts: new GatewayReceipts(path.join(stateDir, "gateway-receipts")), signal: controller.signal,
  });
  const newest = tools.definitions, registered = await tools.isRegistered("session");
  const own = await tools.forSession!("session");
  if (own) tools = own;
  await tools.register("fresh");
  if (setup.ended) controller.abort();
  const results = [];
  for (const [index, call] of calls.entries()) {
    for (const [name, content] of Object.entries(call.change ?? {})) writeFileSync(path.join(directory, name), content);
    const args = JSON.parse(JSON.stringify(call.arguments ?? null).replaceAll("$D", directory));
    let activity = 0;
    try {
      const { text, isError } = await tools.call({ name: call.name, arguments: args, callId: call.id ?? `call${index}`, sessionId: call.session ?? "s", abortSignal: call.aborted ? stopped.signal : new AbortController().signal, onActivity: () => { activity++; } });
      results.push({ text, isError: isError ?? false, activity });
    } catch (error) { results.push({ thrown: (error as Error).name === "ZodError" ? "ZodError" : (error as Error).message }); }
  }
  const timeline = path.join(stateDir, "timeline.log.jsonl");
  const events = existsSync(timeline) ? readFileSync(timeline, "utf8").trim().split("\n").map(line => { const { timestamp, ...event } = JSON.parse(line); return event; }) : [];
  const digest = (list: readonly unknown[]) => sha(JSON.stringify(list));
  const record = {
    setup, calls, newest: digest(newest), registered, definitions: digest(tools.definitions), instructions: tools.instructions.length > 1200 ? sha(tools.instructions) : tools.instructions, turnInstructions: tools.turnInstructions && (tools.turnInstructions.length > 1200 ? sha(tools.turnInstructions) : tools.turnInstructions),
    executionInstructions: tools.executionInstructions, fresh: (await appToolRegistration(stateDir, "fresh").read(null))?.toolVersion, results, log, delivered, events, stateFiles: readdirSync(stateDir).sort(),
  };
  rmSync(directory, { recursive: true });
  return JSON.parse(JSON.stringify(record).replaceAll(directory, "$D").replace(/workbench-[0-9a-f-]{36}/gu, "workbench-UUID"));
};

const file = (name: string, args: object = {}) => ({ name: "app_send_file", arguments: { path: `$D/${name}`, kind: "file", ...args } });
const batch = (list: Array<[string, object?]>, caption?: string) => ({ name: "app_send_batch", arguments: { artifacts: list.map(([name, args]) => ({ path: `$D/${name}`, kind: "file", ...args })), ...(caption === undefined ? {} : { caption }) } });
const damaged = [undefined, null, "text", 1, true, [], {}, { arguments: {} }];
const target = { deviceId: "device", windowId: "window", tabId: "tab" };
const workbench = (request: object) => ({ name: "app_workbench", arguments: { requestId: "r1", ...request } });
const newer = ["app_plugin_agent", "app_canvas_agent", "app_workbench", "app_show_widget", "app_send_batch", "app_send_file", "app_capability", "app_unknown", "", "send_file"];
const cases: Array<[Setup, Call[]]> = [
  // What is registered decides the tools; each is tried once.
  ...contracts.map((contract): [Setup, Call[]] => [{ live: "plugin", session: contract.digest, options: { engine: "codex" }, turnText: "画图表 with slides, 发文件, baoyu canvas" }, newer.map(name => ({ name, arguments: {} }))]),
  [{ live: "plugin", session: "unknown" }, []], [{ live: "canvas" }, []], [{ live: "old" }, []], [{}, newer.map(name => ({ name, arguments: {} }))],
  ...(["plugin", "canvas", "old"] as const).map((live): [Setup, Call[]] => [{ live, options: { widgetsEnabled: false, engine: "claude" }, turnText: "画图表", turnInstructions: "first" }, [...newer.map(name => ({ name, arguments: {} })), { name: "app_capability", arguments: { topic: "widgets" } }, { name: "app_show_widget", arguments: { title: "t", summary: "s", html: "<p>x</p>" } }]]),
  [{ live: "plugin", suppressDelivery: true, turnInstructions: "", executionInstructions: "execution" }, newer.map(name => ({ name, arguments: {} }))],
  [{ live: "plugin", ephemeral: true, turnInstructions: "given" }, [...newer.map(name => ({ name, arguments: {} })), file("workspace/a.txt"), batch([["workspace/b.txt"]])]],
  [{ live: "plugin", ended: true }, [file("workspace/a.txt")]], [{ live: "plugin" }, [{ ...file("workspace/a.txt"), aborted: true }]],
  // One file
  [{ live: "plugin", replyTo: "msg_reply" }, [
    ...damaged.map(args => ({ name: "app_send_file", arguments: args })),
    { name: "app_send_file", arguments: { path: "workspace/a.txt", kind: "file" } }, { name: "app_send_file", arguments: { path: "", kind: "file" } }, file("workspace/a.txt", { kind: "text" }), file("workspace/a.txt", { caption: 1 }), file("workspace/a.txt", { caption: null }),
    file("workspace/a.txt", { caption: "x".repeat(12_001) }), file("workspace/a.txt", { to: "someone" }), file("x".repeat(4100)), file("workspace/missing.txt"), file("workspace"), file("workspace/empty.txt"), file("outside/secret.txt"), file("state/config.json"),
    file("workspace/huge.bin"), file("workspace/a.txt", { kind: "image" }), file("workspace/pic.svg", { kind: "image" }), file("workspace/image.heic", { kind: "image" }), file("workspace/pic.png", { kind: "image", caption: "图" }), file("workspace/报告 1.pdf"), file("workspace/sub/deep.MP4", { kind: "video" }), file("workspace/a.txt", { kind: "audio" }),
    file("out/made.webp", { kind: "image" }), file("workspace/sub/../a.txt", { caption: "x".repeat(12_000) }),
  ]],
  // Paths outside follow the current permission of the Bot.
  ...([{ config: { engine: "codex", approvalMode: "normal" } }, { config: { engine: "codex", approvalMode: "bypass" } }, { config: { engine: "claude", approvalMode: "normal", claudePermissionMode: "auto" } }, { config: { engine: "claude", approvalMode: "full-auto" } }, { config: { engine: "nonsense" } }, { config: { engine: "codex", approvalMode: 5 } },
    { config: { engine: "codex", approvalMode: "bypass" }, botEnv: "TAROBOT_ALLOW_ANY_FILE_PATH=0\n" }, { config: { engine: "codex", approvalMode: "bypass" }, botEnv: "# x\nTAROBOT_ALLOW_ANY_FILE_PATH=\"yes\"\n" }, { config: { engine: "codex", approvalMode: "normal" }, botEnv: "TAROBOT_ALLOW_ANY_FILE_PATH=1\n" }] as Setup[])
    .map((setup): [Setup, Call[]] => [{ live: "plugin", ...setup }, [file("outside/secret.txt"), file("state/config.json"), file("workspace/a.txt"), file("out/made.webp"), file("workspace/../outside/secret.txt"), batch([["workspace/b.txt"], ["outside/secret.txt"]]), workbench({ operation: "image.insert", target, imagePath: "$D/outside/secret.txt" })]]),
  // Repeated calls and repeated files
  [{ live: "plugin" }, [
    { ...file("workspace/a.txt"), id: "one" }, { ...file("workspace/a.txt"), id: "one" }, { ...file("workspace/b.txt"), id: "one" }, { ...file("workspace/a.txt"), id: "one", session: "other" }, { ...file("workspace/a.txt"), id: "two" },
    file("workspace/a.txt", { caption: "" }), file("workspace/a.txt", { caption: "new" }), file("workspace/a.txt", { kind: "audio" }), file("workspace/same.txt"), { ...file("workspace/a.txt"), change: { "workspace/a.txt": "changed" } }, { ...file("workspace/a.txt"), id: "one", change: { "workspace/a.txt": "" } },
  ]],
  // Failed deliveries
  [{ live: "plugin" }, [
    { ...file("workspace/a.txt", { caption: "fail:socket" }), id: "one" }, { ...file("workspace/a.txt", { caption: "fail:socket" }), id: "one" }, file("workspace/a.txt", { caption: "fail:socket" }),
    { ...file("workspace/a.txt", { caption: "refuse:upload_failed" }), id: "two" }, { ...file("workspace/a.txt", { caption: "refuse:upload_failed" }), id: "two" }, file("workspace/a.txt", { caption: "refuse:upload_failed:503" }), file("workspace/a.txt", { caption: "refuse:too-large:413:2" }), file("workspace/a.txt", { caption: "refuse:too-large:413:2" }),
  ]],
  // Several files
  [{ live: "plugin", replyTo: "msg_reply" }, [
    ...damaged.map(args => ({ name: "app_send_batch", arguments: args })),
    batch([]), batch(Array.from({ length: 51 }, () => ["workspace/a.txt"])), batch([["workspace/a.txt", { caption: "x".repeat(12_001) }]]), batch([["workspace/a.txt"]], "x".repeat(12_001)), batch([["workspace/a.txt", { extra: 1 }]]),
    batch(Array.from({ length: 20 }, () => ["workspace/a.txt", { caption: "\n".repeat(6000) }])), { name: "app_send_batch", arguments: { artifacts: "none" } }, { name: "app_send_batch", arguments: { artifacts: [{ path: "a.txt", kind: "file" }] } },
    batch([["workspace/a.txt"], ["workspace/missing.txt"]]), batch([["workspace/a.txt"], ["workspace/b.txt"], ["workspace/empty.txt"]]), batch([["workspace/half.bin"], ["workspace/other.bin"]]), batch([["workspace/huge.bin"]]), batch([["workspace/a.txt"], ["workspace/pic.svg", { kind: "image" }], ["workspace/b.txt", { kind: "image" }]]),
    batch([["workspace/a.txt"], ["workspace/a.txt"]]), batch([["workspace/a.txt"], ["workspace/a.txt", { caption: "again" }], ["workspace/same.txt"]], "titled"), batch([["workspace/pic.png", { kind: "image", caption: "图 1" }], ["workspace/报告 1.pdf"], ["workspace/sub/deep.MP4", { kind: "video", caption: "" }]]),
  ]],
  [{ live: "plugin" }, [
    { ...batch([["workspace/a.txt"], ["workspace/b.txt", { caption: "b" }]], "both"), id: "one" }, { ...batch([["workspace/a.txt"], ["workspace/b.txt", { caption: "b" }]], "both"), id: "one" }, { ...batch([["workspace/a.txt"]], "both"), id: "one" }, batch([["workspace/a.txt"], ["workspace/b.txt", { caption: "b" }]], "both"),
    batch([["workspace/a.txt"], ["workspace/b.txt", { caption: "b" }]]), batch([["workspace/a.txt"], ["workspace/pic.png"]]), file("workspace/a.txt"), file("workspace/b.txt", { caption: "b" }), file("workspace/b.txt"), batch([["workspace/b.txt"]]), batch([["workspace/pic.png"]]), file("workspace/pic.png"),
  ]],
  [{ live: "plugin" }, [
    { ...batch([["workspace/a.txt"], ["workspace/b.txt"]], "fail:socket"), id: "one" }, { ...batch([["workspace/a.txt"], ["workspace/b.txt"]], "fail:socket"), id: "one" }, batch([["workspace/a.txt"], ["workspace/b.txt"]], "fail:socket"), file("workspace/a.txt"), batch([["workspace/a.txt"]]),
  ]],
  [{ live: "plugin" }, [
    batch([["workspace/a.txt"], ["workspace/b.txt"]], "refuse:upload_failed:500:1"), batch([["workspace/a.txt"], ["workspace/b.txt"]], "refuse:upload_failed:500:0"), batch([["workspace/a.txt"], ["workspace/b.txt"]], "refuse:too-large"), batch([["workspace/a.txt"], ["workspace/b.txt"]]), file("workspace/a.txt"),
  ]],
  // Procedures
  ...([{ live: "plugin", context: { target } }, { live: "plugin", context: null }, { live: "plugin" }, { live: "plugin", omitted: "history_limit", context: { target } }, { live: "plugin", contextError: "workbench_input_pending" }, { live: "plugin", contextError: "workbench_context_unavailable" }, { live: "plugin", contextError: "socket" }, {}] as Setup[])
    .map((setup): [Setup, Call[]] => [setup, ["files", "documents", "media", "browser", "schedules", "questions", "widgets"].map(topic => ({ name: "app_capability", arguments: { topic } }))]),
  [{ live: "plugin", options: { engine: "claude", claudeChrome: true } }, [...damaged, { topic: "other" }, { topic: "files", more: 1 }, { topic: "browser" }].map(args => ({ name: "app_capability", arguments: args }))],
  // Widgets
  [{ live: "plugin", replyTo: "msg_reply" }, [
    ...damaged, { title: "t", summary: "s" }, { title: "", summary: "s", html: "<p>x</p>" }, { title: "t", summary: "s", html: "<p>x</p>", report: {} }, { title: "t", summary: "s", html: "<p>x</p>" }, { title: "source", summary: "s", html: "<p>x</p><script>go()</script>" },
    { title: "t", summary: "s", html: "<iframe src='https://example.com'></iframe>" }, { title: "t", summary: "s", html: "<script src='https://example.com/a.js'></script>" }, { title: "fail:widgets_disabled", summary: "s", html: "<p>x</p>" }, { title: "fail:widget_settings_unavailable", summary: "s", html: "<p>x</p>" }, { title: "fail:socket", summary: "s", html: "<p>x</p>" },
    { title: "table", summary: "s", report: { version: 1, columns: [{ key: "a", label: "A" }], rows: [{ a: 1 }] } },
  ].map(args => ({ name: "app_show_widget", arguments: args }))],
  [{ live: "plugin" }, [{ title: "t", summary: "s", html: "<p>x</p>" }, { title: "t", summary: "s", html: "<p>x</p>" }, { title: "other", summary: "s", html: "<p>x</p>" }].map(args => ({ name: "app_show_widget", arguments: args, id: "one" }))],
  // Canvas and plugins
  [{ live: "plugin" }, [
    ...damaged, { tool: "" }, { tool: "canvas_list_tools" }, { tool: "canvas_list_tools", arguments: [] }, { tool: "canvas_list_tools", arguments: { ignored: true }, projectId: "fail:no" }, { tool: "other" }, { tool: "x".repeat(129) }, { tool: "canvas_get_state", extra: 1 }, { tool: "canvas_get_state", projectId: "" },
    ...CANVAS_TOOL_NAMES.flatMap(tool => [{ tool }, { tool, arguments: {} }, { tool, arguments: { unknown: 1 }, projectId: "p1" }, { tool, arguments: { nodeIds: ["n1"], ids: ["n1"], ops: [], query: "q", projectId: "p" } }]), { tool: "canvas_get_state", projectId: "fail:canvas_tab_missing" },
  ].map(args => ({ name: "app_canvas_agent", arguments: args }))],
  [{ live: "plugin" }, [
    ...damaged, { action: "list" }, { action: "list_sessions" }, { action: "list_sessions", tool: "ignored", pluginId: "com.example.arcade" }, { action: "list_tools" }, { action: "list_tools", pluginId: "com.example.arcade", tabId: "tab-1_A" }, { action: "list_tools", pluginId: "Not An Id" }, { action: "list_tools", tabId: "a b" }, { action: "list_tools", tabId: "x".repeat(129) },
    { action: "call_tool" }, { action: "call_tool", tool: "" }, { action: "call_tool", tool: "x".repeat(161) }, { action: "call_tool", tool: "level", arguments: [] }, { action: "call_tool", tool: "level" }, { action: "call_tool", tool: "level", arguments: { b: 1, a: [null] }, pluginId: "com.example.arcade", tabId: "t" }, { action: "call_tool", tool: "fail:plugin_tab_closed" }, { action: "call_tool", tool: "level", more: 1 },
  ].map(args => ({ name: "app_plugin_agent", arguments: args }))],
  // The workbench
  [{ live: "plugin" }, [
    ...damaged.map(args => ({ name: "app_workbench", arguments: args })), workbench({}), workbench({ operation: "unknown" }), workbench({ operation: "tabs.list", contextMessageId: "msg_1" }), workbench({ operation: "tabs.list", requestId: "a b" }), workbench({ operation: "tabs.list", imagePath: 1 }), workbench({ operation: "tabs.list", target: { deviceId: "d" } }),
    ...workbenchOperations.flatMap(operation => [workbench({ operation }), workbench({ operation, target }), workbench({ operation, target, payload: {} }), workbench({ operation, target, payload: { format: "slides", content: "x", title: "t", url: "https://example.com" }, expectedRevision: 1 }), workbench({ operation, payload: { source: { delivered: true } } })]),
    ...["success", "applied", "applied_not_saved", "conflict", "unknown"].map(status => workbench({ operation: "browser", target, payload: { action: "snapshot", status } })),
    ...[{ attachmentId: "att_1" }, { attachmentId: "att_1", mime: "image/jpeg" }, { attachmentId: 1 }, "none", { attachmentId: "fail:gone" }].map(shot => workbench({ operation: "browser", target, payload: { action: "screenshot", shot } })),
  ]],
  [{ live: "plugin", output: false }, [workbench({ operation: "browser", target, payload: { action: "screenshot", shot: { attachmentId: "att_1" } } })]],
  [{ live: "plugin" }, [
    "workbench_context_unavailable", "design_canvas_removed", "workbench_slides_host_update_required", "workbench_markdown_host_update_required", "workbench_design_host_update_required", "workbench_design_open_host_update_required", "workbench_design_suite_host_update_required", "workbench_target_required",
    "workbench_open_target_required", "workbench_open_target_mismatch", "workbench_open_target_unavailable", "workbench_input_pending", "workbench_busy", "workbench_target_closed", "workbench_app_unavailable", "workbench_target_ambiguous", "workbench_capability_unsupported", "socket",
  ].flatMap(code => ["whiteboard.read", "whiteboard.patch"].map(operation => workbench({ operation, target, payload: { fail: `fail:${code}` } })))],
  ...["workbench_busy", "workbench_target_closed", "workbench_capability_unsupported", "design_canvas_removed", "connection_closed", "gateway_disconnected", "workbench_outcome_unknown", "workbench_turn_ended", "workbench_bot_disconnected", "request_id_conflict", "workbench_user_turn_required", "workbench_host_update_required"].map((workbenchError): [Setup, Call[]] => [{ live: "plugin", workbenchError }, [
    { operation: "design.read", target, payload: {} }, { operation: "design.publish", target, expectedRevision: 0, payload: { files: { "project/Main.dc.html": { content: "<x-dc>Design</x-dc>", contentType: "text/html" } } } }, { operation: "markdown.read", target }, { operation: "whiteboard.read" }, { operation: "tabs.list" },
    { operation: "design.create", target: { deviceId: "device", windowId: "window" }, payload: { title: "Design", format: "slides" } }, { operation: "design.open", payload: { format: "slides" } }, { operation: "whiteboard.create" }, { operation: "browser", payload: { action: "navigate", url: "https://example.org/" } },
    { operation: "chart.open", target, payload: { source: { messageId: "report", blockIndex: 0, version: 1 } } }, { operation: "chart.update", target, payload: { source: { messageId: "report", blockIndex: 0, version: 1 }, previousSource: { messageId: "older" } } }, { operation: "markdown.patch", target, expectedRevision: 2, payload: { edits: [{ oldText: "", newText: "x" }] } }, { operation: "markdown.patch", target, expectedRevision: 2, payload: { edits: [{ oldText: "a", newText: "x" }] } },
    { operation: "design.restore", target, payload: { version: 3 }, expectedRevision: 5 }, { operation: "design.comments.reply", target, payload: { threadId: "c_0123456789", text: "done" } }, { operation: "design.history.list", target, payload: { limit: 20 } },
  ].map(workbench)]),
  [{ live: "plugin" }, [...workbenchOperations.map(operation => workbench({ operation, target, payload: { fail: "fail:socket" } }))]],
  [{ live: "plugin" }, [
    workbench({ operation: "image.insert", target, imagePath: "$D/workspace/pic.png" }), workbench({ operation: "image.insert", target, imagePath: "$D/workspace/pic.png", payload: { x: 1, attachmentId: "att_image", y: 2 } }), workbench({ operation: "image.insert", target, imagePath: "$D/workspace/pic.png", payload: { attachmentId: "att_other" } }),
    workbench({ operation: "image.insert", target, imagePath: "" }), workbench({ operation: "tabs.list", imagePath: "$D/workspace/pic.png" }), ...["photo.jpg", "long.txt", "missing.png", "a.txt", "empty.txt", "huge.bin", "pic.svg"].map(name => workbench({ operation: "image.insert", target, imagePath: `$D/workspace/${name}` })),
    workbench({ operation: "image.insert", target, imagePath: "$D/outside/secret.txt" }), workbench({ operation: "image.insert", target, imagePath: "workspace/pic.png" }), workbench({ operation: "image.insert", target, imagePath: "x".repeat(4097) }), workbench({ operation: "image.insert", target, imagePath: "$D/out/made.webp", payload: { fail: "fail:socket" } }),
  ]],
];
const recorded = [];
for (const [setup, calls] of cases) recorded.push(await run(setup, calls));

// --- Reply text after native deliveries --------------------------------------
const stripDirectory = path.join(base, "strip");
mkdirSync(path.join(stripDirectory, "sub"), { recursive: true });
for (const name of ["a.txt", "b.txt", "sub/c d.png"]) writeFileSync(path.join(stripDirectory, name), name);
const receipts = [{ path: "$D/a.txt", sha256: sha("a.txt"), messageId: "msg_1" }, { path: "$D/sub/c d.png", sha256: sha("sub/c d.png"), messageId: "msg_1" }, { path: "$D/b.txt", sha256: sha("older"), messageId: "msg_2" }];
const tag = (payload: unknown) => `\`\`\`tool-call\n${JSON.stringify(payload)}\n\`\`\``;
const replies = [
  "", "Nothing to send.", "Done [send-file:$D/a.txt]", "[send-image:$D/a.txt] and [send-file:$D/b.txt]", "[send-file:$D/sub/../a.txt]\n\n\nmore", "[send-file:$D/missing.txt]", "[send-file:a.txt]", "`[send-file:$D/a.txt]`", "a\n[send-file:$D/a.txt]\nb",
  tag({ name: "send.file", payload: { path: "$D/a.txt" } }), `before\n${tag({ name: "send.image", payload: { path: "$D/sub/c d.png", caption: "c" } })}\nafter`, tag({ name: "send.batch", payload: { files: ["$D/a.txt", "$D/b.txt"] } }), tag({ name: "send.batch", payload: { message: "all", files: ["$D/a.txt"] } }),
  tag({ name: "send.batch", payload: { files: [{ path: "$D/a.txt", caption: "x" }, { path: "$D/b.txt", caption: "y" }], images: ["$D/sub/c d.png"] } }), tag({ name: "send.batch", payload: { files: [] } }), tag({ name: "send.file", payload: {} }), tag({ name: "other.tool", payload: { path: "$D/a.txt" } }), "```tool-call\nnot json\n```",
  tag({ name: "send.file", payload: { path: "$D/a.txt", caption: "with words" } }), `[send-file:$D/a.txt]\n${tag({ name: "send.file", payload: { path: "$D/b.txt" } })}`, "[send-file:$D/a.txt][send-file:$D/a.txt]", "[tool:{\"name\":\"send.file\",\"payload\":{\"path\":\"$D/a.txt\"}}]",
];
const strip = [];
for (const reply of replies) for (const queued of [[], ["$D/b.txt"]]) {
  const real = (value: string) => value.replaceAll("$D", stripDirectory);
  const result = await stripAlreadyDeliveredAppArtifacts(real(reply), receipts.map(receipt => ({ ...receipt, path: real(receipt.path) })), new Set(queued.map(real)));
  strip.push({ reply, queued, result: JSON.parse(JSON.stringify({ result }).replaceAll(stripDirectory, "$D")).result });
}

// --- Checks before a file is read --------------------------------------------
const payloads: unknown[] = [
  null, "text", [], {}, { path: "/a.txt" }, { path: " /a.txt ", caption: " c " }, { path: "/a.txt", caption: "" }, { path: "/a.txt", caption: 1 }, { path: "" }, { path: "  " }, { path: 1 }, { path: "a.png", message: "m" }, { path: "/a.txt", message: 5 },
  { files: "a" }, { files: [] }, { files: [""] }, { files: [" "] }, { files: [123] }, { files: [null] }, { files: ["/a.txt", "/b.JPEG", "/c.svg", "/d.webp "] }, { files: [{ path: "/a.png", caption: "P" }, { path: "/b.pdf" }] }, { files: [{ caption: "x" }] }, { files: [{ path: "" }] }, { files: [{ path: "/a.pdf", caption: 3 }] }, { files: [{ path: "/a.pdf", extra: true }] },
  { images: ["/a.png", { path: "/b.png", caption: " b " }] }, { images: [{ file: "/a.png" }] }, { images: {} }, { images: [1] }, { audios: ["/a.mp3"] }, { audios: [{ path: "/a.mp3" }] }, { audio: ["/a.mp3"] }, { videos: ["/a.mp4", ""] }, { videos: [false] }, { video: ["/a.mp4"] },
  { message: " hello ", files: ["/a.txt"], images: ["/b.png"], audios: ["/c.mp3"], videos: ["/d.mp4"] }, { message: "only text" }, { message: 7, files: ["/a.txt"] }, { text: "t", caption: "c", files: ["/a.txt"] }, { images: Array.from({ length: 21 }, (_, index) => `/workspace/p${index + 1}.png`) },
  { files: ["/same.txt", "/same.txt"], images: ["/same.txt"] }, { artifacts: [{ path: "/a.txt", kind: "file" }] },
];
const sendTools = ["send.file", "send.image", "send.audio", "send.video", "send.batch"].flatMap(name => payloads.map(payload => ({ name, payload, result: normalizeCoreSendTool(name as CoreSendToolName, payload) })));
const sendNames = ["send.file", "send.batch", "send.widget", "SEND.FILE", ""].map(name => [name, isCoreSendToolName(name)]);
const checks = path.join(base, "checks");
const tree = ["state/workspace/a.txt", "state/workspace/.env", "state/workspace/.ssh/id_rsa", "state/workspace/key.pem", "state/workspace/credentials.json", "state/workspace/a b.txt", "state/workspace/c%20d.txt", "state/workspace/c d.txt", "state-other/b.txt", "out/made.txt", "override/o.txt", "group/one/g.txt", "group/two/g.txt", "elsewhere/x.txt"];
const links: Record<string, string> = { "state/workspace/escape.txt": "elsewhere/x.txt", "state/workspace/inside.txt": "state/workspace/a.txt", "state/workspace/plain.txt": "state/workspace/.env", "group/linked": "elsewhere", "state/workspace/dangling%20x.txt": "nowhere" };
for (const name of tree) { mkdirSync(path.dirname(path.join(checks, name)), { recursive: true }); writeFileSync(path.join(checks, name), name); }
for (const [name, to] of Object.entries(links)) symlinkSync(path.join(checks, to), path.join(checks, name));
const inputs = [{}, { stateDir: "$D/state" }, { stateDir: "$D/missing" }, { stateDir: "$D/state", requestOutputDir: "$D/out" }, { stateDir: "$D/state", workspaceOverride: "$D/override" }, { stateDir: "$D/state", workspaceOverride: "$D/group/one", groupWorkspaces: ["$D/group/one", "$D/group/two"] }, { stateDir: "$D/state", groupWorkspaces: ["$D/group/linked", "$D/group/none"] }, { explicitAllowedRoots: ["$D/elsewhere", "$D/group/linked"] }];
const paths = [...tree.map(name => `$D/${name}`), ...Object.keys(links).map(name => `$D/${name}`), "$D/group/linked/x.txt", "", "  ", " $D/state/workspace/a.txt\n", "state/workspace/a.txt", "$D/state/workspace", "$D/state/workspace/a.txt/x", "$D/state/workspace/../../elsewhere/x.txt", "$D/STATE/none.txt"];
const place = (value: unknown) => JSON.parse(JSON.stringify(value).replaceAll("$D", checks));
const shown = (value: unknown) => JSON.parse(JSON.stringify(value ?? null).replaceAll(checks, "$D").replace(/inode:\d+:\d+/gu, "inode"));
const preflight = [];
for (const input of inputs) {
  const roots = await withChannelProfile("gateway", () => resolveCoreDeliveryRoots(place(input)));
  const results = [];
  for (const file of paths) results.push(shown(await withChannelProfile("gateway", () => preflightCoreDeliveryPath(place(file), roots))));
  preflight.push({ input, roots: shown(roots), results });
}
const replyPaths = [];
for (const file of ["$D/state/workspace/a%20b.txt", "$D/state/workspace/c%20d.txt", " $D/state/workspace/a%20b.txt ", "$D/state/workspace/dangling%20x.txt", "$D/state/workspace/none%20", "$D/state/workspace/a.txt/b%20c", "a%20b.txt", "$D/none%20/x", "$D/no%20ne/x%20y"]) replyPaths.push([file, shown(await resolveReplyArtifactPath(place(file)))]);
rmSync(base, { recursive: true });

writeFileSync(new URL("./app-tools.json", import.meta.url), JSON.stringify({ tools, contracts, files, sparse, cases: recorded, receipts, strip, sendTools, sendNames, tree, links, paths, preflight, replyPaths }, null, 1) + "\n");
console.log(`${contracts.length} contracts, ${recorded.length} cases, ${recorded.reduce((sum, one) => sum + one.calls.length, 0)} calls`);
