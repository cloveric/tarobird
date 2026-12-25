// Scripted OMP processes and what the App does with them, for omp.ts. A
// scenario is plain JSON, so that crates/engine-omp/tests/vectors.rs can play
// the same one against the Rust adapter.
export type Json = null | boolean | number | string | Json[] | { [key: string]: Json | undefined };
export type Frame = { type: string; [key: string]: Json | undefined };

/** How the process answers one command. Texts may contain "$id" (the command's
 * id), "$prompt" (the id of the last prompt) and "$dir". */
export interface Reaction {
  before?: Frame[];
  /** The `data` of the answer; without it the default answer is sent. */
  data?: Json;
  /** Success without `data`. */
  empty?: true;
  error?: [message: string, code?: string];
  /** No answer at all. */
  silent?: true;
  after?: Frame[];
  exit?: number;
  /** What `get_state` and `get_entries` report from here on. */
  now?: { state?: { [key: string]: Json }; entries?: Json };
}

export type Decision =
  | { allow: true; session?: true; input?: Json }
  | { deny: true }
  | { fail: true }
  /** Until the request is withdrawn; then denied. */
  | { wait: true };

export interface Input {
  text: string;
  authoredText?: string;
  files?: string[];
  locale?: string;
  instructions?: string;
  turnInstructions?: string;
  override?: { model?: string; effort?: string };
  tools?: string[];
  conversationKey?: string;
  disableRuntimeTimeout?: true;
  decisions?: Decision[];
  /** No engine events wanted. */
  quiet?: true;
  workspaceOverride?: string;
}

export type Step =
  | { do: "send"; as: string; session?: string; input: Input }
  | { do: "until"; kind: string; count?: number }
  | { do: "emit"; frames: Frame[] }
  | { do: "await"; as: string }
  | { do: "abort"; as: string }
  | { do: "steer"; as: string; session?: string; text: string; strict?: true }
  | { do: "call"; as: string; method: string; args: Json[]; wait?: false }
  | { do: "config"; value: Json }
  /** The extension inside OMP asks whether a tool may run, with any payload. */
  | { do: "ask"; as: string; payload: Json; wait?: false }
  | { do: "withdraw"; as: string }
  | { do: "hang-up" }
  | { do: "file"; name: string; content: string }
  | { do: "pause"; ms: number };

export interface Scenario {
  name: string;
  /** Uses the real approval bridge; the process connects to it at its start. A list: the commands of its terminal. */
  bridge?: true | string[];
  /** Each process reports the file it opened; like omp, it moves on to a copy when another process has that file open. */
  files?: true;
  options?: { inactivityTimeoutMs?: number; cancelGraceMs?: number; carriesHostDirectives?: string };
  config?: Json;
  state?: { [key: string]: Json };
  entries?: Json;
  script?: Record<string, Reaction | Reaction[]>;
  steps: Step[];
}

const assistant = (text: string, more: Record<string, Json> = {}): Frame =>
  ({ type: "message_end", message: { role: "assistant", content: [{ type: "text", text }], stopReason: "stop", ...more } });
const done = (more: Record<string, Json> = {}): Frame =>
  ({ type: "prompt_result", id: "$prompt", agentInvoked: true, status: "completed", sessionSettled: true, ...more });
const delta = (text: string, type = "text_delta"): Frame => ({ type: "message_update", assistantMessageEvent: { type, delta: text } });
const user = (text: string, timestamp = 1000, messageId?: string): Frame =>
  ({ type: "message_start", ...(messageId ? { messageId } : {}), message: { role: "user", content: text, timestamp } });
const started: Frame = { type: "agent_start" };

/** A prompt that is accepted and answered with these frames. */
const answers = (...frames: Frame[]): Reaction => ({ data: {}, after: [started, ...frames, done()] });
const accepted: Reaction = { data: {}, after: [started] };
const turn = (as: string, input: Partial<Input> = {}, session?: string): Step[] =>
  [{ do: "send", as, ...(session ? { session } : {}), input: { text: "Synthetic request", ...input } }, { do: "await", as }];
/** A turn that stays open until the scenario ends it. */
const open = (as: string, input: Partial<Input> = {}): Step[] =>
  [{ do: "send", as, input: { text: "Synthetic request", ...input } }, { do: "until", kind: "prompt" }];
const call = (as: string, method: string, ...args: Json[]): Step => ({ do: "call", as, method, args });
const emit = (...frames: Frame[]): Step => ({ do: "emit", frames });
const pause = (ms = 15): Step => ({ do: "pause", ms });

const scenarios: Scenario[] = [];
/** A prompt without a script of its own is answered at once. */
const add = (scenario: Scenario) => scenarios.push({ ...scenario, script: { prompt: answers(assistant("Done")), ...scenario.script } });

// Frames of a turn.
add({
  name: "text, thinking and usage",
  script: { prompt: answers(
    delta("Think", "thinking_delta"), delta("One "), delta("two"), delta("ignored", "toolcall_delta"),
    { type: "message_update", assistantMessageEvent: { type: "text_delta" } }, { type: "message_update" },
    assistant("One two", { usage: { input: 10, output: 5, cacheRead: 3, cacheWrite: 2, cost: { total: 0.25 } } }),
    assistant("Final answer", { usage: { input: 1, output: 2 } }),
    { type: "message_end", message: { role: "toolResult", content: "no" } }, { type: "message_end" },
  ) },
  steps: turn("a"),
});
for (const [name, content] of Object.entries({
  "a plain string": "Plain text",
  "several blocks": [{ type: "text", text: "A" }, { type: "thinking", thinking: "x" }, { type: "text", text: "B" }, null, "loose", { type: "text" }],
  "nothing": [],
  "an object": { text: "no" },
} satisfies Record<string, Json>)) {
  add({ name: `an answer that is ${name}`, script: { prompt: answers(delta("Streamed"), { type: "message_end", message: { role: "assistant", content } }) }, steps: turn("a") });
}
add({ name: "deltas only", script: { prompt: answers(delta("Only "), delta("streamed")) }, steps: turn("a") });
add({ name: "no text at all", script: { prompt: answers() }, steps: turn("a") });
add({ name: "no event sink", script: { prompt: answers(delta("x"), { type: "command_output", text: "out" }, { type: "manual_compaction_start" }, assistant("Quiet")) }, steps: turn("a", { quiet: true }) });
add({
  name: "tools of every shape",
  script: { prompt: answers(
    { type: "tool_execution_start", toolCallId: "t1", toolName: "bash", args: { command: "echo 1" } },
    { type: "tool_execution_start", toolCallId: "t2" },
    { type: "tool_execution_start", toolName: "read" },
    { type: "tool_execution_start", toolCallId: "t4", toolName: "", args: null },
    { type: "tool_stream_update", toolCallId: "t1", delta: "part" }, { type: "tool_stream_update", delta: "no id" }, { type: "tool_stream_update", toolCallId: "t1", delta: "" },
    { type: "tool_execution_update", toolCallId: "t1", partialResult: "x" },
    { type: "tool_execution_end", toolCallId: "t1", toolName: "bash", result: "text result", durationMs: 12.5 },
    { type: "tool_execution_end", toolCallId: "t2", toolName: "bash", result: { content: [{ type: "text", text: "ok" }], exitCode: 0 }, isError: true },
    { type: "tool_execution_end", toolCallId: "t3", result: { long: "汉字😀x".repeat(1500) } },
    { type: "tool_execution_end", toolCallId: "t5", result: null, isError: false }, { type: "tool_execution_end", toolCallId: "t6", result: 0 },
    { type: "tool_execution_end", toolCallId: "t7", result: "" }, { type: "tool_execution_end", toolCallId: "t8", result: 7, isError: "yes" }, { type: "tool_execution_end" },
    assistant("Done"),
  ) },
  steps: turn("a"),
});
const todo = (details: Json, more: Record<string, Json> = {}): Frame => ({ type: "tool_execution_end", toolName: "todo", toolCallId: "todo", result: { details }, ...more });
const phase = (...tasks: Json[]): Json => ({ storage: "session", phases: [{ name: "P", tasks }] });
add({
  name: "todo lists",
  script: { prompt: answers(
    todo(phase({ content: "A", status: "pending" }, { content: "B", status: "in_progress" }, { content: "C", status: "completed" }, { content: "D", status: "abandoned" })),
    todo(phase()), todo({ storage: "session", phases: [] }), todo({ storage: "memory", phases: [{ name: "P", tasks: [{ content: "x", status: "pending" }] }] }),
    todo(phase({ content: "", status: "pending" })), todo(phase({ content: "  spaced  ", status: "pending" })), todo(phase({ content: "x", status: "odd" })), todo(phase({ status: "pending" })), todo(phase("text")),
    todo({ storage: "session" }), todo({ storage: "session", phases: "x" }), todo({ storage: "session", phases: [{ name: "P" }] }), todo({ storage: "session", phases: [null] }), todo(null),
    todo({ storage: "session", phases: [{ name: "P", tasks: [{ content: "one", status: "pending" }] }, { name: "Q", tasks: [{ content: "two", status: "completed" }] }] }),
    todo(phase({ content: "nested", status: "pending" }), { parentToolCallId: "p" }), todo(phase({ content: "unnested", status: "pending" }), { parentToolCallId: "" }),
    todo(phase({ content: "failed", status: "pending" }), { isError: true }), { ...todo(phase({ content: "other", status: "pending" })), toolName: "todos" },
    { type: "tool_execution_end", toolName: "todo", result: "text" }, assistant("Done"),
  ) },
  steps: turn("a"),
});
add({
  name: "command output",
  script: { prompt: answers({ type: "command_output", text: "  first  " }, { type: "command_output", output: "second ``` fence" }, { type: "command_output", text: " " }, { type: "command_output" }, { type: "command_output", text: "", output: "not used" }) },
  steps: turn("a"),
});
add({
  name: "command output that looks like a directive", options: { carriesHostDirectives: "[" },
  script: { prompt: answers({ type: "command_output", text: "[send-file:/x]" }, { type: "command_output", text: "plain" }) },
  steps: turn("a"),
});
add({
  name: "retries",
  script: { prompt: answers(...["HTTP 429", "Rate limited", "503 upstream", "Overloaded", "reset", undefined].flatMap((errorMessage, index): Frame[] => [
    { type: "auto_retry_start", ...(index ? { attempt: index, delayMs: index * 1000 + 5 } : {}), ...(errorMessage ? { errorMessage } : {}) },
    { type: "auto_retry_end", success: index % 2 === 0, ...(index ? { attempt: index } : {}) },
  ]), assistant("Done")) },
  steps: turn("a"),
});
add({
  name: "compactions during a turn",
  script: { prompt: answers(
    { type: "auto_compaction_start" }, { type: "auto_compaction_end" }, { type: "auto_compaction_end" }, { type: "auto_compaction_start" }, { type: "auto_compaction_end", errorMessage: "  " },
    { type: "manual_compaction_start" }, { type: "manual_compaction_end", skipped: true, errorMessage: "Nothing to compact (session too small)" },
    { type: "manual_compaction_start" }, { type: "manual_compaction_end", skipped: true, errorMessage: "other" }, { type: "manual_compaction_start" }, { type: "manual_compaction_end", skipped: true },
    { type: "manual_compaction_start" }, { type: "manual_compaction_end", aborted: true, skipped: true, errorMessage: "Already compacted" }, assistant("Done"),
  ) },
  steps: turn("a"),
});
add({
  name: "frames nobody handles",
  script: { prompt: answers({ type: "notice", message: "x" }, { type: "extension_error", error: "x" }, { type: "ttsr_triggered" }, { type: "turn_start" }, { type: "turn_end" }, { type: "retry_fallback_applied" }, { type: "goal_updated", goal: null }, { type: "queue_update", steering: ["x"], followUp: [] }, { type: "something_new" }, { type: "agent_end", isTerminal: true }, assistant("Done")) },
  steps: turn("a"),
});

// Sub-agents.
const lifecycle = (payload: Json): Frame => ({ type: "subagent_lifecycle", payload });
const progress = (payload: Json): Frame => ({ type: "subagent_progress", payload });
add({
  name: "sub-agent states",
  script: { prompt: { data: {}, after: [started,
    ...["started", "running", "completed", "failed", "aborted", "odd", undefined].map((status, index) => lifecycle({ id: `s${index}`, ...(status ? { status } : {}), ...(index % 2 ? { agent: "scout" } : { description: "Look around", index }) })),
    lifecycle({}), lifecycle(null), lifecycle({ id: "" }), { type: "subagent_lifecycle" }, lifecycle({ id: "s0", status: "completed", description: "Another name", agent: "late", index: 9 }),
  ] } },
  steps: [...open("a"), pause(), call("tasks", "listTasks", "s"), emit(assistant("Done"), done()), { do: "await", as: "a" }, call("later", "listTasks", "s")],
});
add({
  name: "sub-agent progress",
  script: { prompt: { data: {}, after: [started,
    lifecycle({ id: "known", index: 1, agent: "scout", status: "started" }),
    progress({ index: 1, agent: "scout", progress: { currentTool: "grep", lastIntent: "Search the tree" } }),
    progress({ index: 1, agent: "other", progress: "text only" }), progress({ index: 1, progress: { status: "running", text: "words" } }), progress({ agent: "alone", progress: { recentTools: [{ tool: "read", args: "a.txt" }, { tool: "bash" }] } }),
    progress({ index: 7 }), progress({ index: 7, agent: "seventh", task: "A task", progress: { currentTool: "bash", currentToolArgs: "ls -la" } }), progress({ id: "new", description: "Named", progress: {} }), progress({ id: "new", progress: { text: "x".repeat(900) } }),
    progress({ id: "new", progress: "  " }), progress({ id: "new", progress: { lastIntent: "汉".repeat(400) } }), progress({ id: "new", progress: { status: "waiting" } }), progress({ id: "new", progress: 5 }), progress({ id: "new", currentTool: "grep", status: "running" }), progress(null), progress("x"), progress([]),
  ] } },
  steps: [...open("a"), pause(), call("tasks", "listTasks", "s"), emit(assistant("Done"), done()), { do: "await", as: "a" }],
});
add({
  name: "sub-agent events and stopping one",
  script: {
    prompt: { data: {}, after: [started, lifecycle({ id: "w", task: "Work", status: "running" }),
      ...([{ type: "tool_execution_start", toolCallId: "c", toolName: "read", args: { path: "a" } }, { type: "tool_execution_start", toolCallId: "c" }, { type: "tool_execution_end", toolCallId: "c", isError: true, result: "x" }, { type: "message_update" }, null, "x"] as Json[])
        .map((event): Frame => ({ type: "subagent_event", payload: { id: "w", event } })), { type: "subagent_event", payload: { event: {} } }, { type: "subagent_event" },
      { type: "subagent_event", payload: { id: "unseen", event: { type: "tool_execution_end" } } }] },
    cancel_subagent: [{ data: { cancelled: true } }, { data: { cancelled: false } }, { data: {} }, { error: ["no such agent", "not_found"] }],
  },
  steps: [...open("a"), pause(), ...["w", "w", "x", "y"].map((id, index) => call(`stop${index}`, "stopTask", "s", { taskId: id })), call("none", "stopTask", "other", { taskId: "w" }),
    emit(assistant("Done"), done()), { do: "await", as: "a" }],
});
add({
  name: "sub-agents read on demand",
  script: { get_subagents: [{ error: ["not now"] }, { data: { subagents: [{ id: "q", agent: "scout", status: "running", index: 2 }, { id: "", status: "running" }, { status: "running" }] } }] },
  steps: [...turn("a"), call("first", "listTasks", "s"), call("second", "listTasks", "s"), call("other", "listTasks", "unknown")],
});

// The end of a turn.
const failed = (error?: Json): Reaction => ({ data: {}, after: [started, delta("Partial"), done({ status: "error", ...(error === undefined ? {} : { error }) })] });
add({ name: "a provider error with details", script: { prompt: failed({ message: "Quota used up", code: "quota", provider: "anthropic", model: "m", httpStatus: 429, retryable: true }) }, steps: turn("a") });
add({ name: "an error without a message", script: { prompt: failed({ code: "x" }) }, steps: turn("a") });
add({ name: "an error without details", script: { prompt: failed() }, steps: turn("a") });
add({ name: "an error after an answer", script: { prompt: { data: {}, after: [started, assistant("Complete text"), done({ status: "error", error: { message: "late" } })] } }, steps: turn("a") });
add({ name: "aborted by OMP itself", script: { prompt: { data: {}, after: [started, delta("Partial"), done({ status: "aborted" })] } }, steps: turn("a") });
add({ name: "tokens used before an error", script: { prompt: { data: {}, after: [started, assistant("Part", { usage: { inputTokens: 7, outputTokens: 3, cachedTokens: 2, costUsd: 0.5 } }), done({ status: "error", error: { message: "late" } })] } }, steps: turn("a") });
add({ name: "a refused prompt", script: { prompt: { error: ["No model configured", "no_model"] } }, steps: [...turn("a"), ...turn("b")] });
// omp answers /fresh itself, resets the session and with it the prompt that carried the command.
const reset: Reaction = { data: {}, after: [{ type: "command_output", text: "Fresh provider session started (0 provider states pruned)." }, done({ status: "aborted" })] };
add({ name: "a command that resets the session", script: { get_available_commands: { data: { commands: [{ name: "fresh", source: "builtin" }] } }, prompt: [reset, answers(assistant("Done")), { data: {}, after: [done({ status: "aborted" })] }] }, steps: [...turn("a", { text: "/fresh" }), ...turn("b"), ...turn("c", { text: "/fresh" })] });
add({ name: "a command that is stopped", script: { prompt: { data: {}, after: [{ type: "command_output", text: "Working" }] }, abort_and_restore_queue: { data: {}, after: [done({ status: "aborted" })] } }, steps: [...open("a", { text: "/dump" }), pause(), { do: "abort", as: "a" }, { do: "await", as: "a" }] });
add({ name: "settled before the result", script: { prompt: { data: {}, after: [started, assistant("Early"), { type: "session_settled" }, done({ sessionSettled: false }), { type: "session_settled" }] } }, steps: turn("a") });
add({ name: "a result for another prompt", script: { prompt: { data: {}, after: [started, done({ id: "other", status: "error" }), assistant("Mine"), done()] } }, steps: turn("a") });
add({ name: "a result without an id", script: { prompt: { data: {}, after: [started, assistant("Mine"), { type: "prompt_result", agentInvoked: true, status: "completed", sessionSettled: true }] } }, steps: turn("a") });
add({ name: "answered without the agent", script: { prompt: { before: [{ type: "command_output", text: "Local" }], data: { agentInvoked: false } } }, steps: [...turn("a"), ...turn("b")] });
add({ name: "the process ends during a turn", script: { prompt: [{ data: {}, after: [started, delta("Partial")], exit: 3 }, answers(assistant("Again"))] }, steps: [...turn("a"), ...turn("b")] });
add({ name: "the process ends instead of answering", script: { prompt: { silent: true, exit: 0 } }, steps: turn("a") });

// What the prompt contains.
add({
  name: "instructions, files and locales",
  state: { model: { id: "m", provider: "p", name: "M", input: ["text", "image"], reasoning: true, contextWindow: 1000, maxTokens: 10 } },
  script: { prompt: answers(assistant("Done")) },
  steps: [
    { do: "file", name: "a.png", content: "png" }, { do: "file", name: "b.txt", content: "text" }, { do: "file", name: "c.webp", content: "webp" }, { do: "file", name: "d.JPG", content: "jpg" },
    ...turn("a", { instructions: "Private rules.", turnInstructions: "Only now." }), ...turn("b", { instructions: "Private rules." }), ...turn("c", { turnInstructions: "Only now.", authoredText: "Synthetic request" }),
    ...turn("d", { files: ["$dir/a.png", "$dir/b.txt", "$dir/c.webp", "$dir/d.JPG", "$dir/missing.gif"] }), ...turn("e", { text: "", files: ["$dir/a.png"] }),
  ],
});
add({
  name: "images for a model without them", script: { prompt: answers(assistant("Done")) },
  steps: [{ do: "file", name: "a.png", content: "png" }, ...(["en", "zh", "ja"] as const).flatMap(locale => turn(locale, { files: ["$dir/a.png", "$dir/b.txt"], locale }))],
});
const commands: Json = { commands: [{ name: "review", source: "skill", description: " Look " }, { name: "plan", source: "builtin", aliases: ["p", " "] }, { name: "fast", source: "extension" }, { name: " " }, {}, { name: "bare", source: "prompt" }] };
add({
  name: "slash commands",
  script: { get_available_commands: { data: commands }, prompt: answers(assistant("Done")) },
  steps: [...turn("a"), ...["/review", "/REVIEW it", "/p now", "/bare", "/unknown x", "/review:sub x", " /review padded", "//double", "/", "/etc/hosts", "text /review"].flatMap((text, index) => turn(`c${index}`, { text: `[private]\n${text}`, authoredText: text })),
    ...turn("untyped", { text: "/review" }), call("advertised", "advertisedCommands")],
});
add({
  name: "commands that change while it runs",
  script: { prompt: [{ data: {}, after: [started, { type: "available_commands_update", commands: [{ name: "late", source: "skill", description: "New" }] }, assistant("Done"), done()] }, answers(assistant("Done"))] },
  steps: [...turn("a"), ...turn("b", { text: "/late x", authoredText: "/late x" }), call("advertised", "advertisedCommands")],
});
const catalog = (...names: string[]): Reaction => ({ data: { commands: names.map(name => ({ name, source: "file" })) } });
add({
  name: "commands of OMP's own terminal", bridge: ["fork", "quit", "q"], script: { get_available_commands: [...Array(5).fill(catalog("review")), catalog("review", "fork")], prompt: answers(assistant("Done")) },
  steps: [...turn("a"), ...turn("en", { text: "/fork", authoredText: "/fork", locale: "en" }), ...turn("zh", { text: "/fork", authoredText: "/fork", locale: "zh" }), ...turn("alias", { text: "/Q now", authoredText: "/Q now", locale: "ja" }),
    ...turn("text of a Bot", { text: "/fork" }), ...turn("unknown", { text: "/unknown", authoredText: "/unknown" }), ...turn("a command of the person", { text: "[private]\n/fork this", authoredText: "/fork this" })],
});
add({ name: "a bridge that cannot tell the commands of the terminal", bridge: true, script: { prompt: answers(assistant("Done")) }, steps: [...turn("a", { text: "/fork", authoredText: "/fork" })] });
add({ name: "commands cannot be read", script: { get_available_commands: { error: ["busy"] }, prompt: answers(assistant("Done")) }, steps: [...turn("a", { text: "/plan x", authoredText: "/plan x" }), ...turn("b", { text: "/other", authoredText: "/other" })] });
for (const [name, compact] of Object.entries({
  "with a summary": { before: [{ type: "manual_compaction_start" }, { type: "manual_compaction_end" }], data: { summary: "Short version" } },
  "without a summary": { data: {} }, "without data": { empty: true }, "refused": { error: ["Compaction failed", "x"] }, "of nothing": { error: ["Nothing to compact (session too small)"] }, "already done": { error: ["Already compacted"] },
} satisfies Record<string, Reaction>)) {
  add({ name: `/compact ${name}`, script: { compact }, steps: [...(["en", "zh"] as const).flatMap(locale => turn(locale, { text: "/compact keep it", authoredText: "/compact keep it", locale })), ...turn("bare", { text: "x", authoredText: "/compact" })] });
}
for (const locale of ["en", "zh", "ja"]) {
  add({
    name: `/fast in ${locale}`,
    script: { get_available_commands: [{ data: { commands: [{ name: "fast", source: "builtin" }] } }, { data: { commands: [] } }], prompt: { before: [{ type: "command_output", text: "Native reply" }], data: { agentInvoked: false } } },
    steps: [...turn("cold", { text: "/fast", authoredText: "/fast", locale }), ...turn("a"), ...["/fast", "/fast on", "/fast off", "/fast status", "/fast maybe"].flatMap(text => turn(text, { text, authoredText: text, locale })), ...turn("typed", { text: "/fast", locale })],
  });
}

// Model, effort and approvals.
const config = (more: Record<string, Json> = {}): Json => ({ engine: "omp", approvalMode: "bypass", ...more });
add({
  name: "model and effort from the settings", config: config({ model: "openai/gpt-x", effort: "high" }), script: { prompt: answers(assistant("Done")) },
  steps: [...turn("a"), ...turn("b"), { do: "config", value: config({ effort: "low" }) }, ...turn("c"), { do: "config", value: config() }, ...turn("d"), ...turn("e", { override: { model: "anthropic/claude-sonnet-4-6", effort: "medium" } }), ...turn("f", { override: { model: "anthropic/a/b" } }), ...turn("g")],
});
add({
  name: "a process that really changes its model", config: config({ model: "openai/gpt-x", effort: "high" }),
  script: { get_state: [{}, { data: { model: { provider: "openai", id: "gpt-x" }, thinkingLevel: "medium" } }, { data: { model: { provider: "openai", id: "gpt-x" }, thinkingLevel: "high" } }], prompt: answers(assistant("Done")) },
  steps: [...turn("a"), ...turn("b"), { do: "config", value: config() }, ...turn("c")],
});
add({ name: "a model OMP refuses", config: config({ model: "openai/gpt-x" }), script: { set_model: { error: ["Model not found", "unknown_model"] } }, steps: turn("a") });
add({ name: "a model without a provider", config: config({ model: "plain" }), steps: turn("a") });
add({ name: "an effort OMP refuses", config: config({ effort: "max" }), script: { set_thinking_level: { error: ["Unsupported level"] } }, steps: turn("a") });
add({ name: "an effort of another engine", config: config({ effort: "persistent" }), steps: turn("a") });
add({ name: "settings that are not JSON", steps: [{ do: "file", name: "config.json", content: "{" }, ...turn("a")] });
add({ name: "approvals without a bridge", config: config({ approvalMode: "normal" }), steps: [...turn("a"), { do: "config", value: config({ approvalMode: "full-auto" }) }, ...turn("b"), { do: "config", value: { engine: "omp" } }, ...turn("c")] });
// Tool approvals through the bridge.
const normal = config({ approvalMode: "normal" });
let calls = 0;
const tool = (as: string, toolName: string, origin = "builtin", input: Json = { command: "echo 1" }, wait?: false): Step => ({ do: "ask", as, payload: { toolName, toolCallId: `call-${++calls}`, origin, input }, ...(wait === false ? { wait } : {}) });
const finish = (as: string): Step[] => [emit(assistant("Done"), done()), { do: "await", as }];
const reopen = (as: string, count: number, input: Partial<Input> = {}): Step[] => [{ do: "send", as, input: { text: "Synthetic request", ...input } }, { do: "until", kind: "prompt", count }];
add({
  name: "tools that need approval", bridge: true, config: normal, script: { prompt: accepted },
  steps: [...open("a", { decisions: [{ allow: true, session: true }, { allow: true }, { allow: true }, { deny: true }, { fail: true }, { allow: true, input: { command: "changed" } }] }),
    ...["read", "grep", "find", "ls", "glob", "ask"].map(name => tool(name, name)), tool("session", "bash"), tool("remembered", "bash", "builtin", { command: "echo 2" }), tool("other origin", "bash", "other"), tool("read of an extension", "read", "other"), tool("denied", "write", "builtin", null), tool("failed", "write", "builtin", [1]), tool("changed", "edit", "other", "text"), tool("no more answers", "edit", "other"),
    ...finish("a"), tool("after the turn", "write"), tool("remembered after the turn", "bash"), ...reopen("b", 2), tool("nobody", "write"), tool("remembered in the next turn", "bash"), ...finish("b")],
});
add({
  name: "requests that are no requests", bridge: true, config: normal, script: { prompt: accepted },
  steps: [...open("a", { decisions: [{ allow: true }, { allow: true }] }), ...([null, "x", {}, { toolName: "bash" }, { toolName: "bash", toolCallId: "", origin: "mcp", input: 1 }, { toolName: "x".repeat(257), toolCallId: "", origin: "other", input: 1 }, { toolName: "bash", toolCallId: "", origin: "other", input: 1, more: 1 }, { toolName: "bash", toolCallId: "", origin: "other", input: 1, inputTruncated: false }, { toolName: "bash", toolCallId: "", origin: "other", input: 1, inputTruncated: true }, { toolName: "", toolCallId: "", origin: "other" }] as Json[]).map((payload, index): Step => ({ do: "ask", as: `p${index}`, payload })), ...finish("a")],
});
add({
  name: "an approval that is withdrawn or stopped", bridge: true, config: normal, script: { prompt: accepted, abort_and_restore_queue: { data: {}, after: [done({ status: "aborted" })] } },
  steps: [...open("a", { decisions: [{ wait: true }, { wait: true }] }), tool("withdrawn", "bash", "other", 1, false), pause(), { do: "withdraw", as: "withdrawn" }, pause(), tool("stopped", "bash", "other", 1, false), pause(), { do: "abort", as: "a" }, { do: "await", as: "a" }, { do: "await", as: "stopped" }],
});
add({
  name: "approval modes that change", bridge: true, config: normal, script: { prompt: accepted },
  steps: [...open("a", { tools: ["ok"] }), tool("app tool", "ok", "other"), tool("nobody", "bash"), ...finish("a"), { do: "config", value: config() }, ...reopen("b", 2, { tools: ["ok", "error"] }), ...finish("b"), { do: "config", value: config({ approvalMode: "full-auto" }) }, ...reopen("c", 3), tool("no app tool", "ok", "other"), ...finish("c"), ...reopen("d", 4), ...finish("d"), { do: "config", value: { engine: "omp" } }, ...reopen("e", 5), ...finish("e")],
});
add({
  name: "a bridge that is lost", bridge: true, config: normal, script: { prompt: accepted },
  steps: [...open("a"), { do: "hang-up" }, pause(30), ...finish("a"), ...turn("b"), { do: "config", value: config() }, ...reopen("c", 2), ...finish("c")],
});
add({
  name: "approvals of a watched goal", bridge: true, config: normal, state: { isSettled: false }, script: { goal: [{ data: { goal: null } }, { data: { goal: { objective: "Ship", status: "active" } } }] },
  steps: [{ do: "call", as: "w", method: "watchThreadGoal", args: ["s", { objective: "Ship", decisions: [{ allow: true }, { wait: true }] }], wait: false }, { do: "until", kind: "goal", count: 3 }, pause(30), tool("allowed", "bash"), tool("stopped", "bash", "builtin", 1, false), pause(), { do: "abort", as: "w" }, { do: "await", as: "w" }, { do: "await", as: "stopped" }, tool("late", "bash")],
});
add({ name: "a start that OMP cancels", script: { open_session: { data: { cancelled: true } } }, steps: turn("a") });
add({ name: "a process that knows few commands", script: { negotiate_protocol: { data: { protocolVersion: 2 } }, set_subagent_subscription: { error: ["unknown command"] }, set_ask_dialog: { error: ["unknown command"] }, get_entries: { error: ["unknown command"] }, prompt: answers(assistant("Done")) }, steps: turn("a") });
add({ name: "a refused negotiation", script: { negotiate_protocol: { error: ["no"] } }, steps: turn("a") });

// Host tools.
const hostCall = (id: string, toolName: string, more: Record<string, Json> = {}): Frame => ({ type: "host_tool_call", id, toolCallId: `c-${id}`, toolName, ...more });
add({
  name: "host tools",
  script: { prompt: { data: {}, after: [started] } },
  steps: [...open("a", { tools: ["ok", "error", "fail", "wait"] }), emit(hostCall("1", "ok", { arguments: { a: 1 } }), hostCall("2", "error"), hostCall("3", "fail", { arguments: null }), { type: "host_tool_call", id: "4", toolName: "ok", arguments: [1] }, hostCall("5", "unknown")), pause(),
    emit(hostCall("6", "wait")), pause(), emit({ type: "host_tool_cancel", targetId: "6" }, { type: "host_tool_cancel", targetId: "6" }, { type: "host_tool_cancel", targetId: "none" }), pause(), emit(assistant("Done"), done()), { do: "await", as: "a" },
    ...open("b", { tools: ["ok"] }).slice(0, 1), { do: "until", kind: "prompt", count: 2 }, emit(assistant("Done"), done()), { do: "await", as: "b" }, emit(hostCall("7", "ok")), pause(),
    { do: "send", as: "c", input: { text: "No tools" } }, { do: "until", kind: "prompt", count: 3 }, emit(hostCall("8", "ok")), pause(), emit(done()), { do: "await", as: "c" }],
});
add({ name: "host tools OMP refuses", script: { set_host_tools: { error: ["no host tools"] }, prompt: answers(assistant("Done")) }, steps: [...turn("a", { tools: ["ok"] }), ...turn("b", { tools: ["ok"] }), ...turn("c")] });

// Dialogs.
const dialog = (id: string, method: string, more: Record<string, Json> = {}): Frame => ({ type: "extension_ui_request", id, method, ...more });
const selections = (...answers: Json[]): Json => ({ selections: answers });
const ask = (name: string, request: Record<string, Json>, method: string, decisions: Decision[], more: Partial<Input> = {}) => add({
  name: `${method}: ${name}`,
  script: { prompt: accepted },
  steps: [...open("a", { decisions, ...more }), emit(...decisions.map((_, index) => dialog(`d${index}`, method, request))), pause(30), emit(assistant("Done"), done()), { do: "await", as: "a" }],
});
const deny: Decision = { deny: true }, fail: Decision = { fail: true };
const allow = (input?: Json): Decision => ({ allow: true, ...(input === undefined ? {} : { input }) });
ask("with a title", { title: "Go on?", message: "Really" }, "confirm", [allow(), deny, fail]);
ask("bare", {}, "confirm", [allow({ x: 1 })]);
ask("every answer", { title: "Name", message: "Detail", placeholder: "type", prefill: "old" }, "input", [
  allow(selections({ text: "By position" })), allow({ answers: { Name: "label only" } }), allow({ answers: { "Name\n\nDetail": "By label" } }), allow({ answers: { "Name\n\nDetail": ["First", "Second"] } }), allow({ answers: { "Name\n\nDetail": 5 } }), allow({ answers: { "Name\n\nDetail": "" } }), allow(), allow(selections({ text: "" })), allow(selections({ options: [0] })), deny, fail,
]);
ask("bare", {}, "input", [allow({ answers: { omp: "x" } })]);
ask("short", { title: "Edit", prefill: "text" }, "editor", [allow(selections({ text: "line 1\nline 2" })), deny]);
ask("too long", { title: "Edit", prefill: "汉".repeat(16_001) }, "editor", [allow()]);
ask("just short enough", { prefill: "汉".repeat(16_000) }, "editor", [allow(selections({ text: "ok" }))]);
const picks: Decision[] = [
  allow(selections({ options: [1] })), allow(selections({ options: [0, 1] })), allow(selections({ options: [9] })), allow({ answers: { Pick: "B" } }), allow({ answers: { Pick: " other " } }), allow({ answers: { Pick: "" } }), allow({ answers: { Pick: ["A", "B"] } }), allow(), deny,
];
ask("with a title", { title: "Pick", options: ["A", "B", " "], optionDetails: [{ description: "first" }, {}] }, "select", picks);
ask("with a message", { message: "Pick", options: ["A", "B"] }, "select", picks.slice(0, 4), { locale: "zh" });
ask("bare", { options: ["A"] }, "select", [allow({ answers: { "Choose an option": "A" } }), allow({ answers: { 请选择一项: "A" } })]);
ask("bare in Chinese", { options: ["A"] }, "select", [allow({ answers: { 请选择一项: "A" } })], { locale: "zh" });
ask("without options", { title: "Pick" }, "select", [allow()]);
const questions: Json = [
  { id: "q1", header: "H", question: "One?", options: [{ label: "A, B", description: "both" }, { label: "C", preview: "p" }] },
  { id: "q2", question: "Many?", multi: true, options: [{ label: "X" }, { label: "Y" }, { label: "" }] },
  { id: "q3", question: "", options: [] },
];
ask("every answer", { questions }, "ask", [
  allow(selections({ options: [0] }, { options: [0, 1], text: " more " }, { text: "free" })), allow(selections({ options: [5] }, null, {})),
  allow({ answers: { "One?": "C", "Many?": "X, Z,Y , W", q3: "typed" } }), allow({ answers: { "One?": "A, B", "Many?": "X" } }), allow({ answers: { "One?": "none of them", "Many?": "" } }), allow({ answers: { "One?": ["C"], "Many?": ["X", "Y"] } }),
  allow({ selections: { "One?": { selectedOptions: ["C", 1], customInput: " why " }, "Many?": { customInput: " " }, "": null } }), allow({ answers: [] }), allow({ selections: "x" }), allow(null), allow(), deny, fail,
]);
ask("without questions", { questions: [] }, "ask", [allow()]);
const fields: Json = [
  { name: " env ", type: "radio", label: "Env", options: ["dev", { value: "p", label: "Prod", description: "live" }] }, { name: "tags", type: "multiselect", options: ["a", "b", "c"], required: false }, { name: "count", type: "number", value: "3" },
  { name: "notes", type: "multiline", placeholder: "Write" }, { name: "size", type: "select", options: ["S", "M"] }, { name: "free" }, { name: " " }, { name: "auto", options: ["x"] }, null, { type: "text" },
];
ask("fields and positions", { fields }, "form", [
  allow(selections({ options: [1] }, { options: [0, 2], text: " d " }, { text: " 42 " }, { text: "note " }, { text: "XL" }, { text: "" }, { options: [0] })),
  allow(selections({ options: [7] }, null, { text: "many" }, null, { options: [1] })), allow({ answers: { Env: "Prod", tags: "a, z", count: "1e3", notes: " keep ", size: "M", free: "f", auto: "x" } }), allow({ answers: { Env: "p", tags: "", count: "", size: "other" } }), allow({ answers: { count: "0x10" } }), allow({ answers: { count: "Infinity" } }), allow(), deny, fail,
]);
ask("html", { title: "T", html: "<form><fieldset><legend>Place</legend><label><input type=radio name=p value=1> One</label><label><input type=radio name=p value=2> Two</label></fieldset><label for=n>Name</label><input id=n name=n placeholder=who required></form>" }, "form", [allow(selections({ options: [0] }, { text: "Ada" })), allow({ answers: { Place: "Two", Name: "Bob" } })]);
ask("a deck, a lone checkbox and a list", { html: "<form><p>Which findings?</p><booldeck yes=Fix><card name=a><p>Leak</p><p>Seen twice</p></card><card name=b><p>Typo</p></card></booldeck><label><input type=checkbox name=t value=run checked> Run the tests</label><select name=s><option value=m>M<option value=l selected>L</select><input type=radio name=n value=1><input type=radio name=n value=2><input name=n></form>" }, "form", [
  allow(selections({ options: [0] }, { options: [] }, { options: [0] }, { options: [0], text: "XL" }, { options: [1] }, { text: "" })), allow(selections({ options: [1] }, { options: [1] }, { options: [] }, { options: [], text: "XL" }, { options: [], text: "3" }, null)),
  allow({ answers: { "Which findings?\n\nSeen twice": "Fix", Typo: "No", "Run the tests": "Run the tests", s: "XL" } }),
]);
ask("a plan to approve", { title: 'Approve plan "Tidy" and start?\n\n**Tidy**\n1. Read\n2. Write', options: ["Approve and execute", "Refine plan"] }, "select", [allow(selections({ options: [0] })), allow({ answers: { "**Tidy**\n1. Read\n2. Write": "Refine plan" } })]);
ask("nothing to fill in", { html: "<p>No fields</p>" }, "form", [allow()]);
ask("unknown", { title: "x" }, "wizard", [allow()]);
add({
  name: "dialogs without an answer", script: { prompt: accepted },
  steps: [...open("a"), emit(dialog("x", "confirm"), dialog("n", "notify"), dialog("s", "setStatus"), dialog("u", "open_url"), dialog("e", "set_editor_text"), { type: "extension_ui_request", method: "confirm" }, { type: "extension_ui_request", id: "m" }), pause(), emit(done()), { do: "await", as: "a" }, emit(dialog("late", "input")), pause()],
});
for (const method of ["confirm", "input", "ask"]) {
  add({
    name: `${method}: withdrawn, too late and stopped`, script: { prompt: accepted, abort_and_restore_queue: { data: {}, after: [done({ status: "aborted" })] } },
    steps: [...open("a", { decisions: [{ wait: true }, { wait: true }, { wait: true }] }), emit(dialog("w", method, { questions, title: "T" })), pause(), emit(dialog("c", "cancel", { targetId: "w" })), pause(), emit(dialog("t", method, { questions, title: "T", timeout: 10 })), pause(40),
      emit(dialog("r", method, { questions, title: "T", timeout: 0 })), pause(), { do: "abort", as: "a" }, { do: "await", as: "a" }],
  });
}

// Stopping.
const restored: Json = { steering: ["later"], followUp: ["more"] };
add({ name: "stop", script: { prompt: accepted, abort_and_restore_queue: { data: restored, after: [done({ status: "aborted" })] } }, steps: [...open("a"), emit(delta("Partial")), pause(), { do: "abort", as: "a" }, { do: "await", as: "a" }] });
add({ name: "stop with an older OMP", script: { prompt: [accepted, answers(assistant("Next"))], abort_and_restore_queue: { error: ["unknown command"] }, abort: { data: {}, after: [done({ status: "aborted" })] } }, steps: [...open("a"), { do: "abort", as: "a" }, { do: "await", as: "a" }, ...turn("b")] });
add({ name: "stop that OMP answers with a finished turn", script: { prompt: accepted, abort_and_restore_queue: { data: restored, after: [assistant("Finished anyway"), done()] } }, steps: [...open("a"), { do: "abort", as: "a" }, { do: "await", as: "a" }] });
add({ name: "stop that OMP ignores", options: { cancelGraceMs: 25 }, script: { prompt: [accepted, answers(assistant("Fresh"))], abort_and_restore_queue: { silent: true } }, steps: [...open("a"), { do: "abort", as: "a" }, { do: "await", as: "a" }, ...turn("b")] });
add({ name: "stop before the prompt is accepted", options: { cancelGraceMs: 25 }, script: { prompt: [{ silent: true }, answers(assistant("Fresh"))], abort_and_restore_queue: { data: restored } }, steps: [...open("a"), { do: "abort", as: "a" }, { do: "await", as: "a" }, ...turn("b")] });
add({ name: "stop with tools and dialogs open", script: { prompt: accepted, abort_and_restore_queue: { data: {}, after: [done({ status: "aborted" })] } }, steps: [...open("a", { tools: ["wait"], decisions: [{ wait: true }] }), emit(hostCall("1", "wait"), dialog("d", "input", { title: "T" })), pause(), { do: "abort", as: "a" }, { do: "await", as: "a" }, pause()] });
add({ name: "silence", options: { inactivityTimeoutMs: 60, cancelGraceMs: 20 }, script: { prompt: [accepted, answers(assistant("Fresh"))], abort_and_restore_queue: { data: {}, after: [done({ status: "aborted" })] } }, steps: [...turn("a"), ...turn("b")] });
add({ name: "silence of a dead process", options: { inactivityTimeoutMs: 40, cancelGraceMs: 20 }, script: { prompt: [accepted, answers(assistant("Fresh"))], abort_and_restore_queue: { silent: true } }, steps: [...turn("a"), ...turn("b")] });
add({ name: "silence while somebody is asked", options: { inactivityTimeoutMs: 60, cancelGraceMs: 20 }, script: { prompt: accepted }, steps: [...open("a", { decisions: [{ wait: true }] }), emit(dialog("d", "input", { title: "T" })), pause(150), emit(assistant("Still here"), done()), { do: "await", as: "a" }] });
add({ name: "a turn without a time limit", options: { inactivityTimeoutMs: 40, cancelGraceMs: 20 }, script: { prompt: accepted }, steps: [...open("a", { disableRuntimeTimeout: true }), pause(100), emit(assistant("Slow"), done()), { do: "await", as: "a" }] });

// Steering and side questions.
const steer = (as: string, text: string, strict?: true): Step => ({ do: "steer", as, text, ...(strict ? { strict } : {}) });
add({ name: "steering", script: { prompt: accepted, steer: [{ empty: true }, { error: ["Queue is full", "queue_full"] }, { error: ["Queue is full"] }, { empty: true }] }, steps: [steer("cold", "x"), steer("strict", "x", true), ...open("a"), emit(delta("Before")), pause(), steer("s1", "First"), emit(user("First", 5, "m1"), delta("After")), pause(), steer("s2", "Second"), steer("s3", "Third", true), steer("s4", "Fourth"), emit(user("Unknown", 6), user("  ", 7), user("First", 5, "m1"), done()), { do: "await", as: "a" }, steer("late", "x", true)] });
add({ name: "steering before the stop", script: { prompt: accepted, steer: { empty: true }, abort_and_restore_queue: { data: restored, after: [done({ status: "aborted" })] } }, steps: [...open("a"), pause(), steer("s1", "later"), steer("s2", "gone"), { do: "abort", as: "a" }, { do: "await", as: "a" }] });
add({ name: "steering a turn that fails", script: { prompt: accepted, steer: { empty: true } }, steps: [...open("a"), pause(), steer("s1", "x"), emit(done({ status: "error", error: { message: "bad" } })), { do: "await", as: "a" }] });
add({ name: "steering a process that ends", script: { prompt: accepted, steer: [{ empty: true }, { silent: true, exit: 9 }] }, steps: [...open("a"), pause(), steer("s1", "x"), steer("s2", "y"), { do: "await", as: "a" }] });
const record = (status: string, more: Record<string, Json> = {}): Json => ({ id: "b", question: "Q", answer: "", status, leafId: null, createdAt: 1, updatedAt: 1, ...more });
for (const [name, reaction] of Object.entries({
  "answered at once": { data: { record: record("complete", { answer: "A" }) } }, "cancelled at once": { data: { record: record("cancelled") } }, "failed at once": { data: { record: record("error", { error: "Why" }) } }, "failed without a reason": { data: { record: record("error") } }, "interrupted": { data: { record: record("interrupted") } },
  "streamed": { data: { record: record("running") }, after: [{ type: "btw_delta", recordId: "b", delta: "one " }, { type: "btw_delta", recordId: "other", delta: "x" }, { type: "btw_delta", recordId: "b", delta: "two" }, { type: "btw_record", record: record("running") }, { type: "btw_record", record: record("complete") }] },
  "failed later": { data: { record: record("running") }, after: [{ type: "btw_record", record: record("error", { error: "Later" }) }] }, "interrupted later": { data: { record: record("running") }, after: [{ type: "btw_record", record: record("interrupted") }] },
  "a follow-up": { data: { record: record("complete", { answer: "old", followUps: [{ question: "F", answer: "", status: "running", createdAt: 1, updatedAt: 1 }] }) }, after: [{ type: "btw_delta", recordId: "b", delta: "new" }, { type: "btw_record", record: record("complete", { answer: "old", followUps: [{ question: "F", answer: "", status: "complete", createdAt: 1, updatedAt: 1 }] }) }] },
  "refused": { error: ["No side questions", "unsupported"] },
} satisfies Record<string, Reaction>)) {
  add({ name: `a side question: ${name}`, script: { btw: reaction }, steps: [call("cold", "askAside", "s", "Q"), ...turn("a"), call("aside", "askAside", "s", "Q", {}), call("again", "askAside", "s", "Q", { recordId: "b" })] });
}
add({ name: "messages into queues", script: { follow_up: [{ empty: true }, { error: ["full"] }], steer: [{ empty: true }, { error: ["full"] }] }, steps: [call("cold", "steerSession", "s", "x"), ...turn("a"), call("s1", "steerSession", "s", "x"), call("s2", "steerSession", "s", "x"), call("f1", "followUpSession", "s", "x"), call("f2", "followUpSession", "s", "x")] });

// Goals.
const goal = (more: Record<string, Json> = {}): Json => ({ objective: "Ship", status: "active", tokenBudget: null, tokensUsed: 1, timeUsedSeconds: 2, createdAt: 3, updatedAt: 4, ...more });
const reads = (...data: Json[]): Reaction[] => data.map(item => ({ data: item }));
add({
  name: "goals of every shape", script: { goal: reads(
    { goal: goal() }, { goal: null }, {}, { state: { goal: goal({ status: "paused" }), enabled: true } }, { state: { status: "complete", goal: goal() } }, { goal: { objective: "Old", token_budget: 9, tokens_used: 8, time_used_seconds: 7, created_at: 6, updated_at: 5 } }, { goal: goal({ status: "dropped" }) }, { goal: goal({ status: "odd" }) }, { goal: goal({ status: "budget-limited" }) }, { goal: goal({ status: "usageLimited" }) }, { goal: goal({ status: "blocked" }) }, { goal: { status: "active" } }, { goal: { goal: goal(), tokensUsed: 77, timeUsedSeconds: 78, status: "paused" } }, { goal: "x" },
  ) },
  steps: [call("cold", "getThreadGoal", "s"), ...turn("a"), ...Array.from({ length: 14 }, (_, index) => call(`g${index}`, "getThreadGoal", "s"))],
});
add({
  name: "changing a goal", script: { goal: { data: { goal: goal({ tokenBudget: 100 }) } } },
  steps: [call("set", "setThreadGoal", "s", { objective: "New" }), call("budget", "setThreadGoal", "s", { objective: "New", tokenBudget: 50 }), call("zero", "setThreadGoal", "s", { objective: "New", tokenBudget: 0 }), call("none", "setThreadGoal", "s", { objective: "New", tokenBudget: null }),
    call("pause", "updateThreadGoal", "s", { status: "paused" }), call("resume", "updateThreadGoal", "s", { status: "active" }), call("complete", "updateThreadGoal", "s", { status: "complete" }), call("nothing", "updateThreadGoal", "s", {}), call("edit", "updateThreadGoal", "s", { objective: "Edited" }), call("editPaused", "updateThreadGoal", "s", { objective: "Edited", status: "paused" }), call("unlimited", "updateThreadGoal", "s", { tokenBudget: null }), call("limited", "updateThreadGoal", "s", { tokenBudget: 7, status: "active" }),
    call("clear", "clearThreadGoal", "s"), call("other", "clearThreadGoal", "elsewhere")],
});
add({ name: "changing a goal that is gone", script: { goal: { data: { goal: null } } }, steps: [call("edit", "updateThreadGoal", "s", { objective: "Edited" }), call("clear", "clearThreadGoal", "s")] });
add({ name: "a goal OMP refuses", script: { goal: { error: ["Goals are off", "goal_disabled"] } }, steps: [call("set", "setThreadGoal", "s", { objective: "x" }), call("get", "getThreadGoal", "s"), call("clear", "clearThreadGoal", "s"), call("watch", "watchThreadGoal", "s", { objective: "x" })] });
const updated = (data: Record<string, Json>): Frame => ({ type: "goal_updated", ...data });
const settled: Frame = { type: "session_settled" };
/** The answers to `get`, `drop`, `create` and everything after them, while OMP works on the goal. */
const working = { state: { isSettled: false }, script: { goal: reads({ goal: null }, { goal: null }, { goal: goal() }) } };
const watch = (as: string, more: Record<string, Json> = {}, commands = 3): Step[] =>
  [{ do: "call", as, method: "watchThreadGoal", args: ["s", { objective: "Ship", ...more }], wait: false }, { do: "until", kind: "goal", count: commands }, pause(120)];
for (const [mode, before, commands] of [[undefined, null, 3], ["replace", null, 3], ["resume", goal({ status: "paused" }), 2], ["observe", goal(), 1]] as const) {
  add({
    name: `watching a goal (${mode ?? "default"})`, state: { isSettled: false }, script: { goal: reads(...[{ goal: before }, { goal: null }].slice(0, commands - 1), { goal: goal() }) },
    steps: [...watch("w", { tokenBudget: 10, ...(mode ? { mode } : {}) }, commands), emit(started, delta("Working"), updated({ goal: goal({ tokensUsed: 5 }) }), updated({ goal: goal({ status: "complete" }) }), delta("Done"), assistant("Done"), settled), { do: "await", as: "w" }],
  });
  add({ name: `watching a goal that nothing works on (${mode ?? "default"})`, script: { goal: { data: { goal: goal() } } }, steps: [...watch("w", mode ? { mode } : {}, 1), ...(mode === "observe" ? [emit(updated({ state: { goal: null } }), settled)] : []), { do: "await", as: "w" }] });
}
add({ name: "a goal left active by an earlier process", state: { isSettled: false }, script: { goal: { data: { goal: goal() } } }, steps: [...watch("w", {}, 4), emit(updated({ goal: goal({ status: "budget-limited" }) }), settled), { do: "await", as: "w" }] });
add({ name: "a goal after messages", ...working, steps: [...turn("a"), ...watch("w"), ...turn("during"), emit(updated({ goal: goal({ status: "complete" }) }), settled), { do: "await", as: "w" }, ...turn("after")] });
add({ name: "a goal during a message", ...working, script: { ...working.script, prompt: accepted }, steps: [...open("a"), { do: "call", as: "w", method: "watchThreadGoal", args: ["s", { objective: "Ship" }], wait: false }, pause(120), emit(assistant("First"), done()), { do: "await", as: "a" }, { do: "until", kind: "goal", count: 3 }, pause(120), emit(updated({ goal: goal({ status: "complete" }) }), settled), { do: "await", as: "w" }] });
add({ name: "a goal while a subagent works", ...working, script: { ...working.script, prompt: answers({ type: "subagent_lifecycle", payload: { id: "sub-1", agent: "task", status: "started", index: 0 } }, assistant("Done")) }, steps: [...turn("a"), call("w", "watchThreadGoal", "s", { objective: "Ship" })] });
add({ name: "a goal without more progress", ...working, script: { goal: reads({ goal: null }, { goal: null }, { goal: goal() }, { goal: goal({ status: "paused" }) }) }, steps: [...watch("w"), emit(started, assistant("No more ideas"), settled), { do: "await", as: "w" }] });
add({ name: "a goal that the model fails", ...working, steps: [...watch("w"), emit(started, assistant("", { stopReason: "error", errorMessage: "402 Insufficient balance" }), settled), { do: "await", as: "w" }] });
add({ name: "watching a goal that is over", script: { goal: { data: { goal: goal({ status: "complete" }) } } }, steps: [call("w", "watchThreadGoal", "s", { objective: "Ship" })] });
add({ name: "a watch that is stopped", ...working, script: { ...working.script, abort_and_restore_queue: { error: ["unknown"] } }, steps: [...watch("w"), { do: "abort", as: "w" }, { do: "await", as: "w" }, pause()] });
add({ name: "a watch that is cleared", ...working, steps: [...watch("w"), call("busy", "getHistoryState", "s"), call("clear", "clearThreadGoal", "s"), { do: "await", as: "w" }] });
add({ name: "dialogs of a watched goal", ...working, steps: [...watch("w", { decisions: [{ allow: true }, { wait: true }] }), emit(dialog("c", "confirm", { title: "Go?" })), pause(), emit(dialog("i", "input", { title: "T" })), pause(), emit(updated({ goal: null }), settled), { do: "await", as: "w" }, pause()] });
add({ name: "the process ends during a watch", ...working, steps: [...watch("w"), { do: "emit", frames: [{ type: "$exit" }] }, { do: "await", as: "w" }] });

// History.
const entry = (id: string, parentId: string | null, role?: string, text?: string): Json => ({ id, parentId, type: role ? "message" : "marker", ...(role ? { message: { role, content: text ?? id } } : {}) });
const tree: Json = { entries: [entry("u1", null, "user"), entry("a1", "u1", "assistant"), entry("u2", "a1", "user"), entry("t2", "u2", "toolResult"), entry("a2", "t2", "assistant"), entry("b2", "a1", "user", "side branch")], leafId: "a2" };
const anchor = (inputId: string, more: Record<string, Json> = {}): Json => ({ sessionId: "s", inputId, rewind: true, fork: true, forkBoundary: "after-turn", ...more });
for (const [name, state] of Object.entries({
  "idle": {}, "streaming": { isStreaming: true }, "compacting": { isCompacting: true }, "not settled": { isSettled: false }, "with background work": { hasPendingAsyncWork: true }, "with queued messages": { queuedMessageCount: 1 }, "with pending messages": { pendingMessageCount: 1 }, "with an active goal": { goal: goal() }, "with a paused goal": { goal: goal({ status: "paused" }) }, "without a file": { sessionFile: null },
} satisfies Record<string, Record<string, Json>>)) {
  add({ name: `history state: ${name}`, state, script: { get_entries: { data: tree } }, steps: [call("cold", "getHistoryState", "s"), ...turn("a"), call("state", "getHistoryState", "s"), call("fork", "forkHistory", "s", {}), call("rewind", "rewindHistory", "s", { anchor: anchor("u2") })] });
}
add({ name: "history that cannot be read", script: { get_entries: { error: ["no"] } }, steps: [...turn("a"), call("state", "getHistoryState", "s"), call("fork", "forkHistory", "s", { anchor: anchor("u1") }), call("rewind", "rewindHistory", "s", { anchor: anchor("u2") })] });
add({ name: "an empty history", steps: [...turn("a"), call("state", "getHistoryState", "s"), call("fork", "forkHistory", "s", {}), call("rewind", "rewindHistory", "s", { anchor: anchor("u2") }), call("expected", "forkHistory", "s", { expectedHead: "x" })] });
add({
  name: "forks", script: { get_entries: { data: tree }, fork: [{ data: { cancelled: false } }, { data: { cancelled: true } }, { data: {} }, { error: ["disk full", "io"] }] },
  steps: [...turn("a"), call("stale", "forkHistory", "s", { expectedHead: "a1" }), call("missing", "forkHistory", "s", { anchor: anchor("nowhere") }), call("other", "forkHistory", "s", { anchor: { ...(anchor("u1") as Record<string, Json>), sessionId: "x" } }), call("refused", "forkHistory", "s", { anchor: anchor("u1", { fork: false }) }), call("whole", "forkHistory", "s", { expectedHead: "a2" })],
});
for (const [name, args] of Object.entries({
  "after the first turn": anchor("u1"), "before the second input": anchor("u2", { forkBoundary: "before-input" }), "before the first input": anchor("u1", { forkBoundary: "before-input" }), "without a boundary": { sessionId: "s", inputId: "u2", rewind: true, fork: true }, "with a known leaf": anchor("u1", { data: { forkLeafId: "a1" } }), "with a leaf that is gone": anchor("u1", { data: { forkLeafId: "gone" } }), "on another branch": anchor("b2"), "after the last turn": anchor("u2"),
} satisfies Record<string, Json>)) {
  add({ name: `a fork ${name}`, state: { sessionFile: "$dir/main.jsonl" }, script: { get_entries: { data: tree } }, steps: [...turn("a"), call("fork", "forkHistory", "s", { anchor: args }), call("rewind", "rewindHistory", "s", { anchor: args })] });
}
const source = "$dir/main.jsonl", forked = "$dir/omp/sessions/s/forked.jsonl";
const at = (leafId: Json): Json => ({ ...(tree as Record<string, Json>), leafId });
const moves: Record<string, Reaction> = { fork: { now: { state: { sessionFile: forked }, entries: at("a1") } }, switch_session: { now: { state: { sessionFile: source }, entries: tree } } };
for (const [name, script] of Object.entries({
  "that works": moves, "to a file elsewhere": { ...moves, fork: { now: { state: { sessionFile: "$dir/main2.jsonl" }, entries: at("a1") } } }, "whose file is missing": moves, "that cannot switch back": { ...moves, switch_session: { data: { cancelled: true } } }, "that stays on the copy": { ...moves, switch_session: {} }, "that is refused as busy": { fork: { error: ["busy", "session_busy"] } }, "at an entry OMP does not know": { fork: { error: ["gone", "entry_not_found"] } }, "whose answer is lost": { fork: { silent: true, exit: 4 } }, "that fails late": { ...moves, switch_session: { error: ["no", "session_busy"] } },
} satisfies Record<string, Record<string, Reaction>>)) {
  add({
    name: `a fork ${name}`, state: { sessionFile: source }, entries: tree, script,
    steps: [{ do: "file", name: "main.jsonl", content: "{}\n" }, { do: "file", name: "main2.jsonl", content: "elsewhere\n" }, ...(name === "whose file is missing" ? [] : [{ do: "file", name: "omp/sessions/s/forked.jsonl", content: "forked\n" } as Step]), ...turn("a"), call("fork", "forkHistory", "s", { anchor: anchor("u1"), expectedHead: "a2" }), ...turn("b")],
  });
}
for (const [name, script] of Object.entries({
  "that works": { navigate_tree: { now: { entries: at("a1") } } }, "to the beginning": { navigate_tree: { now: { entries: at(null) } } }, "that is refused as busy": { navigate_tree: { error: ["busy", "session_busy"] } }, "to an entry OMP does not know": { navigate_tree: { error: ["gone", "entry_not_found"] } }, "that OMP aborts": { navigate_tree: { data: { aborted: true } } }, "that cannot be checked": { navigate_tree: {}, get_entries: [{ data: tree }, { data: tree }, { data: tree }, { error: ["no"] }] },
} satisfies Record<string, Record<string, Reaction | Reaction[]>>)) {
  add({ name: `a rewind ${name}`, entries: tree, script, steps: [...turn("a"), call("rewind", "rewindHistory", "s", { anchor: anchor(name === "to the beginning" ? "u1" : "u2") }), call("state", "getHistoryState", "s"), ...turn("b")] });
}
add({ name: "rewinds OMP refuses", script: { get_entries: { data: tree }, navigate_tree: [{ data: { cancelled: true } }, { error: ["busy", "x"] }, { data: { cancelled: false } }] }, steps: [...turn("a"), call("cancelled", "rewindHistory", "s", { anchor: anchor("u2") }), call("failed", "rewindHistory", "s", { anchor: anchor("u2") }), call("stale", "rewindHistory", "s", { anchor: anchor("u2"), expectedHead: "a1" }), call("missing", "rewindHistory", "s", { anchor: anchor("zz") }), call("ok", "rewindHistory", "s", { anchor: anchor("u2"), expectedHead: "a2" }), call("root", "rewindHistory", "s", { anchor: anchor("u1") }), call("off", "rewindHistory", "s", { anchor: anchor("u1", { rewind: false }) })] });

// The context window and external sessions.
for (const [name, contextUsage] of Object.entries({ "known": { tokens: 10, contextWindow: 100, percent: 10 }, "unknown tokens": { tokens: null, contextWindow: 100, percent: null }, "no window": { tokens: 5, contextWindow: 0 }, "nothing": null, "only a window": { contextWindow: 100 } } satisfies Record<string, Json>)) {
  add({ name: `context use: ${name}`, state: { contextUsage }, script: { get_session_stats: [{ data: { contextUsage } }, { error: ["no"] }, { data: {} }] }, steps: [call("cold", "getContextUsage", "s", { passive: true }), call("none", "getContextUsage", "s", {}), ...turn("a"), call("passive", "getContextUsage", "s", { passive: true }), call("read", "getContextUsage", "s", {}), call("refused", "getContextUsage", "s", {}), call("empty", "getContextUsage", "s", {}), call("after", "getContextUsage", "s", { passive: true })] });
}
add({
  name: "external sessions",
  steps: [
    { do: "file", name: "omp/sessions/own/a.jsonl", content: '{"type":"session","id":"own-1","cwd":"$dir"}\n{"type":"session_info","name":" First "}\n{"type":"session_info","name":"Second"}\n' }, { do: "pause", ms: 12 },
    { do: "file", name: "home/.omp/agent/sessions/p/b.jsonl", content: '{"type":"session","id":"native-1","cwd":"$dir/elsewhere","timestamp":"x"}\n{"type":"session_info","name":"  "}\n' }, { do: "pause", ms: 12 },
    { do: "file", name: "omp/sessions/tarobot-btw-1/a.jsonl", content: '{"type":"session","id":"side-1","cwd":"$dir"}\n' },
    { do: "file", name: "home/.omp/agent/sessions/p/c.jsonl", content: "not json" }, { do: "file", name: "home/.omp/agent/sessions/p/d.txt", content: "{}" },
    call("all", "listExternalSessions"), call("one", "listExternalSessions", { limit: 1 }), call("here", "listExternalSessions", { cwd: "$dir" }), call("elsewhere", "listExternalSessions", { cwd: "$dir/elsewhere" }),
    call("own", "validateExternalSession", "own-1"), call("ownAgain", "validateExternalSession", "own-1"), call("native", "validateExternalSession", "native-1"), call("byDirectory", "validateExternalSession", "own"), call("missing", "validateExternalSession", "zzz"),
    ...turn("resume", {}, "native-1"),
  ],
});
const header = (id: string, cwd = "$dir") => `{"type":"title","v":1,"title":" ${id} "}\n{"type":"session","version":3,"id":"${id}","cwd":"${cwd}"}\n`;
const adopt = (id: string, workspaceOverride = "$dir"): Step => call(id, "validateExternalSession", id, { workspaceOverride });
add({
  name: "a session that an idle conversation holds open", files: true,
  steps: [{ do: "file", name: "omp/sessions/s/held.jsonl", content: header("held-1") }, ...turn("a"), adopt("held-1"), ...turn("b", {}, "held-1"), ...turn("back")],
});
add({
  name: "a session that a busy conversation holds open", files: true, script: { prompt: [accepted, answers(assistant("Done"))], abort_and_restore_queue: { data: {}, after: [done({ status: "aborted" })] } },
  steps: [{ do: "file", name: "omp/sessions/s/held.jsonl", content: header("held-1") }, ...open("a"), adopt("held-1"), ...turn("b", {}, "held-1"), { do: "abort", as: "a" }, { do: "await", as: "a" }, ...turn("c", {}, "held-1")],
});
add({
  name: "a session of another folder", files: true,
  steps: [
    { do: "file", name: "home/.omp/agent/sessions/p/a.jsonl", content: header("far-1", "$dir/far") }, { do: "file", name: "far/note.txt", content: "x" },
    call("listed", "listExternalSessions", { limit: 20 }), adopt("far-1"), adopt("far-1", "$dir/near"),
    { do: "send", as: "b", session: "far-1", input: { text: "Synthetic request", workspaceOverride: "$dir/far" } }, { do: "await", as: "b" },
  ],
});
add({ name: "speed without a session", steps: [call("none", "getSpeedState", null, {}), call("set", "setSpeedState", null, { conversationKey: "k", tier: "flex" }), call("get", "getSpeedState", null, { conversationKey: "k" }), ...turn("a", { conversationKey: "k" }), call("live", "getSpeedState", "s", { conversationKey: "k" }), call("follow", "setSpeedState", "s", { conversationKey: "k", tier: "" }), call("odd", "setSpeedState", null, { tier: "priority" })] });
add({ name: "quota", steps: [call("quota", "getAccountQuota", {})] });

export default scenarios;
