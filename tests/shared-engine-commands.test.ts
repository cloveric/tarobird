import { mkdtemp, readFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { removeTempRoot } from "./helpers/temp-files.js";

import { describe, expect, it, vi } from "vitest";

import { EngineCancellationUnconfirmedError, EngineStopTooLateError, EngineTurnCancelledError } from "../src/codex/adapter.js";
import { renderCoreUserFacingError } from "../src/core/errors.js";
import { handleLocalEngineCoreCommand } from "../src/core/shared/engine-commands.js";
import { parseAuditEvents } from "../src/state/audit-log.js";
import type { CommandMessage } from "../src/runtime/command-message.js";

function createNormalizedMessage(text: string): CommandMessage {
  return {
    chatId: 123,
    userId: 456,
    chatType: "private",
    text,
    attachments: [],
  };
}

describe("handleLocalEngineTelegramCommand", () => {
  it.each(["/compact", "/context", "/ultrareview review the current work"])("honors the timeout policy for %s", async (command) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "engine-timeout-policy-"));
    const run = vi.fn().mockResolvedValue({ text: "done" });
    try {
      for (const disableRuntimeTimeout of [true, false]) {
        await handleLocalEngineCoreCommand({
          stateDir: root, startedAt: Date.now(), locale: "en",
          cfg: { engine: "claude", disableRuntimeTimeout },
          normalized: createNormalizedMessage(command),
          context: { api: { sendMessage: vi.fn().mockResolvedValue({ message_id: 1 }) } as never },
          bridge: { handleAuthorizedMessage: run },
          sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() },
          updateInstanceConfig: vi.fn(),
        });
      }
      expect(run.mock.calls.map(([input]) => input.disableRuntimeTimeout)).toEqual([true, false]);
    } finally { await removeTempRoot(root); }
  });

  it.each(["/compact", "/context", "/ultrareview check"])("propagates stop outcomes for %s without recording success", async (command) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "engine-stop-"));
    try {
      for (const error of [new EngineTurnCancelledError("cancelled"), new EngineCancellationUnconfirmedError(), new EngineStopTooLateError()]) {
        const controller = new AbortController();
        const sendMessage = vi.fn().mockResolvedValue({ message_id: 1 });
        await expect(handleLocalEngineCoreCommand({
          stateDir: root, startedAt: Date.now(), locale: "en",
          cfg: { engine: "claude" }, normalized: createNormalizedMessage(command),
          context: { api: { sendMessage } as never, abortSignal: controller.signal },
          bridge: { handleAuthorizedMessage: async () => {
            if (!(error instanceof EngineTurnCancelledError)) controller.abort();
            throw error;
          } },
          sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() }, updateInstanceConfig: vi.fn(),
        })).rejects.toBe(error);
        expect(sendMessage).toHaveBeenCalledTimes(command === "/context" ? 0 : 1);
      }
    } finally { await removeTempRoot(root); }
  });

  it("shows engine choices on bare /engine", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "claude" },
        normalized: createNormalizedMessage("/engine"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 76,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn(),
        },
        sessionStore: {
          removeByChatId: vi.fn(),
          clearAll: vi.fn(),
        },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      expect(api.sendMessage).toHaveBeenCalledWith(
        123,
        [
          "Current engine: claude",
          "Choose an engine with /engine <name>:",
          "/engine claude",
          "/engine codex",
          "/engine kimi",
          "/engine deepseek",
          "/engine antigravity",
          "/engine pi",
          "/engine omp",
          "/engine opencode",
          "Restart this instance after switching to apply the change.",
        ].join("\n"),
      );
      const audit = parseAuditEvents(await readFile(path.join(root, "audit.log.jsonl"), "utf8"));
      expect(audit).toContainEqual(expect.objectContaining({
        type: "update.handle",
        outcome: "success",
        metadata: expect.objectContaining({
          command: "engine",
          value: "query",
        }),
      }));
    } finally {
      await removeTempRoot(root);
    }
  });

  it("rejects /swarm clearly on Antigravity print runtime without sending to model", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "agy-print-swarm-"));
    const sendMessage = vi.fn().mockResolvedValue({ message_id: 21 });
    const run = vi.fn().mockResolvedValue({ text: "must not reach model" });
    try {
      const handledZh = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now(),
        locale: "zh",
        cfg: { engine: "antigravity" },
        normalized: createNormalizedMessage("/swarm parallel check"),
        context: { api: { sendMessage } as never },
        bridge: { handleAuthorizedMessage: run },
        sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() },
        updateInstanceConfig: vi.fn(),
      });
      expect(handledZh).toBe(true);
      expect(sendMessage).toHaveBeenCalledWith(123, expect.stringContaining("print"));
      expect(sendMessage.mock.calls[0]![1]).toContain("acp");

      const handledAcp = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now(),
        locale: "en",
        cfg: { engine: "antigravity", antigravityRuntime: "acp" },
        normalized: createNormalizedMessage("/swarm parallel check"),
        context: { api: { sendMessage } as never },
        bridge: { handleAuthorizedMessage: run },
        sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() },
        updateInstanceConfig: vi.fn(),
      });
      expect(handledAcp).toBe(false);
      expect(run).not.toHaveBeenCalled();
    } finally {
      await removeTempRoot(root);
    }
  });

  it("switches engine locally and clears incompatible model overrides", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };
    const order: string[] = [];
    const sessionStore = {
      removeByChatId: vi.fn().mockResolvedValue(true),
      clearAll: vi.fn().mockResolvedValue(2),
      clearAllThen: vi.fn().mockImplementation(async (commit: () => Promise<unknown>) => {
        order.push("clear");
        await commit();
        return 2;
      }),
    };
    const updateInstanceConfig = vi.fn(async (mutate: (cfg: Record<string, unknown>) => void) => {
      order.push("config");
      const cfg: Record<string, unknown> = { engine: "claude", model: "opus" };
      mutate(cfg);
      expect(cfg.engine).toBe("codex");
      expect(cfg.model).toBeUndefined();
    });

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "claude", model: "opus" },
        normalized: createNormalizedMessage("/engine codex"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 76,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn(),
        },
        sessionStore,
        updateInstanceConfig,
      });

      expect(handled).toBe(true);
      expect(updateInstanceConfig).toHaveBeenCalledOnce();
      expect(sessionStore.clearAllThen).toHaveBeenCalledOnce();
      expect(order).toEqual(["clear", "config"]);
      expect(api.sendMessage).toHaveBeenCalledWith(
        123,
        "Engine set to codex. Cleared the previous model override and reset this instance's session bindings. Restart this instance to apply.",
      );
      const audit = parseAuditEvents(await readFile(path.join(root, "audit.log.jsonl"), "utf8"));
      expect(audit).toContainEqual(expect.objectContaining({
        type: "update.handle",
        outcome: "success",
        metadata: expect.objectContaining({
          command: "engine",
          value: "codex",
        }),
      }));
    } finally {
      await removeTempRoot(root);
    }
  });

  it("switches to Antigravity locally and clears incompatible model overrides", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };
    const sessionStore = {
      removeByChatId: vi.fn().mockResolvedValue(true),
      clearAll: vi.fn().mockResolvedValue(1),
      clearAllThen: vi.fn().mockImplementation(async (commit: () => Promise<unknown>) => { await commit(); return 1; }),
    };
    const updateInstanceConfig = vi.fn(async (mutate: (cfg: Record<string, unknown>) => void) => {
      const cfg: Record<string, unknown> = { engine: "codex", model: "gpt-5.4", codexServiceTier: "fast" };
      mutate(cfg);
      expect(cfg.engine).toBe("antigravity");
      expect(cfg.approvalMode).toBe("bypass");
      expect(cfg.model).toBeUndefined();
      expect(cfg.codexServiceTier).toBeUndefined();
    });

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "codex", model: "gpt-5.4" },
        normalized: createNormalizedMessage("/engine antigravity"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 76,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn(),
        },
        sessionStore,
        updateInstanceConfig,
      });

      expect(handled).toBe(true);
      expect(updateInstanceConfig).toHaveBeenCalledOnce();
      expect(sessionStore.clearAllThen).toHaveBeenCalledOnce();
      expect(api.sendMessage).toHaveBeenCalledWith(
        123,
        "Engine set to antigravity. Cleared the previous model override and reset this instance's session bindings. Restart this instance to apply.",
      );
    } finally {
      await removeTempRoot(root);
    }
  });

  it("keeps the old engine when session bindings cannot be reset first", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };
    const sessionStore = {
      removeByChatId: vi.fn().mockResolvedValue(true),
      clearAll: vi.fn().mockResolvedValue(0),
      clearAllThen: vi.fn().mockRejectedValue(new Error("session store unavailable")),
    };
    const updateInstanceConfig = vi.fn();

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "claude", model: "opus" },
        normalized: createNormalizedMessage("/engine codex"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 77,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn(),
        },
        sessionStore,
        updateInstanceConfig,
      });

      expect(handled).toBe(true);
      expect(sessionStore.clearAllThen).toHaveBeenCalledOnce();
      expect(updateInstanceConfig).not.toHaveBeenCalled();
      expect(api.sendMessage).toHaveBeenCalledWith(
        123,
        "Could not switch to codex because this instance's session bindings could not be reset first. Engine remains claude.",
      );
    } finally {
      await removeTempRoot(root);
    }
  });

  it("returns usage for /engine commands with extra trailing words", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "claude" },
        normalized: createNormalizedMessage("/engine codex please"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 78,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn(),
        },
        sessionStore: {
          removeByChatId: vi.fn(),
          clearAll: vi.fn(),
        },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      expect(api.sendMessage).toHaveBeenCalledWith(123, "Usage: /engine [claude|codex|kimi|deepseek|antigravity|pi|omp|opencode]");
    } finally {
      await removeTempRoot(root);
    }
  });

  it("rejects /context on the wrong engine", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "codex" },
        normalized: createNormalizedMessage("/context"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 77,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn(),
        },
        sessionStore: {
          removeByChatId: vi.fn(),
          clearAll: vi.fn(),
        },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      expect(api.sendMessage).toHaveBeenCalledWith(
        123,
        "/context is only supported with the Claude or DeepSeek engine. The current engine does not expose local context.",
      );
      const audit = parseAuditEvents(await readFile(path.join(root, "audit.log.jsonl"), "utf8"));
      expect(audit).toContainEqual(expect.objectContaining({
        type: "update.handle",
        outcome: "success",
        metadata: expect.objectContaining({
          command: "context",
          rejected: "wrong-engine",
        }),
      }));
    } finally {
      await removeTempRoot(root);
    }
  });

  it("rejects /compact on the wrong engine instead of sending it as a model prompt", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };
    const bridge = {
      handleAuthorizedMessage: vi.fn(),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "codex" },
        normalized: createNormalizedMessage("/compact"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 78,
        },
        bridge,
        sessionStore: {
          removeByChatId: vi.fn(),
          clearAll: vi.fn(),
        },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      expect(bridge.handleAuthorizedMessage).not.toHaveBeenCalled();
      expect(api.sendMessage).toHaveBeenCalledWith(
        123,
        "/compact is only supported with the Claude, Kimi, DeepSeek, and OpenCode engines. The current engine does not run local context compaction; use /reset to clear this conversation.",
      );
      const audit = parseAuditEvents(await readFile(path.join(root, "audit.log.jsonl"), "utf8"));
      expect(audit).toContainEqual(expect.objectContaining({
        type: "update.handle",
        outcome: "success",
        metadata: expect.objectContaining({
          command: "compact",
          rejected: "wrong-engine",
        }),
      }));
    } finally {
      await removeTempRoot(root);
    }
  });

  it("forwards /compact to a Kimi ACP session", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = { sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }) };
    const bridge = {
      handleAuthorizedMessage: vi.fn().mockResolvedValue({ text: "Compaction completed" }),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "kimi" },
        normalized: createNormalizedMessage("/compact"),
        context: { api: api as never, instanceName: "default", updateId: 79 },
        bridge,
        sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      expect(bridge.handleAuthorizedMessage).toHaveBeenCalledWith(expect.objectContaining({
        text: "/compact",
        files: [],
      }));
      expect(api.sendMessage).toHaveBeenNthCalledWith(2, 123, "Context compacted.\n\nCompaction completed");
    } finally {
      await removeTempRoot(root);
    }
  });

  it("forwards /compact to a DeepSeek Harness session", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = { sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }) };
    const bridge = {
      handleAuthorizedMessage: vi.fn().mockResolvedValue({ text: "DeepSeek compaction completed" }),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "deepseek" },
        normalized: createNormalizedMessage("/compact"),
        context: { api: api as never, instanceName: "default", updateId: 80 },
        bridge,
        sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      expect(bridge.handleAuthorizedMessage).toHaveBeenCalledWith(expect.objectContaining({
        text: "/compact",
        files: [],
      }));
      expect(api.sendMessage).toHaveBeenNthCalledWith(
        2,
        123,
        "Context compacted.\n\nDeepSeek compaction completed",
      );
    } finally {
      await removeTempRoot(root);
    }
  });

  it.each([
    ["zh", "当前会话没有足够的内容可压缩。", "这次没有压缩上下文。DeepSeek 没能生成有效的摘要，原有内容已保留。可以继续对话，有新内容后再试。"],
    ["en", "There is nothing to compact in this session yet.", "DeepSeek couldn't produce a useful summary. Your context is unchanged. Keep chatting and try again after adding more content."],
    ["ja", "このセッションにはまだ圧縮できる内容がありません。", "DeepSeek が有効な要約を生成できなかったため、コンテキストは圧縮されませんでした。元の内容はそのままです。会話を続けてから、もう一度お試しください。"],
  ] as const)("distinguishes DeepSeek /compact no-op and rejected summary (%s)", async (locale, empty, rejected) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "compact-receipts-"));
    const sessionStore = { removeByChatId: vi.fn(), clearAll: vi.fn() };
    const api = { sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }) };
    const bridge = { handleAuthorizedMessage: vi.fn()
      .mockResolvedValueOnce({ text: "No compactable history yet.\n" })
      .mockRejectedValueOnce(new Error("Compaction could not produce a useful summary. The attempt is recorded in the session log.")) };
    try {
      for (const [index, expected] of [empty, rejected].entries()) {
        await handleLocalEngineCoreCommand({
          stateDir: root, startedAt: Date.now(), locale, cfg: { engine: "deepseek" },
          normalized: createNormalizedMessage("/compact"),
          context: { api: api as never, instanceName: "default", updateId: 90 + index },
          bridge, sessionStore, updateInstanceConfig: vi.fn(),
        });
        expect(api.sendMessage).toHaveBeenNthCalledWith(2 * (index + 1), 123, expected);
      }
      expect(bridge.handleAuthorizedMessage).toHaveBeenCalledTimes(2);
      expect(sessionStore.removeByChatId).not.toHaveBeenCalled();
      expect(sessionStore.clearAll).not.toHaveBeenCalled();
    } finally {
      await removeTempRoot(root);
    }
  });

  it.each([
    ["zh", "Kimi 已开始在后台压缩上下文。完成前发送新消息可能会取消这次压缩。"],
    ["en", "Kimi started compacting in the background. Sending a message before it finishes may cancel compaction."],
    ["ja", "Kimi がバックグラウンドでコンテキストの圧縮を開始しました。完了前にメッセージを送信すると、圧縮がキャンセルされることがあります。"],
  ] as const)("reports Kimi background compaction as started without claiming success (%s)", async (locale, expected) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "compact-kimi-"));
    const api = { sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }) };
    const receipt = "Context compaction started — it runs in the background and the compacted context applies once it finishes.";
    const bridge = { handleAuthorizedMessage: vi.fn().mockResolvedValue({ text: receipt + "\n" }) };
    try {
      await handleLocalEngineCoreCommand({
        stateDir: root, startedAt: Date.now(), locale, cfg: { engine: "kimi" },
        normalized: createNormalizedMessage("/compact"),
        context: { api: api as never, instanceName: "default", updateId: 99 },
        bridge, sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() }, updateInstanceConfig: vi.fn(),
      });
      expect(api.sendMessage).toHaveBeenNthCalledWith(2, 123, expected);
      expect(bridge.handleAuthorizedMessage).toHaveBeenCalledTimes(1);
    } finally {
      await removeTempRoot(root);
    }
  });

  it("reads /context from an Antigravity ACP session and keeps rejecting it in print mode", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "agy-context-"));
    try {
      for (const antigravityRuntime of ["acp", undefined] as const) {
        const api = { sendMessage: vi.fn().mockResolvedValue({ message_id: 1 }) };
        const bridge = { handleAuthorizedMessage: vi.fn(), getContextUsage: vi.fn().mockResolvedValue({ pressureTokens: 18833, contextWindow: 1048576 }) };
        await handleLocalEngineCoreCommand({
          stateDir: root, startedAt: Date.now(), locale: "en",
          cfg: { engine: "antigravity", ...(antigravityRuntime ? { antigravityRuntime } : {}) },
          normalized: createNormalizedMessage("/context"), context: { api: api as never }, bridge,
          sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() }, updateInstanceConfig: vi.fn(),
        });
        if (antigravityRuntime) {
          expect(bridge.getContextUsage).toHaveBeenCalledTimes(1);
          expect(api.sendMessage).toHaveBeenCalledWith(123, "Context: ~18,833 / 1,048,576 tokens (1.8%)\nLast provider sample: 18,833 tokens");
        } else {
          expect(bridge.getContextUsage).not.toHaveBeenCalled();
          expect(api.sendMessage).toHaveBeenCalledWith(123, "/context is only supported with the Claude or DeepSeek engine. The current engine does not expose local context.");
        }
      }
    } finally {
      await removeTempRoot(root);
    }
  });

  it("forwards /compact to an Antigravity ACP session and keeps rejecting it in print mode", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "agy-compact-"));
    try {
      for (const antigravityRuntime of ["acp", undefined] as const) {
        const api = { sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }) };
        const bridge = { handleAuthorizedMessage: vi.fn().mockResolvedValue({ text: "Compacted the conversation." }) };
        const handled = await handleLocalEngineCoreCommand({
          stateDir: root, startedAt: Date.now() - 10, locale: "en",
          cfg: { engine: "antigravity", ...(antigravityRuntime ? { antigravityRuntime } : {}) },
          normalized: createNormalizedMessage("/compact"), context: { api: api as never, instanceName: "default", updateId: 81 }, bridge,
          sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() }, updateInstanceConfig: vi.fn(),
        });
        expect(handled).toBe(true);
        if (antigravityRuntime) {
          expect(bridge.handleAuthorizedMessage).toHaveBeenCalledWith(expect.objectContaining({ text: "/compact", files: [] }));
          expect(api.sendMessage).toHaveBeenNthCalledWith(2, 123, "Context compacted.\n\nCompacted the conversation.");
        } else {
          expect(bridge.handleAuthorizedMessage).not.toHaveBeenCalled();
          expect(api.sendMessage).toHaveBeenCalledWith(123, "/compact is only supported with the Claude, Kimi, DeepSeek, and OpenCode engines. The current engine does not run local context compaction; use /reset to clear this conversation.");
        }
      }
    } finally {
      await removeTempRoot(root);
    }
  });

  it("reports a native compact that returned no text with the Host line alone", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "agy-compact-empty-"));
    try {
      for (const locale of ["en", "zh"] as const) {
        const api = { sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }) };
        await handleLocalEngineCoreCommand({
          stateDir: root, startedAt: Date.now() - 10, locale,
          cfg: { engine: "antigravity", antigravityRuntime: "acp" },
          normalized: createNormalizedMessage("/compact"), context: { api: api as never, instanceName: "default", updateId: 82 },
          bridge: { handleAuthorizedMessage: vi.fn().mockResolvedValue({ text: "" }) },
          sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() }, updateInstanceConfig: vi.fn(),
        });
        expect(api.sendMessage).toHaveBeenNthCalledWith(2, 123, locale === "zh" ? "上下文已压缩。" : "Context compacted.");
      }
    } finally {
      await removeTempRoot(root);
    }
  });

  it("uses Pi's configured workspace before a fallback resume workspace for /context", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "pi-context-"));
    const api = { sendMessage: vi.fn().mockResolvedValue({ message_id: 1 }) };
    const bridge = { handleAuthorizedMessage: vi.fn(), getContextUsage: vi.fn().mockResolvedValue(null) };
    try {
      await handleLocalEngineCoreCommand({
        stateDir: root, startedAt: Date.now(), locale: "en",
        cfg: { engine: "pi", workspacePath: "/synthetic/current", resume: { workspacePath: "/synthetic/previous" } },
        normalized: createNormalizedMessage("/context"), context: { api: api as never }, bridge,
        sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() }, updateInstanceConfig: vi.fn(),
      });
      expect(bridge.getContextUsage).toHaveBeenCalledWith(expect.objectContaining({ workspaceOverride: "/synthetic/current" }));
      expect(bridge.handleAuthorizedMessage).not.toHaveBeenCalled();
    } finally { await removeTempRoot(root); }
  });

  it("renders DeepSeek Harness context pressure without sending a model prompt", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = { sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }) };
    const bridge = {
      handleAuthorizedMessage: vi.fn(),
      getContextUsage: vi.fn().mockResolvedValue({
        pressureTokens: 12_000,
        projectedTokens: 13_107,
        contextWindow: 131_072,
      }),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "deepseek", resume: { workspacePath: "/tmp/work" } },
        normalized: createNormalizedMessage("/context"),
        context: { api: api as never, instanceName: "default", updateId: 81 },
        bridge,
        sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      expect(bridge.getContextUsage).toHaveBeenCalledWith(expect.objectContaining({
        chatId: 123,
        workspaceOverride: "/tmp/work",
      }));
      expect(bridge.handleAuthorizedMessage).not.toHaveBeenCalled();
      expect(api.sendMessage).toHaveBeenCalledWith(
        123,
        "Context: ~13,107 / 131,072 tokens (10.0%)\nLast provider sample: 12,000 tokens",
      );
    } finally {
      await removeTempRoot(root);
    }
  });

  it("keeps the session intact (no reset) when /compact execution fails", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };
    const sessionStore = {
      removeByChatId: vi.fn().mockResolvedValue(true),
      removeByConversationKey: vi.fn().mockResolvedValue(true),
      clearAll: vi.fn(),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "claude" },
        normalized: createNormalizedMessage("/compact"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 78,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn().mockRejectedValue(new Error("unsupported")),
        },
        sessionStore,
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      // A compact failure must NOT reset the session — that would destroy the
      // very conversation the user was trying to preserve (compact != reset).
      expect(sessionStore.removeByChatId).not.toHaveBeenCalled();
      expect(sessionStore.removeByConversationKey).not.toHaveBeenCalled();
      expect(api.sendMessage).toHaveBeenNthCalledWith(1, 123, "Compacting session context...");
      expect(api.sendMessage).toHaveBeenNthCalledWith(2, 123, "Couldn't compact the context this time; your conversation is unchanged. Send /reset if you want to start fresh.");
      const audit = parseAuditEvents(await readFile(path.join(root, "audit.log.jsonl"), "utf8"));
      expect(audit).toContainEqual(expect.objectContaining({
        type: "update.handle",
        outcome: "success",
        metadata: expect.objectContaining({
          command: "compact",
        }),
      }));
    } finally {
      await removeTempRoot(root);
    }
  });

  it("keeps the topic session intact (no reset) when /compact fails in a forum topic", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };
    const normalized = createNormalizedMessage("/compact");
    normalized.chatId = -100123;
    normalized.chatType = "supergroup";
    normalized.messageThreadId = 88;
    normalized.conversationKey = "chat:-100123:topic:88";
    const sessionStore = {
      removeByChatId: vi.fn().mockResolvedValue(true),
      removeByConversationKey: vi.fn().mockResolvedValue(true),
      clearAll: vi.fn(),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "claude" },
        normalized,
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 79,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn().mockRejectedValue(new Error("unsupported")),
        },
        sessionStore,
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      // No reset of the topic session on a compact failure.
      expect(sessionStore.removeByConversationKey).not.toHaveBeenCalled();
      expect(sessionStore.removeByChatId).not.toHaveBeenCalled();
    } finally {
      await removeTempRoot(root);
    }
  });


  it("says that /compact failed for want of a sign-in and keeps the session", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };
    const sessionStore = {
      removeByChatId: vi.fn().mockResolvedValue(true),
      clearAll: vi.fn(),
    };
    const authError = new Error("unauthorized");

    try {
      expect(await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "claude" },
        normalized: createNormalizedMessage("/compact"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 78,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn().mockRejectedValue(authError),
        },
        sessionStore,
        updateInstanceConfig: vi.fn(),
      })).toBe(true);

      expect(sessionStore.removeByChatId).not.toHaveBeenCalled();
      expect(api.sendMessage.mock.calls).toEqual([
        [123, "Compacting session context..."],
        [123, renderCoreUserFacingError(authError, "engine", "en")],
      ]);
    } finally {
      await removeTempRoot(root);
    }
  });

  it("runs /ultrareview on Claude and relays the result", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };
    const bridge = {
      handleAuthorizedMessage: vi.fn().mockResolvedValue({ text: "review output" }),
    };

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "claude", resume: { workspacePath: "/tmp/work" } },
        normalized: createNormalizedMessage("/Ultrareview@tarobot 42"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 79,
          abortSignal: undefined,
        },
        bridge,
        sessionStore: {
          removeByChatId: vi.fn(),
          clearAll: vi.fn(),
        },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      expect(bridge.handleAuthorizedMessage).toHaveBeenCalledWith(expect.objectContaining({
        chatId: 123,
        text: "/ultrareview 42",
        workspaceOverride: "/tmp/work",
      }));
      expect(api.sendMessage).toHaveBeenNthCalledWith(1, 123, "Running code review...");
      expect(api.sendMessage).toHaveBeenNthCalledWith(2, 123, "review output");
    } finally {
      await removeTempRoot(root);
    }
  });

  it.each(["/context", "/ultrareview"])("gives the App the long answer of %s as one message, so that its tables stay whole", async (command) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const text = ["| Tool | Tokens |", "| --- | --- |", ...Array.from({ length: 300 }, (_, row) => `| example_tool_${row} | ${row} |`)].join("\n");
    const sendMessage = vi.fn().mockResolvedValue({ message_id: 11 });
    try {
      await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now(),
        locale: "en",
        cfg: { engine: "claude" },
        normalized: createNormalizedMessage(command),
        context: { api: { sendMessage } as never, channel: "gateway" },
        bridge: { handleAuthorizedMessage: vi.fn().mockResolvedValue({ text }) },
        sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() },
        updateInstanceConfig: vi.fn(),
      });
      expect(sendMessage.mock.calls.filter(([, sent]) => sent.includes("example_tool"))).toEqual([[123, text]]);
    } finally {
      await removeTempRoot(root);
    }
  });

  it.each(["/context", "/ultrareview"])("tells why %s failed as after an ordinary message, but leaves a stop to its caller", async (command) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const sendMessage = vi.fn().mockResolvedValue({ message_id: 11 });
    const stop = new AbortController(), failure = new Error("unauthorized");
    const run = () => handleLocalEngineCoreCommand({
      stateDir: root, startedAt: Date.now(), locale: "en", cfg: { engine: "claude" }, normalized: createNormalizedMessage(command),
      context: { api: { sendMessage } as never, channel: "gateway", abortSignal: stop.signal },
      bridge: { handleAuthorizedMessage: vi.fn().mockRejectedValue(failure) },
      sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() }, updateInstanceConfig: vi.fn(),
    });
    try {
      expect(await run()).toBe(true);
      expect(sendMessage).toHaveBeenLastCalledWith(123, renderCoreUserFacingError(failure, "engine", "en"));
      stop.abort();
      await expect(run()).rejects.toBe(failure);
    } finally {
      await removeTempRoot(root);
    }
  });

  it("forwards the abort signal so /stop can cancel /compact", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));
    const api = {
      sendMessage: vi.fn().mockResolvedValue({ message_id: 11 }),
    };
    const bridge = {
      handleAuthorizedMessage: vi.fn().mockResolvedValue({ text: "compacted" }),
    };
    const abortSignal = new AbortController().signal;

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now() - 10,
        locale: "en",
        cfg: { engine: "claude", resume: { workspacePath: "/tmp/work" } },
        normalized: createNormalizedMessage("/compact"),
        context: {
          api: api as never,
          instanceName: "default",
          updateId: 81,
          abortSignal,
        },
        bridge,
        sessionStore: {
          removeByChatId: vi.fn(),
          clearAll: vi.fn(),
        },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(true);
      expect(bridge.handleAuthorizedMessage).toHaveBeenCalledWith(expect.objectContaining({
        text: "/compact",
        abortSignal,
      }));
    } finally {
      await removeTempRoot(root);
    }
  });

  it.each([
    ["en", "Context compacted.", "There is nothing to compact in this session yet.", "Couldn't compact the context this time; your conversation is unchanged. Send /reset if you want to start fresh."],
    ["zh", "上下文已压缩。", "当前会话没有足够的内容可压缩。", "这次没能压缩上下文，会话保持不变。如果想清空、重新开始，请发送 /reset。"],
  ] as const)("says that Claude compacted only when Claude stated it (%s)", async (locale, done, nothing, failed) => {
    const root = await mkdtemp(path.join(os.tmpdir(), "claude-compact-"));
    const silent = "Claude 本轮已结束，未返回文字回复。";
    try {
      for (const [command, statuses, reply, expected] of [
        ["/compact", ["started", "completed"], silent, done],
        ["/compact@bot keep the numbers", ["completed"], silent, done],
        ["/compact", [], "Error: No messages to compact", nothing],
        ["/compact", ["started"], "Error: the summary failed", `${failed}\n\nError: the summary failed`],
        ["/compact", [], "I cannot run /compact myself.", `${failed}\n\nI cannot run /compact myself.`],
      ] as const) {
        const sendMessage = vi.fn().mockResolvedValue({ message_id: 1 });
        const handleAuthorizedMessage = vi.fn(async (input: { text: string; onEngineEvent?: (event: never) => void }) => {
          for (const status of statuses) input.onEngineEvent?.({ type: "context_compaction", id: "c", status } as never);
          return { text: reply };
        });
        await handleLocalEngineCoreCommand({
          stateDir: root, startedAt: Date.now(), locale, cfg: { engine: "claude" },
          normalized: createNormalizedMessage(command), context: { api: { sendMessage } as never },
          bridge: { handleAuthorizedMessage }, sessionStore: { removeByChatId: vi.fn(), clearAll: vi.fn() }, updateInstanceConfig: vi.fn(),
        });
        expect(handleAuthorizedMessage.mock.calls[0]![0].text).toBe(command.replace("@bot", ""));
        expect(sendMessage.mock.calls.at(-1)).toEqual([123, expected]);
      }
    } finally { await removeTempRoot(root); }
  });

  it("returns false for non-engine commands", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "telegram-engine-commands-"));

    try {
      const handled = await handleLocalEngineCoreCommand({
        stateDir: root,
        startedAt: Date.now(),
        locale: "en",
        cfg: { engine: "claude" },
        normalized: createNormalizedMessage("/help"),
        context: {
          api: { sendMessage: vi.fn() } as never,
          instanceName: "default",
          updateId: 80,
        },
        bridge: {
          handleAuthorizedMessage: vi.fn(),
        },
        sessionStore: {
          removeByChatId: vi.fn(),
          clearAll: vi.fn(),
        },
        updateInstanceConfig: vi.fn(),
      });

      expect(handled).toBe(false);
    } finally {
      await removeTempRoot(root);
    }
  });
});
