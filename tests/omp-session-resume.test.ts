import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it } from "vitest";
import { OmpRpcAdapter } from "../src/codex/omp-rpc-adapter.js";
import { readOmpSessionHeader } from "../src/codex/omp-session-store.js";

type Frame = Record<string, unknown>;

/** Keeps the session file it opened. Like omp, it moves on to a copy when another process has that file open. */
class FakeOmp extends EventEmitter {
  static open: FakeOmp[] = [];
  readonly stdin = new PassThrough();
  readonly stdout = new PassThrough();
  readonly stderr = new PassThrough();
  readonly pid = 1_000_061_616;
  exitCode: number | null = null;
  file = "";
  promptId = "";

  constructor(readonly cwd: string, private readonly answer: () => boolean) {
    super();
    FakeOmp.open.push(this);
    let rest = "";
    this.stdin.on("data", (chunk: Buffer) => {
      const lines = (rest + chunk.toString("utf8")).split("\n");
      rest = lines.pop()!;
      for (const line of lines) this.receive(JSON.parse(line) as Frame);
    });
    this.stdin.on("end", () => this.kill());
    setImmediate(() => this.send({ type: "ready", protocolVersion: 1, supportedProtocolVersions: [1, 2], maxFrameBytes: 1048576 }));
  }
  send(frame: Frame): void { this.stdout.write(`${JSON.stringify(frame)}\n`); }
  kill = () => {
    if (this.exitCode !== null) return true;
    this.exitCode = 0;
    this.emit("exit", 0, null);
    this.emit("close", 0, null);
    return true;
  };
  finish(): void { this.send({ type: "prompt_result", id: this.promptId, agentInvoked: true, status: "completed", sessionSettled: true }); }
  private receive(command: Frame): void {
    const reply = (data: Frame) => this.send({ id: command.id, type: "response", command: command.type, success: true, data });
    if (command.type === "switch_session" || command.type === "open_session") {
      const file = String(command.sessionPath ?? path.join(String(command.sessionDir), "new.jsonl"));
      this.file = FakeOmp.open.some(other => other !== this && other.exitCode === null && other.file === file) ? `${file}.copy` : file;
      return reply({ cancelled: false });
    }
    if (command.type === "get_state") return reply({ isStreaming: false, isSettled: true, sessionFile: this.file });
    if (command.type === "get_entries") return reply({ entries: [], leafId: null });
    reply({});
    if (command.type !== "prompt") return;
    this.promptId = String(command.id);
    this.send({ type: "agent_start" });
    this.send({ type: "message_end", message: { role: "assistant", content: [{ type: "text", text: `Saved in ${path.basename(this.file)}` }] } });
    if (this.answer()) this.finish();
  }
}

let dir: string, answers: boolean, adapter: OmpRpcAdapter;
const session = (id: string, cwd: string) => `${JSON.stringify({ type: "title", v: 1, title: ` Talk ${id} ` })}\n${JSON.stringify({ type: "session", version: 3, id, cwd })}\n`;
const put = async (name: string, content: string) => {
  await mkdir(path.dirname(path.join(dir, name)), { recursive: true });
  await writeFile(path.join(dir, name), content);
  return path.join(dir, name);
};
const say = (sessionId: string, workspaceOverride = dir) => adapter.sendUserMessage(sessionId, { text: "Hello", files: [], workspaceOverride });

beforeEach(async () => {
  dir = await realpath(await mkdtemp(path.join(os.tmpdir(), "omp-resume-")));
  answers = true;
  FakeOmp.open = [];
  adapter = new OmpRpcAdapter({
    launch: { command: "/nonexistent/omp", args: [] }, workspacePath: dir, stateDir: dir, childEnv: { OMP_CONFIG_DIR: path.join(dir, "home") },
    spawnFn: ((_command: string, _args: string[], options: { cwd: string }) => new FakeOmp(options.cwd, () => answers)) as never,
    killProcessTreeFn: () => {},
  });
});
afterEach(async () => { await adapter.destroy(); await rm(dir, { recursive: true, force: true }); });

it("reads the header behind the title record of omp 19", async () => {
  expect(await readOmpSessionHeader(await put("new.jsonl", session("n-1", "/w")))).toEqual({ id: "n-1", cwd: "/w", title: "Talk n-1" });
  expect(await readOmpSessionHeader(await put("old.jsonl", '{"type":"session","id":"o-1"}\n'))).toEqual({ id: "o-1" });
  expect(await readOmpSessionHeader(await put("cut.jsonl", session("n-1", "/w").split("\n")[0]!))).toBeUndefined();
});

it("resumes a session that an idle conversation still holds open, and goes back to it", async () => {
  await put("omp/sessions/s/held.jsonl", session("held-1", dir));
  expect((await say("s")).text).toBe("Saved in held.jsonl");
  await adapter.validateExternalSession("held-1", { workspaceOverride: dir });
  expect((await say("held-1")).text).toBe("Saved in held.jsonl");
  expect(FakeOmp.open.map(omp => omp.exitCode)).toEqual([0, null]);
  expect((await say("s")).text).toBe("Saved in held.jsonl");
  expect(FakeOmp.open.map(omp => omp.exitCode)).toEqual([0, 0, null]);
});

it("leaves a session alone while another conversation works in it", async () => {
  await put("omp/sessions/s/held.jsonl", session("held-1", dir));
  answers = false;
  const working = say("s");
  await expect.poll(() => FakeOmp.open[0]?.promptId).toBeTruthy();
  answers = true;
  await adapter.validateExternalSession("held-1", { workspaceOverride: dir });
  await expect(say("held-1")).rejects.toThrow("still working in another conversation");
  FakeOmp.open[0]!.finish();
  expect((await working).text).toBe("Saved in held.jsonl");
});

it("does not list the session a side question got when there was none", async () => {
  await put("omp/sessions/tarobot-btw-1/a.jsonl", session("side-1", dir));
  await put("omp/sessions/tarobot-2/b.jsonl", session("own-1", dir));
  await put("home/agent/sessions/tarobot-btw-folder/c.jsonl", session("native-1", dir));
  expect((await adapter.listExternalSessions({ cwd: dir })).map(listed => listed.sessionId).sort()).toEqual(["native-1", "own-1"]);
});

it("accepts every session it lists and opens it in its own folder", async () => {
  const far = path.join(dir, "far");
  await mkdir(far);
  await put("home/agent/sessions/p/a.jsonl", session("far-1", far));
  const [listed] = await adapter.listExternalSessions({ limit: 20 });
  expect(listed).toMatchObject({ sessionId: "far-1", cwd: far, title: "Talk far-1" });
  const adopted = await adapter.validateExternalSession("far-1", { workspaceOverride: dir });
  expect(adopted).toMatchObject({ sessionId: "far-1", cwd: far });
  expect((await say("far-1", far)).text).toBe("Saved in a.jsonl");
  expect(FakeOmp.open[0]!.cwd).toBe(far);
});
