import "fake-indexeddb/auto";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Message } from "../../src/client-protocol/index.js";
import {
  teamworkWorkflowConfigSchema,
  type TeamworkRun,
  type TeamworkWorkflow,
  type TeamworkWorkflowConfig,
} from "../../src/client-protocol/teamwork.js";
import type { AdhdHost } from "../src/AdhdBoard.js";
import type { Bot, HubConnection } from "../src/connection.js";
import {
  buildNodeReplaceTargets,
  computeReplacePopoverPosition,
  diffReplacedNodeIds,
  isCurrentNodeAgent,
  matchAgentTargets,
  nodeAgentBinding,
  replaceTeamworkNodeAgent,
  sameNodeAgentBinding,
  type TeamworkAgentTarget,
} from "../src/teamwork/node-replace.js";
import type { AssistantTarget } from "../src/teamwork/assistant-plan.js";
import { TeamworkOrchestrator, type TeamworkOrchestratorCallbacks } from "../src/teamwork/orchestrator.js";
import { teamworkRuntime } from "../src/teamwork/runtime-manager.js";
import {
  createTeamworkWorkflow,
  readTeamworkDetail,
  saveTeamworkRun,
  teamworkStorageTarget,
  updateTeamworkDraft,
} from "../src/teamwork/storage.js";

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

function makeBot(id: string, name: string, engine: string, overrides: Partial<Bot> = {}): Bot {
  return {
    id,
    name,
    engine,
    model: "demo",
    effort: "high",
    online: 1,
    managed: 1,
    ...overrides,
  } as unknown as Bot;
}

describe("buildNodeReplaceTargets (palette alignment)", () => {
  it("shows offline ready hosts alongside online hosts, excludes blocked/unready hosts, and deduplicates multi-Bot group chats", () => {
    const macBots = [
      makeBot("bot_codex", "Codex Architect", "codex"),
      makeBot("bot_kimi", "Kimi Writer", "kimi"),
      makeBot("bot_artist", "Canvas Artist", "claude"),
      makeBot("bot_deleted", "Old Bot", "codex", { deletedAt: 100 } as unknown as Partial<Bot>),
      makeBot("bot_unmanaged", "External Bot", "codex", { managed: 0 } as unknown as Partial<Bot>),
      makeBot("bot_dispatch", "Dispatcher", "codex", { role: "dispatcher" } as unknown as Partial<Bot>),
    ];
    const srvBots = [makeBot("bot_ds", "DeepSeek Analyst", "deepseek")];

    const hosts = [
      {
        host: { id: "host_mac", registrationId: "reg_mac", name: "Studio Mac", publicKey: "pk_mac_11112222", state: "ready" },
        connection: { state: { status: "online", bots: macBots } },
        directory: {
          bots: macBots,
          conversations: [
            { id: "conv_direct", type: "direct", title: "Architecture review", botIds: ["bot_codex"], archived: false, createdAt: 10 },
            { id: "conv_group", type: "group", title: "Release War Room", botIds: ["bot_codex", "bot_kimi", "bot_artist"], archived: false, createdAt: 20 },
            { id: "conv_archived", type: "direct", title: "Archived chat", botIds: ["bot_codex"], archived: true, createdAt: 30 },
            { id: "conv_hidden", type: "direct", title: "Hidden ticket", botIds: ["bot_codex"], archived: false, hidden: true, createdAt: 40 },
            { id: "conv_empty", type: "group", title: "Empty chat", botIds: [], archived: false, createdAt: 50 },
          ],
          activity: {},
        },
        blocked: false,
      },
      {
        host: { id: "host_srv", registrationId: "reg_srv", name: "Cloud Server", publicKey: "pk_srv_55556666", state: "ready" },
        connection: { state: { status: "offline", bots: srvBots } },
        directory: {
          bots: srvBots,
          conversations: [
            { id: "conv_offline_chat", type: "direct", title: "Metrics baseline", botIds: ["bot_ds"], archived: false, createdAt: 5 },
          ],
          activity: {},
        },
        blocked: false,
      },
      {
        host: { id: "host_blocked", registrationId: "reg_blocked", name: "Blocked Host", publicKey: "pk_blk_77778888", state: "ready" },
        connection: { state: { status: "online", bots: srvBots } },
        directory: { bots: srvBots, conversations: [], activity: {} },
        blocked: true,
      },
      {
        host: { id: "host_pending", registrationId: "reg_pending", name: "Pending Host", publicKey: "pk_pnd_99990000", state: "pairing" },
        connection: { state: { status: "online", bots: srvBots } },
        directory: { bots: srvBots, conversations: [], activity: {} },
        blocked: false,
      },
    ] as unknown as AdhdHost[];

    const targets = buildNodeReplaceTargets(hosts);
    const botTargets = targets.filter(t => !t.conversationId);
    const chatTargets = targets.filter(t => Boolean(t.conversationId));

    // Bots: only managed, non-deleted, non-dispatcher Bots from ready non-blocked hosts (including offline Cloud Server).
    expect(botTargets.map(t => [t.hostName, t.botId, t.hostOnline])).toEqual([
      ["Studio Mac", "bot_codex", true],
      ["Studio Mac", "bot_kimi", true],
      ["Studio Mac", "bot_artist", true],
      ["Cloud Server", "bot_ds", false],
    ]);

    // Conversations: group chat appears ONCE (not 3 times!), offline host conversation included, archived/hidden/empty excluded.
    expect(chatTargets.map(t => [t.hostName, t.conversationId, t.botId, t.hostOnline])).toEqual([
      ["Studio Mac", "conv_group", "bot_codex", true],
      ["Studio Mac", "conv_direct", "bot_codex", true],
      ["Cloud Server", "conv_offline_chat", "bot_ds", false],
    ]);

    const groupTarget = chatTargets.find(t => t.conversationId === "conv_group")!;
    expect(groupTarget.memberBotIds).toEqual(["bot_codex", "bot_kimi", "bot_artist"]);
    expect(groupTarget.memberBotNames).toEqual(["Codex Architect", "Kimi Writer", "Canvas Artist"]);

    // Searching by a non-primary member Bot name or engine matches the single deduplicated group chat.
    const engine = (_pk: string, botId: string) =>
      botId === "bot_kimi" ? "kimi" : botId === "bot_artist" ? "claude" : "codex";
    expect(matchAgentTargets(chatTargets, "Kimi", engine).map(t => t.conversationId)).toEqual(["conv_group"]);
    expect(matchAgentTargets(chatTargets, "claude war", engine).map(t => t.conversationId)).toEqual(["conv_group"]);
    expect(matchAgentTargets(chatTargets, "Cloud", engine).map(t => t.conversationId)).toEqual(["conv_offline_chat"]);
  });
});

describe("replace-then-retry workflow persistence and execution", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function stubBrowserStorage() {
    const storage = new Map<string, string>();
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => {
        storage.set(key, value);
      },
    });
    vi.stubGlobal("window", new EventTarget());
  }

  it("diffs replaced node bindings accurately and ignores reverted or unchanged bindings", () => {
    const base = buildBaseConfig();
    const baseline = new Map(base.nodes.map(node => [node.id, nodeAgentBinding(node)]));
    expect(diffReplacedNodeIds(baseline, base.nodes)).toEqual(new Set());

    const swapped = replaceTeamworkNodeAgent(base, "node_worker", {
      ...HOST_MAC,
      botId: "bot_kimi",
      botName: "Kimi Writer",
    });
    expect(diffReplacedNodeIds(baseline, swapped.nodes)).toEqual(new Set(["node_worker"]));
    expect(sameNodeAgentBinding(baseline.get("node_entry")!, swapped.nodes[0]!)).toBe(true);
    expect(sameNodeAgentBinding(baseline.get("node_worker")!, swapped.nodes[1]!)).toBe(false);
  });

  it("local-orchestrator retry saves the replaced Agent first, bypasses stale prior-turn check, dispatches to the new fresh Bot chat, and binds it", async () => {
    stubBrowserStorage();
    const listeners = new Set<() => void>();
    const messages = new Map<string, Message[]>();
    const sentConversations: string[] = [];
    const createdChats: Array<{ id: string; title: string; botIds: string[] }> = [];

    const connection = {
      identity: { hubPublicKey: HOST_MAC.hostPublicKey },
      teamworkAvailable: false,
      isReadOnly: false,
      state: { status: "online", user: { id: "owner", role: "owner" }, bots: [] },
      subscribe: (fn: () => void) => {
        listeners.add(fn);
        return () => listeners.delete(fn);
      },
      cache: {
        messages: async (convId: string) => [...(messages.get(convId) ?? [])],
      },
      http: vi.fn(async () => ({})),
      createConversation: vi.fn(async (frame: { title: string; botIds: string[] }) => {
        const chat = { id: `conv_new_${createdChats.length + 1}`, title: frame.title, botIds: frame.botIds, archived: false };
        createdChats.push(chat);
        messages.set(chat.id, []);
        return chat;
      }),
      send: vi.fn(async (frame: { conversationId: string; clientMsgId: string; mentions?: string[] }) => {
        sentConversations.push(frame.conversationId);
        const list = messages.get(frame.conversationId) ?? [];
        messages.set(frame.conversationId, list);
        const userId = `u_${frame.clientMsgId}`;
        list.push(
          {
            id: userId,
            conversationId: frame.conversationId,
            authorId: "owner",
            authorType: "user",
            clientMsgId: frame.clientMsgId,
            status: "complete",
            version: 1,
            createdAt: Date.now(),
            blocks: [{ type: "text", text: "prompt" }],
          },
          {
            id: `b_${frame.clientMsgId}`,
            conversationId: frame.conversationId,
            authorId: frame.mentions?.[0] ?? "bot_kimi",
            authorType: "bot",
            replyTo: userId,
            status: "complete",
            version: 1,
            createdAt: Date.now(),
            blocks: [{ type: "text", text: "Recovered by Kimi" }],
          },
        );
        listeners.forEach(fn => fn());
      }),
    } as unknown as HubConnection;

    const host = {
      host: { id: HOST_MAC.hostId, name: HOST_MAC.hostName, publicKey: HOST_MAC.hostPublicKey, state: "ready" },
      connection,
      directory: { bots: [], conversations: [], activity: {} },
      blocked: false,
    } as unknown as AdhdHost;
    teamworkRuntime.setHostsProvider(() => [host]);

    const target = teamworkStorageTarget(connection);
    const initialConfig = teamworkWorkflowConfigSchema.parse({
      name: "Local Replace Retry",
      triggerMode: "manual",
      nodes: [
        {
          id: "node_worker",
          kind: "conversation",
          ...HOST_MAC,
          botId: "bot_codex",
          botName: "Codex Architect",
          conversationId: "conv_stale_old",
          conversationTitle: "Stale Chat",
          role: "Implement task",
          x: 100,
          y: 100,
        },
      ],
      edges: [],
    });
    const created = await createTeamworkWorkflow(initialConfig, target);
    const baseline = new Map(created.nodes.map(node => [node.id, nodeAgentBinding(node)]));
    const failedRun: TeamworkRun = {
      id: "run_local_fail_1",
      workflowId: created.id,
      goal: "Fix build",
      triggerMode: "manual",
      questionPolicy: "auto_resolve",
      status: "failed",
      snapshotSequence: 2,
      startedAt: 100,
      finishedAt: 200,
      error: "node_reply_timeout",
      nodeStates: {
        node_worker: {
          status: "failed",
          startedAt: 100,
          finishedAt: 200,
          lastInputClientMsgId: "twmsg_old_timed_out",
          error: "node_reply_timeout",
          roundsCompleted: 0,
        },
      },
      edgeStates: {},
      resolvedQuestions: [],
    };
    await saveTeamworkRun(created.id, failedRun, target, false);

    // Replace node_worker -> fresh Bot Kimi, persist draft locally, then retry.
    const replacedConfig = replaceTeamworkNodeAgent(initialConfig, "node_worker", {
      ...HOST_MAC,
      botId: "bot_kimi",
      botName: "Kimi Writer",
    });
    const saved = await updateTeamworkDraft(created, replacedConfig, target);
    const replacedNodeIds = diffReplacedNodeIds(baseline, saved.nodes);
    expect(replacedNodeIds).toEqual(new Set(["node_worker"]));

    await teamworkRuntime.retryNode(target, saved, failedRun, "node_worker", { replacedNodeIds });

    expect(createdChats).toHaveLength(1);
    expect(createdChats[0]!.botIds).toEqual(["bot_kimi"]);
    expect(sentConversations).toEqual(["conv_new_1"]);
    expect(sentConversations).not.toContain("conv_stale_old");

    const detail = await readTeamworkDetail(created.id, target);
    expect(detail?.workflow.nodes[0]).toMatchObject({
      id: "node_worker",
      kind: "bot",
      botId: "bot_kimi",
      conversationId: "conv_new_1",
    });
    expect(detail?.runs[0]).toMatchObject({
      id: "run_local_fail_1",
      status: "completed",
      nodeStates: { node_worker: { status: "completed", outputExcerpt: "Recovered by Kimi" } },
    });
  });

  it("Hub-backed retry saves the updated workflow revision first, claims retry on the new revision, and dispatches to the replaced Agent", async () => {
    stubBrowserStorage();
    const listeners = new Set<() => void>();
    const messages = new Map<string, Message[]>([["conv_new_target", []]]);
    const sentConversations: string[] = [];
    const callOrder: string[] = [];

    let hubWorkflow: TeamworkWorkflow = {
      id: "tw_hub_retry",
      revision: "rev_1",
      name: "Hub Replace Retry",
      description: "",
      triggerMode: "manual",
      questionPolicy: "auto_resolve",
      layoutPreset: "horizontal",
      createdAt: 1,
      updatedAt: 1,
      nodes: [
        {
          id: "node_worker",
          kind: "conversation",
          ...HOST_MAC,
          botId: "bot_codex",
          botName: "Codex Architect",
          conversationId: "conv_stale_old",
          conversationTitle: "Stale Chat",
          role: "Execute step",
          x: 100,
          y: 100,
        },
      ],
      edges: [],
    };
    let hubRun: TeamworkRun = {
      id: "run_hub_fail_1",
      workflowId: hubWorkflow.id,
      goal: "Run on Hub",
      triggerMode: "manual",
      questionPolicy: "auto_resolve",
      status: "failed",
      snapshotSequence: 3,
      startedAt: 100,
      finishedAt: 200,
      error: "node_reply_timeout",
      nodeStates: {
        node_worker: {
          status: "failed",
          startedAt: 100,
          finishedAt: 200,
          lastInputClientMsgId: "twmsg_hub_old",
          error: "node_reply_timeout",
          roundsCompleted: 0,
        },
      },
      edgeStates: {},
      resolvedQuestions: [],
    };

    const claimedRevisions: string[] = [];
    const connection = {
      identity: { hubPublicKey: HOST_MAC.hostPublicKey },
      teamworkAvailable: true,
      isReadOnly: false,
      state: { status: "online", user: { id: "owner", role: "owner" }, bots: [] },
      subscribe: (fn: () => void) => {
        listeners.add(fn);
        return () => listeners.delete(fn);
      },
      cache: {
        messages: async (convId: string) => [...(messages.get(convId) ?? [])],
      },
      http: vi.fn(async (route: string, init?: { method?: string; body?: string }) => {
        if (route === `/api/teamworks/${hubWorkflow.id}` && init?.method === "PUT") {
          callOrder.push("PUT_WORKFLOW");
          const body = JSON.parse(init.body ?? "{}") as { revision: string; config: TeamworkWorkflowConfig };
          expect(body.revision).toBe(hubWorkflow.revision);
          hubWorkflow = { ...hubWorkflow, ...body.config, revision: "rev_2", updatedAt: 2 };
          return hubWorkflow;
        }
        if (route === `/api/teamworks/${hubWorkflow.id}/runs/${hubRun.id}/retry` && init?.method === "POST") {
          callOrder.push("POST_RETRY_CLAIM");
          const body = JSON.parse(init.body ?? "{}") as { revision: string; nodeId: string; claimId: string; expectedSequence: number };
          claimedRevisions.push(body.revision);
          expect(body.revision).toBe(hubWorkflow.revision);
          hubRun = {
            ...hubRun,
            status: "running",
            cancellationAttempt: body.claimId,
            finishedAt: undefined,
            error: undefined,
            snapshotSequence: (hubRun.snapshotSequence ?? 0) + 1,
          };
          return hubRun;
        }
        if (route === `/api/teamworks/${hubWorkflow.id}/runs` && init?.method === "POST") {
          const body = JSON.parse(init.body ?? "{}") as { run: TeamworkRun };
          hubRun = body.run;
          return hubRun;
        }
        return { workflow: hubWorkflow, runs: [hubRun] };
      }),
      send: vi.fn(async (frame: { conversationId: string; clientMsgId: string; mentions?: string[] }) => {
        callOrder.push(`SEND:${frame.conversationId}`);
        sentConversations.push(frame.conversationId);
        const list = messages.get(frame.conversationId) ?? [];
        messages.set(frame.conversationId, list);
        const userId = `u_${frame.clientMsgId}`;
        list.push(
          {
            id: userId,
            conversationId: frame.conversationId,
            authorId: "owner",
            authorType: "user",
            clientMsgId: frame.clientMsgId,
            status: "complete",
            version: 1,
            createdAt: Date.now(),
            blocks: [{ type: "text", text: "prompt" }],
          },
          {
            id: `b_${frame.clientMsgId}`,
            conversationId: frame.conversationId,
            authorId: frame.mentions?.[0] ?? "bot_kimi",
            authorType: "bot",
            replyTo: userId,
            status: "complete",
            version: 1,
            createdAt: Date.now(),
            blocks: [{ type: "text", text: "Hub retry succeeded on new chat" }],
          },
        );
        listeners.forEach(fn => fn());
      }),
    } as unknown as HubConnection;

    const host = {
      host: { id: HOST_MAC.hostId, name: HOST_MAC.hostName, publicKey: HOST_MAC.hostPublicKey, state: "ready" },
      connection,
      directory: { bots: [], conversations: [], activity: {} },
      blocked: false,
    } as unknown as AdhdHost;
    teamworkRuntime.setHostsProvider(() => [host]);

    const target = teamworkStorageTarget(connection);
    const baseline = new Map(hubWorkflow.nodes.map(node => [node.id, nodeAgentBinding(node)]));
    const replacedConfig = replaceTeamworkNodeAgent(
      teamworkWorkflowConfigSchema.parse({
        name: hubWorkflow.name,
        description: hubWorkflow.description,
        triggerMode: hubWorkflow.triggerMode,
        questionPolicy: hubWorkflow.questionPolicy,
        layoutPreset: hubWorkflow.layoutPreset,
        nodes: hubWorkflow.nodes,
        edges: hubWorkflow.edges,
      }),
      "node_worker",
      {
        ...HOST_MAC,
        botId: "bot_kimi",
        botName: "Kimi Writer",
        conversationId: "conv_new_target",
        conversationTitle: "New Target Chat",
      },
    );

    const saved = await updateTeamworkDraft(hubWorkflow, replacedConfig, target);
    const replacedNodeIds = diffReplacedNodeIds(baseline, saved.nodes);
    await teamworkRuntime.retryNode(target, saved, hubRun, "node_worker", { replacedNodeIds });

    expect(callOrder).toEqual(["PUT_WORKFLOW", "POST_RETRY_CLAIM", "SEND:conv_new_target"]);
    expect(claimedRevisions).toEqual(["rev_2"]);
    expect(sentConversations).toEqual(["conv_new_target"]);
    expect(sentConversations).not.toContain("conv_stale_old");
    expect(teamworkRuntime.getRun(target, hubWorkflow.id)).toMatchObject({
      status: "completed",
      nodeStates: { node_worker: { status: "completed", outputExcerpt: "Hub retry succeeded on new chat" } },
    });
  });

  it("still enforces teamwork_previous_turn_unconfirmed when retrying an unchanged failed node without terminal evidence", async () => {
    const orchestrator = new TeamworkOrchestrator();
    const workflow = teamworkWorkflowConfigSchema.parse({
      name: "Unchanged Retry Guard",
      triggerMode: "manual",
      nodes: [
        {
          id: "node_worker",
          kind: "conversation",
          ...HOST_MAC,
          botId: "bot_codex",
          botName: "Codex Architect",
          conversationId: "conv_same",
          conversationTitle: "Same Chat",
          role: "Execute step",
          x: 100,
          y: 100,
        },
      ],
      edges: [],
    });
    const host = {
      host: { id: HOST_MAC.hostId, name: HOST_MAC.hostName, publicKey: HOST_MAC.hostPublicKey, state: "ready" },
      connection: {
        state: { status: "online" },
        cache: { messages: async () => [] },
        send: vi.fn(),
        subscribe: () => () => undefined,
      },
      blocked: false,
    } as unknown as AdhdHost;
    const callbacks: TeamworkOrchestratorCallbacks = {
      getHosts: () => [host],
      onNodeConversationBound: vi.fn(),
      onRunUpdate: vi.fn(),
    };
    const failedRun: TeamworkRun = {
      id: "run_unchanged_fail",
      workflowId: "tw_unchanged",
      goal: "Guard test",
      triggerMode: "manual",
      questionPolicy: "auto_resolve",
      status: "failed",
      snapshotSequence: 2,
      startedAt: 100,
      finishedAt: 200,
      error: "node_reply_timeout",
      nodeStates: {
        node_worker: {
          status: "failed",
          startedAt: 100,
          finishedAt: 200,
          lastInputClientMsgId: "twmsg_still_running",
          error: "node_reply_timeout",
          roundsCompleted: 0,
        },
      },
      edgeStates: {},
      resolvedQuestions: [],
    };

    await expect(
      orchestrator.retryNode({
        workflow,
        run: failedRun,
        nodeId: "node_worker",
        replacedNodeIds: new Set(),
        callbacks,
      }),
    ).rejects.toThrow("teamwork_previous_turn_unconfirmed");
  });
});
