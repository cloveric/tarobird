// Scenarios of core-turn.ts. `$ROOT` is the state directory.
export type Step = { event: Record<string, unknown> } | { stream: string } | { write: [string, string] } | { delivered: [string, string] } | { stop: true };
export type Turn = {
  steps?: Step[]; text?: string; usage?: Record<string, number>;
  error?: { message: string; kind?: "cancelled" | "unconfirmed" | "incomplete" | "not_admitted" | "withdrawn"; usage?: Record<string, number> };
};
export type Scenario = {
  name: string;
  config?: Record<string, unknown>;
  files?: Record<string, string>;
  spent?: number;
  denied?: { text?: string };
  groupWorkspaces?: string[];
  /** Kinds of messages that the channel refuses, or the numbers of its sends. */
  refuse?: string[];
  refuseSends?: number[];
  /** Updates of cards fail from this one on; with 1 it does not depend on the time. */
  failUpdates?: number;
  downloadFails?: string;
  transcript?: string;
  message: { text: string; group?: boolean; thread?: string; resources?: [string, string, string?, boolean?][]; extra?: Record<string, unknown> };
  /** The engine's calls; the last one repeats. */
  turns: Turn[];
};

const zh = { engine: "codex" }, en = { engine: "codex", locale: "en" };
const confined = { "bot.env": "TAROBOT_ALLOW_ANY_FILE_PATH=0\n" };
const report = { "workspace/report.md": "# Report\n" };
const usage = { inputTokens: 11, outputTokens: 7, cachedTokens: 3, costUsd: 0.0012 };
const event = (event: Record<string, unknown>): Step => ({ event });
const read = event({ type: "tool_use", toolName: "Read", toolInput: { file_path: "README.md" }, toolUseId: "t1" });
const readDone = event({ type: "tool_result", toolName: "Read", toolUseId: "t1", output: "ok" });
const wrote = event({ type: "tool_use", toolName: "Write", toolInput: { file_path: "/x/out.md" }, toolUseId: "t2" });
const retry = event({ type: "engine_retry", status: "retrying", attempt: 1, reason: "connection", delayMs: 0 });
const notice = (more: Record<string, unknown>) => event({ type: "task_notification", status: "completed", text: "The build is done.", ...more });

export const scenarios: Scenario[] = [
  { name: "an answer", message: { text: "hello" }, turns: [{ text: "the answer", usage }] },
  { name: "an answer in English with tools", config: en, message: { text: "hello" }, turns: [{ steps: [event({ type: "thinking", text: "Let me look" }), read, readDone, { stream: "the " }, { stream: "answer" }], text: "the answer", usage }] },
  { name: "a streamed answer with an empty result", message: { text: "hello" }, turns: [{ steps: [{ stream: "streamed answer" }], text: "" }] },
  { name: "no answer at all", message: { text: "hello" }, turns: [{ text: "" }] },
  { name: "nothing twice in English", config: en, message: { text: "make a file" }, turns: [{ text: "" }, { text: " \n" }] },
  { name: "a group", message: { text: "hello", group: true }, turns: [{ text: "for the group" }] },
  { name: "a topic of a group", message: { text: "hello", group: true, thread: "omt_1" }, turns: [{ text: "in the topic" }] },
  { name: "a private topic", message: { text: "hello", thread: "omt_1" }, turns: [{ text: "in the topic" }] },
  { name: "no access", denied: {}, message: { text: "hello" }, turns: [{}] },
  { name: "no access in English", config: en, denied: {}, message: { text: "hello" }, turns: [{}] },
  { name: "no access for a group", denied: {}, message: { text: "hello", group: true }, turns: [{}] },
  { name: "no access with a reason", denied: { text: "Ask the owner" }, message: { text: "hello", group: true, thread: "omt_1" }, turns: [{}] },
  { name: "no budget", config: { ...en, budgetUsd: 1 }, spent: 1.5, message: { text: "hello" }, turns: [{}] },
  { name: "the budget ends with the turn", config: { ...zh, budgetUsd: 1 }, spent: 0.9, message: { text: "hello" }, turns: [{ text: "the answer", usage: { ...usage, costUsd: 0.2 } }] },
  { name: "the budget ends before a repair", config: { ...zh, budgetUsd: 1 }, spent: 0.9, files: confined, message: { text: "发我报告" }, turns: [{ text: "[send-file:/etc/none.txt]", usage: { ...usage, costUsd: 0.2 } }] },
  { name: "no run card", refuse: ["card"], message: { text: "hello" }, turns: [{ text: "the answer" }] },
  { name: "no run card for a file", refuse: ["card"], files: report, message: { text: "发我报告" }, turns: [{ text: "Here.\n[send-file:$ROOT/workspace/report.md]" }] },
  { name: "a card that takes no updates", failUpdates: 1, message: { text: "hello" }, turns: [{ text: "the answer" }] },
  { name: "nothing can be sent", refuse: ["card", "text", "markdown", "media"], message: { text: "hello" }, turns: [{ text: "the answer" }] },
  { name: "no card and no text for a failure", refuse: ["card", "text", "markdown"], message: { text: "hello" }, turns: [{ error: { message: "exploded" } }] },
  { name: "a file", files: report, message: { text: "发我报告" }, turns: [{ text: "报告在这里。\n[send-file:$ROOT/workspace/report.md]" }] },
  { name: "an image and a file", files: { ...report, "workspace/a.png": "png" }, message: { text: "发我图和报告" }, turns: [{ text: "看图\n[send-image:$ROOT/workspace/a.png]\n[send-file:$ROOT/workspace/report.md]" }] },
  { name: "a relative path", files: report, message: { text: "发我报告" }, turns: [{ text: "[send-file:report.md]" }] },
  { name: "a file block", message: { text: "写个笔记" }, turns: [{ text: "```file:note.md\n# Note\n\nText\n```" }] },
  { name: "a file block in an answer", message: { text: "写个笔记" }, turns: [{ text: "好的。\n```file:note.md\n# Note\n```\n完成。" }] },
  { name: "a refused upload", refuse: ["media"], files: report, message: { text: "发我报告" }, turns: [{ text: "报告在这里。\n[send-file:$ROOT/workspace/report.md]" }] },
  { name: "a refused upload in English without a card", config: en, refuse: ["media", "card"], files: report, message: { text: "send it" }, turns: [{ text: "Here it is.\n[send-file:$ROOT/workspace/report.md]" }] },
  { name: "a missing file that the repair finds", files: report, message: { text: "发我报告" }, turns: [{ text: "报告在这里。\n[send-file:$ROOT/workspace/none.md]", usage }, { text: "[send-file:$ROOT/workspace/report.md]", usage }] },
  { name: "a missing file that stays missing", message: { text: "发我报告" }, turns: [{ text: "报告在这里。\n[send-file:$ROOT/workspace/none.md]" }] },
  { name: "a missing file in English", config: en, message: { text: "send the report" }, turns: [{ text: "Here.\n[send-file:$ROOT/workspace/none.md]" }, { text: "I cannot find it." }] },
  { name: "a missing file next to a good one", files: report, message: { text: "发我两份" }, turns: [{ text: "两份\n[send-file:$ROOT/workspace/report.md]\n[send-file:$ROOT/workspace/none.md]" }, { text: "没有。" }] },
  { name: "a file outside", files: { ...confined, "outside/secret.txt": "secret" }, message: { text: "发我文件" }, turns: [{ text: "这里\n[send-file:$ROOT/outside/secret.txt]" }] },
  { name: "a file outside in English", config: en, files: { ...confined, "outside/secret.txt": "secret" }, message: { text: "send it" }, turns: [{ text: "Here\n[send-file:$ROOT/outside/secret.txt]" }, { text: "Not possible." }] },
  { name: "a file outside that the repair copies", files: { ...confined, "outside/a.txt": "a" }, message: { text: "发我文件" }, turns: [{ text: "这里\n[send-file:$ROOT/outside/a.txt]" }, { steps: [{ write: ["workspace/a.txt", "a"] }], text: "[send-file:$ROOT/workspace/a.txt]" }] },
  { name: "the repair fails", files: { ...confined, ...report, "outside/a.txt": "a" }, message: { text: "发我文件" }, turns: [{ text: "这里\n[send-file:$ROOT/outside/a.txt]\n[send-file:$ROOT/workspace/report.md]" }, { error: { message: "exploded" } }] },
  { name: "the repair is stopped", files: { ...confined, ...report, "outside/a.txt": "a" }, message: { text: "发我文件" }, turns: [{ text: "这里\n[send-file:$ROOT/outside/a.txt]\n[send-file:$ROOT/workspace/report.md]" }, { steps: [{ stop: true }], error: { message: "stopped", kind: "cancelled" } }] },
  { name: "the repair says nothing", files: { ...confined, "outside/a.txt": "a" }, message: { text: "发我文件" }, turns: [{ text: "这里\n[send-file:$ROOT/outside/a.txt]" }, { text: "" }] },
  { name: "a private file", files: { "workspace/.env": "KEY=1" }, message: { text: "发我配置" }, turns: [{ text: "[send-file:$ROOT/workspace/.env]" }] },
  { name: "a broken tool call", message: { text: "发我文件" }, turns: [{ text: "好\n[tool:{\"name\":\"send.file\",]" }] },
  { name: "a broken directive", message: { text: "发我文件" }, turns: [{ text: "好\n[send-file:]" }, { text: "没有文件。" }] },
  { name: "a claim without a delivery", message: { text: "发给我了吗，我没看到文件" }, turns: [{ text: "已经发过了，往上翻。" }, { text: "还没有生成。" }] },
  { name: "a claim that the repair settles", files: report, message: { text: "报告呢？我没收到" }, turns: [{ steps: [{ stream: "已经发给你了。" }], text: "已经发给你了。" }, { text: "重新发送：\n[send-file:$ROOT/workspace/report.md]" }] },
  { name: "a claim in English", config: en, message: { text: "I didn't receive the file" }, turns: [{ text: "I already sent it, scroll up." }, { text: "I already sent it." }] },
  { name: "a stale answer after a file request", message: { text: "生成一份新报告", resources: [["file", "f1", "data.csv"]] }, turns: [{ text: "好的。" }] },
  { name: "an attachment", message: { text: "看看", resources: [["file", "f1", "data.csv"]] }, turns: [{ text: "两列数据。" }] },
  { name: "an image without words", message: { text: "", resources: [["image", "i1"]] }, turns: [{ text: "一只猫。" }] },
  { name: "a failed download", downloadFails: "resource_download_failed", message: { text: "看看", resources: [["file", "f1", "data.csv"]] }, turns: [{ text: "没有。" }] },
  { name: "a failed download in English", config: en, downloadFails: "ENOENT: /private/x", message: { text: "look", resources: [["image", "i1"]] }, turns: [{ text: "none" }] },
  { name: "a recording", transcript: "买牛奶", message: { text: "", resources: [["audio", "a1", "voice.webm", true]] }, turns: [{ text: "记下了。" }] },
  { name: "a silent recording", transcript: "", message: { text: "", resources: [["audio", "a1", "voice.webm", true]] }, turns: [{ text: "听不清。" }] },
  { name: "an uploaded song", transcript: "la la", message: { text: "放到素材里", resources: [["file", "a1", "song.mp3"]] }, turns: [{ text: "好的。" }] },
  { name: "an engine error", message: { text: "hello" }, turns: [{ error: { message: "engine exploded at /Users/tester/x", usage } }] },
  { name: "an engine error in English after text", config: en, message: { text: "hello" }, turns: [{ steps: [{ stream: "half an ans" }], error: { message: "stream closed" } }] },
  { name: "an incomplete answer", message: { text: "hello" }, turns: [{ steps: [{ stream: "half an ans" }], error: { message: "Pi exited before the turn finished", kind: "incomplete", usage } }] },
  { name: "an incomplete answer with a file", files: report, message: { text: "发我报告" }, turns: [{ steps: [{ stream: "报告\n[send-file:$ROOT/workspace/report.md]\n" }], error: { message: "Pi exited before the turn finished", kind: "incomplete" } }] },
  { name: "an idle engine", message: { text: "hello" }, turns: [{ error: { message: "Codex app-server turn became inactive after 15 minutes" } }] },
  { name: "an idle engine in English without a card", config: en, refuse: ["card"], message: { text: "hello" }, turns: [{ steps: [{ stream: "so far" }], error: { message: "Codex app-server turn became inactive after 15 minutes" } }] },
  { name: "a runtime limit", message: { text: "hello" }, turns: [{ steps: [read, { stream: "so far" }], error: { message: "Codex turn timed out after 30 minutes" } }] },
  { name: "stopped compact command", config: { engine: "claude" }, message: { text: "/compact" }, turns: [{ steps: [{ stop: true }], error: { message: "stopped" } }] },
  { name: "cancelled native review", config: { engine: "claude" }, message: { text: "/ultrareview check" }, turns: [{ error: { message: "cancelled", kind: "cancelled" } }] },
  { name: "unconfirmed context stop", config: { engine: "claude" }, message: { text: "/context" }, turns: [{ steps: [{ stop: true }], error: { message: "stopped", kind: "unconfirmed" } }] },
  { name: "a stop", message: { text: "hello" }, turns: [{ steps: [{ stream: "so far" }, { stop: true }], error: { message: "stopped", kind: "cancelled" } }] },
  { name: "a stop without a card", refuse: ["card"], message: { text: "hello" }, turns: [{ steps: [{ stop: true }], error: { message: "stopped", kind: "cancelled" } }] },
  { name: "a stop that the engine did not notice", message: { text: "hello" }, turns: [{ steps: [{ stop: true }], text: "the answer" }] },
  { name: "a stopped goal", config: { engine: "claude", locale: "en" }, message: { text: "work", extra: { goalObjective: "all tests pass" } }, turns: [{ steps: [{ stop: true }], error: { message: "stopped", kind: "cancelled" } }] },
  { name: "a stopped swarm", config: { engine: "antigravity", antigravityRuntime: "acp" }, message: { text: "/swarm research" }, turns: [{ steps: [{ stream: "Two of three." }, { stop: true }], error: { message: "stopped", kind: "cancelled" } }] },
  { name: "a stop that may have failed", message: { text: "hello" }, turns: [{ steps: [{ stop: true }], error: { message: "unconfirmed", kind: "unconfirmed" } }] },
  { name: "a file that the App already got", files: report, message: { text: "发我报告" }, turns: [{ steps: [{ delivered: ["$ROOT/workspace/report.md", "m9"] }], text: "报告在这里。\n[send-file:$ROOT/workspace/report.md]" }] },
  { name: "a file that the App got before the error", files: report, message: { text: "发我报告" }, turns: [{ steps: [{ delivered: ["$ROOT/workspace/report.md", "m9"] }], error: { message: "exploded" } }] },
  { name: "background work", message: { text: "build" }, turns: [{ steps: [notice({ taskId: "b1" })], text: "started" }] },
  { name: "background work in English", config: en, message: { text: "build", group: true, thread: "omt_1" }, turns: [{ steps: [notice({ taskId: "b1", status: "failed" }), notice({ taskId: "b2", status: "stopped", origin: "unattributed" })], text: "started" }] },
  { name: "background work with a file", files: report, message: { text: "build" }, turns: [{ steps: [notice({ taskId: "b1", text: "Done\n[send-file:$ROOT/workspace/report.md]" })], text: "started" }] },
  { name: "background work that belongs to the answer", message: { text: "build" }, turns: [{ steps: [notice({ taskId: "b1", settlesCurrentTurn: true })], text: "built" }] },
  { name: "background work that nobody should see", message: { text: "build" }, turns: [{ steps: [notice({ taskId: "b1", suppressUserDelivery: true })], text: "started" }] },
  { name: "background work of the engine's own", config: { engine: "claude" }, message: { text: "build" }, turns: [{ steps: [notice({ taskId: "b1", origin: "bound", scopeId: "agent-1", contentKind: "command_output" })], text: "started" }] },
  { name: "a retry of the engine", message: { text: "hello" }, turns: [{ steps: [{ stream: "first try" }, retry, { stream: "second try" }], text: "second try" }] },
  { name: "a changed file, and no word about it", message: { text: "修一下" }, turns: [{ steps: [wrote], text: "" }] },
  { name: "a plan", message: { text: "plan" }, turns: [{ steps: [event({ type: "plan_update", todos: [{ content: "one", status: "completed" }, { content: "two", status: "in_progress" }] }), { stream: "ok" }], text: "ok" }] },
  { name: "a scheduled group turn", message: { text: "Good morning", group: true, extra: { groupSchedule: { id: "job", title: "Morning" } } }, turns: [{ text: "Good morning." }] },
  { name: "a member of a discussion", config: { engine: "claude" }, message: { text: "Your turn", group: true, extra: { groupDiscussion: { id: "d", runId: "r", phase: "speak" } } }, turns: [{ text: "My opinion." }] },
  { name: "work for another Bot", message: { text: "Review this", extra: { botSource: { hostId: "h", hostName: "Example", botId: "b", botName: "Reviewer", requestId: "r", hops: 1 } } }, turns: [{ text: "Fine." }] },
  { name: "a quoted message", message: { text: "why?", extra: { replyContext: { messageId: "om_0", text: "Because." } } }, turns: [{ text: "So." }] },
  { name: "the folders of a group", files: { ...confined, "web/a.md": "a" }, groupWorkspaces: ["$ROOT/web"], message: { text: "send a", group: true, extra: { workspaceOverride: "$ROOT/web" } }, turns: [{ text: "Here\n[send-file:$ROOT/web/a.md]" }] },
  { name: "a long answer", message: { text: "write" }, turns: [{ text: Array.from({ length: 700 }, (_, line) => `Line ${line} of a long answer.`).join("\n") }] },
  { name: "a very long answer without a card", refuse: ["card"], message: { text: "write" }, turns: [{ text: Array.from({ length: 700 }, (_, line) => `第 ${line} 行，内容不多。`).join("\n") }] },
  { name: "tables and code", config: en, message: { text: "table" }, turns: [{ text: "| a | b |\n|---|---|\n| 1 | 2 |\n\n```js\nlet x = 1;\n```\n\n<at id=all></at> **bold**" }] },
  { name: "a choice for the user", message: { text: "plan mode" }, turns: [{ text: "[tool:{\"name\":\"lark.choice\",\"payload\":{\"title\":\"下一步\",\"options\":[{\"label\":\"A\",\"value\":\"a\"},{\"label\":\"B\",\"value\":\"b\"}]}}]" }] },
  { name: "a reminder", message: { text: "提醒我" }, turns: [{ text: "好的。\n[tool:{\"name\":\"cron.add\",\"payload\":{\"in\":\"10m\",\"prompt\":\"站起来\"}}]" }] },
  { name: "a turn without a time limit", config: { ...en, disableRuntimeTimeout: true, workspacePath: "$ROOT/workspace" }, message: { text: "hello" }, turns: [{ text: "ok" }] },
  { name: "another model for this turn", config: { engine: "claude" }, message: { text: "hello", extra: { engineOverride: { model: "sonnet", effort: "low" } } }, turns: [{ text: "ok" }] },
];

/** Turns put together from parts, the same ones on every run. */
export function random(count: number): Scenario[] {
  let state = 20261225;
  const below = (limit: number) => {
    state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
    return ((state ^ (state >>> 13)) >>> 0) % limit;
  };
  const pick = <T>(list: readonly T[]): T => list[below(list.length)]!;
  const files = { ...report, "workspace/a.png": "png", "workspace/out/b [x].txt": "b", "workspace/.env": "KEY=1", "outside/c.txt": "c" };
  const requests = ["hello", "把报告发给我", "我没收到文件", "send me the report", "where is the file? I can't see it", "生成一张图片发我", "/continue", "重新发一次", "fix the bug", "继续"];
  const directives = [
    "[send-file:$ROOT/workspace/report.md]", "[send-image:$ROOT/workspace/a.png]", "[send-file:$ROOT/workspace/out/b [x].txt]", "[send-file:$ROOT/workspace/.env]", "[send-file:$ROOT/outside/c.txt]",
    "[send-file:$ROOT/workspace/none.md]", "[send-file:report.md]", "[send-file:out/b%20[x].txt]", "```file:made.md\n# Made\n```", "[tool:{\"name\":\"send.file\",\"payload\":{\"path\":\"$ROOT/workspace/report.md\"}}]",
    "[tool:{\"name\":\"send.batch\",\"payload\":{\"message\":\"两份\",\"files\":[\"$ROOT/workspace/report.md\",\"$ROOT/workspace/none.md\"]}}]", "[tool:{\"name\":\"send.image\",\"payload\":{\"path\":\"$ROOT/workspace/a.png\",\"caption\":\"图\"}}]",
    "```tool-call\n{\"name\":\"send.batch\",\"payload\":{\"images\":[{\"path\":\"$ROOT/workspace/a.png\",\"caption\":\"一\"}],\"files\":[\"$ROOT/outside/c.txt\"]}}\n```", "[tool:{broken]", "[tool:{\"name\":\"unknown.tool\",\"payload\":{}}]",
  ];
  const words = ["完成。", "报告如下。", "已经发给你了。", "I already sent the file above.", "The file is attached.", "Done.", "这个字段是后来加的。", "", "附件已发送，请查收。", "**Result**\n\n1. one\n2. two"];
  const answer = () => Array.from({ length: 1 + below(3) }, () => below(5) < 3 ? pick(words) : pick(directives)).filter(Boolean).join(pick(["\n", "\n\n", " "]));
  const events: Step[] = [read, readDone, wrote, { stream: "报告如下。" }, { stream: "Done." }, event({ type: "thinking", text: "hm" }), notice({ taskId: "r1" }), retry, { delivered: ["$ROOT/workspace/report.md", "m9"] }];
  const failures = [{ message: "exploded" }, { message: "stream closed", kind: "incomplete" as const }, { message: "Codex turn timed out after 30 minutes" }, { message: "Codex app-server turn became inactive after 15 minutes", usage }];
  const turn = (): Turn => {
    const text = answer(), steps = Array.from({ length: below(4) }, () => pick(events));
    if (below(3) === 0 && text) steps.push({ stream: text });
    if (below(7) === 0) return { steps, error: pick(failures) };
    return { steps, text: below(9) === 0 ? "" : text, ...(below(2) ? { usage } : {}) };
  };
  return Array.from({ length: count }, (_, index) => {
    const refuse = pick([[], [], [], [], ["card"], ["media"], ["card", "media"], ["text", "markdown"]]);
    return {
      name: `random ${index}`,
      config: { engine: pick(["codex", "claude", "pi", "kimi"]), ...(below(2) ? { locale: "en" } : {}) },
      files: { ...files, ...(below(3) ? confined : {}) },
      ...(refuse.length ? { refuse } : {}),
      ...(below(8) === 0 ? { failUpdates: 1 } : {}),
      ...(below(10) === 0 ? { refuseSends: [1 + below(4)] } : {}),
      message: { text: pick(requests), ...(below(4) ? {} : { group: true }), ...(below(6) ? {} : { thread: "omt_1" }), ...(below(8) ? {} : { resources: [["file", "f1", "data.csv"]] as [string, string, string][] }) },
      turns: [turn(), turn()],
    };
  });
}
