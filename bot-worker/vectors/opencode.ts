// Records what the pure parts of the OpenCode and custom ACP adapters make of
// ordinary, odd and random input, and what the schemas of the ACP SDK accept:
//   npx tsx bot-worker/vectors/opencode.ts
// Replayed by the `vectors` tests of crates/engine-opencode.
import { toOpenCodeEffort } from "../../src/runtime/opencode-model-discovery.js";
import { zCreateElicitationRequest, zRequestPermissionRequest, zSessionNotification } from "../../node_modules/@agentclientprotocol/sdk/dist/v1/unstable/schema/zod.gen.js";
import { chance, exposed, pick, random, save, some } from "./opencode-lib.js";

const names = ["RequestError", "OpenCodeHistoryError", "normalizeConfigOptions", "afterUnconfirmedModelChange", "readAcpErrorMessage", "isMissingSessionError", "historyRejection",
  "extractTextFromContent", "extractDiffsFromContent", "extractLocationPath", "extractToolUsage", "isProbablyUtf8Text", "mapPlanStatus", "isSubagentToolName", "extractSubagentLabel",
  "extractChildSessionMeta", "extractChildSessionIdFromParentTool", "isBackgroundSubagentLaunch", "mapChildTerminalStatus", "extractToolResultPayload", "formatChildToolProgress",
  "extractBaseMessageId", "formatTimeoutMinutes", "openCodeLaunchKey"];
const oc = await exposed("src/codex/opencode-acp-adapter.ts", names);
const custom = await exposed("src/codex/custom-acp-adapter.ts", ["isUnrecoverableMissingSessionError"]);
// No program can be found, let alone a real engine.
process.env.PATH = "";
const times = <T>(count: number, make: (index: number) => T) => Array.from({ length: count }, (_, index) => make(index));
const once = <T>(rows: T[]) => [...new Map(rows.map(row => [JSON.stringify(row), row])).values()];

const odd = [null, "", "  ", 0, 1, -1.5, true, false, [], {}, ["a"], { a: 1 }] as const;
const long = "long words and 字 ".repeat(34);
const words = ["Audit auth", " spaced\n out\ttext ", "task", "Subagent", "é😀", ...odd];
const list = (item: () => unknown, most = 4) => chance(8) ? pick(odd) : times(random(most + 1), () => chance(8) ? pick(odd) : item());

// ---- Configuration -----------------------------------------------------------
const selects = times(250, () => list(() => some({
  id: ["model", "effort", "mode", "x", "", ...odd], category: ["model", "thought_level", "mode", ...odd], currentValue: ["high", "persistent", "a/b", ...odd],
  options: times(3, () => list(() => some({ value: ["persistent", "default", "high", "a/b", ...odd], name: ["Name", null] }, 80))),
}, 85)));
const config = selects.map(raw => {
  const options = oc.normalizeConfigOptions(raw);
  const shown = (values: any[]) => values.map(({ id, category, currentValue, options: choices }) => [id, category, currentValue ?? null, choices.map((choice: any) => choice.value)]);
  return [raw, shown(options), shown(oc.afterUnconfirmedModelChange(options))];
});
const contents = [undefined, "", "   ", "{", "[]", "null", "1", '"x"', '{"permission":"allow","model":"a"}', '{"b":1,"permission":{"*":"allow"},"a":{"z":1.0,"y":[1e21,"é"]}}', ' {"mcp":{}} ',
  // What a file denies stays denied.
  '{"permission":"deny"}', '{"permission":{"task":"deny"},"permissions":[{"action":"*","resource":"*","effect":"ask"}],"b":1}', '{"permissions":[{"action":"*","resource":"a","effect":"allow"}]}',
  '{"tools":{"webfetch":false,"bash":true,"x":1},"permission":{"bash":{"*":"allow","rm *":"deny","rm -i *":"allow"},"write":"sometimes","read":{"secret/*":"deny","é":"ask"}},"permissions":[{"action":"gr?p","resource":"docs/*","effect":"allow"},{"action":"x"},null,{"action":"l*t","resource":"*","effect":"ask"},{"action":"to*re*","resource":"*","effect":"allow"}]}'];
const configContent = ["normal", "bypass", "read-only"].flatMap(mode => contents.map(raw => [mode, raw ?? null, oc.buildOpenCodeConfigContent(mode, raw)]));
const launchKeys = [["/a", "{}", []], ["/a b", "{\"a\":1}", ["/x", "é\"\\"]], ["C:\\a", "{}", ["\u2028"]]].map(([dir, content, extra]) => [dir, content, extra, oc.openCodeLaunchKey(dir, content, extra)]);
const effort = [undefined, "", " ", "off", " OFF ", "High", "persistent", "max", "ultra", "default", "x y"].map(value => [value ?? null, toOpenCodeEffort(value)]);
const minutes = [0, 1, 29_999, 30_000, 60_000, 89_999, 90_000, 150_000, 3_600_000, 5_430_001].map(ms => [ms, oc.formatTimeoutMinutes(ms)]);

// ---- Errors ------------------------------------------------------------------
const messages = ["Internal error", "Session not found", "session  not\nfound: ses_1", "unknown session x", "no such session", "session does not exist", "mysession not found", "Session expired", "missing session", "Resource not found", "not found", "file not found", "cancelled", "session not found (timeout)",
  "unauthorized: session not found", "rate limit", "Rate  Limit session not found", "enoent", "", "Method not found"];
const ids = ["ses_1", "ses_2", " ses_1 ", "session://ses_1", "session://ses_2", "file:///x", "/abs", ""];
const errors = once(times(700, () => {
  const kind = pick(["request", "request", "request", "plain", "history"]);
  const data = chance(15) ? pick([null, "text", 5, [], ["a"], undefined]) : some({
    details: ["Internal error", "More to say", "  padded ", "", 5, null], sessionId: [...ids, 0, 1, null], session_id: ids, resourceId: ids, resourceType: ["session", "Session", "file", 1], resource: ["session", "SESSION", "ses_1", "file"],
    uri: ids, path: ["/x", " ", ""], file: ["x"], cwd: ["/", ""], filePath: ["a"], dir: ["d"], directory: ["d"],
  }, 14);
  return [kind, kind === "history" ? pick(["unsupported", "source_missing", "not_ready", "source_changed"]) : pick(messages), pick([-32002, -32002, -32601, -32603, -32000, -32700, -32600, -32602, -32800, 0, 1]), data ?? null];
})).map(([kind, message, code, data]) => {
  const error = kind === "request" ? new oc.RequestError(code, message, data ?? undefined) : kind === "history" ? new oc.OpenCodeHistoryError(message) : new Error(message as string);
  const rpc = new custom.AcpRpcError(message, kind === "history" ? { isTimeout: true } : kind === "plain" ? { data } : { code, data });
  return [kind, message, code, data, [oc.readAcpErrorMessage(error), oc.isMissingSessionError(error), oc.historyRejection(error), custom.isUnrecoverableMissingSessionError(rpc, "ses_1")]];
});

// ---- Tool calls ----------------------------------------------------------------
const block = () => {
  switch (random(5)) {
    case 0: return some({ type: ["text"], text: ["one", " two\n", "", 5] }, 90);
    case 1: case 2: return { type: "content", content: chance(10) ? pick(odd) : some({ type: ["text", "text", "image"], text: ["a\nb", " c ", "", "sessionID: ses_b", "Session_ID:ses_a", null] }, 90) };
    case 3: return some({ type: ["diff"], path: ["a.txt", " b.txt ", " ", 1], oldText: ["old\n", "", null, 1], newText: ["new\n", "", "old\n", "same\nmore\n", 1] }, 85);
    default: return { type: "terminal", terminalId: "t" };
  }
};
const content = times(400, () => list(block)).map(value => [value, chance(50) ? "fallback.txt" : null]).map(([value, path]) =>
  [value, path, oc.extractTextFromContent(value), oc.extractDiffsFromContent(value, path ?? undefined).map((diff: any) => [diff.path, diff.oldText ?? null, diff.newText])]);
const locations = times(60, () => list(() => some({ path: ["/a", " /b ", " ", "", 1, null], line: [1] }, 90))).map(value => [value, oc.extractLocationPath(value) ?? null]);
const counts = [0, 1, 250, 12_000_000_000, null, "5", true];
const usage = [...odd, ...times(200, () => some({ inputTokens: counts, outputTokens: counts, cachedReadTokens: counts, cachedTokens: counts }, 60))].map(raw => [raw, oc.extractToolUsage(raw) ?? null]);
const bytes = [[], [0], [65, 0], [0xff], [0xe5, 0xad, 0x97], [0xe5, 0xad], [0xef, 0xbb, 0xbf, 65], [0xed, 0xa0, 0x80], [0xf4, 0x90, 0x80, 0x80], [0xc0, 0x80], times(4095, () => 97).concat(0xc3, 0xa9), times(4096, () => 97).concat(0xc3), times(4096, () => 97).concat(0)];
const utf8 = bytes.map(data => [Buffer.from(data).toString("base64"), oc.isProbablyUtf8Text(Buffer.from(data))]);
const plan = [...odd, "completed", "DONE", "In_Progress", "in-progress", "active", "pending", " done"].map(value => [value, oc.mapPlanStatus(value)]);
const status = [undefined, "completed", " Done ", "idle", "finished", "SUCCEEDED", "success", "failed", "error", "errored", "timeout", "timed_out", "stopped", "cancelled", "canceled", "aborted", "killed", "interrupted", "running", "", "pending"]
  .map(value => [value ?? null, oc.mapChildTerminalStatus(value) ?? null]);
const toolNames = ["subagent", " Task ", "AGENT", "agents", "", "read"].map(name => [name, oc.isSubagentToolName(name)]);
const messageIds = [...odd, "m1", "m1:0", ":x", " m2:1:2 ", "a: b"].map(value => [value, oc.extractBaseMessageId(value) ?? null]);
const input = () => chance(10) ? pick(odd) : some({
  description: words, title: words, label: words, name: words, role: [long, ...words], subagent_type: ["explore", ...words], agent: words,
  prompt: ["Look at it", "x".repeat(80), "y".repeat(81), `${"字".repeat(75)}😀${"字".repeat(10)}`, long, ...words],
  run_in_background: [true, false, 1], background: [true, "true"], async: [true, null], sessionID: ["ses_a", "ses_own", " ", 1], sessionId: ["ses_b", ""],
}, 18);
const labels = once(times(500, () => [input(), pick([null, "A title", " task ", long, ""])])).map(([raw, title]) => [raw, title, oc.extractSubagentLabel(raw, title ?? undefined) ?? null]);

const sessionIds = ["ses_a", "ses_b", " ses_c ", "ses_own", "", null, 1];
const childMark = () => chance(10) ? pick(odd) : some({ id: sessionIds, sessionId: sessionIds, sessionID: sessionIds, parentID: sessionIds, parentId: sessionIds, title: words, label: words, status: ["idle", "", " done ", 1], depth: [1, "1"], parentToolCallId: ["s1", " ", null] }, 35);
const mark = () => chance(10) ? pick(odd) : some({
  "opencode/child-session": [childMark(), childMark(), null], childSession: [childMark()], parentToolCallId: ["s2", "", null], "opencode/parentToolCallId": ["s3"], "opencode/childSessionId": sessionIds, childSessionId: sessionIds,
  parentSessionId: sessionIds, parentID: sessionIds, title: words, label: words, status: ["idle", "failed", null], other: [1],
}, 25);
const childMeta = once(times(500, () => [pick(["ses_own", "ses_own", "ses_own", "ses_a", ""]), chance(85) ? { _meta: mark() } : {}])).map(([session, update]) => {
  const found = oc.extractChildSessionMeta({ sessionId: "ses_own" }, { sessionId: session }, update);
  return [session, update, found ? [found.childSessionId, found.parentSessionId ?? null, found.parentToolCallId ?? null, found.title ?? null, found.status ?? null] : null];
});
const output = () => chance(10) ? pick(odd) : some({
  metadata: [some({ sessionID: sessionIds, sessionId: sessionIds, childSessionId: sessionIds, status: ["running", " Started ", "queued", "pending", "done", "", 1], exit: [0, 1, "1", null], exitCode: [2, 0], truncated: [true, false] }), pick(odd)],
  sessionID: sessionIds, sessionId: sessionIds, childSessionId: sessionIds, status: ["running", "completed", null], output: ["raw out", "", 1], exitCode: [0, 3, null], truncated: [true, 1],
}, 35);
const texts = ["", "Session is working in the background now", "sessionID: ses_a", "session_id:ses_own", "x session_id: ses-9_Z. more", "mysession_id: ses_a", "sessionID:\n ses_b"];
const launches = once(times(500, () => {
  const update = { ...(chance(75) ? { rawOutput: output() } : {}), ...(chance(25) ? { _meta: mark() } : {}) };
  return [{ rawInput: chance(70) ? input() : undefined, lastOutput: chance(40) ? pick(texts) : undefined }, update, pick(texts)];
})).map(([tool, update, text]: any) => [tool, update, text, oc.extractChildSessionIdFromParentTool({ sessionId: "ses_own" }, tool, update, text) ?? null, oc.isBackgroundSubagentLaunch(tool.rawInput, update, text)]);
const results = once(times(500, () => [{
  name: pick(["Bash", "read"]), title: pick([undefined, "bash", "Scope: Run  it", "Scope: ", "", long, "Other title"]), status: pick(["completed", "failed"]), lastOutput: pick([undefined, "shown", ""]),
  diffs: chance(40) ? times(1 + random(2), () => ({ path: pick(["a", "b c"]), oldText: pick([null, "", "old\nsame\n", "same\n"]), newText: pick(["new\nsame\n", "same\n", ""]) })) : undefined,
}, chance(80) ? { rawOutput: output() } : {}]).concat(times(150, () => [{
  // OpenCode sends no diff for these.
  name: pick(["write", "write", "write", "edit"]), status: pick(["completed", "completed", "completed", "failed"]), lastOutput: pick(["Created file successfully: a", "Wrote file successfully: a", "Created", undefined]),
  locationPath: pick([undefined, "/w/a"]), rawInput: chance(8) ? pick(odd) : some({ path: ["/w/b", " ", 1], content: ["x\ny", "", 1] }, 85),
}, chance(30) ? { rawOutput: { output: "Created file successfully: a" } } : {}]))).map(([tool, update]) => [tool, update, oc.extractToolResultPayload(tool, update), oc.formatChildToolProgress(tool, "Scope")]);

// ---- The custom adapter's turn --------------------------------------------------
const agent = custom.CustomAcpAdapter.prototype;
const customUpdates = once(times(400, () => chance(4) ? pick(odd) : some({
  sessionUpdate: ["agent_message_chunk", "agent_thought_chunk", "tool_call", "tool_call_update", "tool_call_update", "tool_call_update", "plan", 1], text: ["t", "", 1],
  content: [list(block), list(block), { type: "text", text: "plain" }, { text: 1 }, "s", block(), [{ type: "content", content: { type: "text", text: "Created file successfully: a" } }]], title: ["Run", " Read ", " ", "write", 1], toolCallId: ["t1", 5], status: ["completed", "failed", "in_progress", null],
  rawInput: [{ a: 1 }, null, "x", 0, { path: "/w/b", content: "x\ny" }], locations: [[{ path: "/a" }], null], rawOutput: ["out", "", { b: [1.0, null] }, null, 5],
}, 62))).map(update => {
  const events: unknown[] = [];
  const turn = { text: "", tools: new Map(), onEngineEvent: (event: unknown) => { events.push(event); } };
  agent.handleNotification.call(Object.assign(Object.create(agent), { activeTurns: new Map([["ses", turn]]) }), "session/update", { sessionId: "ses", update });
  return [update, turn.text, events];
});
const customPermissions: unknown[] = [];
for (let index = 0; index < 400; index++) {
  const options = list(() => some({ optionId: ["once", "all", "no", "", 1], kind: ["allow_once", "allow_once", "allow_always", "allow_always", "reject_once", "reject_always", "odd", null], name: ["Always here", " ", "", null] }, 93), 5);
  const params = { sessionId: chance(95) ? "ses" : "other", ...(chance(90) ? { toolCall: chance(8) ? pick(odd) : some({ title: [" Run ls ", " ", 1], kind: ["execute", "", 1], rawInput: [{ command: "ls" }, null, "x"], toolCallId: ["t1"], content: [[1]] }, 60) } : {}), ...(chance(96) ? { options } : {}) };
  const mode = pick(["normal", "normal", "normal", "bypass"]), decision = pick(["once", "session", "deny", "throws", "nobody"]);
  const asked: any[] = [], sent: any[] = [];
  const onApprovalRequest = async (request: any) => {
    asked.push(JSON.parse(JSON.stringify({ ...request, abortSignal: undefined })));
    if (decision === "throws") throw new Error("no");
    return decision === "deny" ? { behavior: "deny" } : { behavior: "allow", scope: decision };
  };
  const turn = { text: "", tools: new Map(), approvalMode: mode, ...(decision === "nobody" ? {} : { onApprovalRequest }) };
  const self = Object.assign(Object.create(agent), { activeTurns: new Map([["ses", turn]]), agent: { id: "a1", name: "My agent" }, options: {}, sendRaw: (message: any) => { sent.push(message); } });
  await agent.handleInboundRequest.call(self, 7, "session/request_permission", params);
  customPermissions.push([params, mode, decision, asked, sent[0].result.outcome]);
}

// ---- Schemas -------------------------------------------------------------------
// What passes is compared as the adapter sees it. For a permission request that
// fails also the text the agent gets for it.
const check = (schema: any, value: unknown, told = true) => {
  const parsed = schema.safeParse(JSON.parse(JSON.stringify(value)));
  return parsed.success ? { ok: parsed.data } : { failed: told && parsed.error.format() };
};
const metas = [{ "opencode/goal": { objective: "x" } }, null, 5, {}];
const toolStatus = ["pending", "in_progress", "completed", "failed", "odd", null, 1];
const kinds = ["read", "edit", "delete", "move", "search", "execute", "think", "fetch", "switch_mode", "other", "odd", null];
const toolFields = () => some({
  title: ["Read", null, 1], kind: kinds, status: toolStatus, content: [[block(), block()], [], null, "x", [pick(odd), block()], [{ type: "content", content: { type: "image", data: "aa", mimeType: "image/png" } }]],
  locations: [[{ path: "/a", line: 3 }], [{ path: 1 }, { path: "/b", line: -1 }], null, "x"], rawInput: [{ command: "ls" }, null, "text", 1], rawOutput: [{ output: "o" }, null], name: ["bash", null, 1], _meta: metas, extra: [1],
}, 45);
const updates = () => {
  const text = () => chance(80) ? { type: "text", text: "hello", ...some({ annotations: [{ audience: ["user"], priority: 1 }, null, 5], _meta: metas, extra: [1] }, 15) }
    : pick([{ type: "text" }, { type: "image", data: "aa", mimeType: "image/png", uri: null }, { type: "resource", resource: { uri: "file:///a", text: "t" } }, { type: "resource_link", name: "n", uri: "u", size: 5 }, { type: "odd", a: 1 }, { type: "audio", data: "a" }, null, "x"]);
  switch (random(12)) {
    case 0: case 1: return { sessionUpdate: pick(["agent_message_chunk", "agent_thought_chunk", "user_message_chunk"]), content: text(), ...some({ messageId: ["m1", null, 5], _meta: metas, extra: [1] }, 30) };
    case 2: case 3: return { sessionUpdate: "tool_call", toolCallId: pick(["t1", "t1", 1, null]), ...toolFields() };
    case 4: case 5: return { sessionUpdate: "tool_call_update", toolCallId: "t1", ...toolFields() };
    case 6: return { sessionUpdate: "plan", entries: list(() => some({ content: ["Do it", 1], status: ["pending", "in_progress", "completed", "odd"], priority: ["high", "medium", "low", "odd"], _meta: metas }, 85)), ...some({ _meta: metas }) };
    case 7: return { sessionUpdate: "usage_update", ...some({ used: [5, -1, "5", null, 1.5], size: [100, 0, null], cost: [{ amount: 0.5, currency: "USD" }, { amount: "1" }, null, { amount: 1 }], _meta: metas }, 85) };
    case 8: return { sessionUpdate: "session_info_update", ...some({ title: ["T", null, 1], updatedAt: ["2026-01-01T00:00:00Z", null, 5], status: ["idle"], _meta: metas }, 60) };
    case 9: return { sessionUpdate: "available_commands_update", availableCommands: list(() => some({ name: ["review", 1], description: ["d", null], input: [{ hint: "h" }, null, 5], _meta: metas }, 85)) };
    case 10: return { sessionUpdate: "config_option_update", configOptions: list(() => some({ type: ["select", "boolean", "odd"], id: ["model", 1], name: ["Model", null], category: ["model", "odd", null, 1], description: ["d", null], currentValue: ["a", true, 1], options: [[{ value: "a", name: "A" }], [{ group: "g", name: "G", options: [{ value: "b", name: "B" }] }], [], [{ value: 1 }], "x"], _meta: metas }, 92)) };
    default: return pick([{ sessionUpdate: "current_mode_update", currentModeId: pick(["plan", 1, null]) }, { sessionUpdate: "odd_update", a: { b: 1 } }, { sessionUpdate: 5 }, {}, null, "x", { sessionUpdate: "plan" }, { sessionUpdate: "plan_removed", id: "p" }, { sessionUpdate: "plan_update", plan: { type: "markdown", planId: "p", content: "# P" } }, { sessionUpdate: "state_update", state: pick(["running", "idle", "odd"]) }]);
  }
};
const notifications = once(times(800, () => chance(96) ? { sessionId: chance(97) ? "ses_1" : pick([1, null]), update: updates(), ...some({ _meta: metas, extra: [1] }, 10) } : pick([null, {}, [], "x"]))).map(value => [value, check(zSessionNotification, value, false)]);
const permissions = once(times(250, () => ({
  sessionId: chance(96) ? "ses_1" : 5, toolCall: chance(95) ? { toolCallId: chance(96) ? "t1" : 1, ...toolFields() } : pick(odd),
  options: chance(95) ? list(() => some({ optionId: ["once", "", 1], name: ["Allow", ""], kind: ["allow_once", "allow_always", "reject_once", "reject_always", "odd"], _meta: metas }, 96)) : pick(odd), ...some({ _meta: metas, extra: [1] }, 10),
}))).map(value => [value, check(zRequestPermissionRequest, value)]);
const choice = () => some({ const: ["a", " b", 1], title: ["A", " "], description: ["d", null, 1], _meta: metas }, 94);
const property = () => {
  const shared = some({ title: ["Title", null, 5], description: ["What?", 1], default: ["a", 1, true, ["a", 1], null], _meta: metas, extra: [1] }, 25);
  switch (random(7)) {
    case 0: return { type: "string", ...shared, ...some({ enum: [["a", "b"], ["a", 1], null], oneOf: [[choice()], null], minLength: [1, -1, 1.5], maxLength: [5, 5_000_000_000], pattern: ["^a$", 1], format: ["email", "date-time", "odd"] }, 25) };
    case 1: return { type: "number", ...shared, ...some({ minimum: [0, "1"], maximum: [1.5, null] }) };
    case 2: return { type: "integer", ...shared, ...some({ minimum: [0, 0.5], maximum: [9_007_199_254_740_993, 7] }) };
    case 3: return { type: "boolean", ...shared };
    case 4: case 5: return { type: "array", ...shared, ...some({ items: [{ type: "string", enum: ["a", "b"] }, { anyOf: [choice(), choice()] }, { enum: ["a"] }, { type: "odd", x: 1 }, { type: "string" }, null, 5] }, 92), ...some({ minItems: [0, -1], maxItems: [3, null] }, 25) };
    default: return pick([{ type: "object" }, { type: "odd", x: 1 }, {}, null, "x", { type: 5 }]);
  }
};
const forms = once(times(500, () => ({
  message: chance(97) ? "Choose" : 5, ...(chance(94) ? { mode: pick(["form", "form", "form", "form", "url", "odd", 5]) } : {}),
  ...(chance(94) ? { sessionId: chance(97) ? "ses_1" : 5 } : {}), ...some({ requestId: [1, "r", null, 1.5], toolCallId: ["t1", null, 5], url: ["https://example.com/a", "nope"], elicitationId: ["e", 1], _meta: metas, extra: [1] }, 12),
  ...(chance(94) ? { requestedSchema: chance(96) ? { ...some({ type: ["object", "object", "odd"], title: ["Form", null, 1], description: ["d", 1], required: [["q0"], [1], null], _meta: metas, extra: [1] }, 45),
    ...(chance(95) ? { properties: chance(95) ? Object.fromEntries(times(random(4), index => [pick([`q${index}`, `q${index}_custom`, String(index)]), property()])) : pick(odd) } : {}) } : pick(odd) } : {}),
}))).map(value => [value, check(zCreateElicitationRequest, value, false)]);

save("opencode", { config, configContent, launchKeys, effort, minutes, errors, content, locations, usage, utf8, plan, status, toolNames, messageIds, labels, childMeta, launches, results, customUpdates, customPermissions, notifications, permissions, forms });
