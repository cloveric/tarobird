import { randomUUID } from "node:crypto";
import { EventEmitter } from "node:events";
import { mkdtemp } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("../src/codex/process-tree.js", () => ({ killProcessTree: vi.fn(async () => undefined) }));

import { CodexAppServerAdapter, CodexThreadArchivedError, CodexThreadMissingError } from "../src/codex/app-server-adapter.js";
import { handleLocalSessionCoreCommand } from "../src/core/shared/session-commands.js";
import { ReceiptDeferredError } from "../src/core/types.js";
import { Bridge, type AccessStoreLike } from "../src/runtime/bridge.js";
import { SessionManager } from "../src/runtime/session-manager.js";
import { SessionStore } from "../src/state/session-store.js";
import { removeTempRoot } from "./helpers/temp-files.js";

/**
 * A chat whose Codex history is gone says so. It never moves to a new thread on
 * its own, because that drops the context without telling anyone.
 *
 * The app-server here is scripted after codex-cli 0.180.0, checked against the
 * real CLI with a loopback provider: a thread has no history until its first
 * input or goal, and a process that did not start it reports it as "no rollout
 * found", with the same words as for a thread whose history was deleted.
 */

type Request = { id: number; method: string; params: Record<string, unknown> };

function fakeCodex() {
  const history = new Map<string, string[]>();
  const archived = new Set<string>();
  const requests: Request[] = [];
  let started = 0;
  const spawn = () => {
    const loaded = new Set<string>();
    const stdout = new EventEmitter(), stderr = new EventEmitter();
    const emit = (message: unknown) => stdout.emit("data", `${JSON.stringify(message)}\n`);
    const answer = ({ id, method, params }: Request) => {
      const threadId = String(params.threadId ?? "");
      const reply = (result: unknown) => emit({ id, result });
      const refuse = (message: string) => emit({ id, error: { code: -32600, message } });
      switch (method) {
        case "thread/start": { const fresh = `native-${++started}`; loaded.add(fresh); return reply({ thread: { id: fresh } }); }
        case "thread/resume":
          if (archived.has(threadId)) return refuse(`session ${threadId} is archived. Run \`codex unarchive ${threadId}\` to unarchive it first.`);
          if (!history.has(threadId)) return refuse(`no rollout found for thread id ${threadId}`);
          loaded.add(threadId);
          return reply({ thread: { id: threadId } });
        case "thread/goal/clear": history.set(threadId, history.get(threadId) ?? []); return reply({ cleared: false });
        case "thread/goal/set": return reply({ goal: { threadId, objective: params.objective, status: "active", tokenBudget: null, tokensUsed: 0, timeUsedSeconds: 0, createdAt: 1, updatedAt: 1 } });
        case "turn/start": {
          if (!loaded.has(threadId)) return refuse(`thread not found: ${threadId}`);
          const text = (params.input as Array<{ text: string }>)[0]!.text;
          const turns = [...history.get(threadId) ?? [], text];
          history.set(threadId, turns);
          const turn = { id: `turn-${id}`, items: [], status: "completed", error: null };
          reply({ turn: { ...turn, status: "inProgress" } });
          emit({ method: "item/completed", params: { threadId, turnId: turn.id, item: { type: "agentMessage", id: `item-${id}`, text: `saw ${turns.length}` } } });
          return emit({ method: "turn/completed", params: { threadId, turn } });
        }
        default: return reply({});
      }
    };
    return Object.assign(new EventEmitter(), {
      pid: undefined as number | undefined, stdout, stderr, kill() {},
      stdin: {
        write(chunk: string | Buffer, callback?: (error?: Error | null) => void): boolean {
          for (const line of chunk.toString().split("\n")) {
            if (!line.trim()) continue;
            const message = JSON.parse(line) as Partial<Request>;
            if (typeof message.id !== "number" || typeof message.method !== "string") continue;
            const request = { id: message.id, method: message.method, params: message.params ?? {} };
            requests.push(request);
            queueMicrotask(() => answer(request));
          }
          callback?.(null);
          return true;
        },
      },
    });
  };
  return { history, archived, spawn, sent: (method: string) => requests.filter(request => request.method === method) };
}

const cleanup: Array<() => Promise<void> | void> = [];
afterEach(async () => { for (const task of cleanup.splice(0).reverse()) await task(); });

async function host() {
  const root = await mkdtemp(path.join(os.tmpdir(), "codex-missing-history-"));
  cleanup.push(() => removeTempRoot(root));
  const codex = fakeCodex();
  const store = new SessionStore(path.join(root, "session.json"));
  const scope = { chatId: -84, conversationKey: `missing-history:${randomUUID()}` };
  const access = { load: vi.fn().mockResolvedValue({ policy: "allowlist", allowlist: [-84], pendingPairs: [], pairedUsers: [] }), issuePairingCode: vi.fn() } as AccessStoreLike;
  let adapter!: CodexAppServerAdapter, bridge!: Bridge;
  /** A new Host process: nothing but session.json and Codex's own history survives. */
  const restartHost = () => {
    adapter?.destroy();
    adapter = new CodexAppServerAdapter("codex", root, codex.spawn as never);
    bridge = new Bridge(access, new SessionManager(store, adapter), adapter);
  };
  restartHost();
  cleanup.push(() => adapter.destroy());
  const send = (text: string, extra: Record<string, unknown> = {}) =>
    bridge.handleAuthorizedMessage({ ...scope, userId: 42, chatType: "private", text, files: [], ...extra });
  const reset = () => handleLocalSessionCoreCommand({
    stateDir: root, startedAt: Date.now(), locale: "en", cfg: { engine: "codex" },
    normalized: { ...scope, userId: 42, chatType: "private", text: "/reset", attachments: [] },
    context: { api: { sendMessage: vi.fn().mockResolvedValue({ message_id: 1 }) } as never },
    sessionStore: store, updateInstanceConfig: vi.fn().mockResolvedValue(undefined),
  });
  const bound = async () => (await store.findByConversationKey(scope.conversationKey))?.codexSessionId;
  return { codex, scope, send, reset, bound, restartHost, get adapter() { return adapter; }, get bridge() { return bridge; } };
}

describe("a chat whose Codex history is gone", () => {
  it("runs nothing, starts no thread and stays bound, for the message and for everything queued behind it", async () => {
    const h = await host();
    await h.send("first");
    expect(await h.bound()).toBe("native-1");
    h.codex.history.delete("native-1");
    h.restartHost();

    const committed = vi.fn();
    const outcomes = await Promise.allSettled([h.send("second", { onEngineInputCommitted: committed }), h.send("queued"), h.send("queued too")]);

    for (const outcome of outcomes) {
      expect(outcome.status).toBe("rejected");
      expect((outcome as PromiseRejectedResult).reason).toBeInstanceOf(CodexThreadMissingError);
    }
    expect(committed).not.toHaveBeenCalled();
    expect(h.codex.sent("thread/start").length).toBe(1);
    expect(h.codex.sent("turn/start").length).toBe(1);
    expect(await h.bound()).toBe("native-1");
  });

  it("continues the original context once its history is back", async () => {
    const h = await host();
    await h.send("first");
    const saved = h.codex.history.get("native-1")!;
    h.codex.history.delete("native-1");
    h.restartHost();
    await expect(h.send("second")).rejects.toBeInstanceOf(CodexThreadMissingError);

    h.codex.history.set("native-1", saved);

    expect((await h.send("second")).text).toBe("saw 2");
    expect(h.codex.history.get("native-1")).toEqual(["first", "second"]);
    expect(await h.bound()).toBe("native-1");
  });

  it("starts over only after the user resets, and resends nothing by itself", async () => {
    const h = await host();
    await h.send("first");
    h.codex.history.delete("native-1");
    h.restartHost();
    await expect(h.send("second")).rejects.toBeInstanceOf(CodexThreadMissingError);

    await h.reset();
    expect(await h.bound()).toBeUndefined();
    expect(h.codex.sent("turn/start").length).toBe(1);

    expect((await h.send("third")).text).toBe("saw 1");
    expect(h.codex.history.get("native-2")).toEqual(["third"]);
    expect(await h.bound()).toBe("native-2");
  });

  it("does not set a new goal on a replacement thread", async () => {
    const h = await host();
    await h.send("first");
    h.codex.history.delete("native-1");
    h.restartHost();

    await expect(h.bridge.setThreadGoal({ ...h.scope, objective: "New goal" })).rejects.toBeInstanceOf(CodexThreadMissingError);
    await expect(h.bridge.watchThreadGoal({ ...h.scope, objective: "New goal" })).rejects.toBeInstanceOf(CodexThreadMissingError);

    expect(h.codex.sent("thread/start").length).toBe(1);
    expect(h.codex.sent("thread/goal/set")).toEqual([]);
    expect(await h.bound()).toBe("native-1");
  });

  it("is told apart from one whose history is archived", async () => {
    const h = await host();
    await h.send("first");
    h.codex.archived.add("native-1");
    h.restartHost();

    await expect(h.send("second")).rejects.toMatchObject({ name: "CodexThreadArchivedError", threadId: "native-1" });
    await expect(h.send("second")).rejects.toBeInstanceOf(CodexThreadArchivedError);
    expect(h.codex.sent("thread/start").length).toBe(1);

    h.codex.archived.delete("native-1");
    expect((await h.send("second")).text).toBe("saw 2");
  });
});

describe("a new chat whose first message never reached Codex", () => {
  it("is not bound when the Host defers that message, so its redelivery after an update just works", async () => {
    const h = await host();
    let checks = 0;
    await expect(h.send("first", { assertBeforeInputCommit: () => {
      // Let the thread start, then begin draining just before the input is sent.
      if (h.codex.sent("thread/start").length && ++checks === 2) throw new ReceiptDeferredError();
    } })).rejects.toBeInstanceOf(ReceiptDeferredError);
    expect(h.codex.sent("thread/start").length).toBe(1);
    expect(h.codex.sent("turn/start")).toEqual([]);
    expect(await h.bound()).toBeUndefined();

    h.restartHost();

    expect((await h.send("first")).text).toBe("saw 1");
    expect(await h.bound()).toBe("native-2");
  });

  it("replaces a thread it was already bound to when Codex restarts before anything was sent", async () => {
    const h = await host();
    const stop = new AbortController();
    await expect(h.send("first", { abortSignal: stop.signal, onEngineEvent: (event: { type: string }) => { if (event.type === "session") stop.abort(); } })).rejects.toThrow();
    expect(await h.bound()).toBe("native-1");
    expect(h.codex.history.has("native-1")).toBe(false);

    h.adapter.destroy(); // The Codex child is gone; the Host still knows the thread is unused.

    expect((await h.send("second")).text).toBe("saw 1");
    expect(await h.bound()).toBe("native-2");

    // The replacement has received something, so it is not replaceable any more.
    h.codex.history.delete("native-2");
    h.adapter.destroy();
    await expect(h.send("third")).rejects.toBeInstanceOf(CodexThreadMissingError);
    expect(await h.bound()).toBe("native-2");
  });
});

describe("what stays as it was", () => {
  it("binds a new chat before its first turn runs, and resumes it after a restart", async () => {
    const h = await host();
    const order: string[] = [];
    await h.send("first", { onEngineEvent: async (event: { type: string }) => { if (event.type === "session") order.push(`${await h.bound()}:${h.codex.sent("turn/start").length}`); } });
    expect(order[0]).toBe("native-1:0");

    h.restartHost();

    expect((await h.send("second")).text).toBe("saw 2");
    expect(h.codex.sent("thread/start").length).toBe(1);
  });

  it("a new goal keeps its thread across a restart", async () => {
    const h = await host();
    await h.bridge.setThreadGoal({ ...h.scope, objective: "New goal" });
    h.restartHost();
    expect((await h.send("first")).text).toBe("saw 1");
    expect(await h.bound()).toBe("native-1");
  });
});
