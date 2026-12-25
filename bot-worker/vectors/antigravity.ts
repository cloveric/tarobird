// Records what the pure parts of the Antigravity engine make of ordinary, odd
// and random input: versions, model lists, task lists, the swarm board and the
// background task files. Run with `npx tsx bot-worker/vectors/antigravity.ts`;
// replayed by crates/engine-antigravity/tests/vectors.rs.
import { mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

import { antigravityVersionSupportsAcp, antigravityVersionSupportsSwarm, applyAntigravityChildEnv } from "../../src/codex/antigravity-acp-support.js";
import { antigravityEffortChoices, parseAntigravityModels } from "../../src/codex/antigravity-models.js";
import * as swarm from "../../src/codex/antigravity-swarm.js";
import { extractAntigravityTaskPlan, parseAntigravityTaskMarkdownSummary, parseStructuredStepItems } from "../../src/codex/antigravity-task-plan.js";
import * as tasks from "../../src/codex/antigravity-tasks.js";

let seed = 20_261_225;
const random = (below: number) => { seed = (Math.imul(seed, 1_103_515_245) + 12_345) & 0x7fffffff; return (seed >>> 8) % below; };
const pick = <T>(list: readonly T[]) => list[random(list.length)]!;
const maybe = <T>(odds: number, value: () => T) => random(odds) === 0 ? undefined : value();
const times = <T>(count: number, make: (index: number) => T) => Array.from({ length: count }, (_, index) => make(index));
const clean = <T>(value: T): T => JSON.parse(JSON.stringify(value));
const base = Date.parse("2026-11-20T08:00:00.000Z");
const now = base + 3_600_000;
Date.now = () => now;

// --- versions, environment, models -------------------------------------------------
const versions = ["1.5.10", "1.5.9", "1.5.5", "1.5.4", "1.6.0", "2.0.0", "0.9.99", "v1.5.10", "agy version 1.5.12 (abc)", "1.5.10-beta.1", "1.5.10+build", "1.5", "", "x1.5.10", "1.5.10.300", "99999999999999999999.1.1", "\n1.5.30\n", "agy 1.4.99, node 22.1.0"]
  .map(text => ({ text, acp: antigravityVersionSupportsAcp(text), swarm: antigravityVersionSupportsSwarm(text) }));
const environments = [{}, { TELEGRAM_BOT_TOKEN: "x", A: "1" }, { AGY_CLI_HIDE_ACCOUNT_INFO: "0", AGY_CLI_DISABLE_AUTO_UPDATE: "" }]
  .flatMap(env => (["darwin", "win32"] as const).map(platform => ({ env, platform, result: applyAntigravityChildEnv(env, platform) })));
const lists = ["Fetching available models...\n\x1b[32mflash-high\tFlash High\x1b[0m\nflash-low\tFlash Low\npro-xhigh\tPro Xhigh\nflash-high\tDuplicate\nunknown\tOpaque model\ncredential: value\n",
  "a-low\tA\r\na-max\tA max\ta third column\r\na-ultra\t  \n a-high\tindented\nb/c.d_e-medium\tB\n", `long\t${"长".repeat(200)}\n${"x".repeat(129)}\ttoo long`, "", "no tabs at all", "-dash\tD\n9nine\tN  \n"]
  .map(text => { const models = parseAntigravityModels(text); return { text, models, choices: ["", "flash", "flash-high", "a", "b/c.d_e", "9nine", "missing"].map(model => ({ model, efforts: antigravityEffortChoices(models, model) })) }; });

// --- task lists --------------------------------------------------------------------
const markdownParts = ["- [ ] Read the code", "- [x] Write it", "* [X] Test", "+ [/] Ship", "1. [-] Number", "2) [~] Paren", "  - [ ] Nested <!-- id: 3 --> tail", "- [ ]   ", "- [y] no", "```", "~~~~", "```js", "# Title", "", "- [x] <!-- only -->", `- [ ] ${"长".repeat(400)}`, "\t- [x] tab\r", "- [ ]no space", "-  [ ]  two  "];
const markdown = [...times(40, () => times(random(12), () => pick(markdownParts)).join(pick(["\n", "\r\n"]))), times(70, index => `- [${index % 3 ? "x" : " "}] item ${index}`).join("\n")];
const statuses = ["completed", "Done", " finished ", "success", "skipped", "cancelled", "in progress", "in-progress", "IN_PROGRESS", "running", "active", "failed", "error", "pending", "todo", "", 3, null, undefined];
const step = () => clean({ content: maybe(3, () => pick(["Look", " Build ", "[skipped] old", "[FAILED] twice", "", 7])), title: maybe(2, () => pick(["Title", " "])), text: maybe(2, () => "Text"), status: pick(statuses) });
const structured = [undefined, null, {}, [], [null, 3, "x"], ...times(60, () => times(random(8), step)), times(60, index => ({ title: `t${index}`, status: index % 2 ? "done" : "pending" }))];
const session = "0f3a-Session";
const oldMarkdown = "- [ ] one\n- [ ] two\n- [ ] one\n";
const rawInputs = () => pick<unknown>([undefined, {}, { steps: [{ title: "a", status: "done" }] }, { steps: [] }, { steps: [{ title: "a" }] }, { Path: `/h/.gemini/antigravity/brain/abc/task.md`, Content: "- [x] full" }, { path: `C:\\x\\${session}\\task.md`, Content: "\n- [ ] more", Append: true },
  { Path: "/w/task.md", Content: "- [x] full", ArtifactMetadata: {} }, { Path: "/w/task.md", Content: "- [x] full" }, { Path: `/b/${session}/task.md`, Target: "- [ ] one", Replacement: "- [x] $& one" }, { Path: `/b/${session}/task.md`, Target: "missing", Replacement: "x" },
  { Path: `/b/${session}/task.md`, Edits: [{ Target: "- [ ] one", Replacement: "- [x] 1" }, { target: "- [ ] two", replacement: "- [/] 2" }] }, { Path: `/b/${session}/task.md`, Edits: [{ Target: "one\n- [ ] two", Replacement: "x" }, { Target: "two", Replacement: "y" }] },
  { Path: `/b/${session}/task.md`, Edits: [{ Target: "one", Replacement: "x" }, { Target: "gone", Replacement: "y" }] }, { Path: `/b/${session}/task.md`, Edits: [{ Target: "one" }] }, [1], "text"]);
const plans = times(500, () => {
  const update = clean({
    kind: maybe(2, () => pick(["edit", "Edit ", "other", "think", "execute", "", " "])), name: maybe(3, () => pick(["write_file", "edit_file", "update_steps", "Update Steps", "read_file", ""])), title: maybe(3, () => pick(["Update steps", "task.md", `/x/${session}/task.md`, "Edit task.md", "Other"])),
    status: maybe(2, () => pick(["completed", "in_progress", "failed", " Completed "])), rawInput: rawInputs(), args: maybe(4, rawInputs),
    content: maybe(2, () => pick<unknown>([[{ type: "diff", path: `/a/${session}/task.md`, newText: "- [x] from diff\n- [ ] rest" }], [{ type: "content", path: "/other.md" }], "x", [null]])), locations: maybe(2, () => pick<unknown>([[{ path: `/a/${session}/task.md` }], [{ path: "/no.md" }], [3]])),
  });
  const options = maybe(2, () => clean({ toolKind: maybe(2, () => pick(["edit", "other"])), toolName: maybe(2, () => pick(["edit_file", "update_steps"])), toolTitle: maybe(2, () => pick(["Update steps", `/a/${session}/task.md`])), toolStatus: maybe(2, () => pick(["completed", "in_progress", "failed"])), toolRawInput: rawInputs(), toolDiffNewText: maybe(2, () => "- [x] earlier diff"), alreadyTaskArtifact: maybe(2, () => true) }));
  const previous = maybe(2, () => oldMarkdown);
  return { update, previous, options, result: extractAntigravityTaskPlan(update, session, previous, options) ?? null };
});

// --- swarm -------------------------------------------------------------------------
const states = ["working", "Running", "idle", "sleeping", "killed", "done", "failed", "paused", "quota_exhausted", "RUNNING", "odd", "", 5];
const stamps = [base / 1000, base + 5000, new Date(base + 9000).toISOString(), String(base / 1000 + 60), "0x10", "", "nonsense", -1, null];
const names = ["Ada", "@Bo", "coordinator", "monitor", "system", "@@Cy", "ada", " "];
const memberEntry = () => clean({ name: maybe(4, () => pick(names)), member: maybe(2, () => pick(names)), id: maybe(3, () => "m1"), role: maybe(2, () => pick(["coder", "Coordinator", "narrator", ""])), type: maybe(4, () => "helper"), state: maybe(2, () => pick(states)), status: maybe(3, () => pick(states)), phase: maybe(2, () => pick(states)), wake_mode: maybe(3, () => pick(states)), killed: maybe(5, () => pick([true, false, "yes"])),
  model: maybe(3, () => "gemini-x"), latestActivity: maybe(3, () => pick(["Reading files", " ", "Writing"])), task: maybe(3, () => "Do it"), conversationId: maybe(3, () => "c-1"), updatedAt: maybe(2, () => pick(stamps)), timestamp: maybe(3, () => pick(stamps)), startedAt: maybe(2, () => pick(stamps)) });
const post = () => clean({ id: maybe(2, () => pick(["p1", "p2", "p3"])), author: maybe(4, () => pick(names)), from: maybe(3, () => "Ada"), content: maybe(4, () => pick(["Hi @Ada and (@Bo) mail a@b.c", " ", "Plan\n is   ready"])), title: maybe(2, () => pick(["News", "Plan"])), mentions: maybe(3, () => pick<unknown>([["@Ada", "ada", 3], "x", ["Zed"]])), to: maybe(3, () => ["Bo"]), kind: maybe(3, () => "note"), createdAt: maybe(2, () => pick(stamps)), ts: maybe(3, () => pick(stamps)), goal: maybe(4, () => "Goal from board") });
const membersFile = () => pick<() => string | undefined>([() => undefined, () => "", "{broken" as unknown as () => string, () => "[]", () => "3", () => JSON.stringify(times(random(5), memberEntry)), () => JSON.stringify({ title: maybe(2, () => " Swarm title "), goal: maybe(2, () => "Goal"), status: maybe(2, () => pick(["running", "done", "Stopped", "odd"])), members: times(random(4), memberEntry) }),
  () => JSON.stringify({ workers: Object.fromEntries(times(random(4), index => [pick(["2", "1", "Zed", "Ada"]) + (index || ""), pick<unknown>([memberEntry(), 3])])) }), () => JSON.stringify({ state: "active", roster: {} }), () => JSON.stringify({ title: "T", updatedAt: 1, Ada: memberEntry(), "10": memberEntry(), "9": { note: 1 }, Bo: {} }), () => "{}"].map(make => typeof make === "string" ? () => make as string : make))();
const boardFile = () => maybe(4, () => times(random(7), () => pick<() => string>([() => JSON.stringify(post()), () => JSON.stringify(post()), () => "{broken", () => "", () => "3"])()).join("\n"));
const acpUpdate = () => clean(pick<() => Record<string, unknown>>([
  () => ({ sessionUpdate: "swarm_update", title: maybe(3, () => "New title"), status: maybe(2, () => pick(["done", "running", "odd"])), members: maybe(2, () => times(random(3), memberEntry)), member: maybe(3, memberEntry), post: maybe(2, post) }),
  () => ({ sessionUpdate: "swarm_member", name: pick(names), state: maybe(2, () => pick(states)), status: maybe(2, () => pick(states)), content: maybe(2, () => "Said"), author: maybe(2, () => "Ada") }),
  () => ({ sessionUpdate: "tool_call", name: pick(["swarm", "Swarm_spawn", "swarm.kill", "swarm-stop"]), status: maybe(2, () => pick(["completed", "failed", "in_progress"])), title: maybe(2, () => "Spawn a worker"), rawInput: maybe(5, () => ({ action: maybe(2, () => pick(["title", "status", "kill", "spawn", "models"])), title: maybe(2, () => "Swarm name"), name: maybe(3, () => pick(names)), worker: maybe(3, () => "Dee"), role: maybe(3, () => pick(["coder", "monitor"])), model: maybe(3, () => "m"), brief: maybe(2, () => "Brief"), state: maybe(3, () => pick(states)) })), rawOutput: maybe(3, () => ({ state: pick(states) })) }),
  () => ({ sessionUpdate: "tool_call_update", name: maybe(2, () => pick(["whiteboard", "run_command"])), status: maybe(2, () => pick(["completed", "failed", "in_progress"])), title: maybe(2, () => pick(["@Ada: Reading", "[Bo] Writing", "@system: x", "Plain", "@Cy – dash"])), _meta: maybe(2, () => ({ workerName: maybe(2, () => pick(names)), sender: maybe(3, () => "Ada"), model: maybe(3, () => "mm"), role: maybe(3, () => "narrator"), state: maybe(3, () => pick(states)) })), workerName: maybe(5, () => "Bo"), rawInput: maybe(3, () => ({ agentName: maybe(3, () => "Eve"), CommandLine: "ls" })), rawOutput: maybe(3, () => ({ state: pick(states) })) }),
])());
const memberView = (member: swarm.AcpSwarmMember) => ({ name: member.name, role: member.role, helper: member.helper, state: member.state, model: member.model, latestActivity: member.latestActivity, updatedAt: member.updatedAt, startedAt: member.startedAt, conversationId: member.conversationId, inferredState: member.inferredState });
const work = mkdtempSync(path.join(os.tmpdir(), "agy-vectors-"));
const put = (file: string, content: string, mtime: number) => { mkdirSync(path.dirname(file), { recursive: true }); writeFileSync(file, content); utimesSync(file, mtime / 1000, mtime / 1000); };
const boards = [];
for (let index = 0; index < 360; index++) {
  let [members, board] = [membersFile(), boardFile()];
  // The limits, once each: they make long records.
  if (index === 0) members = JSON.stringify(times(70, at => ({ name: `n${at}`, state: "working" })));
  if (index === 1) board = JSON.stringify({ author: "Ada", content: "长".repeat(16_100) });
  if (index === 2) members = JSON.stringify([{ name: "Ada", state: "working", latestActivity: "长".repeat(2100) }]);
  if (index === 3) board = times(210, at => JSON.stringify({ id: `p${at}`, author: "Ada", content: "x" })).join("\n");
  const id = `s${index}`;
  const dir = path.join(work, id, ".system_generated", "swarm");
  if (members !== undefined) put(path.join(dir, "members.json"), members, base + 1000);
  if (board !== undefined) put(path.join(dir, "board.jsonl"), board, base + 2000);
  const files = await swarm.readSwarmBoardFiles(work, id);
  const updates = maybe(3, () => times(random(6), () => ({ update: acpUpdate(), other: random(2) === 0 })));
  let state: swarm.AcpSwarmState | undefined;
  if (updates) {
    state = { active: true, stoppedByUser: random(6) === 0, timedOut: random(6) === 0, startedAt: base, updatedAt: base, members: new Map(), posts: [] };
    updates.forEach(({ update, other }, at) => swarm.applySwarmAcpUpdate(state!, update, base + 4000 + at, { hasOtherOpenWorkerTools: other }));
  }
  const merged = swarm.mergeSwarmSnapshots(state, files);
  boards.push(clean({
    members, board, updates, stoppedByUser: state?.stoppedByUser, timedOut: state?.timedOut,
    files: { ...files, members: files.members.map(memberView) },
    state: state && { active: state.active, explicitlyEnded: Boolean(state.explicitlyEnded), title: state.title, updatedAt: state.updatedAt, members: [...state.members.values()].map(memberView), posts: state.posts },
    merged: merged && { ...swarm.toSwarmV1Snapshot(merged), states: merged.members.map(member => member.state) }, executing: swarm.hasActiveSwarmExecution(merged), tasks: swarm.swarmMembersToEngineTasks(id, merged, base), summary: [swarm.renderSwarmBoardSummary(merged, "en"), swarm.renderSwarmBoardSummary(merged, "zh")],
  }));
}

// --- background tasks --------------------------------------------------------------
const texts = ["Command exited with code 0", "Command exited with code 3", "it was killed", "all fine", "error: bad", 'Workflow "x" completed', 'Workflow "x" failed', 'Workflow "x" cancelled', "Traceback (most recent call last):\n x", 'Workflow "x" running as a background task', "The command is running as a background task. task id: abc/task-2", ""];
const completion = texts.map(text => ({ text, notice: tasks.isBackgroundTaskStartNotice(text), workflow: tasks.inferCompletionStatus("workflow", text), shell: tasks.inferCompletionStatus("shell", text) }));
const logLines = ["- [phase] Gather", "- [phase] Write  up", "- [agent:self] Lane A: running (77337552-cc76)", '- [agent:self] Lane A: done (77337552-cc76): "A\\nB"', "- [agent] Lane B: running", "- [agent] Lane B: done (b-1): ok", "- [agent:x] Bad: running (../etc)", "- [agent:x] Bad: done (a..b)", "-[agent:self] Tight: FAILED: no", "- [agent:self] C: started", "- plain line", "", "Output:", '{"ok":true}', "Bearer abcdefghijkl", "\r", "- [agent:self] Lane: B: timeout (c-9): "];
const logs = times(150, () => { const text = times(random(12), () => pick(logLines)).join(pick(["\n", "\r\n"])); return { text, parsed: tasks.parseWorkflowLog(text, false, base) }; });
const stripped = ["Created At: x\nCompleted At: y\nbody\nCreated At: z", "body", "Log: file:///a/.system_generated/tasks/task-1.log\nrest", "Task logs are available at: file:///C:\\x\\.system_generated\\y\r\nrest", "Log: file:///a/b.log"].map(text => ({ text, steps: tasks.stripStepTimestamps(text), uris: tasks.stripInternalLogUriLines(text) }));

const at = (seconds: number) => new Date(base + seconds * 1000).toISOString();
const toolCalls = ["run_workflow", "run_command", "invoke_subagent", "send_message", "finish", "view_file"];
const parentStep = (index: number) => clean(pick<() => Record<string, unknown>>([
  () => ({ step_index: index, type: "PLANNER_RESPONSE", status: pick(["DONE", "RUNNING", "ERROR"]), created_at: at(index), model: maybe(2, () => " gemini-x "), content: maybe(2, () => pick(["Text here", "done", "Sent it.", "长 text"])), thinking: maybe(2, () => pick(["Hmm\n ok", " "])), input_tokens: maybe(3, () => 10), output_tokens: maybe(3, () => 5), cache_read_tokens: maybe(4, () => 2),
    tool_calls: maybe(3, () => times(1 + random(3), () => ({ name: pick(toolCalls), args: pick<unknown>([undefined, { CommandLine: "npm test", toolSummary: "\"Run tests\"" }, { Description: "Big job", Script: "phase('x')" }, { Message: "\"Result is 4\"" }, { result: "{\"answer\": 4}" }, { result: "plain" }, { Path: "/a/b", n: "12", flag: "true", none: "null" }]) }))) }),
  () => ({ step_index: index, type: "GENERIC", status: pick(["DONE", "RUNNING", "ERROR"]), created_at: at(index), content: pick([`Created At: 1\nThe command is running as a background task. task id: s/task-${index}`, "Command exited with code 0\nLog: file:///x/.system_generated/tasks/task-1.log", "Task is complete. Bye", "Message sent to parent", `see /.system_generated/tasks/task-${index}.log`, "", 'Workflow "x" completed\nLogs:\n- [phase] P\n- [agent:self] L: done (child-1): "ok"\nOutput:\nfin']) }),
  () => ({ step_index: index, type: "USER_INPUT", status: "DONE", createdAt: at(index), content: pick(["<USER_REQUEST> <user_message>Do it</user_message> </USER_REQUEST>", "plain ask", "<USER_REQUEST>\nAsk\n</USER_REQUEST> tail", ""]) }),
  () => ({ step_index: index, type: "SYSTEM_MESSAGE", status: "DONE", created_at: at(index), content: pick(["The following is a <SYSTEM_MESSAGE> not actually sent by the user <SYSTEM_MESSAGE>\n[Message] from=a content=Please look\n</SYSTEM_MESSAGE>", "<SYSTEM_MESSAGE>inner</SYSTEM_MESSAGE>", "The following is a <SYSTEM_MESSAGE> without end", "note"]) }),
])());
const transcript = (count: number) => times(count, index => random(12) === 0 ? pick(["{broken", "", "3"]) : JSON.stringify(parentStep(index))).join("\n") + pick(["", "\n"]);
type Files = Record<string, { text: string; at: number }>;
const listings = [];
for (let index = 0; index < 170; index++) {
  const id = `parent-${index}`;
  const files: Files = {};
  const add = (name: string, text: string, seconds: number) => { files[name] = { text, at: base + seconds * 1000 }; };
  const kids = [`kid-${index}-a`, `kid-${index}-b`];
  if (random(8)) add(`${id}/.system_generated/logs/transcript.jsonl`, transcript(random(9)), 40);
  for (let message = 0; message < random(4); message++) {
    add(`${id}/.system_generated/messages/m${message}.json`, JSON.stringify(clean({ sender: pick([`${id}/task-${random(9)}`, kids[0], kids[1], " ", "x/task-1"]), timestamp: maybe(4, () => at(random(60))), content: pick(texts), renderDetails: maybe(2, () => ({ messageTitle: "Job\ttitle" })), sourceMetadata: maybe(2, () => ({ stepIndex: random(9), tool: { toolCall: pick<unknown>([{ name: "run_workflow", argumentsJson: "{\"Description\":\"From args\",\"Script\":\"s\"}" }, { name: " run_command ", args: { CommandLine: "make", toolSummary: "Make" } }, { argumentsJson: "{broken" }]) } })) })), 41 + message);
  }
  for (const kid of kids) {
    if (random(3) === 0) add(`${id}/.system_generated/subagents/${kid}.json`, JSON.stringify(clean({ conversationId: kid, state: pick(["RUNNING", "KILLED", "FAILED", "COMPLETED", "", "idle"]), spawnStepIndex: maybe(3, () => random(8)), subagentDescriptor: maybe(3, () => ({ typeName: pick(["self", "swarm", "research"]), role: maybe(2, () => "Reviewer") })) })), 42);
    if (random(2)) add(`${kid}/.system_generated/logs/transcript.jsonl`, transcript(1 + random(6)), 43);
  }
  for (let task = 0; task < random(4); task++) {
    const key = random(9);
    if (random(4)) add(`${id}/.system_generated/tasks/task-${key}.log`, pick([times(random(8), () => pick(logLines)).join("\n"), `- [phase] P\n- [agent:self] L: running (${kids[0]})\n- [agent:self] M: done (${kids[1]}): "fine"\n${pick(["", "Output:\nall good"])}`, "line one\nline two\r\n\n", index === 7 || index === 8 ? "x".repeat(9000) : "tail"]), 44 + task);
    if (random(3) === 0) add(`${id}/.system_generated/steps/${key}/output.txt`, pick(texts) + pick(["", "\nmore"]), 50 + task);
  }
  // Parents before their files, so that no folder looks newer than it is.
  const folders = new Set<string>();
  for (const [name, file] of Object.entries(files)) { put(path.join(work, name), file.text, file.at); for (let dir = path.dirname(name); dir !== "."; dir = path.dirname(dir)) folders.add(dir); }
  for (const folder of [...folders].sort((a, b) => b.length - a.length)) utimesSync(path.join(work, folder), (base + 45_000) / 1000, (base + 45_000) / 1000);
  const options = { workerLive: random(2) === 0, workerStartedAt: maybe(2, () => base + random(80) * 1000), excludeSwarm: random(2) === 0, excludeConversationIds: new Set(random(5) === 0 ? [kids[0]!] : []) };
  const listed = await tasks.readAntigravityTasks(work, id, options);
  const details = [];
  for (const task of listed.tasks) details.push(await tasks.readAntigravityTaskDetail(work, id, task.id, options));
  listings.push(clean({ id, files, options: { ...options, excludeConversationIds: [...options.excludeConversationIds] }, tasks: listed.tasks, roles: [...listed.subagentRoles].sort(), workflows: [...listed.workflowLabels].sort(), commands: [...listed.shellCommands].sort(), details, bounded: tasks.boundAntigravityTasks([], listed.tasks, [], 3).map(task => task.id) }));
}
rmSync(work, { recursive: true, force: true });

const output = {
  now, base, versions, environments, lists,
  markdown: markdown.map(text => ({ text, parsed: parseAntigravityTaskMarkdownSummary(text) })), structured: structured.map(entries => ({ entries, parsed: parseStructuredStepItems(entries) })),
  session, plans, boards, completion, logs, stripped, listings,
};
writeFileSync(new URL("./antigravity.json", import.meta.url), `${JSON.stringify(output)}\n`);
console.log(Object.entries(output).map(([name, list]) => `${name}: ${Array.isArray(list) ? list.length : 1}`).join(", "));
