import { afterEach, expect, it, vi } from "vitest";
import type { AppUpdateCommand, AppUpdateView } from "../../src/client-protocol/app-update.js";
import { AppUpdateAgent, AppWithoutHost, type AgentHost } from "../src/app-update-agent.js";
import { UpdateController, type UpdateBackend, type UpdateOffer } from "../src/update-controller.js";

const cleanups: (() => void)[] = [];
afterEach(() => { while (cleanups.length) cleanups.pop()!(); });
/** The Host of this computer: keeps the request and whatever the App reports. */
function fakeHost(running = 0) {
  const listeners = new Set<() => void>(), reports: Extract<AppUpdateCommand, { action: "report" }>[] = [];
  const state: AgentHost["state"] = { status: "online", appUpdateAvailable: true, appUpdate: { v: 1, seq: 1, version: "1.16.2", kind: "app", appOpen: true, opening: false, running, request: null, app: null } };
  const set = (more: Partial<AppUpdateView>) => { state.appUpdate = { ...state.appUpdate!, ...more }; for (const listener of listeners) listener(); return state.appUpdate; };
  return {
    state, reports, set, running,
    ask: (id: string | null) => set({ request: id ? { id } : null }),
    phases: () => reports.map(item => item.report.phase).filter((phase, index, all) => phase !== all[index - 1]),
    subscribe: (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    async refreshAppUpdate() { return set({ running: this.running }); },
    async appUpdateCommand(command: AppUpdateCommand) {
      if (command.action === "cancel") return set({ request: null });
      if (command.action === "report") { reports.push(command); if (command.finished && command.finished === state.appUpdate!.request?.id) return set({ request: null, app: command.report }); return set({ app: command.report }); }
      return state.appUpdate!;
    },
  };
}
function setup(options: { next?: string | null; running?: number; attempt?: string; install?: () => Promise<void>; download?: () => Promise<void>; noticeOnly?: boolean } = {}) {
  const calls: string[] = [], host = fakeHost(options.running), known = { value: options.attempt ?? null as string | null };
  const offer: UpdateOffer = { version: options.next ?? "1.17.0", body: "Notes", noticeOnly: options.noticeOnly, close: async () => undefined,
    ...(options.noticeOnly ? {} : { download: async progress => { calls.push("download"); progress({ event: "Started", data: { contentLength: 100 } }); progress({ event: "Progress", data: { chunkLength: 62 } }); await options.download?.(); },
      downloadAndInstall: async () => { calls.push("install"); await options.install?.(); } }) };
  const backend: UpdateBackend = { info: async () => ({ configured: true, version: "1.16.2", provider: "github", public: true }), check: async () => { calls.push("check"); return options.next === null ? null : offer; }, restart: async () => undefined };
  const updater = new UpdateController(backend, true);
  const agent = new AppUpdateAgent(updater, { pollMs: 5, reportMs: 0, attempts: { get: () => known.value, set: id => { known.value = id; } } });
  cleanups.push(agent.attach(host));
  return { calls, host, updater, agent, known };
}

it("downloads at once, waits for the running tasks and then installs", async () => {
  const { calls, host, updater, agent, known } = setup({ running: 2 });
  await updater.check(); host.ask("r1");
  await vi.waitFor(() => expect(agent.snapshot()).toEqual({ active: true, waiting: 2 }));
  expect(calls).toEqual(["check", "check", "download"]);
  host.running = 0;
  await vi.waitFor(() => expect(updater.state.phase).toBe("installed"));
  expect(calls).toEqual(["check", "check", "download", "install"]); expect(known.value).toBe("r1");
  expect(host.phases()).toEqual(["available", "checking", "downloading", "waiting", "installing"]);
  expect(host.reports.find(item => item.report.percent === 62)?.report).toMatchObject({ version: "1.16.2", nextVersion: "1.17.0", notes: "Notes" });
  await vi.waitFor(() => expect(host.state.appUpdate!.request).toBeNull());
});

it("never installs without a request", async () => {
  const { calls, host, updater } = setup();
  await updater.check(); host.set({ running: 0 }); await new Promise(resolve => setTimeout(resolve, 20));
  expect(calls).toEqual(["check"]);
});

it("goes on waiting when a task began in the last moment", async () => {
  let tries = 0;
  const context = setup({ install: async () => { if (!tries++) { context.host.running = 1; throw new Error("github_update_host"); } } });
  await context.updater.check(); context.host.ask("r1");
  await vi.waitFor(() => expect(context.agent.snapshot().waiting).toBe(1));
  context.host.running = 0;
  // Nothing was installed: an App that restarts now may still try.
  expect(context.known.value).toBe("");
  await vi.waitFor(() => expect(context.updater.state.phase).toBe("installed"));
  expect([tries, context.known.value]).toEqual([2, "r1"]);
});

it("reports a failure once and ends the request", async () => {
  const { host, updater, agent } = setup({ install: async () => { throw new Error("github_update_permissions"); } });
  await updater.check(); host.ask("r1");
  await vi.waitFor(() => expect(host.state.appUpdate).toMatchObject({ request: null, app: { phase: "failed", error: "github_update_permissions" } }));
  expect(agent.snapshot()).toEqual({ active: false });
  // Asked again, it tries again.
  host.ask("r2");
  await vi.waitFor(() => expect(host.reports.filter(item => item.finished).map(item => item.finished)).toEqual(["r1", "r2"]));
});

it("does not install the same request twice after the restart", async () => {
  const failed = setup({ attempt: "r1" });
  await failed.updater.check(); failed.host.ask("r1");
  await vi.waitFor(() => expect(failed.host.state.appUpdate).toMatchObject({ request: null, app: { phase: "failed", error: "github_update_install" } }));
  expect(failed.calls).not.toContain("install");
  const done = setup({ attempt: "r1", next: null });
  await done.updater.check(); done.host.ask("r1");
  await vi.waitFor(() => expect(done.host.state.appUpdate).toMatchObject({ request: null, app: { phase: "current" } }));
});

it("stops when the owner skips this computer, and keeps the download", async () => {
  const { calls, host, updater, agent } = setup({ running: 1 });
  await updater.check(); host.ask("r1");
  await vi.waitFor(() => expect(agent.snapshot().waiting).toBe(1));
  await agent.skip(); host.running = 0; await new Promise(resolve => setTimeout(resolve, 30));
  expect(calls).not.toContain("install"); expect(updater.state.phase).toBe("ready"); expect(agent.snapshot()).toEqual({ active: false });
  expect(host.state.appUpdate!.app?.phase).toBe("available");
});

it("waits while its Host does not answer instead of taking that for idle", async () => {
  const { calls, host, updater, agent } = setup();
  await updater.check(); host.refreshAppUpdate = async () => { throw new Error("offline"); }; host.ask("r1");
  await vi.waitFor(() => expect(calls).toContain("download")); await new Promise(resolve => setTimeout(resolve, 30));
  expect(calls).not.toContain("install"); expect(agent.snapshot()).toEqual({ active: true });
});

it("tells a Host that came back everything again", async () => {
  const { host, updater } = setup({ next: null });
  await updater.check(); await vi.waitFor(() => expect(host.reports).toHaveLength(1));
  host.state.status = "offline"; host.set({}); host.state.status = "online"; host.set({ app: null });
  await vi.waitFor(() => expect(host.reports).toHaveLength(2));
});

it("leaves an App that cannot replace itself alone", async () => {
  const { calls, host, updater } = setup({ noticeOnly: true });
  await updater.check(); await vi.waitFor(() => expect(host.state.appUpdate!.app?.phase).toBe("manual"));
  host.ask("r1"); await vi.waitFor(() => expect(host.state.appUpdate).toMatchObject({ request: null, app: { phase: "failed", error: "linux_update_notice_only" } }));
  expect(calls).not.toContain("download");
});

it("updates an App that runs no Host on its computer", async () => {
  const { calls, updater, agent } = setup(), own = new AppWithoutHost();
  agent.attach(own); await updater.check();
  await vi.waitFor(() => expect(own.state.appUpdate).toMatchObject({ version: "1.16.2", running: 0, app: { phase: "available", nextVersion: "1.17.0" } }));
  await own.appUpdateCommand({ action: "start" }); expect(own.state.appUpdate.request).not.toBeNull();
  await vi.waitFor(() => expect(updater.state.phase).toBe("installed"));
  expect(calls).toEqual(["check", "check", "download", "install"]);
  await vi.waitFor(() => expect(own.state.appUpdate.request).toBeNull());
});

it("ignores a late skip for the previous App-only update", async () => {
  const own = new AppWithoutHost();
  const first = await own.appUpdateCommand({ action: "start" });
  const cancel = { action: "cancel" as const, requestId: first.request!.id };
  expect((await own.appUpdateCommand(cancel)).request).toBeNull();
  const next = await own.appUpdateCommand({ action: "start" });
  expect((await own.appUpdateCommand(cancel)).request).toEqual(next.request);
});
