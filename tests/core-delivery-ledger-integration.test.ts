import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

import { describe, expect, it, vi } from "vitest";

import { handleCoreMessage } from "../src/core/message-handler.js";
import { createCoreServiceRuntime } from "../src/core/runtime.js";
import type { EngineStreamEvent } from "../src/codex/adapter.js";
import { readDeliveryObligations } from "../src/state/delivery-obligation-store.js";
import { parseTimelineEvents } from "../src/state/timeline-log.js";
import { UsageStore } from "../src/state/usage-store.js";
import { removeTempRoot } from "./helpers/temp-files.js";

describe("Core ordinary turn × delivery ledger", () => {
  it("records the final answer as an obligation and settles it delivered", async () => {
    const stateDir = await mkdtemp(path.join(os.tmpdir(), "cctb-ledger-int-"));
    const channel = {
      send: vi.fn(async () => ({ messageId: "sent_1" })),
      stream: vi.fn(),
      updateCard: vi.fn(async () => undefined),
      recallMessage: vi.fn(async () => undefined),
      downloadResource: vi.fn(async () => Buffer.from("")),
    };
    const bridge = {
      checkAccess: vi.fn(async () => ({ kind: "allow" as const })),
      handleAuthorizedMessage: vi.fn(async () => ({ text: "the final engine answer" })),
    };
    try {
      const handled = await handleCoreMessage({
        channel,
        bridge,
        runtime: createCoreServiceRuntime(),
        stateDir,
        message: {
          messageId: "om_turn",
          chatId: "oc_chat",
          chatType: "p2p",
          senderId: "ou_user",
          content: "hello there",
          rawContentType: "text",
          resources: [],
          mentions: [],
          mentionAll: false,
          mentionedBot: false,
          createTime: Date.now(),
        },
      });
      expect(handled).toBe(true);
      expect(bridge.handleAuthorizedMessage).toHaveBeenCalled();
      const rows = await readDeliveryObligations(stateDir);
      expect(rows).toHaveLength(1);
      expect(rows[0]!.state).toBe("delivered");
      expect(rows[0]!.content).toBe("the final engine answer");
      expect(rows[0]!.chatId).toBe("oc_chat");
      expect(rows[0]!.replyTo).toBe("om_turn");
    } finally {
      await removeTempRoot(stateDir);
    }
  });

  it("ledgers a background-task notification delivery alongside the final answer", async () => {
    const stateDir = await mkdtemp(path.join(os.tmpdir(), "cctb-ledger-notif-"));
    const channel = {
      send: vi.fn(async () => ({ messageId: "sent_1" })),
      stream: vi.fn(),
      updateCard: vi.fn(async () => undefined),
      recallMessage: vi.fn(async () => undefined),
      downloadResource: vi.fn(async () => Buffer.from("")),
    };
    const bridge = {
      checkAccess: vi.fn(async () => ({ kind: "allow" as const })),
      handleAuthorizedMessage: vi.fn(async (input: {
        onEngineEvent?: (event: EngineStreamEvent) => void | Promise<void>;
      }) => {
        await input.onEngineEvent?.({
          type: "task_notification",
          text: "background job finished: report ready",
          status: "completed",
          taskId: "task-1",
        });
        return { text: "final answer" };
      }),
    };
    try {
      await handleCoreMessage({
        channel,
        bridge,
        runtime: createCoreServiceRuntime(),
        stateDir,
        message: {
          messageId: "om_turn2",
          chatId: "oc_chat",
          chatType: "p2p",
          senderId: "ou_user",
          content: "run something",
          rawContentType: "text",
          resources: [],
          mentions: [],
          mentionAll: false,
          mentionedBot: false,
          createTime: Date.now(),
        },
      });
      const rows = await readDeliveryObligations(stateDir);
      expect(rows).toHaveLength(2);
      expect(rows.every((row) => row.state === "delivered")).toBe(true);
      const notification = rows.find((row) => row.content.includes("background job finished"));
      expect(notification).toBeDefined();
    } finally {
      await removeTempRoot(stateDir);
    }
  });

  it("keeps the obligation failed and records a partial turn when an artifact cannot be confirmed", async () => {
    const stateDir = await mkdtemp(path.join(os.tmpdir(), "cctb-ledger-artifact-fail-"));
    const workspace = path.join(stateDir, "workspace");
    const imagePath = path.join(workspace, "report.png");
    await mkdir(workspace, { recursive: true });
    await writeFile(imagePath, "image bytes");
    const channel = {
      send: vi.fn(async (_to: string, payload: unknown) => {
        const record = payload as {
          card?: { body?: { elements?: Array<{ tag?: string }> } };
          image?: unknown;
          file?: unknown;
        };
        if ((record.card?.body?.elements ?? []).some((element) => element.tag === "img")) {
          throw new Error("image card rejected");
        }
        if (record.image !== undefined || record.file !== undefined) {
          throw new Error("artifact fallback rejected");
        }
        return { messageId: "sent_1" };
      }),
      stream: vi.fn(),
      updateCard: vi.fn(async () => undefined),
      recallMessage: vi.fn(async () => undefined),
      downloadResource: vi.fn(async () => Buffer.from("")),
      uploadImage: vi.fn(async (_body: Buffer) => "img_key"),
    };
    const bridge = {
      checkAccess: vi.fn(async () => ({ kind: "allow" as const })),
      handleAuthorizedMessage: vi.fn(async () => ({
        text: `report ready\n\n[send-image:${imagePath}]`,
      })),
    };
    try {
      await handleCoreMessage({
        channel,
        bridge,
        runtime: createCoreServiceRuntime(),
        stateDir,
        message: {
          messageId: "om_artifact_fail",
          chatId: "oc_chat",
          chatType: "p2p",
          senderId: "ou_user",
          content: "send report",
          rawContentType: "text",
          resources: [],
          mentions: [],
          mentionAll: false,
          mentionedBot: false,
          createTime: Date.now(),
        },
      });

      const rows = await readDeliveryObligations(stateDir);
      expect(rows).toHaveLength(1);
      expect(rows[0]!.state).toBe("failed");
      const timeline = parseTimelineEvents(await readFile(path.join(stateDir, "timeline.log.jsonl"), "utf8"));
      expect(timeline).toContainEqual(expect.objectContaining({
        type: "turn.completed",
        outcome: "partial",
      }));
    } finally {
      await removeTempRoot(stateDir);
    }
  });

  it("delivers valid siblings and keeps a mixed missing-artifact obligation failed", async () => {
    const stateDir = await mkdtemp(path.join(os.tmpdir(), "cctb-ledger-path-partial-"));
    const workspace = path.join(stateDir, "workspace");
    const coverPath = path.join(workspace, "cover.jpg");
    const typoPagePath = path.join(workspace, "page-3.png");
    await mkdir(workspace, { recursive: true });
    await writeFile(coverPath, "cover bytes");
    const uploadImage = vi.fn(async (_body: Buffer) => "img_cover");
    const channel = {
      send: vi.fn(async () => ({ messageId: "sent_1" })),
      stream: vi.fn(),
      updateCard: vi.fn(async () => undefined),
      recallMessage: vi.fn(async () => undefined),
      downloadResource: vi.fn(async () => Buffer.from("")),
      uploadImage,
    };
    const firstResponse = [
      "images ready",
      "```tool-call",
      JSON.stringify({
        name: "send.batch",
        payload: { images: [coverPath, typoPagePath] },
      }),
      "```",
    ].join("\n");
    const bridge = {
      checkAccess: vi.fn(async () => ({ kind: "allow" as const })),
      handleAuthorizedMessage: vi.fn().mockResolvedValue({ text: firstResponse }),
    };
    try {
      await handleCoreMessage({
        channel,
        bridge,
        runtime: createCoreServiceRuntime(),
        stateDir,
        message: {
          messageId: "om_path_repair",
          chatId: "oc_chat",
          chatType: "p2p",
          senderId: "ou_user",
          content: "send images",
          rawContentType: "text",
          resources: [],
          mentions: [],
          mentionAll: false,
          mentionedBot: false,
          createTime: Date.now(),
        },
      });

      expect(bridge.handleAuthorizedMessage).toHaveBeenCalledTimes(1);
      expect(uploadImage).toHaveBeenCalledTimes(1);
      const sent = JSON.stringify(channel.send.mock.calls);
      expect(sent).toContain("img_cover");
      expect(sent).toContain("文件不存在");
      const rows = await readDeliveryObligations(stateDir);
      expect(rows).toHaveLength(1);
      expect(rows[0]!.state).toBe("failed");
      expect(rows[0]!.content).toBe(firstResponse);
      const timeline = parseTimelineEvents(await readFile(path.join(stateDir, "timeline.log.jsonl"), "utf8"));
      expect(timeline).toContainEqual(expect.objectContaining({
        type: "turn.completed",
        outcome: "partial",
      }));
    } finally {
      await removeTempRoot(stateDir);
    }
  });

  it("keeps an artifact obligation recoverable when post-engine bookkeeping fails before upload", async () => {
    const stateDir = await mkdtemp(path.join(os.tmpdir(), "cctb-ledger-pre-upload-fail-"));
    const workspace = path.join(stateDir, "workspace");
    const imagePath = path.join(workspace, "report.png");
    await mkdir(workspace, { recursive: true });
    await writeFile(imagePath, "image bytes");
    // Usage is recorded before artifact delivery. A directory at the ledger path
    // forces that bookkeeping step to fail without making the whole stateDir read-only.
    await mkdir(path.join(stateDir, "usage.json"));
    const uploadImage = vi.fn(async (_body: Buffer) => "img_key");
    const channel = {
      send: vi.fn(async () => ({ messageId: "sent_1" })),
      stream: vi.fn(),
      updateCard: vi.fn(async () => undefined),
      recallMessage: vi.fn(async () => undefined),
      downloadResource: vi.fn(async () => Buffer.from("")),
      uploadImage,
    };
    const bridge = {
      checkAccess: vi.fn(async () => ({ kind: "allow" as const })),
      handleAuthorizedMessage: vi.fn(async () => ({
        text: `report ready\n\n[send-image:${imagePath}]`,
      })),
    };
    try {
      await handleCoreMessage({
        channel,
        bridge,
        runtime: createCoreServiceRuntime(),
        stateDir,
        message: {
          messageId: "om_pre_upload_fail",
          chatId: "oc_chat",
          chatType: "p2p",
          senderId: "ou_user",
          content: "send report",
          rawContentType: "text",
          resources: [],
          mentions: [],
          mentionAll: false,
          mentionedBot: false,
          createTime: Date.now(),
        },
      });

      expect(uploadImage).not.toHaveBeenCalled();
      const rows = await readDeliveryObligations(stateDir);
      expect(rows).toHaveLength(1);
      expect(rows[0]!.state).toBe("failed");
      const timeline = parseTimelineEvents(await readFile(path.join(stateDir, "timeline.log.jsonl"), "utf8"));
      expect(timeline).toContainEqual(expect.objectContaining({
        type: "turn.completed",
        outcome: "partial",
      }));
    } finally {
      await removeTempRoot(stateDir);
    }
  });

  it("counts the usage of an answer that a stopping Bot cannot deliver", async () => {
    const stateDir = await mkdtemp(path.join(os.tmpdir(), "cctb-ledger-stopped-"));
    let stopped = false;
    const reach = () => { if (stopped) throw new Error("gateway_stopped"); };
    const channel = {
      profile: "gateway" as const,
      send: vi.fn(async () => { reach(); return { messageId: "sent_1" }; }),
      stream: vi.fn(),
      updateCard: vi.fn(async () => reach()),
      recallMessage: vi.fn(async () => undefined),
      downloadResource: vi.fn(async () => Buffer.from("")),
    };
    const bridge = {
      checkAccess: vi.fn(async () => ({ kind: "allow" as const })),
      handleAuthorizedMessage: vi.fn(async () => {
        stopped = true;
        return { text: "the final engine answer", usage: { inputTokens: 11, outputTokens: 7, costUsd: 0.25 } };
      }),
    };
    try {
      await handleCoreMessage({
        channel, bridge, runtime: createCoreServiceRuntime(), stateDir,
        message: {
          messageId: "om_stopped", chatId: "oc_chat", chatType: "p2p", senderId: "ou_user", content: "hello there", rawContentType: "text",
          resources: [], mentions: [], mentionAll: false, mentionedBot: false, createTime: Date.now(),
        },
      });
      expect((await readDeliveryObligations(stateDir))[0]!.state).toBe("failed");
      expect(await new UsageStore(stateDir).load()).toMatchObject({ requestCount: 1, totalCostUsd: 0.25 });
    } finally {
      await removeTempRoot(stateDir);
    }
  });
});
