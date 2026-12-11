import { describe, expect, it } from "vitest";
import { teamworkWorkflowConfigSchema, type TeamworkWorkflowConfig } from "../../src/client-protocol/teamwork.js";
import {
  computeReplacePopoverPosition,
  isCurrentNodeAgent,
  matchAgentTargets,
  replaceTeamworkNodeAgent,
  type TeamworkAgentTarget,
} from "../src/teamwork/node-replace.js";
import type { AssistantTarget } from "../src/teamwork/assistant-plan.js";

const HOST_MAC = { hostId: "host_mac", hostPublicKey: "pk_mac_11112222", hostName: "Studio Mac" };
const HOST_WIN = { hostId: "host_win", hostPublicKey: "pk_win_33334444", hostName: "Build PC" };
const HOST_SRV = { hostId: "host_srv", hostPublicKey: "pk_srv_55556666", hostName: "Cloud Server" };

function buildBaseConfig(): TeamworkWorkflowConfig {
  return teamworkWorkflowConfigSchema.parse({
    name: "Release pipeline",
    description: "Multi-host workflow",
    triggerMode: "manual",
    questionPolicy: "auto_resolve",
    layoutPreset: "horizontal",
    nodes: [
      {
        id: "node_entry",
        kind: "conversation",
        ...HOST_MAC,
        botId: "bot_codex",
        botName: "Codex Architect",
        conversationId: "conv_arch",
        conversationTitle: "Architecture review",
        role: "Produce architecture plan and acceptance criteria",
        x: 100,
        y: 180,
      },
      {
        id: "node_worker",
        kind: "bot",
        ...HOST_MAC,
        botId: "bot_codex",
        botName: "Codex Architect",
        conversationId: "conv_bound_worker",
        conversationTitle: "Release pipeline · Codex Architect",
        role: "Implement changes cleanly",
        x: 460,
        y: 180,
      },
      {
        id: "node_review",
        kind: "bot",
        ...HOST_WIN,
        botId: "bot_claude",
        botName: "Claude Reviewer",
        conversationTitle: "",
        role: "Verify build and return LGTM",
        x: 820,
        y: 180,
      },
    ],
    edges: [
      {
        id: "edge_in",
        fromNodeId: "node_entry",
        toNodeId: "node_worker",
        relation: "handoff",
        taskPrompt: "Implement every item from the plan",
        mergePolicy: "all",
        maxRounds: 2,
        payloadMode: "full_reply",
        curveStyle: "bezier",
        fromPort: "right",
        toPort: "left",
      },
      {
        id: "edge_out",
        fromNodeId: "node_worker",
        toNodeId: "node_review",
        relation: "handoff",
        taskPrompt: "Run tests and verify edge cases",
        mergePolicy: "any",
        maxRounds: 3,
        payloadMode: "summary",
        curveStyle: "step",
        fromPort: "right",
        toPort: "left",
      },
      {
        id: "edge_back",
        fromNodeId: "node_review",
        toNodeId: "node_worker",
        relation: "review_loop",
        taskPrompt: "Fix review findings",
        mergePolicy: "all",
        maxRounds: 4,
        payloadMode: "full_reply",
        curveStyle: "auto",
        fromPort: "bottom",
        toPort: "bottom",
      },
    ],
  });
}

describe("replaceTeamworkNodeAgent", () => {
  it("swaps Bot -> Bot on the same Host, clearing any previous workflow conversationId while keeping role, position and edges", () => {
    const base = buildBaseConfig();
    const target: TeamworkAgentTarget = {
      ...HOST_MAC,
      botId: "bot_kimi",
      botName: "Kimi Writer",
    };

    const next = replaceTeamworkNodeAgent(base, "node_worker", target);
    expect(next).not.toBe(base);
    expect(() => teamworkWorkflowConfigSchema.parse(next)).not.toThrow();

    const replaced = next.nodes.find(n => n.id === "node_worker")!;
    expect(replaced).toEqual({
      id: "node_worker",
      kind: "bot",
      ...HOST_MAC,
      botId: "bot_kimi",
      botName: "Kimi Writer",
      conversationTitle: "",
      role: "Implement changes cleanly",
      x: 460,
      y: 180,
    });
    expect(replaced.conversationId).toBeUndefined();
    expect("conversationId" in replaced).toBe(false);
    expect(next.edges).toEqual(base.edges);
    expect(next.edges).toBe(base.edges);
  });

  it("swaps Bot -> Bot across Hosts, preserving id, position, role and all incoming/outgoing edges", () => {
    const base = buildBaseConfig();
    const target: TeamworkAgentTarget = {
      ...HOST_SRV,
      botId: "bot_ds",
      botName: "DeepSeek Analyst",
    };

    const next = replaceTeamworkNodeAgent(base, "node_worker", target);
    const replaced = next.nodes.find(n => n.id === "node_worker")!;
    expect(replaced.kind).toBe("bot");
    expect(replaced.hostId).toBe(HOST_SRV.hostId);
    expect(replaced.hostPublicKey).toBe(HOST_SRV.hostPublicKey);
    expect(replaced.hostName).toBe(HOST_SRV.hostName);
    expect(replaced.botId).toBe("bot_ds");
    expect(replaced.botName).toBe("DeepSeek Analyst");
    expect(replaced.conversationId).toBeUndefined();
    expect(replaced.conversationTitle).toBe("");
    expect(replaced.id).toBe("node_worker");
    expect(replaced.x).toBe(460);
    expect(replaced.y).toBe(180);
    expect(replaced.role).toBe("Implement changes cleanly");
    expect(next.edges).toEqual(base.edges);
  });

  it("swaps Bot -> Conversation (same Host and cross-Host)", () => {
    const base = buildBaseConfig();
    const target: TeamworkAgentTarget = {
      ...HOST_WIN,
      botId: "bot_claude",
      botName: "Claude Reviewer",
      conversationId: "conv_build",
      conversationTitle: "Windows build check",
    };

    const next = replaceTeamworkNodeAgent(base, "node_worker", target);
    const replaced = next.nodes.find(n => n.id === "node_worker")!;
    expect(replaced).toEqual({
      id: "node_worker",
      kind: "conversation",
      ...HOST_WIN,
      botId: "bot_claude",
      botName: "Claude Reviewer",
      conversationId: "conv_build",
      conversationTitle: "Windows build check",
      role: "Implement changes cleanly",
      x: 460,
      y: 180,
    });
    expect(next.edges).toEqual(base.edges);
  });

  it("swaps Conversation -> Bot (same Bot or cross-Host Bot), clearing conversationId so next run allocates a fresh chat", () => {
    const base = buildBaseConfig();

    // Same Bot, switching from pinned existing conversation to fresh Bot workflow conversation
    const sameBotTarget: TeamworkAgentTarget = {
      ...HOST_MAC,
      botId: "bot_codex",
      botName: "Codex Architect",
    };
    const nextSameBot = replaceTeamworkNodeAgent(base, "node_entry", sameBotTarget);
    expect(nextSameBot).not.toBe(base);
    const entrySameBot = nextSameBot.nodes.find(n => n.id === "node_entry")!;
    expect(entrySameBot.kind).toBe("bot");
    expect(entrySameBot.conversationId).toBeUndefined();
    expect("conversationId" in entrySameBot).toBe(false);
    expect(entrySameBot.conversationTitle).toBe("");
    expect(entrySameBot.role).toBe("Produce architecture plan and acceptance criteria");
    expect(entrySameBot.x).toBe(100);
    expect(entrySameBot.y).toBe(180);
    expect(nextSameBot.edges).toEqual(base.edges);

    // Cross-Host Bot
    const remoteBotTarget: TeamworkAgentTarget = {
      ...HOST_SRV,
      botId: "bot_ds",
      botName: "DeepSeek Analyst",
    };
    const nextRemote = replaceTeamworkNodeAgent(base, "node_entry", remoteBotTarget);
    const entryRemote = nextRemote.nodes.find(n => n.id === "node_entry")!;
    expect(entryRemote.kind).toBe("bot");
    expect(entryRemote.hostPublicKey).toBe(HOST_SRV.hostPublicKey);
    expect(entryRemote.conversationId).toBeUndefined();
    expect(entryRemote.conversationTitle).toBe("");
    expect(entryRemote.role).toBe("Produce architecture plan and acceptance criteria");
    expect(nextRemote.edges).toEqual(base.edges);
  });

  it("swaps Conversation -> Conversation across Hosts while preserving all edges and prompts", () => {
    const base = buildBaseConfig();
    const target: TeamworkAgentTarget = {
      ...HOST_SRV,
      botId: "bot_ds",
      botName: "DeepSeek Analyst",
      conversationId: "conv_metrics",
      conversationTitle: "Performance baseline",
    };

    const next = replaceTeamworkNodeAgent(base, "node_entry", target);
    const replaced = next.nodes.find(n => n.id === "node_entry")!;
    expect(replaced).toEqual({
      id: "node_entry",
      kind: "conversation",
      ...HOST_SRV,
      botId: "bot_ds",
      botName: "DeepSeek Analyst",
      conversationId: "conv_metrics",
      conversationTitle: "Performance baseline",
      role: "Produce architecture plan and acceptance criteria",
      x: 100,
      y: 180,
    });
    expect(next.edges).toEqual(base.edges);
  });

  it("isolates repeated participants: changing one node leaves sibling nodes sharing a Bot or chat untouched and does not inherit another node's conversation", () => {
    const shared: TeamworkWorkflowConfig = {
      ...buildBaseConfig(),
      nodes: [
        {
          id: "step_1",
          kind: "bot",
          ...HOST_MAC,
          botId: "bot_codex",
          botName: "Codex Architect",
          conversationId: "conv_shared_wf",
          conversationTitle: "Shared Codex Chat",
          role: "Draft",
          x: 80,
          y: 120,
        },
        {
          id: "step_2",
          kind: "bot",
          ...HOST_MAC,
          botId: "bot_codex",
          botName: "Codex Architect",
          conversationId: "conv_shared_wf",
          conversationTitle: "Shared Codex Chat",
          role: "Finalize",
          x: 520,
          y: 120,
        },
        {
          id: "step_3",
          kind: "bot",
          ...HOST_WIN,
          botId: "bot_claude",
          botName: "Claude Reviewer",
          conversationId: "conv_claude_wf",
          conversationTitle: "Shared Claude Chat",
          role: "Review",
          x: 300,
          y: 120,
        },
      ],
      edges: [
        {
          id: "e1",
          fromNodeId: "step_1",
          toNodeId: "step_3",
          relation: "handoff",
          taskPrompt: "Review step 1",
          mergePolicy: "all",
          maxRounds: 2,
          payloadMode: "full_reply",
          curveStyle: "auto",
        },
        {
          id: "e2",
          fromNodeId: "step_3",
          toNodeId: "step_2",
          relation: "handoff",
          taskPrompt: "Apply review",
          mergePolicy: "all",
          maxRounds: 2,
          payloadMode: "full_reply",
          curveStyle: "auto",
        },
      ],
    };

    // Replace step_2 (sharing conv_shared_wf with step_1) with Claude Bot (which appears on step_3 with conv_claude_wf).
    const next = replaceTeamworkNodeAgent(shared, "step_2", {
      ...HOST_WIN,
      botId: "bot_claude",
      botName: "Claude Reviewer",
    });

    // step_1 keeps its exact binding and reference; step_3 keeps its exact binding and reference;
    // step_2 becomes a fresh Bot node without inheriting conv_claude_wf from step_3 or conv_shared_wf from step_1.
    expect(next.nodes[0]).toBe(shared.nodes[0]);
    expect(next.nodes[2]).toBe(shared.nodes[2]);
    expect(next.nodes[1]!.id).toBe("step_2");
    expect(next.nodes[1]!.botId).toBe("bot_claude");
    expect(next.nodes[1]!.conversationId).toBeUndefined();
    expect(next.nodes[1]!.role).toBe("Finalize");
    expect(next.edges).toBe(shared.edges);
  });

  it("is a no-op returning the original config reference when selecting the exact same current binding or unknown node", () => {
    const base = buildBaseConfig();

    // Exact same existing conversation binding
    const sameConv: TeamworkAgentTarget = {
      ...HOST_MAC,
      botId: "bot_codex",
      botName: "Codex Architect",
      conversationId: "conv_arch",
      conversationTitle: "Architecture review",
    };
    expect(isCurrentNodeAgent(base.nodes[0]!, sameConv)).toBe(true);
    expect(replaceTeamworkNodeAgent(base, "node_entry", sameConv)).toBe(base);

    // Exact same Bot binding (fresh Bot node without conversationId)
    const sameFreshBot: TeamworkAgentTarget = {
      ...HOST_WIN,
      botId: "bot_claude",
      botName: "Claude Reviewer",
    };
    expect(isCurrentNodeAgent(base.nodes[2]!, sameFreshBot)).toBe(true);
    expect(replaceTeamworkNodeAgent(base, "node_review", sameFreshBot)).toBe(base);

    // Exact same Bot binding (Bot node that already allocated a workflow conversation)
    const sameBoundBot: TeamworkAgentTarget = {
      ...HOST_MAC,
      botId: "bot_codex",
      botName: "Codex Architect",
    };
    expect(isCurrentNodeAgent(base.nodes[1]!, sameBoundBot)).toBe(true);
    expect(replaceTeamworkNodeAgent(base, "node_worker", sameBoundBot)).toBe(base);

    // Non-existent nodeId
    expect(replaceTeamworkNodeAgent(base, "missing_node", sameFreshBot)).toBe(base);
  });
});

describe("matchAgentTargets & computeReplacePopoverPosition", () => {
  const options: AssistantTarget[] = [
    { key: "k1", ...HOST_MAC, botId: "bot_codex", botName: "Codex Architect" },
    { key: "k2", ...HOST_MAC, botId: "bot_codex", botName: "Codex Architect", conversationId: "conv_arch", conversationTitle: "Architecture review" },
    { key: "k3", ...HOST_WIN, botId: "bot_claude", botName: "Claude Reviewer" },
    { key: "k4", ...HOST_WIN, botId: "bot_claude", botName: "Claude Reviewer", conversationId: "conv_build", conversationTitle: "Windows build check" },
  ];

  it("matches multi-word queries across conversation title, Bot name, engine, host name and key tail", () => {
    const engine = (_pk: string, botId: string) => (botId === "bot_claude" ? "claude" : "codex");
    expect(matchAgentTargets(options, "Build claude", engine).map(o => o.key)).toEqual(["k3", "k4"]);
    expect(matchAgentTargets(options, "windows build", engine).map(o => o.key)).toEqual(["k4"]);
    expect(matchAgentTargets(options, "11112222 review", engine).map(o => o.key)).toEqual(["k2"]);
    expect(matchAgentTargets(options, "   ", engine)).toHaveLength(4);
  });

  it("clamps desktop popover strictly inside the viewport for every corner", () => {
    const vp = { left: 0, top: 0, width: 1280, height: 720, windowHeight: 720 };

    // Near bottom-right corner -> flips above and clamps horizontally
    const bottomRight = computeReplacePopoverPosition(
      { left: 1080, top: 620, right: 1320, bottom: 670 },
      { left: 1070, top: 580, right: 1326, bottom: 700 },
      vp,
    );
    expect(bottomRight.placement).toBe("above");
    expect(bottomRight.left).toBeGreaterThanOrEqual(12);
    expect(bottomRight.left + bottomRight.width).toBeLessThanOrEqual(1280 - 12);
    expect(bottomRight.bottom).toBeGreaterThanOrEqual(12);
    expect((bottomRight.bottom ?? 0) + bottomRight.maxHeight).toBeLessThanOrEqual(720 - 12);

    // Near top-left corner -> opens below and clamps horizontally
    const topLeft = computeReplacePopoverPosition(
      { left: -40, top: 40, right: 200, bottom: 90 },
      { left: -50, top: 10, right: 206, bottom: 130 },
      vp,
    );
    expect(topLeft.placement).toBe("below");
    expect(topLeft.left).toBe(12);
    expect(topLeft.top).toBeGreaterThanOrEqual(12);
    expect((topLeft.top ?? 0) + topLeft.maxHeight).toBeLessThanOrEqual(720 - 12);
  });
});
