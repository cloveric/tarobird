import { describe, expect, it, vi } from "vitest";
import { methods, type ClientConnection, type SessionNotification } from "@agentclientprotocol/sdk/unstable";
import { AntigravityAcpAdapter } from "../src/codex/antigravity-acp-adapter.js";
import { openAgySide } from "../src/codex/antigravity-side.js";

const source = "0ec59b46-0b2d-4694-ac87-77ed851033bc";
const child = "83d48953-7506-4b3c-a362-1356f63771a6";
const old = "13c4530a-b9a7-447e-8911-8cd4728e1960";
const workspace = process.cwd();
const forkOptions = [{ id: "model", currentValue: "gemini-4-neon", options: [] }];
const answer = { text: "ask", abortSignal: new AbortController().signal, onEngineEvent: vi.fn() };

function scenario(options: { fork?: string; resume?: string; preview?: string; busy?: boolean; afterFork?: () => void } = {}) {
  const calls: Array<[string, string]> = [];
  const clean = vi.fn(async (args: string[]) => args[0] === "--help" ? "clean [id...] --dry-run --yes"
    : options.preview ?? ("Matched 1 conversation(s) to delete (128 KB on disk):\n  " + child + " 128 KB test\n"));
  const connect: Parameters<typeof openAgySide>[0]["connect"] = async (signal, run, update) => {
    const emit = (sessionId: string, text: string) => update?.({ sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } } } as SessionNotification);
    const session = methods.agent.session;
    const agent = {
      notify: async ({ name }: { name: string }, body: { sessionId: string }) => { calls.push([name, body.sessionId]); },
      request: async (method: unknown, body: { sessionId: string; cursor?: string }) => {
        if (method === session.list) return body.cursor ? { sessions: [{ sessionId: old, cwd: "another" }] }
          : { sessions: [{ sessionId: source, cwd: workspace }], nextCursor: "second" };
        if (method === session.fork) { expect(body.sessionId).toBe(source); options.afterFork?.(); return { sessionId: options.fork ?? child }; }
        expect(body.sessionId).toBe(child);
        if (method === session.resume) { emit(child, "replay"); return { sessionId: options.resume ?? child, configOptions: forkOptions }; }
        if (method === session.setMode) { expect(body).toMatchObject({ modeId: "plan" }); return {}; }
        if (method !== session.prompt) throw Error("Unexpected method");
        calls.push(["prompt", body.sessionId]);
        emit(source, "parent"); emit(child, "one"); emit(child, "two");
        if (options.busy) await new Promise((_, reject) => signal.addEventListener("abort", () => reject(Error("cancelled"))));
        return { stopReason: "end_turn" };
      },
    };
    return run({ connection: { agent } as unknown as ClientConnection, opened: new Set(), call: request => request() });
  };
  return { calls, params: { source, workspace, clean, connect, usage: () => undefined, sameWorkspace: async (cwd: string) => cwd === workspace } };
}

describe("Antigravity native side sessions", () => {
  it("requires explicit inherited tool support, including for callers that normally request no tools", async () => {
    const adapter = new AntigravityAcpAdapter("agy", { workspacePath: workspace });
    try {
      expect(adapter.sideCapability().context).toBe("none");
      expect(adapter.sideCapability({ tools: "inherited" })).toMatchObject({ context: "native", readOnly: "advisory", toolAccess: "inherited", residue: "deleted-on-close" });
      await expect(adapter.openSideSession({ sourceSessionId: source })).rejects.toThrow("unsupported");
    } finally { await adapter.destroy(); }
  });

  it("resumes just the fork on every question, excludes replay and parent updates, and cleans once", async () => {
    const { params, calls } = scenario();
    const usage = vi.fn(() => ({ inputTokens: 12, outputTokens: 1 }));
    const handle = await openAgySide({ ...params, usage });
    for (let i = 0; i < 2; i++) expect(await handle.send(answer)).toMatchObject({ text: "onetwo", sessionId: child });
    expect(usage).toHaveBeenCalledTimes(2);
    expect(usage).toHaveBeenCalledWith({ stopReason: "end_turn" }, forkOptions);
    expect(calls).toEqual([["prompt", child], ["prompt", child]]);
    await Promise.all([handle.dispose(), handle.dispose()]);
    expect(params.clean.mock.calls.flat()).toEqual([["--help"], ["--dry-run", child], ["--yes", child]]);
    await expect(handle.send(answer)).rejects.toThrow();
  });

  it.each([source, source.toUpperCase(), old, "", "--yes", child.slice(0, 12)])("never closes or deletes a recycled or invalid fork %s", async fork => {
    const { params } = scenario({ fork });
    await expect(openAgySide(params)).rejects.toThrow();
    expect(params.clean).toHaveBeenCalledTimes(1);
  });
  it("refuses to use a parent in another folder", async () => {
    const { params } = scenario();
    await expect(openAgySide({ ...params, sameWorkspace: async () => false })).rejects.toThrow("no_main_session");
    expect(params.clean).toHaveBeenCalledTimes(1);
  });
  it("does not send to a redirected resume", async () => {
    const { params, calls } = scenario({ resume: source });
    const handle = await openAgySide(params);
    await expect(handle.send(answer)).rejects.toThrow("invalid side id");
    expect(calls).toHaveLength(0);
    await handle.dispose();
  });
  it("reclaims a late fork when closing during setup", async () => {
    const stop = new AbortController();
    const { params } = scenario({ afterFork: () => stop.abort() });
    await expect(openAgySide({ ...params, openSignal: stop.signal })).rejects.toThrow();
    expect(params.clean).toHaveBeenLastCalledWith(["--yes", child]);
  });
  it.each(["", "Matched 2 conversation(s) to delete\n" + child, "Matched 1 conversation(s) to delete\n " + source + " " + child])("never deletes an unverified match", async preview => {
    const { params } = scenario({ preview });
    const handle = await openAgySide(params);
    await expect(handle.dispose()).rejects.toThrow();
    expect(params.clean).not.toHaveBeenCalledWith(["--yes", child]);
  });
  it("cancels the child alone before disposal", async () => {
    const { params, calls } = scenario({ busy: true });
    const handle = await openAgySide(params);
    const running = expect(handle.send(answer)).rejects.toThrow("cancelled");
    await vi.waitFor(() => expect(calls).toHaveLength(1));
    await expect(handle.send(answer)).rejects.toThrow("busy");
    await handle.dispose();
    await running;
    expect(calls[1]?.[1]).toBe(child);
    expect(params.clean).toHaveBeenLastCalledWith(["--yes", child]);
  });
});
