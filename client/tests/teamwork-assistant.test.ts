import { describe, expect, it } from "vitest";
import { applyAssistantReply, buildAssistantRequest, parseAssistantReply, type AssistantTarget } from "../src/teamwork/assistant-plan.js";
import { teamworkWorkflowConfigSchema } from "../../src/client-protocol/teamwork.js";

const blank = teamworkWorkflowConfigSchema.parse({ name: "Studio", nodes: [], edges: [] });
const target = (key: string, botName: string, conversationTitle?: string): AssistantTarget => ({
  key, botId: key, botName, hostId: "mock_host", hostName: "Studio", hostPublicKey: "mock_key",
  ...(conversationTitle ? { conversationId: key + "_chat", conversationTitle } : {}),
});
const directory = [target("director", "Director", "Storyboards"), target("artist", "Artist"), target("extra", "Other", "Unrelated conversation")];
const request = buildAssistantRequest(blank, directory, "Use Storyboards to commission Artist, then return both images.");
const graph = {
  nodes: [{ id: "assign", participant: "p1" }, { id: "draw", participant: "p2", role: "Draw one" }, { id: "collect", participant: "p1" }],
  edges: [{ id: "commission", fromNodeId: "assign", toNodeId: "draw" }, { id: "return", fromNodeId: "draw", toNodeId: "collect" }],
};
describe("Teamwork assistant edits", () => {
  it("supplies matching names and avoids sending routing identities or unrelated chat titles", () => {
    expect(request.text).toContain("Storyboards");
    expect(request.text).not.toContain("mock_key");
    expect(request.text).not.toContain("Unrelated conversation");
  });
  it("does not send unrelated conversation titles that happen to contain a named Bot", () => {
    const selected = buildAssistantRequest(blank, [target("editor", "Artist"), target("chat", "Artist", "Artist private invoices")], "Ask Artist to draw");
    expect(selected.text).not.toContain("invoices");
    expect(selected.participants.size).toBe(1);
  });
  it("can start from a role-based brief without exposing the entire conversation list", () => {
    const { participants, text } = buildAssistantRequest(blank, directory, "先研究，再写作");
    expect([...participants.values()].map(p => p.botName)).toEqual(["Artist"]);
    expect(text).not.toContain("Unrelated conversation");
  });
  it("constructs a return to the original chat and edits only the requested node on the second turn", () => {
    const first = applyAssistantReply(blank, request.participants, JSON.stringify(graph));
    expect(first.nodes.map(n => n.conversationId)).toEqual(["director_chat", undefined, "director_chat"]);
    const second = applyAssistantReply(first, new Map(), JSON.stringify({ nodes: [{ id: "draw", role: "Draw two" }] }));
    expect(second).toEqual({ ...first, nodes: first.nodes.map(n => n.id === "draw" ? { ...n, role: "Draw two" } : n) });
  });
  it.each([
    { goal: "Replace the manual goal" }, { action: "run" }, { nodes: [{ id: "x", participant: "unknown" }] },
    { ...graph, edges: [...graph.edges, { id: "cycle", fromNodeId: "collect", toNodeId: "assign" }] },
    { edges: [{ id: "unknown", fromNodeId: "missing", toNodeId: "other" }] },
  ])("rejects invalid or out-of-scope changes without altering the baseline", patch => {
    expect(() => applyAssistantReply(blank, request.participants, JSON.stringify(patch))).toThrow();
    expect(blank.nodes).toEqual([]);
  });
  it("surfaces a clarification and leaves the canvas alone", () => {
    expect(() => applyAssistantReply(blank, request.participants, "Which studio should draw?")).toThrow("Which studio");
  });
  it("parses plain-text clarifying questions as normal chat messages without truncating or throwing (#763)", () => {
    const longQuestion = "Before editing the canvas, I need two answers:\n1. Should review reuse the existing thread?\n2. What max rounds should the review loop allow? " + "detail ".repeat(220);
    const outcome = parseAssistantReply(blank, request.participants, longQuestion);
    expect(outcome).toEqual({ kind: "message", text: longQuestion.trim() });
  });
  it("returns structured patch change summary on valid patches and still rejects invalid JSON patches (#763)", () => {
    const outcome = parseAssistantReply(blank, request.participants, JSON.stringify(graph));
    expect(outcome.kind).toBe("patch");
    if (outcome.kind === "patch") {
      expect(outcome.summary).toEqual({
        addedNodes: 3, updatedNodes: 0, removedNodes: 0,
        addedEdges: 2, updatedEdges: 0, removedEdges: 0,
      });
    }
    expect(() => parseAssistantReply(blank, request.participants, "{not valid json")).toThrow();
    expect(() => parseAssistantReply(blank, request.participants, "   ")).toThrow();
  });
  it("preserves Turn 1 named conversations on blank-canvas clarifying replies without rebinding refs", () => {
    const richDirectory = [
      target("codex", "Codex"),
      target("kimi", "Kimi"),
      target("arch", "Codex", "架构方案评审"),
      target("build", "Claude", "Windows 编译测试"),
    ];
    const turn1 = buildAssistantRequest(blank, richDirectory, "把「架构方案评审」和「Windows 编译测试」连成审查回路");
    expect([...turn1.participants.entries()].map(([ref, p]) => [ref, p.conversationTitle ?? p.botName])).toEqual([
      ["p1", "架构方案评审"],
      ["p2", "Windows 编译测试"],
    ]);

    const turn2 = buildAssistantRequest(blank, richDirectory, "最多 2 轮，直接生成。", {
      priorParticipants: turn1.participants,
      priorRequests: ["把「架构方案评审」和「Windows 编译测试」连成审查回路"],
    });
    expect([...turn2.participants.entries()].map(([ref, p]) => [ref, p.conversationTitle ?? p.botName])).toEqual([
      ["p1", "架构方案评审"],
      ["p2", "Windows 编译测试"],
    ]);
    expect(turn2.text).not.toContain("Kimi");

    const applied = parseAssistantReply(blank, turn2.participants, JSON.stringify({
      name: "评审回路",
      nodes: [{ id: "a", participant: "p1" }, { id: "b", participant: "p2" }],
      edges: [{ id: "e1", fromNodeId: "a", toNodeId: "b", relation: "review_loop", maxRounds: 2 }],
    }));
    expect(applied.kind).toBe("patch");
    if (applied.kind === "patch") {
      expect(applied.config.nodes.map(n => n.conversationId)).toEqual(["arch_chat", "build_chat"]);
    }
  });
  it("keeps Turn 1 added participants on a non-empty canvas across clarifying replies and never reuses pruned refs", () => {
    const seeded = applyAssistantReply(blank, request.participants, JSON.stringify({
      nodes: [{ id: "assign", participant: "p1" }],
      edges: [],
    }));
    const turn1 = buildAssistantRequest(seeded, directory, "Add Artist after Storyboards");
    expect([...turn1.participants.entries()].map(([ref, p]) => [ref, p.key])).toEqual([
      ["p1", "director"],
      ["p2", "artist"],
    ]);

    const turn2 = buildAssistantRequest(seeded, directory, "Use summary mode.", {
      priorParticipants: turn1.participants,
      priorRequests: ["Add Artist after Storyboards"],
    });
    expect([...turn2.participants.entries()].map(([ref, p]) => [ref, p.key])).toEqual([
      ["p1", "director"],
      ["p2", "artist"],
    ]);
    const applied = parseAssistantReply(seeded, turn2.participants, JSON.stringify({
      nodes: [{ id: "draw", participant: "p2", role: "Draw summary" }],
      edges: [{ id: "e1", fromNodeId: "assign", toNodeId: "draw", payloadMode: "summary" }],
    }));
    expect(applied.kind).toBe("patch");

    // If p2 goes offline before Turn 3 and a new chat is mentioned, p2 is pruned and never silently rebound.
    const reducedDirectory = [directory[0]!, directory[2]!];
    const turn3 = buildAssistantRequest(seeded, reducedDirectory, "Use Unrelated conversation instead", {
      priorParticipants: turn2.participants,
      priorRequests: ["Add Artist after Storyboards", "Use summary mode."],
    });
    expect([...turn3.participants.entries()].map(([ref, p]) => [ref, p.key])).toEqual([
      ["p1", "director"],
      ["p3", "extra"],
    ]);
    expect(turn3.participants.has("p2")).toBe(false);
  });
  it("parses fenced JSON patches with leading blank lines or indentation", () => {
    const withBlankLine = "```json\n\n" + JSON.stringify({ name: "Indented Patch" }) + "\n```";
    const withIndent = "```json\r\n  " + JSON.stringify({ name: "Spaced Patch" }) + "  \r\n  ```";
    const parsedBlank = parseAssistantReply(blank, request.participants, withBlankLine);
    expect(parsedBlank.kind).toBe("patch");
    if (parsedBlank.kind === "patch") expect(parsedBlank.config.name).toBe("Indented Patch");

    const parsedIndent = parseAssistantReply(blank, request.participants, withIndent);
    expect(parsedIndent.kind).toBe("patch");
    if (parsedIndent.kind === "patch") expect(parsedIndent.config.name).toBe("Spaced Patch");

    const proseWithFence = "Need confirmation first:\n```json\n{\"name\":\"Example\"}\n```\nProceed?";
    expect(parseAssistantReply(blank, request.participants, proseWithFence)).toEqual({ kind: "message", text: proseWithFence });
  });
});
