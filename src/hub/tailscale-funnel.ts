import { spawn } from "node:child_process";
import type { AssistantAddressProblem } from "../client-protocol/outside-assistants.js";
import { defaultTailscaleCommands, parseTailscaleServePorts } from "./tailscale-serve.js";

/** Funnel accepts these public ports only. 443 first: some assistants reach no other. */
const FUNNEL_PORTS = [443, 8443, 10_000] as const;
const OUTPUT_LIMIT = 256 * 1024;
const CONSENT_URL = /https:\/\/login\.tailscale\.com\/[A-Za-z0-9/_?=&.%-]+/;

export type FunnelRun = { code: number | null; output: string } | "missing";
export type FunnelRunner = (args: readonly string[], options: { timeoutMs: number; until?: RegExp }) => Promise<FunnelRun>;
export type FunnelStatus = { state: "ready"; url: string } | { state: "off" } | { state: "unavailable"; problem: AssistantAddressProblem };
export type FunnelStart = { state: "ready"; url: string } | { state: "failed"; problem: AssistantAddressProblem; helpUrl?: string };

const record = (value: unknown): Record<string, unknown> | undefined => value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : undefined;
const json = (run: FunnelRun): Record<string, unknown> | undefined => {
  if (run === "missing" || run.code !== 0) return undefined;
  try { return record(JSON.parse(run.output || "{}")); } catch { return undefined; }
};

/** One command of the owner's own Tailscale. `until` ends a command that waits
 * for a decision elsewhere (Funnel prints a page to visit and keeps waiting). */
export function runTailscale(args: readonly string[], options: { timeoutMs: number; until?: RegExp }, commands = defaultTailscaleCommands()): Promise<FunnelRun> {
  const attempt = (command: string): Promise<FunnelRun> => new Promise(resolve => {
    let output = "", settled = false, timer: ReturnType<typeof setTimeout> | undefined;
    const child = spawn(command, [...args], { shell: false, stdio: ["ignore", "pipe", "pipe"], windowsHide: true, detached: process.platform !== "win32" });
    const kill = () => {
      try { if (process.platform !== "win32" && child.pid) process.kill(-child.pid, "SIGKILL"); else child.kill("SIGKILL"); } catch { /* already gone */ }
    };
    const finish = (result: FunnelRun, stop = false) => {
      if (settled) return;
      settled = true; clearTimeout(timer);
      if (stop) kill();
      resolve(result);
    };
    const read = (chunk: Buffer) => {
      output = (output + chunk.toString("utf8")).slice(0, OUTPUT_LIMIT);
      if (options.until?.test(output)) finish({ code: null, output }, true);
    };
    timer = setTimeout(() => finish({ code: null, output }, true), options.timeoutMs);
    child.stdout.on("data", read); child.stderr.on("data", read);
    child.once("error", error => finish((error as NodeJS.ErrnoException).code === "ENOENT" ? "missing" : { code: null, output }));
    child.once("close", code => finish({ code, output }));
  });
  return commands.reduce<Promise<FunnelRun>>(async (before, command) => { const result = await before; return result === "missing" ? attempt(command) : result; }, Promise.resolve("missing"));
}

/** Publishes one loopback address through Tailscale Funnel. It only adds or
 * removes the entry that points at `target`; other Serve entries stay. */
export class TailscaleFunnel {
  constructor(private readonly run: FunnelRunner = (args, options) => runTailscale(args, options)) {}

  private async config(): Promise<{ problem: AssistantAddressProblem } | { serve: Record<string, unknown> }> {
    const status = await this.run(["status", "--json"], { timeoutMs: 4_000 });
    if (status === "missing") return { problem: "not_installed" };
    const node = json(status);
    if (!node || node.BackendState !== "Running") return { problem: "not_running" };
    const serve = await this.run(["serve", "status", "--json"], { timeoutMs: 4_000 });
    const parsed = json(serve);
    return parsed ? { serve: parsed } : { problem: "failed" };
  }
  /** `HOST:PORT` entries open to the internet that lead to `target`. */
  private entries(serve: Record<string, unknown>, target: string): { host: string; port: number }[] {
    const web = record(serve.Web), open = record(serve.AllowFunnel), wanted = new URL(target).origin;
    return Object.entries(web ?? {}).flatMap(([hostPort, config]) => {
      const proxy = record(record(record(config)?.Handlers)?.["/"])?.Proxy, match = /^([a-z0-9.-]+):(\d{1,5})$/i.exec(hostPort);
      if (!match || open?.[hostPort] !== true || typeof proxy !== "string") return [];
      try { return new URL(proxy).origin === wanted ? [{ host: match[1]!.toLowerCase(), port: Number(match[2]) }] : []; } catch { return []; }
    });
  }
  private url(entry: { host: string; port: number }): string { return new URL(`https://${entry.host}:${entry.port}`).origin; }

  async status(target: string): Promise<FunnelStatus> {
    const config = await this.config();
    if ("problem" in config) return { state: "unavailable", problem: config.problem };
    const [entry] = this.entries(config.serve, target).sort((a, b) => FUNNEL_PORTS.indexOf(a.port as 443) - FUNNEL_PORTS.indexOf(b.port as 443));
    return entry ? { state: "ready", url: this.url(entry) } : { state: "off" };
  }
  async start(target: string): Promise<FunnelStart> {
    const config = await this.config();
    if ("problem" in config) return { state: "failed", problem: config.problem };
    const current = this.entries(config.serve, target)[0];
    if (current) return { state: "ready", url: this.url(current) };
    const used = parseTailscaleServePorts(config.serve) ?? new Set<number>();
    const port = FUNNEL_PORTS.find(candidate => !used.has(candidate));
    if (!port) return { state: "failed", problem: "ports_in_use" };
    const result = await this.run(["funnel", "--bg", `--https=${port}`, new URL(target).origin], { timeoutMs: 20_000, until: CONSENT_URL });
    if (result === "missing") return { state: "failed", problem: "not_installed" };
    const consent = CONSENT_URL.exec(result.output)?.[0];
    if (result.code !== 0) return consent ? { state: "failed", problem: "permission_needed", helpUrl: consent }
      : { state: "failed", problem: /not (?:supported|available|allowed)|sandbox|open.source/i.test(result.output) ? "unsupported" : "failed" };
    const after = await this.status(target);
    return after.state === "ready" ? after : { state: "failed", problem: after.state === "unavailable" ? after.problem : "failed" };
  }
  async stop(target: string): Promise<void> {
    const config = await this.config();
    if ("problem" in config) return;
    for (const entry of this.entries(config.serve, target)) await this.run(["funnel", `--https=${entry.port}`, "off"], { timeoutMs: 10_000 });
  }
}
