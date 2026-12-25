// Shared by the cards*.ts generators: random input for the real card code.
import { createHash } from "node:crypto";

export type Next = () => number;
export function random(seed: number): Next {
  let state = seed >>> 0;
  return () => { state = (state + 0x6d2b79f5) >>> 0; let t = state; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
}
export const pick = <T>(next: Next, list: readonly T[]): T => list[Math.floor(next() * list.length)]!;
export const int = (next: Next, from: number, to: number): number => from + Math.floor(next() * (to - from + 1));

/** Rust text has no half characters: where JavaScript cuts one in two, the port drops the half. */
export const whole = (text: string): string => text.replace(/[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g, "");
export function clean(value: unknown): unknown {
  if (typeof value === "string") return whole(value);
  if (Array.isArray(value)) return value.map(clean);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).filter(([, item]) => item !== undefined).map(([key, item]) => [key, clean(item)]));
  return value;
}
/** The same with sorted keys, where the order of the original is not part of the contract. */
export function sorted(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(sorted);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).filter(([, item]) => item !== undefined).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)).map(([key, item]) => [key, sorted(item)]));
  return value;
}
const full = process.env.CARDS_FULL === "1";
/** Ten characters of the SHA-256 of the JSON text; the text itself with CARDS_FULL=1, to look for a difference. */
export const digest = (text: string): string => (full ? text : createHash("sha256").update(text).digest("hex").slice(0, 10));

const pieces: ((next: Next) => string)[] = [
  () => "Reading the configuration first.", () => "先看一下配置文件，然后修改。", () => "確認しました。次へ進みます。", () => " ", () => "\n", () => "\n\n", () => "The build is green 🎉", () => "👨‍👩‍👧 ok", () => "ok", () => "在跑了", () => "正在处理…", () => "running.",
  () => "**“重点”** 和 **‘次要’** 以及 **\"plain\"**", () => "`**“code”**` and ``a ` b`` **“x”**", () => "# 标题一\n\n正文", () => "> ## Quoted **bold** title ##\n> text", () => "=====", () => "```ts\nconst a = \"**“x”**\";\n```\n", () => "~~~\n[send-file:/tmp/in-code.txt]\n~~~\n", () => "```\nopen fence",
  () => "$$E = mc^2$$ and $x \\to \\infty$ or $5 \\to $10", () => "\\(\\mathbf{15.4 \\text{万元/吨}}\\) \\[\\frac{a}{b} \\leq \\sqrt{2}\\]", () => "| a | b |\n|---|---|\n| 1 | 2 |\n",
  () => "[send-file:/tmp/report.pdf]", () => "[send-image:/tmp/图 1.png]", () => "[send-file:", () => "[tool:{\"name\":\"send.file\",\"payload\":{\"path\":\"/tmp/a.txt\"}}]", () => "```tool-call\n{\"name\":\"send.image\",\"payload\":{\"path\":\"/tmp/a.png\"}}\n```\n", () => "[tool:{\"name\":\"cron.add\"", () => "[cron-add:{\"in\":\"10m\",\"prompt\":\"look\"}]", () => "[send.file=/tmp/x]",
  (next) => `\ue200cite\ue202turn0search${int(next, 0, 4)}\ue201`, () => "\ue200cite\ue202turn9", (next) => `\ue200cite\ue202turn0search${int(next, 0, 4)}\ue202turn0search${int(next, 0, 4)}\ue201`, () => ":codex-file-citation{path=\"/work/src/a.ts\" line_range_start=1 line_range_end=2}", () => ":codex-followup[Run tests]{prompt=\"x\"}", () => ":codex-fi",
  () => "\n<!-- GOAL_COMPLETE -->\n", () => "```file:notes.md\n# Notes\n```", (next) => "长文本。".repeat(int(next, 1, 60)), (next) => "word ".repeat(int(next, 1, 120)), (next) => "🙂".repeat(int(next, 1, 30)), () => "a/b\\c \"q\" \u0001 \u2028 <&>",
];
export function text(next: Next, most = 6): string {
  return Array.from({ length: int(next, 1, most) }, () => pick(next, pieces)(next)).join(next() < 0.5 ? "" : " ");
}

export type Style = { engine: string; ids: number; partials: number; think: number; scoped: number; tools: string[] };
export const styles: Style[] = [
  { engine: "codex", ids: 1, partials: 0.95, think: 0.2, scoped: 0.1, tools: ["Bash", "FileChange", "CodexAgent", "WebSearch", "mcp__files__read_file"] },
  { engine: "claude", ids: 1, partials: 0.8, think: 0.3, scoped: 0.2, tools: ["Bash", "Read", "Edit", "Write", "NotebookEdit", "Grep", "Glob", "WebFetch", "WebSearch", "Agent", "Task", "TodoWrite", "AskUserQuestion", "mcp__my_server__do__it", "mcp__plain"] },
  { engine: "antigravity", ids: 0.7, partials: 0.5, think: 0.2, scoped: 0.3, tools: ["run_command", "view_file", "list_dir", "TodoWrite", "write_to_file"] },
  { engine: "kimi", ids: 1, partials: 0.9, think: 0.3, scoped: 0, tools: ["Shell", "ReadFile", "SetTodoList", "StrReplaceFile"] },
  { engine: "deepseek", ids: 0.9, partials: 0.7, think: 0.4, scoped: 0.2, tools: ["Bash", "str_replace_editor", "browser.search", "todo_write"] },
  { engine: "pi", ids: 1, partials: 0.9, think: 0.2, scoped: 0, tools: ["bash", "read", "edit", "subagent"] },
  { engine: "omp", ids: 1, partials: 0.9, think: 0.2, scoped: 0.1, tools: ["bash", "read", "wait_agent", "request_user_input"] },
  { engine: "opencode", ids: 1, partials: 0.9, think: 0.2, scoped: 0.1, tools: ["bash", "webfetch", "todowrite", "Task"] },
  { engine: "custom-acp", ids: 0.4, partials: 0, think: 0.2, scoped: 0, tools: ["tool", "", "update_plan"] },
];

const todos = (next: Next) => Array.from({ length: int(next, 0, 6) }, (_, i) => pick(next, [
  { content: `Step ${i}`, status: "completed" }, { content: ` 步骤 ${i} `, status: "in_progress", activeForm: ` 正在做 ${i} ` }, { content: `Task ${i}`, status: "pending" }, { activeForm: "only active", status: "completed" }, { content: "" }, { content: "x".repeat(400), status: "done" }, null, "text",
]));
const planItems = (next: Next) => Array.from({ length: int(next, 0, 5) }, (_, i) => ({ content: pick(next, [`Step ${i}`, " 看 ", ""]), status: pick(next, ["pending", "in_progress", "completed"]) }));
function toolInput(next: Next, name: string): unknown {
  if (/todo|plan/i.test(name)) return pick(next, [{ todos: todos(next) }, { entries: todos(next) }, undefined, null, { plan: "x" }]);
  return pick<unknown>(next, [
    { command: "npm run build\n  --verbose" }, { command: `echo "${"很长".repeat(int(next, 1, 400))}"` }, { file_path: "/home/tester/work/a.ts" }, { file_path: "/srv/b.ts", old_string: "a", new_string: "b" }, { pattern: "foo.*bar".repeat(int(next, 1, 8)), path: "/home/tester/work/src/deep/er/and/deeper" }, { pattern: "x" },
    { url: "https://example.com/a?b=c" }, { query: "weather ".repeat(int(next, 1, 12)) }, { description: " Look  around ", subagent_type: "explore" }, { subagent_type: "explore" }, { action: "spawn", receiverThreadIds: ["a", "b"] }, { command: "view", path: "/x" }, { commandActions: [{ type: "read", path: "/a/b", name: "b", query: 3 }], command: "cat b" },
    { commandActions: [{ type: "other" }] }, { questions: [{ question: "Which?", options: ["a", "b"] }] }, { TargetFile: "/a", Description: "d" }, {}, [], null, "text", 5, undefined, { a: { b: [1, 2.5, 1e21, -0] }, c: "😀" },
  ]);
}

export type Session = { style: Style; calls: string[]; scopes: string[]; count: number };
export function foreground(next: Next, s: Session): Record<string, unknown> {
  const roll = next();
  if (roll < 0.34) return { type: "assistant_text", text: next() < 0.04 ? "" : text(next, 4), ...(next() < s.style.partials ? { delta: true } : pick(next, [{}, { delta: false }])) };
  if (roll < 0.34 + s.style.think * 0.6) return { type: "thinking", text: text(next, 3), ...pick(next, [{}, { delta: true }, { delta: false }]) };
  const id = (): Record<string, unknown> => { if (next() >= s.style.ids) return {}; const known = next() < 0.12 && s.calls.length ? pick(next, s.calls) : `call-${++s.count}`; s.calls.push(known); return { toolUseId: next() < 0.03 ? "" : known }; };
  const name = pick(next, s.style.tools), input = toolInput(next, name);
  if (roll < 0.62) return { type: "tool_use", toolName: name, ...(input === undefined ? {} : { toolInput: input }), ...id() };
  if (roll < 0.66) return { type: "permission_request", toolName: pick(next, [name, "AskUserQuestion", "Bash"]), ...(input === undefined ? {} : { toolInput: input }), ...(next() < 0.5 ? id() : {}) };
  if (roll < 0.74) return { type: "tool_progress", toolUseId: s.calls.length ? pick(next, s.calls) : "call-0", text: next() < 0.05 ? "" : `${text(next, 2)}\n`, ...pick(next, [{}, { delta: true }, { delta: false }]) };
  return {
    type: "tool_result", ...(next() < 0.85 && s.calls.length ? { toolUseId: s.calls[s.calls.length - int(next, 1, Math.min(4, s.calls.length))] } : {}), ...(next() < 0.4 ? { toolName: name } : {}), ...(next() < 0.8 ? { output: text(next, 5) } : {}), ...pick(next, [{}, { isError: true }, { isError: false }]),
    ...(next() < 0.3 ? { exitCode: int(next, 0, 130), durationMs: pick(next, [12, 1.5, 0, 90000]) } : {}), ...(next() < 0.1 ? { truncated: true } : {}),
    ...(next() < 0.12 ? { changes: Array.from({ length: int(next, 0, 22) }, (_, i) => ({ path: `/work/f${i}.ts`, diff: `+${"line\n".repeat(int(next, 0, next() < 0.2 ? 2000 : 5))}` })) } : {}),
    ...(next() < 0.2 ? { sources: Array.from({ length: int(next, 0, 4) }, (_, i) => ({ url: pick(next, [`https://example.com/${i}`, "http://a.example/[x]?q=1|2", "ftp://no", "https://user:pw@example.com/"]), ...pick(next, [{}, { title: `标题 ${i} [x]` }]), ...pick(next, [{}, { refId: `turn0search${i}` }, { refId: "bad id" }]) })) } : {}),
  };
}
export function event(next: Next, s: Session): Record<string, unknown> {
  const roll = next();
  if (roll < s.style.scoped) {
    const scope = next() < 0.4 || !s.scopes.length ? `scope-${s.scopes.length}` : pick(next, s.scopes);
    if (!s.scopes.includes(scope)) s.scopes.push(scope);
    const parent = s.scopes.indexOf(scope) > 1 ? { parentId: s.scopes[0] } : {};
    const inner = next() < 0.75 ? foreground(next, s) : pick<Record<string, unknown>>(next, [{ type: "scope_status", status: pick(next, ["running", "done", "error", "stopped", "unknown"]), ...(next() < 0.4 ? { text: text(next, 2) } : {}) }, { type: "result", text: pick(next, ["", "child result", text(next, 2)]) }]);
    return { type: "scoped", scope: { id: scope, kind: pick(next, ["subagent", "background"]), ...parent, ...pick(next, [{}, { label: "Explorer" }, { parentCallId: "call-1" }]) }, origin: pick(next, ["bound", "unattributed"]), event: inner };
  }
  if (roll < s.style.scoped + 0.16) return pick<() => Record<string, unknown>>(next, [
    () => ({ type: "engine_retry", status: pick(next, ["waiting", "waiting", "retrying", "resumed", "cancelled", "failed"]), attempt: int(next, 1, 3), reason: pick(next, ["capacity", "connection", "rate-limit"]), delayMs: 1500 }),
    () => ({ type: "subagent_activity", id: `a${int(next, 1, 4)}`, kind: pick(next, ["started", "interacted", "interrupted", "completed"]), agentId: "agent-1", label: "Worker 一", ...pick(next, [{}, { model: "m", effort: "high" }]) }),
    () => ({ type: pick(next, ["background_review_wait", "native_input_wait"]), status: pick(next, ["started", "started", "finished", "cancelled"]), ...pick(next, [{}, { engine: "kimi" }, { engine: "codex" }]) }),
    () => ({ type: "context_compaction", id: `c${int(next, 1, 3)}`, status: pick(next, ["started", "started", "completed", "failed", "unknown", "skipped"]), ...pick(next, [{}, { checkpoint: true }, { durationMs: 250 }]) }),
    () => ({ type: "plan_update", todos: planItems(next), ...pick(next, [{}, { continuation: true }]) }),
    () => ({ type: "background_task_started", taskId: `t${int(next, 1, 4)}`, ...pick(next, [{}, { description: "Long build" }, { origin: "unattributed" }]) }),
    () => ({ type: "background_task_finished", taskId: `t${int(next, 1, 4)}`, ...pick(next, [{}, { status: "completed", summary: "Built" }, { origin: "bound" }]) }),
    () => ({ type: "user_input_request", toolName: "request_user_input_async", toolInput: { questions: [{ id: "q", question: "Go?" }] } }),
    () => ({ type: "session", sessionId: "s-1" }),
    () => ({ type: "task_notification", text: "done", taskId: "t1" }),
  ])();
  return foreground(next, s);
}
