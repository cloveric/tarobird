// Records what the pure functions of the original Claude adapter return, for
// bot-worker/crates/engine-claude/src/tests/recorded.rs.
// Run: node bot-worker/vectors/claude.mjs
// All inputs are made up here; nothing is started and nothing is read but the source.
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

const here = import.meta.dirname, root = path.resolve(here, "../..");
const adapterInternals = [
  "markerList", "backgroundedTaskId", "looksLikeClaudeStreamJsonLine", "combineInstructions", "sumSegments", "withSendNowCutNotice", "withInterruptedAnswerNotice",
  "nativeControlRejection", "withDroppedSteerNotice", "appendAssistantText", "sanitizeClaudeUserVisibleText", "readClaudeMcpServerWarnings", "appendClaudeMcpWarnings",
  "renderBackgroundTaskTurnResult", "flattenClaudeToolResultContent", "claudeToolEvidence", "parseClaudeTaskOutputTerminal", "isExplicitBackgroundToolInput",
  "taskOutputTaskId", "hasDeliveryTag", "isTaskNotificationResult", "toTaskNotificationMetadata", "toUserTaskNotificationMetadata", "mergeIntermediateDeliveryText",
  "toApprovalInput", "sessionApprovalKey", "renderPermissionResponse", "renderClaudeStreamError", "renderClaudeStreamExitError",
];
const work = mkdtempSync(path.join(os.tmpdir(), "claude-vectors-"));
try {
  const outfile = path.join(work, "claude.mjs");
  await build({
    stdin: {
      contents: ["claude-stream-adapter", "claude-native-goal", "claude-history", "claude-errors", "claude-turn-recovery", "claude-side-question", "claude-isolated-answer", "claude-app-mcp"]
        .map(name => `export * from "./src/codex/${name}.ts";`).join("\n"),
      resolveDir: root, loader: "ts",
    },
    bundle: true, platform: "node", format: "esm", outfile, logLevel: "error",
    banner: { js: 'import { createRequire as __cr } from "node:module"; const require = __cr(import.meta.url);' },
    plugins: [{
      name: "expose-internals",
      setup(api) {
        api.onLoad({ filter: /[\\/]src[\\/]codex[\\/]claude-stream-adapter\.ts$/ }, async ({ path: file }) => {
          const { readFile } = await import("node:fs/promises");
          return { contents: `${await readFile(file, "utf8")}\nexport { ${adapterInternals.join(", ")} };\n`, loader: "ts" };
        });
      },
    }],
  });
  const source = await import(pathToFileURL(outfile).href);

  const results = {};
  /** `undefined` is recorded as absent (no `out`); a thrown error as its message. */
  const record = (name, inputs, run = source[name]) => {
    results[name] = inputs.map(input => {
      const out = run(...input);
      return { in: input.map(value => value === undefined ? { $undefined: true } : value), ...(out === undefined ? {} : { out }) };
    });
  };
  const no = undefined;

  record("parseClaudeGoalCommand", [
    "/goal", " /goal \n", "/goal clear", "/goal STOP", "/goal Off ", "/goal reset", "/goal none", "/goal cancel", "/goal clear now", "/goal\nall tests pass\nand lint ",
    "/goal\u00a0x", "/goal\u3000中文目标", "/goal\ufeff", "/goalposts", "/Goal x", "say /goal x", "goal", "", "/goal status", "/goal \u0130", "/goal\u0085x", "/goal\u200bx",
  ].map(text => [text]));
  record("claudeGoalFrameContent", [
    [{ kind: "status" }, "context"], [{ kind: "clear" }, "context"], [{ kind: "set", condition: "done" }, "context"], [{ kind: "set", condition: "a\nb" }, ""],
    [{ kind: "set", condition: "done" }, " \n\t"], [{ kind: "set", condition: "done" }, " kept as it is \n"],
  ]);
  record("claudeLocalCommandStdout", [
    "<local-command-stdout>Goal set: x</local-command-stdout>", "<local-command-stdout>a\nb</local-command-stdout>\n ", " <local-command-stdout>a</local-command-stdout>",
    "<local-command-stdout></local-command-stdout>", "<local-command-stdout>a</local-command-stdout> b", "<local-command-stderr>a</local-command-stderr>",
    "<local-command-stdout>a</local-command-stdout></local-command-stdout>", "<local-command-stdout>", "", 7, null, no,
  ].map(value => [value]));
  record("parseClaudeGoalStdout", [
    "Goal set: all tests pass", " Goal set: a\nb ", "Goal set:x", "Goal set: ", "Goal cleared: a (b)", "No goal set", "No goal set. Use /goal <condition>", "No goal set, sorry",
    "Goal active: ship it (not yet evaluated)", "Goal active: ship it (1 turn)", "Goal active: ship it (12 turns)\nLast check: two tests fail", "Goal active: a (3 turns) b (4 turns)",
    "Goal active: a\nb (2 turns)\nLast check: x\ny\n", "Goal active: a (2 turns)\nLast check:  ", "Goal active: a (two turns)", "Goal active:  (0 turns)",
    "Goal active: a (not yet evaluated)\nLast check: b (3 turns)", "Goal active: a (3 turns)\nmore",
    "Goal condition is limited to 4000 characters (got 5000)", "Goal condition is limited to many characters", "/goal is only available in trusted workspaces. Restart",
    "/goal can't run yet, hooks are loading", "/goal can't run while hooks are restricted by policy", "This message was relayed from another session, so /goal was not run",
    "This message was relayed from another session", "Something else", "", " ",
  ].map(text => [text]));
  record("parseClaudeGoalFeedback", [
    ["Stop hook feedback:\n[all tests pass]: two tests fail ", no], ["Stop hook feedback:\n[all tests pass]: two tests fail", "all tests pass"],
    ["Stop hook feedback:\n[other]: two tests fail", "all tests pass"], ["Stop hook feedback:\n[a]: b]: c", no], ["Stop hook feedback:\n[a]: b]: c", "a]: b"],
    ["Stop hook feedback:\n[a]:b", no], ["Stop hook feedback:\n[a\nb]:  c\nd\n", no], ["Stop hook feedback: [a]: b", no], ["x Stop hook feedback:\n[a]: b", no],
    ["Stop hook feedback:\n[]: b", no], ["Stop hook feedback:\n[a]: ", no], ["", no], ["Stop hook feedback:\n[(a+)$]: b", "(a+)$"],
  ]);

  const history = value => [typeof value === "string" ? value : JSON.stringify(value)];
  const good = { v: 1, ok: true, sessionId: "s-1" };
  record("parseClaudeHistoryReply", [
    good, ` ${JSON.stringify(good)}\n`, { ...good, v: 2 }, { ...good, v: "1" }, { ...good, sessionId: "" }, { ...good, sessionId: 4 }, { v: 1, ok: true }, { v: 1, ok: "yes", sessionId: "s" },
    { ...good, messages: [] }, { ...good, messages: [{ uuid: "a", type: "user", text: "dropped" }, { uuid: "b", type: "assistant" }, { uuid: "c", type: "system" }] },
    { ...good, messages: [{ uuid: "a", type: "tool" }] }, { ...good, messages: [{ uuid: "", type: "user" }] }, { ...good, messages: [null] }, { ...good, messages: {} }, { ...good, messages: null },
    { ...good, hasConversationMessages: true, head: "h" }, { ...good, hasConversationMessages: "no" }, { ...good, hasConversationMessages: null }, { ...good, head: "" }, { ...good, head: null },
    { v: 1, ok: false, phase: "fork", error: { code: "source_changed", message: "changed", more: 1 } }, { v: 1, ok: false, phase: "validate", error: { code: "x", message: "" } },
    { v: 1, ok: false, phase: "inspect", error: { code: "x" } }, { v: 1, ok: false, phase: "other", error: { code: "x", message: "y" } }, { v: 1, ok: false, phase: "fork" },
    { v: 1, ok: false, phase: "fork", error: null }, "", "null", "[]", "7", "{", '{"v":1.0,"ok":true,"sessionId":"s"}',
  ].map(history));

  record("claudeAssistantError", [
    { type: "assistant", error: "rate_limit", message: { content: [{ type: "text", text: " API Error: " }, { type: "text", text: "429 " }] } },
    { type: "assistant", error: "authentication_failed" }, { type: "assistant", error: "authentication_error", message: { content: [] } }, { type: "assistant", error: "other", message: {} },
    { type: "assistant", isApiErrorMessage: true, message: { content: [{ type: "tool_use" }, { type: "text", text: "x" }] } }, { type: "assistant", is_error: true }, { type: "assistant", is_error: "true" },
    { type: "assistant", error: "", message: { content: [{ type: "text", text: "x" }] } }, { type: "assistant", error: { type: "x" } }, { type: "user", error: "x" }, { type: "assistant", message: { content: [{ type: "text", text: "fine" }] } },
    { type: "assistant", isApiErrorMessage: "yes" },
  ].map(value => [value]));
  record("claudeResultRepeatsError", [
    ["a b", "a  b\n"], ["a b", "a\u00a0b"], ["a", "b"], ["a", ""], ["a", no], ["a", " "], ["", "a"], [no, no], [no, "a"], ["a", "A"],
  ]);
  record("isClaudeNoResponsePlaceholder", ["No response requested.", " no RESPONSE requested ", "No response requested..", "No response\u00a0requested.", "ſo response requested", "", "No respon\u017fe requested.", "No response requested\u3002"].map(value => [value]));
  record("claudeNoResponseError", [["zh"], ["en"], [no]], locale => source.claudeNoResponseError(locale).message);

  // `[unit, times in the question, times in the response]`
  record("boundedSideHistory", [
    [], [["a", 1, 1]], Array.from({ length: 45 }, (_, index) => ["q", index, 1]), [["x", 150_000, 0], ["y", 1, 60_000], ["e", 1, 1]], [["🙂", 110_000, 0]], [["🙂", 60_000, 0], ["🙂", 0, 50_000], ["a", 1, 1]],
  ].map(history => [history]), history => source.boundedSideHistory(history.map(([unit, question, response]) => ({ question: unit.repeat(question), response: unit.repeat(response) }))).length);
  record("claudeSideProcessArgs", [
    { sourceSessionId: "s", forkSessionId: "f" }, { sourceSessionId: "s", forkSessionId: "f", effort: "high", model: "opus", workspacePath: "/w", appendSystemPromptFile: "/i.md" },
    { sourceSessionId: "s", forkSessionId: "f", effort: "", model: "", workspacePath: "", appendSystemPromptFile: "" }, { sourceSessionId: "s", forkSessionId: "f", model: "sonnet" },
  ].map(value => [value]));
  record("claudeIsolatedAnswerArgs", [
    { instructions: "Answer." }, { instructions: "", model: "opus", effort: "low" }, { instructions: "a\nb", model: "", effort: "" }, { instructions: "x", effort: "max" },
  ].map(value => [value]));
  record("isolatedPrompt", [[{ text: "see @src/a.ts and a@b", list: ["/command", "@"], "@key": 1 }], ["@"], [null], [[1, { a: "\u2028<\u0007" }]]]);
  record("isolatedChildEnv", [[{
    PATH: "p", HOME: "h", TAROBOT_NODE_EXECUTABLE: "a", tarobird_x: "b", TAROCUB_Y: "c", CODEX_TELEGRAM_Z: "d", CODEX_HOME: "e", TELEGRAM_BOT_TOKEN: "f", LARK_APP: "g", LARKSPUR: "i", MY_LARK_APP: "j", TAROBOT: "k",
  }]]);
  record("claudeAppInstructions", [
    "Use app_send_file, then app_send_batch.", "app_send_files my_app_canvas_agent app_plugin_agent.", "app_capability-app_show_widget", "中文app_send_file中文", "", "mcp__tarocub_app__app_send_file",
  ].map(value => [value]));

  // The adapter's own helpers.
  record("markerList", [
    [["a", "b", 3, null, "c"], no], [[], "single"], [no, "single"], [no, ""], [no, 4], ["x", "single"], [Array.from({ length: 80 }, (_, index) => index % 7 ? `u${index}` : index), no], [{}, "s"],
  ]);
  record("backgroundedTaskId", [
    { backgroundedToDeliverMessage: true, backgroundTaskId: "t" }, { backgroundedByUser: true, backgroundTaskId: "t" }, { backgroundTaskId: "t" }, { backgroundedByUser: "true", backgroundTaskId: "t" },
    { backgroundedByUser: true }, { backgroundedByUser: true, backgroundTaskId: "" }, { backgroundedByUser: true, backgroundTaskId: "🙂".repeat(130) }, "text", null, no, [],
  ].map(value => [value]));
  record("looksLikeClaudeStreamJsonLine", ['{"type":"x"', ' \t{ "type" : 1', '{"types":1}', '{"a":1,"type":2}', "type:", "", '\ufeff{\n"type"\u3000:', '{"type"'].map(value => [value]));
  record("combineInstructions", [["a", "b"], [" a ", null], [null, " \n"], [null, null], ["", "b "]]);
  const usage = (inputTokens, outputTokens, more = {}) => ({ inputTokens, outputTokens, ...more });
  record("sumUsage", [
    [usage(1, 2), usage(3, 4)], [usage(1, 2, { cachedTokens: 5, costUsd: 0.1 }), usage(3, 4, { costUsd: 0.2 })], [usage(1, 2), usage(3, 4, { cachedTokens: 0 })], [no, usage(1, 2)], [usage(1, 2), no], [no, no],
    [usage(2, 1, { unpriced: true }), usage(3, 2, { costUsd: 0.4 })],
    [usage(2, 1, { costUsd: 0.4 }), usage(3, 2, { unpriced: true })],
  ], source.sumSegments);
  for (const name of ["withSendNowCutNotice", "withInterruptedAnswerNotice"]) record(name, [["answer", "zh"], ["answer\n", "en"], [" ", "en"], ["", "zh"], ["answer", no]]);
  record("nativeControlRejection", ["Unsupported control request", "is not supported here", "unrecognized subtype", "no such command", ""].map(message => [message]), message => source.nativeControlRejection(new Error(message)));
  record("withDroppedSteerNotice", [["a", 0, "zh"], ["a", 1, "zh"], ["a", 2, "en"], ["", 3, "en"], ["", 0, "en"]]);
  record("appendAssistantText", [["", ""], ["a", ""], ["", "b"], ["a", "b"]]);

  const unchecked = "[auto_mode_unchecked] These actions did not run: Bash, Edit. To run them, try again or change the mode.";
  const auto = more => ({ type: "result", subtype: "success", is_error: true, errors: [unchecked], ...more });
  const denial = (tool_name, auto_mode_unchecked) => ({ tool_name, auto_mode_unchecked });
  record("claudeAutoModeUncheckedNotice", [
    auto(), auto({ errors: ["[auto_mode_unchecked] did not run: Bash. To run them, change the mode."] }), auto({ errors: ["[auto_mode_unchecked] nothing named, try again"] }), auto({ errors: ["[auto_mode_unchecked] nothing named"] }),
    auto({ errors: [unchecked, "other"] }), auto({ errors: [] }), auto({ errors: [unchecked, 4] }), auto({ errors: no }), auto({ is_error: 1 }), auto({ subtype: "error" }), auto({ type: "assistant" }),
    auto({ permission_denials: [denial("Bash", "x"), denial("Edit", "x"), denial("Bash", "y"), { tool_name: "Read" }, null] }), auto({ permission_denials: [denial("Bash", "no_check_in_session")] }),
    auto({ permission_denials: [denial("", "x")] }), auto({ permission_denials: [denial(4, null)] }), auto({ permission_denials: "x" }), auto({ errors: ["[auto_mode_unchecked] a", "did not run: B.c. d. To run them TRY AGAIN [auto_mode_unchecked]"] }),
  ].flatMap(frame => [[frame, "zh"], [frame, "en"]]));

  record("readClaudeMcpServerWarnings", [
    ["plain  text\n here ", "plain text here", "", " ", 4, null, { name: " files ", message: "failed [tool:x]" }, { name: "files", type: "timeout" }, { name: "files" }, { message: "alone" }, { type: "t", message: " " }, { x: 1 }, ["a"]],
    Array.from({ length: 25 }, (_, index) => `w${index}`), ["x".repeat(2_000), "y".repeat(2_001), `a${"🙂".repeat(1_100)}`], ["[send-file:/a]"], [], {}, no, "text",
    ["request with Authorization: Bearer abcdefghijklmnopqrstuvwxyz0123456789 failed", "token=sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789"],
  ].map(value => [value]));
  record("appendClaudeMcpWarnings", [["a", []], [" a ", ["w"]], [" ", ["w", "x"]], ["a\n", ["w", "x"]]]);
  record("renderBackgroundTaskTurnResult", [
    [{ isMonitorEvent: true }, "No response requested."], [{ isMonitorEvent: true }, " "], [{ isMonitorEvent: true, summary: "s" }, no], [{ isMonitorEvent: true }, " new line "], [{ taskId: "t" }, "No response requested."],
    [{ taskId: "t", summary: " s " }, ""], [{ taskId: "t" }, no], [{ status: "failed" }, no], [{ taskId: "t", status: "completed" }, no], [{ taskId: "t", status: "stopped" }, no], [{ taskId: "t", status: "killed" }, no],
    [{ taskId: "t", status: "odd" }, no], [{}, no], [{ summary: " " }, no], [{ toolUseId: "u" }, " "], [{ taskId: "", status: "" }, no],
  ]);
  const contents = [
    "text", " text \n", "", " ", ["a", { type: "text", text: "b" }, { type: "image", source: {} }, null, 4, { text: 5 }], [], [{ type: "text", text: " " }], {}, null, no, [{ type: "x", text: "any type" }, "", "z"],
  ];
  record("flattenClaudeToolResultContent", contents.map(value => [value]));
  const terminal = (id, status) => `<retrieval_status>success</retrieval_status>\n<task_id>${id}</task_id>\n<status>${status}</status>`;
  record("parseClaudeTaskOutputTerminal", [
    terminal("t1", "completed"), terminal(" t1 ", " Failed\n"), terminal("t1", "running"), terminal("t1", "cancelled"), terminal("t1", "canceled"), terminal("t1", "killed"), terminal(" ", "completed"),
    [{ type: "text", text: "<TASK_ID>a</TASK_ID>" }, { type: "text", text: "<Status>STOPPED</Status>" }], "<task_id>a<b</task_id><status>completed</status>", "<status>completed</status>", "", no,
    "<task_id>a</task_id><status>running</status><status>completed</status>",
  ].map(value => [value]));
  const patch = lines => ({ oldStart: 1, oldLines: 2, newStart: 3, newLines: 4, lines });
  record("claudeToolEvidence", [
    { filePath: "/a.ts", structuredPatch: [patch([" a", "-b", "+c"]), patch(["+d"])] }, { filePath: "/a.ts", structuredPatch: [{ ...patch([" a"]), oldStart: 1.5 }, patch(["+d"])] },
    { filePath: "/a.ts", structuredPatch: [{ lines: ["+a", 4, null, "+b"] }, null, { lines: "x" }] }, { filePath: "/a.ts", structuredPatch: [patch([]), patch([])] }, { filePath: "/a.ts", structuredPatch: [{ lines: [] }, { lines: [""] }] },
    { filePath: "/a.ts", structuredPatch: [{ lines: ["", "+a"] }] }, { filePath: "/a.ts", structuredPatch: [], type: "create", content: "one\ntwo\n" }, { filePath: "/a.ts", type: "create", content: "one" }, { filePath: "/a.ts", type: "create", content: "" },
    { filePath: "/a.ts", type: "update", content: "one" }, { filePath: "/a.ts", staged: true, structuredPatch: [patch(["+a"])] }, { filePath: "/a.ts", staged: "true", structuredPatch: [patch(["+a"])] }, { structuredPatch: [patch(["+a"])] },
    { filePath: "", structuredPatch: [patch(["+a"])] }, { results: [{ content: [{ url: "https://a.example", title: "A" }, { url: "https://b.example" }, { title: "none" }, null] }, "text", null, { content: "x" }, { content: [{ url: "https://c.example", title: 4 }] }] },
    { results: [] }, { results: "x" }, { durationMs: 12.5 }, { durationSeconds: 1.25 }, { durationMs: 1, durationSeconds: 9 }, { durationMs: "1", durationSeconds: 0.1 }, { durationMs: -1 }, { durationMs: -1, durationSeconds: 2 }, { durationMs: 0 },
    { filePath: "/a.ts", structuredPatch: [{ ...patch(["+a"]), newLines: -1 }] }, { filePath: "/a.ts", structuredPatch: [{ ...patch(["+a"]), oldStart: 1e20 }] }, [], "text", null, no, 4,
  ].map(value => [value]));
  record("isExplicitBackgroundToolInput", [{ run_in_background: true }, { run_in_background: "true" }, {}, null, no, [], "x"].map(value => [value]));
  record("taskOutputTaskId", [["TaskOutput", { task_id: " t " }], ["TaskOutput", { task_id: " " }], ["TaskOutput", { task_id: 4 }], ["TaskOutput", null], ["TaskOutput", no], ["Bash", { task_id: "t" }], [no, { task_id: "t" }]]);
  record("hasDeliveryTag", ["[send-file:/a]", "x [send-image:/a b] y", "[send-file:]", "[send-video:/a]", "[send-file:/a", "[send-file:a\nb]", ""].map(value => [value]));

  const note = (body, more = {}) => ({ type: "user", origin: { kind: "task-notification" }, message: { content: body }, ...more });
  const envelope = "<task-notification>\n<task-id>t1</task-id>\n<tool-use-id>u1</tool-use-id>\n<output-file>/tmp/a&amp;b</output-file>\n<status>completed</status>\n<summary>Ran &lt;x&gt; &quot;y&quot; &apos;z&apos; &amp;lt;</summary>\n</task-notification>";
  const frames = [
    { type: "result", origin: { kind: "task-notification" } }, { type: "result", origin: { kind: "human" } }, { type: "result" }, { type: "result", origin: null }, note(envelope), note([{ type: "text", text: envelope }]),
    note([{ type: "tool_result", content: envelope }, null, 4, { text: 4, content: 5 }]), note([{ type: "text", text: envelope.slice(0, 40) }, { type: "text", text: envelope.slice(40) }]), note(envelope, { task_id: "direct", status: "failed", summary: "own" }),
    note(envelope, { origin: { kind: "human" } }), note("no envelope"), note("<task-notification><task-id> </task-id></task-notification>"), note("<TASK-NOTIFICATION><TASK-ID>t</TASK-ID><EVENT>line</EVENT></TASK-NOTIFICATION>"),
    note("<task-notification><task-id>t</task-id><event>line</event><status></status></task-notification>"), note("<task-notification><task-id>t</task-id></task-notification>"), note("<task-notification>", { task_id: "t" }), note("<task-notification>", { task_id: "" }),
    note("<task-notification><task-id>a</task-id>x<task-id>b</task-id><summary>one\ntwo</summary></task-notification>", { status: "" }), note(no), { type: "user", origin: { kind: "task-notification" } },
    { type: "system", subtype: "task_notification", task_id: "t", tool_use_id: "u", status: "stopped", summary: "s", output_file: "/o" }, { type: "system", task_id: 4, status: null }, {},
  ];
  for (const name of ["isTaskNotificationResult", "toTaskNotificationMetadata", "toUserTaskNotificationMetadata"]) record(name, frames.map(frame => [frame]));
  record("mergeIntermediateDeliveryText", [
    ["", ""], ["a", ""], ["", "[send-file:/a]"], ["see [send-file:/a]", "[send-file:/a]"], ["a", "a [send-file:/a]"], ["x [send-file:/a] y [send-file:/b]", "[send-file:/b] [send-file:/a]"],
    ["x [send-file:/a]", "[send-file:/a] and [send-file:/b]"], ["done", "[send-image:/a]"], ["done", "no tag"],
  ]);

  const request = more => ({ type: "control_request", request: { subtype: "can_use_tool", ...more } });
  const approvals = [
    request({ tool_name: "Bash", input: { command: "ls", b: 1, a: [1, { z: 1, y: 2 }] }, cwd: "/w", permission_suggestions: [{ type: "addRules" }] }), request({ toolName: "Edit", toolInput: { x: 1 }, permissionSuggestions: [] }),
    request({ tool_name: null, toolName: "Read", input: null, tool_input: { p: 1 } }), request({ tool_name: " " }), request({ tool_name: 4, toolName: "Read" }), request({ tool_name: "Bash", input: "text" }), { type: "control_request" },
    request({ tool_name: "Bash", input: { "ä": 1, a: 2, B: 3, b: 4, _: 5, "1": 6, A: 7, "a-b": 8, ab: 9 } }), request({ tool_name: "Bash", input: { text: "\u2028\"\\\u0001é🙂" } }), request({ tool_name: "Bash", input: { x: 1.0, y: 1e21, z: -0, w: 0.1 }, cwd: 4 }),
  ];
  record("toApprovalInput", approvals.flatMap(frame => [[frame, "s-1"], [frame, null]]));
  record("sessionApprovalKey", approvals.map(frame => [frame]), frame => source.sessionApprovalKey(source.toApprovalInput(frame, null)));
  record("renderPermissionResponse", [
    [{ behavior: "deny" }, { a: 1 }], [{ behavior: "allow" }, { a: 1 }], [{ behavior: "allow", updatedInput: { b: 2 } }, { a: 1 }], [{ behavior: "allow", updatedInput: null }, { a: 1 }], [{ behavior: "allow", scope: "session" }, {}],
  ]);
  record("renderClaudeStreamError", [
    [{ result: " a " }, "err"], [{ result: " " }, " err\n"], [{}, ""], [{ api_error_status: 429, subtype: "success", terminal_reason: "x" }, " "], [{ api_error_status: 0, subtype: "" }, ""], [{ api_error_status: "529" }, ""], [{ terminal_reason: "stopped" }, ""],
  ]);
  record("renderClaudeStreamExitError", [[0, ""], [null, " "], [1, " why \n"], [-1, ""]]);
  const statuses = [500, "502", 503, 504, 529, "529 ", 429, 400, 401, 500.5, "x", null, true];
  record("claudeTransientRetryReason", [
    ...statuses.map(api_error_status => ({ api_error_status, result: "API Error: 429 overloaded" })), ...[429, 529, 500].flatMap(api_error_status => [
      'API Error: 429 {"type":"rate_limit_error"}', "You've hit your session limit", "You have reached your weekly usage limit rate_limit_error", "usage limit reached rate_limit_error", "5-hour limit rate_limit_error", "monthly-limit rate_limit_error",
      "invalid api key rate_limit_error", "credit balance is too low rate_limit_error", "hit your\nlimit rate_limit_error", "",
    ].map(result => ({ api_error_status, result }))), { result: "API Error: 529 overloaded_error" }, { result: " api error:503" }, { result: "API Error: 5000" }, { result: "said API Error: 529" }, {}, { result: "API Error: 429 rate_limit_error" },
  ].map(value => [value]));
  record("buildClaudeCommandInvocation", [
    ["claude", ["-p"], "darwin"], [' "C:\\a b\\claude.exe" ', ["-p"], "win32"], ["claude.cmd", ["-p"], "win32"], ["claude.cmd", ["-p"], "linux"], ["claude.PS1", ["-p"], "linux"], ['"', [], "linux"], ['""', [], "linux"],
  ], (command, args, platform) => { const saved = process.env.ComSpec; delete process.env.ComSpec; try { const { command: file, args: rest } = source.buildClaudeCommandInvocation(command, args, platform); return { command: file, args: rest }; } finally { if (saved !== undefined) process.env.ComSpec = saved; } });
  record("resolveClaudeConfigDir", [[{ CLAUDE_CONFIG_DIR: " /c/claude " , HOME: "/h" }], [{ CLAUDE_CONFIG_DIR: " ", HOME: "/h" }], [{ HOME: "/h" }]], env => source.resolveClaudeConfigDir(env, "darwin"));

  // What a person may see of Claude's text, whole and as it streams in. The
  // fragments are put together at random, always in the same way.
  let seed = 20_251_225;
  const random = below => { seed = (Math.imul(seed, 1_664_525) + 1_013_904_223) >>> 0; return Math.floor(seed / 2 ** 32 * below); };
  const fragments = [
    "<system-reminder>", "</system-reminder>", "<task-notification>", "</task-notification>", "<SYSTEM-reminder>", "<\u017fystem-reminder>", "</Tas\u212a-notification>", "\n", "\n", "\n", "\r\n", "\r", " ", "\t", "   ", "user", "assistant ", "User", "user ",
    "[SYSTEM NOTIFICATION - NOT USER INPUT]", "```", "````", "~~~", "> ", ">", "    ", "```ts", "word", "some words", "<", "<sys", "<task-", "<b>", "中文", "🙂", "\u3000", "\u00a0", "\u2028", "hidden text", "\n\n",
  ];
  const texts = Array.from({ length: 700 }, () => Array.from({ length: 1 + random(22) }, () => fragments[random(fragments.length)]).join(""));
  results.sanitize = texts.map(text => ({ in: [text], out: source.sanitizeClaudeUserVisibleText(text) }));
  results.sanitizePartial = texts.map(text => {
    const pieces = [];
    for (let rest = Array.from(text); rest.length;) pieces.push(rest.splice(0, 1 + random(9)).join(""));
    let raw = "", shown = "";
    return { in: [pieces], out: pieces.map(piece => {
      raw += piece;
      const visible = source.sanitizeClaudeUserVisibleText(raw, true);
      if (!visible.startsWith(shown)) return null;
      const added = visible.slice(shown.length);
      shown = visible;
      return added;
    }) };
  });

  const lines = Object.entries(results).map(([name, cases]) => `${JSON.stringify(name)}:[\n${cases.map(item => JSON.stringify(item)).join(",\n")}\n]`);
  writeFileSync(path.join(here, "claude.json"), `{\n${lines.join(",\n")}\n}\n`);
  console.log(Object.entries(results).map(([name, cases]) => `${name} ${cases.length}`).join("\n"));
  console.log("total", Object.values(results).reduce((sum, cases) => sum + cases.length, 0));
} finally {
  rmSync(work, { recursive: true, force: true });
}
