// The scenarios that card-actions.ts plays with the original. In values, `$1`
// is the id of the first request, `$ROOT` the state folder of the scenario.
type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type Obj = { [key: string]: Json };
type Tap = { value: Json; form?: Json; formKey?: string; text?: boolean; message?: string; chat?: string; operator?: string; receipt?: string };
export type Step =
  | { ask: Obj } | { tap: Tap } | { tapTwice: Tap } | { command: Obj } | { abort: string } | { timeout: true } | { endTurn: string }
  | { choice: { message?: string; card?: Json; handle?: boolean; preserveBody?: boolean; answers?: boolean } }
  | { hold: string; task?: string; card?: "managed" | "plain" } | { release: true | string } | { clearQueue: string }
  | { active: { name: string; card?: boolean; message?: string; goal?: boolean } } | { lock: true } | { activeRun: true } | { choices: true } | { stop: string } | { abortConversation: string } | { stopMessage: string }
  | { autonomous: Obj } | { progress: string; phase: string; toolName?: string };
export interface Scenario {
  name: string;
  config?: Obj;
  sessions?: Json[];
  spent?: number;
  access?: Json;
  abortDuringAccess?: string;
  canSteer?: boolean[];
  groupChat?: boolean;
  noBridge?: boolean;
  /** What `steerActiveTurn` does; without it the engine cannot be steered. */
  steer?: boolean | "rejected" | "throws";
  /** The turns get a run card that records its calls; `throws` names those that fail. */
  runCard?: { throws?: string[]; holdCreate?: boolean; shown?: boolean; partial?: boolean; resolve?: string };
  workflows?: Array<{ uploadId: string } & Obj>;
  showUsage?: boolean;
  /** Which sends and updates fail, counted from 1. */
  failSends?: number[];
  failUpdates?: number[];
  turns?: Array<{ events?: Json[]; text?: string; error?: string; usage?: Json }>;
  validated?: Json;
  external?: Json[];
  background?: Json;
  showState?: boolean;
  steps: Step[];
}

const KEY = "lark:oc_chat";
const zh = { engine: "claude", locale: "zh" }, en = { engine: "claude", locale: "en" };
const mode = { question: "Which mode?", header: "Mode", multiSelect: false, options: [{ label: "Fast" }, { label: "Careful", description: "Reads twice" }] };
const parts = { question: "Which parts?", header: "Parts", multiSelect: true, options: ["A", "B", "C"] };
const question = (questions: Json[], more: Obj = {}, engine = "claude"): Obj => ({ request: { engine, toolName: "AskUserQuestion", toolInput: { questions } }, ...more });
const approval = (more: Obj = {}, request: Obj = {}): Obj => ({ request: { engine: "claude", toolName: "Bash", toolInput: { command: "npm test" }, ...request }, ...more });
const submit = (form: Json, more: Partial<Tap> = {}, id = "$1"): Step => ({ tap: { value: { cctb_lark: "ask_user_question", action: "form_submit", requestId: id }, form, ...more } });
const decide = (decision: string, more: Partial<Tap> = {}, extra: Obj = {}): Step => ({ tap: { value: { cctb_lark: "approval", requestId: "$1", decision, ...extra }, ...more } });
const act = (value: Obj, more: Partial<Tap> = {}): Step => ({ tap: { value: { conversationKey: KEY, bridgeChatType: "private", ...value }, message: "om_card", ...more } });
const choose = (more: Partial<Tap> = {}, extra: Obj = {}): Step => act({ cctb_lark: "choice", label: "继续", value: "continue", ...extra }, more);
const asynchronous = (more: Obj = {}, extra: Obj = {}): Obj => question([mode], { async: { requestId: "native_question", ...more }, ...extra }, "codex");
const card = {
  schema: "2.0",
  body: { elements: [
    { tag: "markdown", content: "Revenue: 12" },
    { tag: "button", text: { tag: "plain_text", content: "Go" }, value: { cctb_lark: "choice", label: "Go" } },
    { tag: "column_set", columns: [{ tag: "column", elements: [
      { tag: "button", behaviors: [{ type: "callback", value: { cctb_lark: "choice" } }, { type: "open_url", default_url: "https://example.test" }] },
      { tag: "button", behaviors: [{ type: "callback", value: { cctb_lark: "choice" } }] },
      { tag: "button", behaviors: [{ type: "callback", value: { cctb_lark: "noop" } }], disabled: false },
    ] }] },
  ] },
};
const archive = act({ cctb_lark: "continue_archive", uploadId: "upload_1" }, { message: "om_archive" });
const events: Json[] = [
  { type: "thinking", text: "Looking" }, { type: "tool_use", toolName: "Read", toolInput: { file_path: "summary.txt" }, toolUseId: "t1" },
  { type: "tool_result", toolName: "Read", toolUseId: "t1", output: "Fixture" }, { type: "assistant_text", text: "Almost done" },
];
const asks: Json = { type: "user_input_request", toolName: "request_user_input_async", requestId: "native_1", toolInput: { questions: [{ question: "Hidden files?", header: "Hidden", options: [{ label: "No" }, { label: "Yes" }] }] } };
const background: Json[] = [
  { type: "task_notification", taskId: "bg_1", status: "completed", summary: "Checksum finished", text: "All 12 entries match." }, { type: "task_notification", taskId: "bg_2", status: "failed", summary: "Nothing found", text: "" },
  { type: "task_notification", taskId: "bg_3", status: "completed", text: "settled", settlesCurrentTurn: true }, { type: "task_notification", taskId: "bg_4", status: "completed", text: "quiet", suppressUserDelivery: true },
];
const denied = { kind: "deny", text: "Only the owner may do this." };

export const scenarios: Scenario[] = [
  // Questions
  { name: "one submit answers every question", steps: [{ ask: question([mode, parts]) }, submit({ q0: "1", q1: ["0", "2"], q1_other: "D" }, { receipt: "receipt_1" }), submit({ q0: "0", q1: "0" })] },
  { name: "labels of earlier forms still count", steps: [{ ask: question([mode, parts]) }, submit({ q0: "Fast", q1: ["A"] })] },
  { name: "a list as JSON text", steps: [{ ask: question([parts]) }, submit({ q0: '["0","2"]' })] },
  { name: "equal labels keep apart by position", steps: [{ ask: question([{ question: "Confirm?", header: "Confirm", options: ["Yes", "Yes", "No"] }]) }, submit({ q0: "1" })] },
  { name: "options the asker picked", steps: [{ ask: question([{ question: "Which mode?", options: [{ label: "Fast" }, { label: "Careful", selected: true }] }, { question: "Which parts?", multiSelect: true, options: [{ label: "A", selected: true }, "B", { label: "C", selected: true }] }]) }, submit({}), submit({ q0: "0", q1: ["1"] })] },
  { name: "a missing answer brings a new form with the picks made", steps: [
    { ask: question([{ ...mode, question: "用哪个画风？", header: "画风" }, { ...mode, header: "页数" }]) }, submit({ q0: "", q1: "1" }), submit({ q0: "0", q1: "1" }, { message: "m1" }), submit({ q0: "0", q1: "1" }, { message: "m2" }),
  ] },
  { name: "limits of a selection", steps: [
    { ask: question([{ ...parts, required: true, min_selections: 2, max_selections: 2 }], {}, "kimi") }, submit({ q0: ["1"] }), submit({ q0: ["0", "1", "2"] }), submit({ q0: ["1", "2"] }),
  ] },
  { name: "a required selection without a pick", config: en, steps: [{ ask: question([{ ...parts, required: true }], { locale: "en" }, "kimi") }, submit({ q0: [] }), { abort: "r1" }] },
  { name: "the answer in the raw event", steps: [{ ask: question([mode]) }, { tap: { value: { cctb_lark: "ask_user_question", requestId: "$1" }, form: '{"q0":"1"}', formKey: "formValue" } }] },
  { name: "the callback value as text", steps: [{ ask: question([mode]) }, submit({ q0_other: "  Neither " }, { text: true })] },
  { name: "free answers and forged ones of codex", steps: [
    { ask: question([{ question: "Choose", header: "Choice", options: ["Blue", "Green"], allowFreeText: false }, { question: "Name", header: "Name", options: [], allowFreeText: true }], {}, "codex") },
    submit({ q0: "0", q0_other: "forged", q1_other: "Acorn" }),
  ] },
  ...(["zh", "en", "ja"].map(locale => ({ name: `a secret question of codex can only be skipped (${locale})`, steps: [
    { ask: question([{ ...mode, question: "Paste the token", secret: true, allowFreeText: true }, mode], { locale }, "codex") }, submit({ q0: "0", q0_other: "typed anyway", q1: "1" }),
  ] })) satisfies Scenario[]),
  { name: "a worker asks inside a thread", config: en, steps: [{ ask: question([mode], { locale: "en", replyInThread: true, request: { engine: "deepseek", toolName: "AskUserQuestion", workerName: "Scout", toolInput: { questions: [mode] } } }) }, submit({ q0: "0" })] },
  { name: "pi gets positions", steps: [{ ask: question([{ question: "Pick", header: "Q", multiSelect: true, options: ["A", "A ", "B"] }], {}, "pi") }, submit({ q0: ["1", "2", "2"], q0_other: "x" })] },
  { name: "antigravity gets positions or nothing", steps: [{ ask: question([mode, parts], {}, "antigravity") }, submit({ q0: "careful", q1: ["7"] })] },
  { name: "no question at all", steps: [{ ask: { request: { engine: "claude", toolName: "AskUserQuestion", toolInput: "?" } } }, submit({})] },
  { name: "a question without its card", failSends: [1], steps: [{ ask: question([mode, parts]) }, submit({ q0: "0", q1: "1" })] },
  { name: "a question without its card or text", failSends: [1, 2, 3], steps: [{ ask: question([mode]) }] },
  { name: "the receipt cannot replace the form", failUpdates: [1], steps: [{ ask: question([mode]) }, submit({ q0: "1" })] },
  { name: "the new form cannot be a card of its own", failSends: [2, 3], steps: [{ ask: question([mode]) }, submit({}), submit({ q0: "1" })] },
  { name: "a question that ran out of time", steps: [{ ask: question([mode]) }, { timeout: true }, submit({ q0: "0" })] },
  { name: "a late submit in a group", config: en, groupChat: true, steps: [submit({ q0: "0" }, { message: "om_old" }, "gone")] },
  { name: "a late submit of somebody else", config: zh, access: denied, steps: [submit({ q0: "0" }, { message: "om_old" }, "gone")] },
  { name: "a question of a stopped turn", steps: [{ ask: question([mode], { locale: "en" }) }, { abort: "r1" }, submit({ q0: "0" })] },
  { name: "a stop during the access check of a submit", config: zh, abortDuringAccess: "r1", steps: [{ ask: question([mode]) }, submit({ q0: "0" })] },
  { name: "a submit from another card, chat or person", config: zh, steps: [
    { ask: question([mode], { requesterUserId: 1 }) }, submit({ q0: "0" }), { ask: question([mode]) }, submit({ q0: "0" }, { chat: "oc_other" }, "$2"), submit({ q0: "0" }, { message: "om_other" }, "$2"), { abort: "r1" }, { abort: "r2" },
  ] },
  { name: "a submit without access", config: zh, access: denied, steps: [{ ask: question([mode]) }, submit({ q0: "0" }), { abort: "r1" }] },
  { name: "an aborted turn asks nothing", steps: [{ active: { name: "turn" } }, { ask: question([mode]) }, { abort: "r1" }, { abort: "turn" }] },
  { name: "two submits at once", config: zh, steps: [{ ask: question([mode]) }, { tapTwice: { value: { cctb_lark: "ask_user_question", action: "form_submit", requestId: "$1" }, form: { q0: "0" } } }] },

  // Questions of Team work
  { name: "a workflow answers for itself", steps: [{ autonomous: { policy: "auto_resolve" } }, { ask: question([{ ...mode, options: ["Memory", "SQLite (Recommended)"] }]) }] },
  { name: "a workflow answers another engine", steps: [{ autonomous: { policy: "auto_resolve" } }, { ask: question([{ ...mode, options: ["Memory", "SQLite (Recommended)"] }], { locale: "en" }, "pi") }] },
  { name: "a workflow answers an asynchronous question", steps: [{ autonomous: { policy: "auto_resolve" } }, { ask: asynchronous({ live: true, answers: true }) }] },
  { name: "a workflow never confirms a side effect", steps: [
    { autonomous: { policy: "auto_resolve" } }, { ask: question([{ header: "发布确认", question: "确认发布到小红书吗？", options: ["确认发布（推荐）", "先不发"] }]) }, submit({}), { abort: "r1" },
  ] },
  { name: "a workflow leaves the question to the node above", steps: [{ autonomous: { policy: "upstream_resolve" } }, { ask: question([mode]) }, { abort: "r1" }] },

  // Asynchronous questions
  { name: "an answer steers the turn that asked", config: zh, steps: [{ ask: asynchronous({ live: true, answers: true }) }, submit({ q0: "1" }, { receipt: "receipt_1" })] },
  { name: "an answer that the turn refuses", config: zh, steps: [{ ask: asynchronous({ live: true, answers: false }) }, submit({ q0: "1" }), submit({ q0: "1" }, { message: "m1" }), { abort: "r1" }] },
  { name: "an answer that is rejected", config: en, steps: [{ ask: asynchronous({ live: true, answers: "rejected" }) }, submit({ q0: "1" }), { abort: "r1" }] },
  { name: "an answer that may have arrived", config: zh, steps: [{ ask: asynchronous({ live: true, answers: "throws" }) }, submit({ q0: "1" }), submit({ q0: "0" })] },
  { name: "a live turn without a way to steer", config: zh, steps: [{ ask: asynchronous({ live: true }) }, submit({ q0: "1" }), { abort: "r1" }] },
  { name: "a refusal while the turn ends becomes a follow-up", config: zh, steps: [{ ask: asynchronous({ live: true, answers: false, endsTurn: true }) }, submit({ q0: "1" })] },
  { name: "an answer after the turn becomes a follow-up", config: { ...en, disableRuntimeTimeout: true }, steps: [{ ask: asynchronous() }, submit({ q0: "1" })] },
  { name: "a follow-up that fails", config: zh, turns: [{ error: "fixture failure" }], steps: [{ ask: asynchronous() }, submit({ q0: "1" })] },
  { name: "a follow-up without budget", config: { ...zh, budgetUsd: 1 }, spent: 2, steps: [{ ask: asynchronous() }, submit({ q0: "1" })] },
  { name: "a queued answer is cancelled by its button", config: zh, steps: [
    { ask: asynchronous() }, { hold: KEY }, submit({ q0: "1" }), act({ cctb_lark: "stop", taskId: "answer:$1" }, { message: "m1" }), act({ cctb_lark: "stop", taskId: "answer:$1" }, { message: "m1" }), { release: true }, act({ cctb_lark: "stop", taskId: "answer:$1" }, { message: "m1" }),
  ] },
  { name: "a queued answer whose conversation changed", config: zh, canSteer: [true, true, false], steps: [{ ask: asynchronous() }, { hold: KEY }, submit({ q0: "1" }), { release: true }] },
  { name: "a queued answer that the queue drops", config: zh, steps: [{ ask: asynchronous() }, { hold: KEY }, submit({ q0: "1" }), { clearQueue: KEY }, { release: true }] },
  { name: "an answer to another session", config: zh, sessions: [{ telegramChatId: 7, conversationKey: KEY, codexSessionId: "new", status: "idle" }], steps: [{ ask: asynchronous({ sessionId: "old" }) }, submit({ q0: "1" })] },
  { name: "an answer to the same session", config: zh, sessions: [{ telegramChatId: 7, conversationKey: KEY, codexSessionId: "same", status: "idle" }], steps: [{ ask: asynchronous({ sessionId: "same" }) }, submit({ q0: "1" })] },
  { name: "an asynchronous answer without a bridge", steps: [{ ask: asynchronous() }, submit({ q0: "1" })] },
  { name: "an asynchronous answer without its card", config: zh, failSends: [1, 2], steps: [{ ask: asynchronous() }, submit({ q0: "1" })] },
  { name: "an asynchronous receipt that cannot be shown", config: zh, failUpdates: [1], steps: [{ ask: asynchronous() }, submit({ q0: "1" })] },
  { name: "two asynchronous submits at once", config: zh, steps: [{ ask: asynchronous() }, { tapTwice: { value: { cctb_lark: "ask_user_question", requestId: "$1" }, form: { q0: "0" } } }] },
  { name: "an asynchronous form with a missing answer", config: zh, steps: [{ ask: asynchronous() }, submit({}), submit({ q0: "0" })] },
  { name: "stopping a conversation closes its questions", config: zh, steps: [{ ask: asynchronous() }, { ask: question([mode]) }, { ask: asynchronous({}, { conversationKey: "lark:oc_other" }) }, { stop: KEY }, { abort: "r2" }, { abort: "r3" }] },

  // Approvals
  ...["allow_once", "allow_session", "deny"].flatMap((decision): Scenario[] => [
    { name: `approval ${decision}`, config: zh, steps: [{ ask: approval({ requesterUserId: 0x7fffffff }) }, decide(decision), { abort: "r1" }] },
    { name: `approval ${decision} in English`, config: en, steps: [{ ask: approval({ locale: "en", replyInThread: true, bridgeChatType: "group" }, { workerName: "Scout" }) }, decide(decision), decide(decision)] },
    { name: `approval ${decision} for a turn`, steps: [{ ask: approval({}, { approvalScopes: { once: "turn" } }) }, decide(decision), { abort: "r1" }] },
    { name: `approval ${decision} forever`, failUpdates: [1], steps: [{ ask: approval({}, { approvalScopes: { once: "once", session: "always" } }) }, decide(decision, {}, { replyInThread: true })] },
    { name: `approval ${decision} without its card`, failSends: [1], steps: [{ ask: approval({}, { workerName: "Scout" }) }, decide(decision)] },
  ]),
  { name: "an approval that ran out of time", steps: [{ ask: approval({ locale: "en" }) }, { timeout: true }, decide("allow_once")] },
  { name: "an approval of a stopped turn", steps: [{ ask: approval() }, { abort: "r1" }] },
  { name: "a stop during the access check of a decision", config: zh, abortDuringAccess: "r1", steps: [{ ask: approval() }, decide("allow_once")] },
  { name: "a decision without access", config: en, access: denied, steps: [{ ask: approval() }, decide("allow_once"), { abort: "r1" }] },
  { name: "a decision without access or reason", config: en, access: { kind: "reply" }, steps: [{ ask: approval({ bridgeChatType: "group", replyInThread: true }) }, decide("deny"), { abort: "r1" }] },
  { name: "a decision from another card, chat or person", config: zh, steps: [{ ask: approval({ requesterUserId: 1 }) }, decide("allow_once"), { abort: "r1" }] },
  { name: "a decision about nothing", config: zh, steps: [decide("allow_once", {}, { bridgeChatType: "group" }), decide("deny", { message: "om_old" })] },
  { name: "a decision nobody knows", steps: [{ ask: approval() }, decide("allow_always"), { abort: "r1" }] },

  // Approvals by text
  { name: "text approvals", steps: [{ ask: approval() }, { command: { text: "/approve" } }, { command: { text: "/approve" } }] },
  { name: "text approvals by id", steps: [{ ask: approval() }, { ask: approval({ replyInThread: true }) }, { command: { text: "/approve-session $2", threadId: "t", replyInThread: true } }, { command: { text: "/deny $1" } }, { command: { text: "/deny unknown" } }, { command: { text: "/approve-session" } }, { command: { text: "/approve-session please" } }] },
  { name: "text denials with a reason", steps: [{ ask: approval() }, { ask: approval({ locale: "en" }) }, { command: { text: "/deny $2 use the other\nfolder", locale: "en" } }, { command: { text: "/deny 不要删" } }, { command: { text: "/deny again" } }] },
  { name: "a text denial whose reason the engine cannot take", steps: [{ ask: approval({}, { engine: "codex" }) }, { command: { text: "/deny no" } }] },
  { name: "a text denial of a question with a reason", steps: [{ ask: question([mode]) }, { command: { text: "/deny ask me later" } }] },
  { name: "text approvals in English", steps: [{ ask: approval({ locale: "en" }) }, { command: { text: " /approve ALWAYS ", locale: "en" } }, { command: { text: "/deny", locale: "en" } }] },
  { name: "text approvals of others", steps: [
    { ask: approval({ requesterUserId: 5, conversationKey: "lark:oc_other", chatId: "oc_other" }) }, { ask: approval({ requesterUserId: 5 }) },
    { command: { text: "/approve $1", userId: 5 } }, { command: { text: "/approve $2", userId: 6 } }, { command: { text: "/approve", userId: 6 } }, { command: { text: "/approve", userId: 5 } }, { abort: "r1" },
  ] },
  { name: "text approvals of a question", steps: [{ ask: question([mode]) }, { command: { text: "/approve" } }, { command: { text: "/deny" } }] },
  { name: "text approvals for a turn", steps: [{ ask: approval({}, { approvalScopes: { once: "turn" } }) }, { command: { text: "/approve session" } }, { command: { text: "/approve" } }, { command: { text: "hello" } }] },
  { name: "text approvals after a missing card", failSends: [1, 2], failUpdates: [1], steps: [{ ask: approval({}, { toolInput: "plain text" }) }, { command: { text: "/approve" } }] },
  { name: "text approvals when nothing can be sent", failSends: [1, 2, 3], steps: [{ ask: approval() }] },

  // Choices
  { name: "a choice starts one turn", config: zh, steps: [{ choice: {} }, choose({ message: "m1" }), choose({ message: "m1" })] },
  { name: "a choice of an unknown card", config: en, steps: [choose({}, { bridgeChatType: "group", replyInThread: true, value: { path: "a", n: 1.5 } }), choose()] },
  { name: "a choice without label or value", config: { ...zh, workspacePath: "$ROOT/workspace" }, steps: [act({ cctb_lark: "choice" }, { message: "om_a" }), act({ cctb_lark: "choice", label: 7, value: null }, { message: "om_b" })] },
  { name: "a choice keeps its card", config: zh, steps: [{ choice: { card, preserveBody: true } }, choose({ message: "m1" }, { label: "Go" })] },
  { name: "a choice replaces its card", config: zh, failUpdates: [1], steps: [{ choice: { card } }, choose({ message: "m1" })] },
  { name: "a choice on a card without a body", config: zh, steps: [{ choice: { card: { schema: "2.0" }, preserveBody: true } }, choose({ message: "m1" })] },
  { name: "a choice that answers the running turn", config: zh, steps: [{ choice: { answers: true } }, choose({ message: "m1", receipt: "receipt_1" })] },
  { name: "a choice that the running turn refuses", config: zh, steps: [{ choice: { answers: false } }, choose({ message: "m1" })] },
  { name: "a choice waits its turn", config: zh, steps: [{ hold: KEY }, choose(), choose(), { release: true }] },
  { name: "a choice that the queue drops", config: en, steps: [{ hold: KEY }, choose(), { clearQueue: KEY }, { release: true }] },
  { name: "a choice whose turn fails", config: en, turns: [{ error: "fixture failure" }], steps: [choose()] },
  { name: "a choice without budget", config: { ...zh, budgetUsd: 1 }, spent: 2, steps: [choose()] },
  { name: "a choice replaces the running turn", config: zh, steps: [{ active: { name: "turn" } }, choose()] },
  { name: "a choice without access", config: zh, access: denied, steps: [choose(), choose({}, { replyInThread: true })] },
  { name: "a choice without a bridge", config: zh, noBridge: true, steps: [choose()] },
  { name: "a choice without a folder", steps: [choose()] },
  { name: "background work of a choice", config: zh, turns: [{ events: [
    { type: "task_notification", status: "completed", text: "卡片后台任务完成。" }, { type: "task_notification", text: "quiet", suppressUserDelivery: true }, { type: "assistant_text", text: "Thinking aloud" },
  ] }], steps: [choose()] },
  { name: "an unknown archive", config: zh, steps: [act({ cctb_lark: "continue_archive", uploadId: "upload_missing" }), act({ cctb_lark: "continue_archive", uploadId: "upload_missing" })] },
  { name: "an unknown archive in English", config: en, steps: [{ choice: {} }, { hold: KEY }, act({ cctb_lark: "continue_archive", uploadId: "upload_missing", replyInThread: true }, { message: "m1" }), { release: true }] },
  { name: "an archive that the queue drops", config: zh, steps: [{ hold: KEY }, act({ cctb_lark: "continue_archive", uploadId: "upload_missing" }), { clearQueue: KEY }, { release: true }] },

  // What the engine reports after an answer
  ...["zh", "en"].map((locale): Scenario => ({ name: `the progress of an answer in ${locale}`, steps: [
    { ask: { locale, request: { engine: "claude", toolName: "AskUserQuestion", toolInput: { questions: [mode] }, supportsAnswerProgress: true } } }, submit({ q0: "1" }),
    { progress: "r1", phase: "sent" }, { progress: "r1", phase: "sent" }, { progress: "r1", phase: "thinking" }, { progress: "r1", phase: "working", toolName: "Read" }, { progress: "r1", phase: "working", toolName: "Grep" },
    { progress: "r1", phase: "working", toolName: "Bash" }, { progress: "r1", phase: "replying" }, { progress: "r1", phase: "finished" }, { progress: "r1", phase: "thinking" },
  ] })),
  ...["interrupted", "unknown", "waiting_input"].map((phase): Scenario => ({ name: `an answer ends as ${phase}`, steps: [
    { ask: { request: { engine: "claude", toolName: "AskUserQuestion", toolInput: { questions: [mode] }, supportsAnswerProgress: true } } }, submit({ q0: "1" }), { progress: "r1", phase }, { progress: "r1", phase: "sent" },
  ] })),
  { name: "an engine without progress", steps: [{ ask: question([mode]) }, submit({ q0: "1" }), { progress: "r1", phase: "sent" }] },

  // Archives with a run card
  ...([
    ["finishes", {}, {}],
    ["finishes unseen", { shown: false }, {}],
    ["finishes with a file that is missing", {}, { text: "Ready.\n[send-file:missing.pdf]" }],
    ["fails", {}, { error: "fixture failure" }],
    ["fails with a part of the answer", { partial: true }, { error: "fixture failure" }],
    ["is idle for too long", {}, { error: "Turn inactive after 15 minutes" }],
    ["runs for too long", {}, { error: "Turn timed out after 30 minutes" }],
    ["cannot settle its card", { throws: ["settle"] }, {}],
    ["cannot finish its card", { throws: ["finish"] }, {}],
    ["cannot create its card", { throws: ["create"] }, {}],
    ["cannot fail its card", { throws: ["fail"] }, { error: "fixture failure" }],
  ] as Array<[string, NonNullable<Scenario["runCard"]>, NonNullable<Scenario["turns"]>[number]]>).flatMap(([name, runCard, turn]): Scenario[] => {
    const turns = [{ events, usage: { inputTokens: 120, outputTokens: 45, cachedTokens: 10, costUsd: 0.012 }, ...turn }];
    return [
      { name: `an archive ${name}`, config: en, workflows: [{ uploadId: "upload_1" }], showUsage: true, runCard, turns, steps: [archive, { activeRun: true }] },
      { name: `a choice ${name}`, config: { ...zh, elementStream: false }, showUsage: true, runCard, turns, steps: [choose(), { activeRun: true }] },
      { name: `an answer ${name}`, config: zh, showUsage: true, runCard, turns, steps: [{ ask: asynchronous() }, submit({ q0: "1" }), { activeRun: true }] },
    ];
  }),
  { name: "an archive without a run card", config: zh, workflows: [{ uploadId: "upload_1" }, { uploadId: "upload_2" }], turns: [{ events }, { error: "fixture failure" }], steps: [archive, { ...act({ cctb_lark: "continue_archive", uploadId: "upload_2" }, { message: "om_2" }) }, archive, { choices: true }] },
  { name: "an archive without budget", config: { ...en, budgetUsd: 1 }, spent: 2, workflows: [{ uploadId: "upload_1" }], runCard: {}, steps: [archive] },
  { name: "an archive that is no longer waiting", config: en, workflows: [{ uploadId: "upload_1", status: "completed" }], runCard: {}, steps: [archive] },
  { name: "an archive that is stopped", config: zh, workflows: [{ uploadId: "upload_1" }], runCard: {}, turns: [{ events: [...events, { hang: true }] }], steps: [archive, { activeRun: true }, { stop: KEY }, { activeRun: true }] },
  { name: "a choice that is stopped", config: zh, runCard: {}, turns: [{ events: [...events, { hang: true }] }], steps: [choose(), { activeRun: true }, act({ cctb_lark: "stop" }), { activeRun: true }] },
  { name: "an answer that is stopped", config: zh, runCard: {}, turns: [{ events: [{ hang: true }] }], steps: [{ ask: asynchronous() }, submit({ q0: "1" }), { stop: KEY }] },
  { name: "an answer that is stopped without a card", config: zh, turns: [{ events: [{ hang: true }] }], steps: [{ ask: asynchronous() }, submit({ q0: "1" }), { stop: KEY }] },
  { name: "a stop while the run card is created", config: zh, runCard: { holdCreate: true }, steps: [{ ask: asynchronous() }, submit({ q0: "1" }), { stop: KEY }, { release: true }] },
  { name: "a stop while the card of an archive is created", config: en, workflows: [{ uploadId: "upload_1" }], runCard: { holdCreate: true }, steps: [archive, { stop: KEY }, { release: true }] },
  { name: "another turn takes the place", config: zh, runCard: {}, turns: [{ events: [{ hold: "engine" }] }], steps: [choose(), { active: { name: "newer" } }, { release: "engine" }, { activeRun: true }] },
  { name: "a goal survives a choice", config: zh, runCard: {}, turns: [{ events: [{ hold: "engine" }] }], steps: [{ active: { name: "goal", goal: true } }, choose(), { activeRun: true }, { release: "engine" }, { activeRun: true }] },
  { name: "a stop reaches the choice beside a goal first", config: zh, runCard: {}, turns: [{ events: [{ hang: true }] }], steps: [{ active: { name: "goal", goal: true } }, choose(), { stop: KEY }, { activeRun: true }, { stop: KEY }] },
  { name: "a restart of the answer attempt", config: zh, workflows: [{ uploadId: "upload_1" }], runCard: { resolve: "Resolved" }, turns: [{ events: [
    { type: "engine_retry", status: "waiting", attempt: 1, delayMs: 1000, reason: "capacity" }, { type: "engine_retry", status: "retrying", attempt: 1, delayMs: 1000, reason: "capacity" },
  ] }], steps: [archive] },
  ...[choose(), archive].flatMap((start, at): Scenario[] => {
    const name = at ? "archive" : "choice", workflows = at ? [{ uploadId: "upload_1" }] : undefined;
    const base = { config: zh, runCard: {}, ...(workflows ? { workflows } : {}) };
    return [
      { ...base, name: `requests of a ${name} turn`, turns: [{ events: [{ approve: { engine: "claude", toolName: "Bash", toolInput: { command: "ls" } } }, { approve: { engine: "claude", toolName: "AskUserQuestion", toolInput: { questions: [mode] } } }] }],
        steps: [start, decide("allow_once"), submit({ q0: "0" }, { receipt: "receipt_2" }, "$2")] },
      { ...base, name: `a question of a ${name} turn that is stopped`, turns: [{ events: [{ approve: { engine: "claude", toolName: "AskUserQuestion", toolInput: { questions: [mode] } } }] }], steps: [start, { stop: KEY }] },
      { ...base, name: `a question of a ${name} turn whose card cannot continue`, runCard: { throws: ["split"] }, turns: [{ events: [{ approve: { engine: "claude", toolName: "AskUserQuestion", toolInput: { questions: [mode] } } }] }], steps: [start, submit({ q0: "0" })] },
      { ...base, name: `an asynchronous question of a ${name} turn`, steer: true, turns: [{ events: [asks, { hold: "engine" }] }], steps: [start, submit({ q0: "1" }, { receipt: "receipt_2" }), { release: "engine" }] },
      { ...base, name: `an asynchronous question of a ${name} turn without steering`, turns: [{ events: [asks, { hold: "engine" }] }, {}], steps: [start, submit({ q0: "1" }), { release: "engine" }, submit({ q0: "1" })] },
      { ...base, name: `an asynchronous question left by a ${name} turn`, steer: true, turns: [{ events: [asks] }, {}], steps: [start, submit({ q0: "1" })] },
      { ...base, name: `background work of a ${name} turn`, turns: [{ events: background }], steps: [start] },
    ];
  }),

  // Sessions while the conversation is busy
  ...["zh", "en"].map((locale): Scenario => ({ name: `resume while the conversation is busy in ${locale}`, config: { engine: "claude", locale }, showState: true, steps: [
    { lock: true }, act({ cctb_lark: "resume", engine: "claude", sessionId: "chosen", workspacePath: "$ROOT/workspace" }), { release: true }, act({ cctb_lark: "resume", engine: "claude", sessionId: "chosen", workspacePath: "$ROOT/workspace" }),
  ] })),
  ...["kimi", "deepseek", "pi", "omp", "opencode"].flatMap((engine, at): Scenario[] => [
    { name: `sessions of ${engine}`, config: { engine, locale: at % 2 ? "en" : "zh", ...(at > 1 ? { workspacePath: "$ROOT/workspace" } : {}) }, external: [
      { sessionId: "s1", cwd: "$ROOT/workspace", title: "First", updatedAt: "2026-12-24T10:00:00.000Z" }, { sessionId: "s2", cwd: "/tmp/synthetic", title: "" }, { sessionId: "s3", cwd: "/tmp/synthetic", updatedAt: "nonsense" },
    ], steps: [act({ cctb_lark: "resume_scan" }), act({ cctb_lark: "resume_scan", replyInThread: true, bridgeChatType: "group" })] },
    { name: `no sessions of ${engine}`, config: { engine, locale: "zh" }, steps: [act({ cctb_lark: "resume_scan" })] },
  ]),
  { name: "sessions whose card cannot be sent", config: { engine: "pi", locale: "en" }, failSends: [1], steps: [act({ cctb_lark: "resume_scan" })] },
  { name: "sessions without a bridge", config: { engine: "pi", locale: "en" }, noBridge: true, steps: [act({ cctb_lark: "resume_scan" })] },

  // Stops
  { name: "the stop button", config: zh, steps: [{ active: { name: "turn" } }, act({ cctb_lark: "stop" }), act({ cctb_lark: "stop", replyInThread: true })] },
  { name: "the stop button of a run card", config: zh, steps: [{ active: { name: "turn", card: true } }, act({ cctb_lark: "stop" })] },
  { name: "the stop button in English", config: en, steps: [act({ cctb_lark: "stop" })] },
  { name: "the stop button and background work", config: zh, background: { stopped: true, summary: "已停止 2 个后台任务。" }, steps: [{ ask: approval() }, act({ cctb_lark: "stop" })] },
  { name: "the stop button of others", config: zh, access: denied, steps: [{ active: { name: "turn" } }, act({ cctb_lark: "stop" })] },
  ...(["managed", "plain"] as const).map((kind): Scenario => ({ name: `the stop button of a ${kind} queue card`, config: zh, steps: [
    { active: { name: "turn" } }, { hold: KEY }, { hold: KEY, task: "om_2", card: kind }, { hold: KEY, task: "om_3" }, act({ cctb_lark: "stop", taskId: "om_2" }), act({ cctb_lark: "stop", taskId: "om_2" }), act({ cctb_lark: "stop", taskId: "om_9" }), { release: true },
  ] })),
  { name: "a queue card that cannot be updated", config: en, failUpdates: [1], steps: [{ hold: KEY }, { hold: KEY, task: "om_2", card: "managed" }, act({ cctb_lark: "stop", taskId: "om_2", replyInThread: true }), { release: true }] },
  { name: "stopping one message", steps: [{ active: { name: "turn", message: "om_7" } }, { hold: KEY }, { hold: KEY, task: "om_8" }, { stopMessage: "om_9" }, { stopMessage: "om_8" }, { stopMessage: "om_7" }, { stopMessage: "om_7" }, { release: true }] },
  { name: "a stop without a state folder", steps: [{ active: { name: "turn" } }, act({ cctb_lark: "stop" }), { stop: KEY }, { abortConversation: KEY }] },

  // Earlier sessions
  ...["claude", "antigravity", "kimi", "deepseek", "pi", "omp", "opencode"].flatMap((engine): Scenario[] => ["zh", "en"].map((locale) => ({
    name: `resume of ${engine} in ${locale}`, config: { engine, locale, resume: { sessionId: "older", dirName: "older", workspacePath: "$ROOT" } }, showState: true,
    sessions: [{ telegramChatId: 7, conversationKey: KEY, codexSessionId: "older", status: "idle" }], validated: { sessionId: "chosen", cwd: "$ROOT/workspace", title: locale === "en" ? "A title" : "" },
    steps: [
      act({ cctb_lark: "resume", engine, sessionId: "chosen", dirName: "-demo", displayName: "demo", workspacePath: "$ROOT/workspace" }),
      act({ cctb_lark: "resume", engine, sessionId: "another", workspacePath: "$ROOT/missing", replyInThread: true }), act({ cctb_lark: "resume", engine, sessionId: "third" }),
    ],
  }))),
  { name: "a session nobody can check", config: { engine: "pi", locale: "zh", workspacePath: "$ROOT/workspace" }, showState: true, steps: [act({ cctb_lark: "resume", engine: "pi", sessionId: "chosen" })] },
  { name: "a session without a folder", config: { engine: "kimi", locale: "en" }, validated: { sessionId: "chosen", cwd: "" }, steps: [act({ cctb_lark: "resume", engine: "kimi", sessionId: "chosen" })] },
  { name: "a session without a bridge", config: { engine: "omp", locale: "zh" }, noBridge: true, steps: [act({ cctb_lark: "resume", engine: "omp", sessionId: "chosen" })] },
  { name: "a session of another engine", config: zh, showState: true, steps: [act({ cctb_lark: "resume", engine: "kimi", sessionId: "chosen" })] },
  { name: "a session of others", config: zh, access: denied, showState: true, steps: [act({ cctb_lark: "resume", engine: "claude", sessionId: "chosen", workspacePath: "$ROOT" }), act({ cctb_lark: "resume_scan" })] },
  { name: "a session of an engine without such cards", config: { engine: "codex", locale: "zh" }, steps: [act({ cctb_lark: "resume", engine: "codex", sessionId: "chosen" }), act({ cctb_lark: "resume_scan" })] },

  // Everything else
  { name: "what no card action is", steps: [
    { tap: { value: null, message: "om_card" } }, { tap: { value: "plain", message: "om_card" } }, { tap: { value: ["stop"], message: "om_card" } }, { tap: { value: { hello: 1 }, message: "om_card" } }, { tap: { value: { cctb_lark: 5 }, message: "om_card" } },
    act({ cctb_lark: "noop" }), act({ cctb_lark: "removed_action" }), act({ cctb_lark: "removed_action", replyInThread: true }), act({ cctb_lark: "config", action: "gone" }), act({ cctb_lark: "resume" }), act({ cctb_lark: "ask_user_question" }), act({ cctb_lark: "continue_archive" }),
    { tap: { value: { cctb_lark: "stop" }, message: "om_card" } }, { tap: { value: { cctb_lark: "choice" }, message: "om_card" } }, { tap: { value: { cctb_lark: "board", conversationKey: KEY }, message: "om_card" } },
  ] },
  { name: "what no card action is, in English", config: en, steps: [act({ cctb_lark: "removed_action" }, { text: true })] },
];

export const textCommands = [
  "/approve", "/approve ", " /approve once", "/approve session", "/approve turn", "/approve always", "/approve Always please", "/approve id_1-a", "/approve id 1", "/approve\nsession", "/approve\n\nx", "/approved", "/APPROVE", "/approve-session", "/approve-session x", "/approve-session x y",
  "/deny", "/deny x", "/deny x y", "/deny\nx\n\ny", "/denyx", "/deny-x", "/approve-sessions", "/deny 0f8fad5b-d9cb-469f-a165-70867728950e", "/DENY 0F8FAD5B-D9CB-469F-A165-70867728950E not now", "/approval x once", "/approval x SESSION", "/approval x deny", "/approval x", "/approval x maybe", "approve", "", "　/approve　", "/approve 选项", "/approve\u2028session", "/deny ſ", "/approve \u212a",
];

// Forms of every shape, from a fixed seed.
export function randomForms(count = 420): Scenario[] {
  let seed = 20261225;
  const next = () => { seed = (seed + 0x6d2b79f5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
  const pick = <T>(from: readonly T[]): T => from[Math.floor(next() * from.length)]!;
  const maybe = <T extends object>(chance: number, make: () => T): T | {} => (next() < chance ? make() : {});
  const label = (): Json => pick<Json>(["A", "B", "A ", " a", "Yes", "yes", "", "  ", "红, 绿", "😀", "0", "1", "Straße", 7, null]);
  const option = (): Json => pick<() => Json>([label, () => ({ label: label() }), () => ({ label: label(), description: pick(["", "why", " x "]), preview: pick(["", "p"]) }), () => ({ value: label() }), () => null, () => ({})])();
  const bound = (): Json => pick<Json>([0, 1, 2, 3, 1.5, -1, "2", null, 2.0]);
  const make = (): Json => pick<() => Json>([
    ...Array<() => Json>(7).fill(() => ({
      question: pick(["Which?", "Which? ", "哪个？", "Mode", "How many"]),
      ...maybe(0.8, () => ({ header: pick<Json>(["Mode", "Which?", " H ", "", "画风", 3]) })),
      ...maybe(0.5, () => pick<Obj>([{ multiSelect: true }, { multi_select: true }, { multiSelect: "true" }, { multiSelect: false }])),
      ...maybe(0.95, () => ({ options: Array.from({ length: Math.floor(next() * 5) }, option) })),
      ...maybe(0.3, () => ({ required: pick<Json>([false, true, null]) })),
      ...maybe(0.5, () => ({ allowFreeText: pick<Json>([true, true, false, null]) })),
      ...maybe(0.3, () => ({ minSelections: bound(), max_selections: bound() })),
      ...maybe(0.2, () => ({ min_selections: bound(), maxSelections: bound() })),
      ...maybe(0.3, () => ({ input: pick<Json>([{ kind: "text", placeholder: "Type" }, { kind: "multiline", prefill: "old\ntext" }, { kind: "text", prefill: "", placeholder: "" }, { kind: "other" }, { kind: "text", prefill: 5 }]) })),
    })),
    () => null, () => ({ header: "No question" }), () => "text",
  ])();
  const answer = (): Json => pick<Json>(["0", "1", "2", " 1 ", "9", "A", "yes", "Yes", "", ["0"], ["0", "1"], ["1", "1", "0"], ["A", "0"], [0, "1"], '["0","1"]', "[broken", '["Yes"]', "00", null, 1, true, { value: "0" }, []]);
  const other = (): Json => pick<Json>(["", " ", "free ", "0", "多行\n文字", 5, null, "old\ntext"]);
  const form = (size: number): Json => Object.fromEntries(Array.from({ length: size }, (_, at) => [...(next() < 0.85 ? [[`q${at}`, answer()]] : []), ...(next() < 0.4 ? [[`q${at}_other`, other()]] : [])]).flat());
  return Array.from({ length: count }, (_, at): Scenario => {
    const questions = Array.from({ length: 1 + Math.floor(next() * 3) }, make);
    const locale = pick(["zh", "en"]);
    const engine = pick(["claude", "codex", "kimi", "deepseek", "pi", "omp", "antigravity", "opencode"]);
    const request: Obj = { engine, toolName: "AskUserQuestion", toolInput: { questions, ...maybe(0.2, () => ({ metadata: { kept: true } })) } as Json, ...maybe(0.2, () => ({ workerName: pick(["Scout", " mode ", ""]) })) };
    return { name: `form ${at}`, steps: [{ ask: { request, locale, ...maybe(0.2, () => ({ replyInThread: true })) } }, submit(form(questions.length)), submit(form(questions.length)), { abort: "r1" }] };
  });
}
