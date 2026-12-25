/**
 * Stands in for the fixture of `tests/codex-goal-native.test.ts`, which replaces
 * methods inside the adapter. Here the same mocks answer as an app-server
 * would, so that the whole adapter runs and its wire traffic can be recorded.
 */
import { EventEmitter } from "node:events";
import { vi } from "vitest";
import type { EngineStreamEvent } from "../../../src/codex/adapter.js";
import { CodexAppServerAdapter } from "./app-server-adapter.js";

const THREAD = "native-goal-thread";
const goal = (status = "active") => ({ threadId: THREAD, objective: "Finish the fixture", status,
  tokenBudget: 500, tokensUsed: 120, timeUsedSeconds: 4, createdAt: 1, updatedAt: 2 });
type Goal = ReturnType<typeof goal>;

class Output extends EventEmitter { setEncoding(): void {} }

export function fixture() {
  let record: Goal | null = goal();
  const ensureInitialized = vi.fn(async (): Promise<void> => {});
  const resolveThreadForMessageWithRetry = vi.fn(async (): Promise<string> => THREAD);
  const interrupt = vi.fn((_threadId: string, _turnId?: string) => {});
  const request = vi.fn(async (method: string, params: Record<string, unknown>, _options?: unknown): Promise<unknown> => {
    if (method === "thread/goal/get") return { goal: record };
    if (method === "thread/goal/clear") { record = null; return { cleared: true }; }
    if (method === "thread/goal/set") {
      record = { ...(record ?? { ...goal(), tokensUsed: 0, timeUsedSeconds: 0 }), ...params } as Goal;
      return { goal: record };
    }
    return {};
  });
  const stdout = new Output();
  const send = (frame: unknown) => { stdout.emit("data", `${JSON.stringify(frame)}\n`); };
  const answer = async (method: string, params: Record<string, unknown>): Promise<unknown> => {
    if (method === "initialize") { await ensureInitialized(); return {}; }
    if (method === "thread/resume") return { thread: { id: await resolveThreadForMessageWithRetry() } };
    if (method === "turn/interrupt") { interrupt(String(params.threadId), params.turnId as string | undefined); return {}; }
    return await request(method, params, {});
  };
  const child = Object.assign(new EventEmitter(), {
    stdout, stderr: new Output(), kill: () => true,
    stdin: Object.assign(new EventEmitter(), {
      write(line: string) {
        const { id, method, params } = JSON.parse(line) as { id: number; method: string; params: Record<string, unknown> };
        void Promise.resolve().then(() => answer(method, params)).then(result => send({ id, result }), error => send({ id, error: { message: String((error as Error).message) } }));
        return true;
      },
      end() {},
    }),
  });
  const adapter = new CodexAppServerAdapter("codex", "/tmp/goal-native-fixture", (() => child) as never);
  const engine = {
    ensureInitialized, resolveThreadForMessageWithRetry,
    get goalWatchers() { return (adapter as unknown as { goalWatchers: Map<string, unknown> }).goalWatchers; },
  };
  const emit = (method: string, params: Record<string, unknown> = {}) => {
    if (method === "thread/goal/updated") record = params.goal as Goal;
    if (method === "thread/goal/cleared") record = null;
    send({ method, params: { threadId: THREAD, ...params } });
  };
  const events: EngineStreamEvent[] = [];
  const watching = (mode?: "replace" | "resume" | "observe", tokenBudget?: number | null) => {
    const result = adapter.watchThreadGoal(THREAD, {
      objective: "Finish the fixture", mode, ...(tokenBudget !== undefined ? { tokenBudget } : {}),
      onEngineEvent: event => { events.push(event); },
    });
    void result.catch(() => {});
    return result;
  };
  return { adapter, engine, request, interrupt, emit, events, watching, setRecord: (value: Goal | null) => { record = value; } };
}
