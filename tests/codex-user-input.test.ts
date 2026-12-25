import { describe, expect, it } from "vitest";
import { normalizeCodexUserInput } from "../src/codex/codex-user-input.js";
import { handleCoreCardAction, requestCoreApproval } from "../src/core/card-actions.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";
import type { CoreChannelLike } from "../src/core/types.js";
import { withChannelProfile } from "../src/gateway/platform-profile.js";

const question = { id: "color", header: "Color", question: "Choose a color", options: [{ label: "Blue", description: "Calm" }, { label: "Green", description: "Fresh" }] };
const request = { threadId: "thread-1", turnId: "turn-1", itemId: "question-1", isBlocking: true, questions: [question] };
describe("native Codex user input", () => {
  it("keeps native answer IDs and accepts only offered choices without Other", () => {
    const form = normalizeCodexUserInput(request)!;
    expect(form.toolInput.questions[0]).toMatchObject({ allowFreeText: false, options: question.options });
    expect(form.response({ behavior: "allow", updatedInput: { answers: { [question.question]: "Blue" } } })).toEqual({ answers: { color: { answers: ["Blue"] } } });
    expect(form.response({ behavior: "allow", updatedInput: { answers: { [question.question]: "Red" } } })).toEqual({ answers: {} });
  });
  it("keeps duplicate question texts distinct and supports free answers", () => {
    const form = normalizeCodexUserInput({ ...request, questions: [question, { ...question, id: "other", isOther: true }, { ...question, id: "text", options: null }] })!;
    expect(new Set(form.toolInput.questions.map((q) => q.question)).size).toBe(3);
    expect(form.toolInput.questions.map((q) => q.allowFreeText)).toEqual([false, true, true]);
    const answers = Object.fromEntries(form.toolInput.questions.map((q, i) => [q.question, ["Blue", "Red", "One, two"][i]]));
    expect(form.response({ behavior: "allow", updatedInput: { answers } })).toEqual({ answers: { color: { answers: ["Blue"] }, other: { answers: ["Red"] }, text: { answers: ["One, two"] } } });
  });
  it.each([
    { ...request, questions: [] },
    { ...request, questions: [question, question] },
    { ...request, questions: [{ ...question, options: [{}] }] },
    { ...request, turnId: null },
  ])("declines unsupported or malformed requests without exposing a form", (input) => {
    expect(normalizeCodexUserInput(input)).toBeUndefined();
  });
  it("does not treat an approval or partial/malformed form as user answers", () => {
    const form = normalizeCodexUserInput(request)!;
    expect(form.response({ behavior: "deny" })).toEqual({ answers: {} });
    expect(form.response({ behavior: "allow", scope: "session" })).toEqual({ answers: {} });
    expect(form.response({ behavior: "allow", updatedInput: { answers: {} } })).toEqual({ answers: {} });
    expect(form.response({ behavior: "allow", updatedInput: { answers: { [question.question]: ["Blue"] } } })).toEqual({ answers: {} });
  });
  it("accepts native nonmodal questions without turning them into tool approvals", () => {
    expect(normalizeCodexUserInput({ ...request, isBlocking: false })!.toolInput.questions[0]).toMatchObject({ required: true, allowFreeText: false });
  });
  it("serializes reserved native IDs as ordinary data", () => {
    const form = normalizeCodexUserInput({ ...request, questions: [{ ...question, id: "__proto__" }] })!;
    const response = form.response({ behavior: "allow", updatedInput: { answers: { [question.question]: "Blue" } } });
    expect(JSON.stringify(response)).toBe('{"answers":{"__proto__":{"answers":["Blue"]}}}');
  });
  it("says that a secret question is for the terminal and tells Codex so, instead of an empty answer", async () => {
    const secret = { id: "token", header: "Token", question: "Paste the token", isSecret: true, isOther: true, options: [{ label: "Later", description: "" }] };
    const form = normalizeCodexUserInput({ ...request, questions: [secret, question] })!;
    const runtime = createCoreServiceRuntime(), cards: unknown[] = [];
    const channel: CoreChannelLike = {
      profile: "gateway", send: async (_to, input) => { cards.push(input); return { messageId: "card" }; }, stream: async () => { throw new Error("unexpected_stream"); },
      updateCard: async () => {}, recallMessage: async () => {}, downloadResource: async () => Buffer.alloc(0),
    };
    const decision = withChannelProfile("gateway", () => requestCoreApproval({ channel, runtime, chatId: "chat", locale: "en", request: { engine: "codex", toolName: "AskUserQuestion", toolInput: form.toolInput } }));
    await expect.poll(() => [...runtime.pendingApprovals.values()].some(entry => entry.managedCard)).toBe(true);
    const card = JSON.stringify(cards[0]);
    expect(card).toContain("so it cannot be answered here");
    expect(card).toContain("Skip this question");
    expect(card).not.toContain("q0_other"); // no field to type a secret into
    const [requestId] = [...runtime.pendingApprovals.keys()];
    await withChannelProfile("gateway", () => handleCoreCardAction({ channel, runtime, event: { messageId: "card", chatId: "chat",
      action: { value: { cctb_lark: "ask_user_question", action: "form_submit", requestId }, form_value: { q0: "0", q1: "1" } } } }));
    expect(form.response(await decision)).toEqual({ answers: { token: { answers: [expect.stringMatching(/^\[Not answered\..*terminal/)] }, color: { answers: ["Green"] } } });
    expect(form.response({ behavior: "deny" })).toEqual({ answers: {} });
  });
});
