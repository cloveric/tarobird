import { describe, expect, it, vi } from "vitest";
import { clientFrameSchema } from "../src/client-protocol/index.js";
import { requestCoreApproval } from "../src/core/card-actions.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";
import { getTeamworkAutonomousTurn, registerTeamworkAutonomousTurn } from "../src/core/teamwork-question.js";

function fakeChannel() {
  return {
    send: vi.fn(async () => ({ messageId: "card_msg_1" })),
    stream: vi.fn(),
    downloadResource: vi.fn(),
  };
}

describe("Team work question authority", () => {
  it("keeps a normal client message on the interactive question path", () => {
    const turn = { runId: "sample_run", nodeId: "sample_node", goal: "Organize notes", policy: "auto_resolve" as const };
    const frame = clientFrameSchema.parse({ v: 1, type: "message.send", conversationId: "chat", clientMsgId: "note",
      text: "Example run instructions", attachments: [], teamworkTurn: turn, teamworkBackground: true });
    expect(frame).not.toHaveProperty("teamworkTurn");
    expect(frame).not.toHaveProperty("teamworkBackground");
    const done = registerTeamworkAutonomousTurn("chat", "workflow_input", { ...turn, startedAt: 1 });
    try {
      expect(getTeamworkAutonomousTurn("chat", "workflow_input")?.runId).toBe("sample_run");
      expect(getTeamworkAutonomousTurn("chat", "note")).toBeUndefined();
      expect(getTeamworkAutonomousTurn("other_chat", "workflow_input")).toBeUndefined();
    } finally { done(); }
    expect(getTeamworkAutonomousTurn("chat", "workflow_input")).toBeUndefined();
  });

  it("auto-resolves ordinary non-side-effect choice cards under auto_resolve", async () => {
    const runtime = createCoreServiceRuntime();
    const channel = fakeChannel();
    const done = registerTeamworkAutonomousTurn("conv_1", "turn_msg_1", {
      runId: "run_1",
      nodeId: "node_1",
      policy: "auto_resolve",
      startedAt: Date.now(),
    });
    try {
      const decision = await requestCoreApproval({
        channel,
        runtime,
        chatId: "chat_1",
        conversationKey: "conv_1",
        replyTo: "turn_msg_1",
        locale: "zh",
        request: {
          engine: "claude",
          toolName: "AskUserQuestion",
          toolInput: {
            questions: [{
              header: "Storage",
              question: "Which persistence backend should we use?",
              options: [
                { label: "In-memory only" },
                { label: "SQLite (Recommended)" },
              ],
            }],
          },
        },
      });
      expect(decision).toMatchObject({
        behavior: "allow",
        updatedInput: {
          answers: { "Which persistence backend should we use?": "SQLite (Recommended)" },
        },
      });
      expect(runtime.pendingApprovals.size).toBe(0);
    } finally {
      done();
    }
  });

  it.each(["auto_resolve", "upstream_resolve"] as const)(
    "never auto-answers side-effect confirmation cards under %s policy",
    async (policy) => {
      const sideEffectInputs = [
        {
          questions: [{
            header: "发布确认",
            question: "确认发布到小红书吗？",
            options: [{ label: "确认发布（推荐）" }, { label: "先不发" }],
          }],
        },
        {
          questions: [{
            header: "Send email",
            question: "Send this email to all customers?",
            options: [{ label: "Send now (Recommended)" }, { label: "Keep draft" }],
          }],
        },
        {
          questions: [{
            header: "删除确认",
            question: "确定要删除生产表中的旧数据吗？",
            options: [{ label: "确认删除（推荐）" }, { label: "取消" }],
          }],
        },
        {
          questions: [{
            header: "Payment",
            question: "Confirm payment of $49.00?",
            options: [{ label: "Pay $49.00 (Recommended)" }, { label: "Cancel" }],
          }],
        },
      ];

      for (const toolInput of sideEffectInputs) {
        const runtime = createCoreServiceRuntime();
        const channel = fakeChannel();
        const abort = new AbortController();
        const done = registerTeamworkAutonomousTurn("conv_se", "turn_se", {
          runId: "run_se",
          nodeId: "node_se",
          policy,
          startedAt: Date.now(),
        });
        try {
          let settled = false;
          const decisionPromise = requestCoreApproval({
            channel,
            runtime,
            chatId: "chat_se",
            conversationKey: "conv_se",
            replyTo: "turn_se",
            locale: "zh",
            abortSignal: abort.signal,
            request: {
              engine: "claude",
              toolName: "AskUserQuestion",
              toolInput,
            },
          }).then(result => {
            settled = true;
            return result;
          });

          await new Promise(resolve => setImmediate(resolve));
          expect(settled).toBe(false);
          expect(runtime.pendingApprovals.size).toBe(1);
          expect(channel.send).toHaveBeenCalledTimes(1);

          abort.abort();
          expect(await decisionPromise).toEqual({ behavior: "deny" });
          expect(runtime.pendingApprovals.size).toBe(0);
        } finally {
          done();
        }
      }
    },
  );
});
