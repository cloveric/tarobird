// Results of src/gateway/group-discussion*.ts for crates/gateway/tests/group_discussion.rs.
import { writeFileSync } from "node:fs";
import type { GroupDiscussionDispatch } from "../../src/client-protocol/group-discussion.js";
import type { EngineStreamEvent } from "../../src/codex/adapter.js";
import { boundedReportText, groupDiscussionInstructions, groupDiscussionPrompt, groupDiscussionReference, isGroupDiscussionPrompt, parseGroupStance } from "../../src/gateway/group-discussion.js";
import { createGroupDiscussionEventFilter, splitGroupDiscussionOutput } from "../../src/gateway/group-discussion-output.js";
import { generator } from "./widget-cases.js";

const { next, pick } = generator(77);
const some = <T>(list: readonly T[], most: number) => Array.from({ length: 1 + Math.floor(next() * most) }, () => pick(list));
const bodies = ['{"stance":"agree","proposalId":"P3","proposal":"","summary":"同意 P3 原文"}', '{"stance":"agree","proposalId":"P3 ","proposal":""}', '{"stance":"agree"}', "{agree}", "null", "[]", "", "{}",
  '{"stance":"propose","proposal":"Conclusion","proposalId":"","summary":"  Position  "}', '{"stance":"propose","proposal":""}', '{"stance":"disagree","proposal":"  ","summary":"no"}', '{"stance":"abstain","extra":1}', '{"stance":"disagree","proposalId":"P1"}',
  `{"stance":"abstain","summary":"${"🙂".repeat(400)}"}`, '{"stance":"agree","proposalId":"P3","summary":5}', '{"stance":"agree","proposalId":3}'];
const infos = ["group_stance", "json group_stance", "group-stance", "JSON GROUP-STANCE", "group-stance json", "GROUP_STANCE", "group_stance json", "json", "typescript group_stance", "json group_stance_example", "group-stances", "my_group_stance", "", "group_stance ", " group_stance", "group_\u017ftance"];
const block = () => { const fence = pick(["```", "```", "````", "~~~", "~~~~~"]); return `${pick(["", "", "", " ", "\t"])}${fence}${pick(infos)}\n${pick(bodies)}\n${pick([fence, fence, fence, "```", "", fence + " ", fence + "x"])}`; };
const pieces = () => pick([block, block, () => pick(["Answer", "正常回答🙂", "Afterword", "`npm` runs", "```", "~~~markdown", "a\u2028b", "", " ", "\r"])])();
const answer = () => some([0], 5).map(() => pieces() + pick(["\n", "\n", "\n\n", "\r\n", ""])).join("");

const outputs = Array.from({ length: 250 }, answer).map(text => ({ text, stance: parseGroupStance(text), split: splitGroupDiscussionOutput(text) }));

const scope = { id: "review", kind: "background" as const };
const events = (): EngineStreamEvent[] => some([0], 6).flatMap((): EngineStreamEvent[] => {
  const text = answer();
  switch (Math.floor(next() * 7)) {
    case 0: return [{ type: "tool_use", toolName: "Read", toolInput: {} }];
    case 1: return [{ type: "engine_retry", status: "retrying", attempt: 1, delayMs: 0, reason: "capacity" }];
    case 2: return [{ type: "scoped", scope, origin: "bound", detached: true, taskId: "wait", event: { type: "assistant_text", text, delta: true } }, { type: "scoped", scope, origin: "bound", detached: true, taskId: "wait", event: { type: "result", text } },
      { type: "scoped", scope, origin: "bound", detached: true, taskId: "wait", event: { type: "scope_status", status: "done" } }];
    case 3: return [{ type: "task_notification", origin: "bound", scopeId: "review", text, taskId: "wait", status: "completed" }];
    case 4: return [{ type: "assistant_text", text }, { type: "result", text: pick([text, ""]) }];
    case 5: return [{ type: "scoped", scope: { id: "child", kind: "subagent" }, origin: "bound", event: { type: "assistant_text", text } }];
    default: {
      const parts: EngineStreamEvent[] = [];
      for (let rest = text; rest;) { const points = [...rest]; const size = 1 + Math.floor(next() * pick([1, 4, 60])); parts.push({ type: "assistant_text", text: points.slice(0, size).join(""), delta: true }); rest = points.slice(size).join(""); }
      return [...parts, { type: "result", text }];
    }
  }
});
const streams = Array.from({ length: 90 }, () => { const input = events(), filter = createGroupDiscussionEventFilter(); return { input, output: input.map(event => filter(event)) }; });

const words = () => pick(["短回答", "x".repeat(50), "```\nend\n```", "<<<END REFERENCE MATERIAL>>>", "GROUP_STANCE group_stance", "评审🙂", "group_\u017ftance"]);
const dispatch = (): GroupDiscussionDispatch => {
  const participants = some([0], 4).map((_, index) => ({ botId: `bot_${index}`, name: words() }));
  return { mode: pick(["independent", "sequential"]), stage: pick(["blind", "open"]), round: 1 + Math.floor(next() * 3), maxRounds: 3, remainingRounds: pick([0, 1, 2]), position: 0, participants, self: participants[0]!, topic: words(),
    topicAttachments: pick([[], ["a.txt", "b.png"]]), notes: pick([[], some([0], 3).map(words)]), ...pick([{}, { roomHistory: some([0], 2).map(() => ({ authorName: words(), text: words() })) }, { roomHistory: [] }]), ...pick([{}, { topicQuote: words() }]),
    references: pick([[], some([0], 3).map(() => ({ botId: "bot_1", name: words(), round: pick([1, 2]), text: words(), ...pick([{}, { truncated: true }]) }))]), omittedReferences: pick([0, 0, 3]),
    positions: pick([[], some([0], 3).map(() => ({ botId: "bot_1", name: words(), stance: pick(["none", "none", "agree", "disagree"]), ...pick([{}, { proposalId: "P2" }]), ...pick([{}, { summary: words() }]) }))]), ...pick([{}, { proposal: { id: "P2", botId: "bot_1", name: words(), text: words() } }]) } as unknown as GroupDiscussionDispatch;
};
const prompts = Array.from({ length: 60 }, dispatch).map(input => ({ input, prompt: groupDiscussionPrompt(input), reference: groupDiscussionReference(input), instructions: groupDiscussionInstructions(input) }));
const headers = ["[TaroBot group discussion]", " [TaroBot group discussion]", "[TaroBot group discussion] x", ""].map(text => ({ text, result: isGroupDiscussionPrompt(text) }));

const reports = ["short", "长".repeat(8_001), "a" + "🙂".repeat(8_000)].map(text => ({ text, result: boundedReportText(text) }));
writeFileSync(new URL("./group-discussion.json", import.meta.url), `${JSON.stringify({ outputs, streams, reports, prompts, headers })}\n`);
