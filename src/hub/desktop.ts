import { HostDirectoryError, guardHostDirectory, assertHostStateIntegrity, hostDirectoryState, assertWindowsRuntimeAdmission } from "../host-cli/windows-state-admission.js";
import { desktopTls, desktopTlsFiles, isDesktopManagedTlsCert, desktopLanAddresses, desktopTailscaleAddresses } from "./desktop-tls.js";
import { parseManualTailscaleAddress } from "../client-protocol/network-candidates.js";
import { annotateAndRankRoutes } from "./network-discovery.js";
import { inspectWindowsMobileFirewall } from "./windows-network-check.js";
import { readHubConfig, type HubConfig } from "./config.js";
import { isTailscaleAddress } from "./network.js";
import { desktopNetworkFile } from "./host-routes.js";
import { hostRouteSelfCheckEntrySchema, type HostRouteSelfCheckEntry } from "../client-protocol/host-routes.js";
import { randomBytes } from "node:crypto";
import { chmod, mkdir, readFile, rename, stat, unlink, writeFile } from "node:fs/promises";
import path from "node:path";
import { freeDesktopPort, verifyNetworkRoute } from "./desktop-network.js";
import { fileURLToPath } from "node:url";
import { spawn } from "node:child_process";
import { z } from "zod";
import { pairingSchema } from "../client-protocol/index.js";
import { hubServiceCommand, inspectHubService, drainedStopGuardSchema, type DrainedStopGuard } from "./service.js";
import { withFileMutex, FileMutexTimeoutError } from "../state/file-mutex.js";
import { acquireInstanceLock } from "../state/instance-lock.js";
import { hostNameSchema, hostProfileSchema } from "../client-protocol/host-profile.js";
import { HubDatabase } from "./database.js";
import { defaultHostName, HOST_PROFILE_KEY, HostProfile } from "./host-profile.js";
import { desktopControllerProofSchema } from "./local-controller.js";
import { isCurrentHostRuntime } from "../host-cli/foreground.js";
import type { DesktopStartIssue } from "../client-protocol/desktop-runtime.js";
import type { DrainBlocker } from "../gateway/control.js";

function extractRouteConflict(error: unknown): HostRouteSelfCheckEntry | undefined {
  if (!error || typeof error !== "object" || !("check" in error)) return undefined;
  const parsed = hostRouteSelfCheckEntrySchema.safeParse((error as { check?: unknown }).check);
  return parsed.success && parsed.data.conflict ? parsed.data : undefined;
}

const actionSchema = z.enum(["status", "start", "resume", "stop", "pair", "pair-challenge", "network", "tailscale"]);
const startSchema = z.object({ hostName: hostNameSchema.optional() }).strict();
async function existingHostName(directory: string): Promise<string> {
  const file = path.join(directory, "hub.sqlite");
  const exists = await stat(file).then(() => true, (error: NodeJS.ErrnoException) => { if (error.code === "ENOENT") return false; throw error; });
  if (!exists) return defaultHostName();
  // Opening the welcome page or resuming a disabled host must not create a
  // database, migrate its schema, or overwrite its saved name.
  const db = await HubDatabase.snapshot(file);
  try {
    const row = await db.get<{ value: string }>("SELECT value FROM meta WHERE key=?", [HOST_PROFILE_KEY]);
    return row ? hostProfileSchema.parse(JSON.parse(row.value)).name : defaultHostName();
  } finally { await db.close(); }
}
type Networks = { lan: boolean; tailscale: boolean };
const MANUAL_TAILSCALE_ADDRESS_FILE = "desktop-tailscale-address.json";
const TOLERATED_PORT_ALLOCATION_CODES = new Set([
  "EADDRNOTAVAIL",
  "ENODEV",
  "ENETUNREACH",
  "EAFNOSUPPORT",
  "EACCES",
  "EADDRINUSE",
]);

export type DesktopRuntimeTlsListener = HubConfig["tlsListeners"][number] & {
  managed?: boolean;
  manualTailscale?: boolean;
};

function manualTailscaleAddressFile(directory: string): string {
  return path.join(directory, MANUAL_TAILSCALE_ADDRESS_FILE);
}

function parseSavedPort(raw: string | Buffer | undefined): number | undefined {
  if (raw === undefined) return undefined;
  try {
    const parsed: unknown = JSON.parse(typeof raw === "string" ? raw : raw.toString("utf8"));
    return typeof parsed === "number" && Number.isInteger(parsed) && parsed >= 1 && parsed <= 65535
      ? parsed
      : undefined;
  } catch {
    return undefined;
  }
}

function parseSavedPortStrict(raw: string | Buffer): number {
  const parsed: unknown = JSON.parse(typeof raw === "string" ? raw : raw.toString("utf8"));
  if (typeof parsed === "number" && Number.isInteger(parsed) && parsed >= 1 && parsed <= 65535) {
    return parsed;
  }
  throw new Error("desktop_network_port_invalid");
}

async function readSavedDesktopNetworkPortStrict(directory: string): Promise<number | undefined> {
  const file = path.join(directory, "desktop-network-port.json");
  let raw: string;
  try {
    raw = await readFile(file, "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return undefined;
    throw error;
  }
  return parseSavedPortStrict(raw);
}

export function manualTailscaleTlsListener(
  directory: string,
  port: number,
): DesktopRuntimeTlsListener & { managed: true; manualTailscale: true } {
  return {
    host: "127.0.0.1",
    exposure: "private",
    port,
    tls: desktopTlsFiles(directory, "tailscale-manual"),
    managed: true,
    manualTailscale: true,
  };
}

/** Read the saved manual Tailscale address alongside its constructed runtime
 * listener. Never reads or mutates config.json. */
export async function configuredManualTailscaleEntry(
  directory: string,
): Promise<{
  address: string;
  listener: DesktopRuntimeTlsListener & { managed: true; manualTailscale: true };
} | undefined> {
  const manualAddress = await readManualTailscaleAddress(directory);
  if (!manualAddress) return undefined;
  const port = await readSavedDesktopNetworkPortStrict(directory);
  if (!port) return undefined;
  return {
    address: manualAddress,
    listener: manualTailscaleTlsListener(directory, port),
  };
}

/** Construct the runtime-only manual Tailscale listener from its saved address
 * and port files. Never reads or mutates config.json. */
export async function configuredManualTailscaleListener(
  directory: string,
): Promise<(DesktopRuntimeTlsListener & { managed: true; manualTailscale: true }) | undefined> {
  return (await configuredManualTailscaleEntry(directory))?.listener;
}

async function readManualTailscaleAddress(directory: string): Promise<string | undefined> {
  let raw: string;
  try {
    raw = await readFile(manualTailscaleAddressFile(directory), "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return undefined;
    throw error;
  }
  try {
    const parsed: unknown = JSON.parse(raw);
    return typeof parsed === "string" ? parseManualTailscaleAddress(parsed) : undefined;
  } catch {
    return undefined;
  }
}

async function writeFileAtomic(file: string, content: string | Buffer): Promise<void> {
  const tempFile = path.join(
    path.dirname(file),
    `.${path.basename(file)}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`,
  );
  await writeFile(tempFile, content, { mode: 0o600 });
  try {
    await chmod(tempFile, 0o600).catch(() => undefined);
    await rename(tempFile, file);
  } catch (error) {
    await unlink(tempFile).catch(() => undefined);
    throw error;
  }
}

async function writeManualTailscaleAddress(directory: string, address: string | undefined): Promise<void> {
  const file = manualTailscaleAddressFile(directory);
  if (address === undefined) {
    await unlink(file).catch((error: NodeJS.ErrnoException) => {
      if (error.code !== "ENOENT") throw error;
    });
    return;
  }
  const serialized = `${JSON.stringify(address)}\n`;
  const current = await readFile(file, "utf8").catch((error: NodeJS.ErrnoException) => {
    if (error.code === "ENOENT") return undefined;
    throw error;
  });
  if (current === serialized) return;
  await writeFileAtomic(file, serialized);
}

async function readOptionalSnapshot(file: string): Promise<Buffer | undefined> {
  try {
    return await readFile(file);
  } catch (error) {
    if ((error as NodeJS.ErrnoException)?.code === "ENOENT") return undefined;
    throw error;
  }
}

async function restoreFileSnapshot(file: string, previous: Buffer | undefined): Promise<void> {
  if (previous !== undefined) {
    await writeFileAtomic(file, previous);
    return;
  }
  await unlink(file).catch((error: NodeJS.ErrnoException) => {
    if (error.code !== "ENOENT") throw error;
  });
}

async function enabledNetworks(directory: string, config: HubConfig): Promise<Networks> {
  const serverCert = desktopTlsFiles(directory, "server").cert;
  const owned = config.tlsListeners.filter(listener => listener.tls.cert === serverCert);
  const enabled = async (mode: keyof Networks) => owned.some(listener => isTailscaleAddress(listener.host) === (mode === "tailscale")) || await readFile(desktopNetworkFile(directory, mode), "utf8").then(v => v.trim() === "true", () => false);
  return { lan: await enabled("lan"), tailscale: await enabled("tailscale") };
}
async function saveNetworks(
  directory: string,
  modes: Networks,
  options?: { disableOfficialTailscale?: boolean },
) {
  for (const mode of ["lan", "tailscale"] as const) {
    const file = desktopNetworkFile(directory, mode);
    if (modes[mode]) {
      if (!await readFile(file, "utf8").then(value => value.trim() === "true", () => false)) {
        await writeFile(file, "true\n", { mode: 0o600 });
      }
    } else if (mode === "tailscale" && options?.disableOfficialTailscale) {
      if (!await readFile(file, "utf8").then(value => value.trim() === "false", () => false)) {
        await writeFile(file, "false\n", { mode: 0o600 });
      }
    }
  }
}
function networkAddresses(modes: Networks) { return [...new Set([...(modes.lan ? desktopLanAddresses() : []), ...(modes.tailscale ? desktopTailscaleAddresses() : [])])]; }
function listeners(addresses: string[], port: number, tls: { cert: string; key: string }): HubConfig["tlsListeners"] {
  return addresses.map(host => ({ host, exposure: isTailscaleAddress(host) ? "private" : "public", port, tls: { cert: tls.cert, key: tls.key } }));
}
async function networkPort(
  directory: string,
  addresses: string[],
  existing?: number,
  options?: {
    reallocate?: boolean;
    manualConfig?: Pick<HubConfig, "port" | "instancePort" | "edgePort">;
    strictSavedPort?: { loaded: true; port: number | undefined };
  },
): Promise<number> {
  const file = path.join(directory, "desktop-network-port.json");
  const saved: unknown = options?.strictSavedPort
    ? options.strictSavedPort.port
    : await readFile(file, "utf8").then((text) => JSON.parse(text), () => undefined);
  const validSaved = Number.isInteger(saved) && Number(saved) > 0 && Number(saved) < 65536 ? Number(saved) : undefined;
  const manual = options?.manualConfig;
  const probeAddresses = manual ? [...new Set([...addresses, "127.0.0.1"])] : addresses;
  const reservedPorts = manual
    ? [manual.port, manual.instancePort, ...(manual.edgePort !== undefined ? [manual.edgePort] : [])]
    : [];
  let port: number;
  if (options?.reallocate) {
    const exclude = new Set<number>([
      ...reservedPorts,
      ...(existing !== undefined ? [existing] : []),
      ...(validSaved !== undefined ? [validSaved] : []),
    ]);
    port = manual
      ? await freeDesktopPort(probeAddresses, exclude, { explicitRange: true })
      : exclude.size
        ? await freeDesktopPort(probeAddresses, exclude)
        : await freeDesktopPort(probeAddresses);
  } else {
    const current = existing ?? validSaved;
    if (current !== undefined) {
      port = current;
    } else if (manual) {
      port = await freeDesktopPort(probeAddresses, new Set<number>(reservedPorts), { explicitRange: true });
    } else {
      port = await freeDesktopPort(probeAddresses);
    }
  }
  if (saved !== port) {
    if (options?.strictSavedPort || manual) await writeFileAtomic(file, JSON.stringify(port));
    else await writeFile(file, JSON.stringify(port), { mode: 0o600 });
  }
  return port;
}

interface PlannedManagedTlsListeners {
  port: number | undefined;
  managedListeners: DesktopRuntimeTlsListener[];
  tlsListeners: HubConfig["tlsListeners"];
  serverTls: Awaited<ReturnType<typeof desktopTls>> | undefined;
  manualTls: Awaited<ReturnType<typeof desktopTls>> | undefined;
  renewed: boolean;
}

async function prepareManagedTlsListeners(
  directory: string,
  config: HubConfig,
  serverAddresses: string[],
  manualAddress: string | undefined,
  options?: {
    reallocatePort?: boolean;
    toleratePortAllocationError?: boolean;
    strictPortRead?: boolean;
    skipPortFile?: boolean;
  },
): Promise<PlannedManagedTlsListeners> {
  const serverCertPath = desktopTlsFiles(directory, "server").cert;
  const existingServer = config.tlsListeners.filter((listener) => listener.tls.cert === serverCertPath);
  const retainedServer = manualAddress !== undefined
    ? existingServer.filter((listener) => !isTailscaleAddress(listener.host))
    : existingServer;
  const unrelated = config.tlsListeners.filter((listener) => !isDesktopManagedTlsCert(directory, listener.tls.cert));
  const useStrictPort = Boolean(options?.strictPortRead || manualAddress !== undefined);
  const strictSavedPort = options?.skipPortFile
    ? undefined
    : useStrictPort
      ? await readSavedDesktopNetworkPortStrict(directory)
      : undefined;
  const existingPort = existingServer[0]?.port ?? strictSavedPort;

  const needsPort = serverAddresses.length > 0
    || manualAddress !== undefined
    || (Boolean(options?.reallocatePort) && retainedServer.length > 0);
  if (!needsPort) {
    return {
      port: existingPort,
      managedListeners: retainedServer,
      tlsListeners: [...unrelated, ...retainedServer],
      serverTls: undefined,
      manualTls: undefined,
      renewed: false,
    };
  }

  const port = options?.skipPortFile
    ? existingPort
    : await networkPort(directory, serverAddresses, existingPort, {
        ...(options?.reallocatePort ? { reallocate: true } : {}),
        ...(manualAddress !== undefined ? { manualConfig: config } : {}),
        ...(useStrictPort ? { strictSavedPort: { loaded: true, port: strictSavedPort } } : {}),
      }).catch((error: NodeJS.ErrnoException) => {
        if (options?.toleratePortAllocationError && TOLERATED_PORT_ALLOCATION_CODES.has(error.code ?? "")) {
          return undefined;
        }
        throw error;
      });

  if (port === undefined) {
    const retainedManual = manualAddress !== undefined && existingPort !== undefined
      ? [manualTailscaleTlsListener(directory, existingPort)]
      : [];
    return {
      port: undefined,
      managedListeners: [...retainedServer, ...retainedManual],
      tlsListeners: [...unrelated, ...retainedServer],
      serverTls: undefined,
      manualTls: undefined,
      renewed: false,
    };
  }

  const serverTls = serverAddresses.length > 0 ? await desktopTls(directory, serverAddresses) : undefined;
  const nextServerListeners = serverTls
    ? listeners(serverAddresses, port, serverTls)
    : retainedServer.map((listener) => (listener.port === port ? listener : { ...listener, port }));

  const manualTls = manualAddress !== undefined
    ? await desktopTls(directory, [manualAddress], "tailscale-manual")
    : undefined;
  const nextManualListeners: DesktopRuntimeTlsListener[] = manualTls
    ? [manualTailscaleTlsListener(directory, port)]
    : [];

  return {
    port,
    managedListeners: [...nextServerListeners, ...nextManualListeners],
    tlsListeners: [...unrelated, ...nextServerListeners],
    serverTls,
    manualTls,
    renewed: Boolean(serverTls?.renewed || manualTls?.renewed),
  };
}

/** The running host retries opted-in networks after boot/wake and renews leaves
 * under the existing desktop mutex. A UI start/stop holding that mutex wins. */
export async function refreshDesktopHostNetworks(
  directory: string,
  apply: (listeners: DesktopRuntimeTlsListener[]) => Promise<void>,
  stopped: () => boolean = () => false,
): Promise<void> {
  try {
    await withFileMutex(path.join(directory, "desktop-start"), async () => {
      if (stopped()) return;
      const config = await readHubConfig(directory);
      const modes = await enabledNetworks(directory, config);
      const manualAddress = await readManualTailscaleAddress(directory);
      if (manualAddress !== undefined) modes.tailscale = false;
      const hasManualCert = await stat(desktopTlsFiles(directory, "tailscale-manual").cert).then(
        () => true,
        (error: NodeJS.ErrnoException) => {
          if (error.code === "ENOENT") return false;
          throw error;
        },
      );
      if (!modes.lan && !modes.tailscale && !manualAddress && !hasManualCert) return;
      const addresses = networkAddresses(modes);
      const planned = await prepareManagedTlsListeners(directory, config, addresses, manualAddress);
      if (stopped()) return;
      // Migrate legacy opt-in state before dropping temporarily absent endpoints.
      await saveNetworks(directory, modes, { disableOfficialTailscale: manualAddress !== undefined });
      await apply(planned.managedListeners);
      if (stopped()) return;
      if (JSON.stringify(planned.tlsListeners) !== JSON.stringify(config.tlsListeners)) {
        await writeFile(path.join(directory, "config.json"), JSON.stringify({ ...config, tlsListeners: planned.tlsListeners }), { mode: 0o600 });
      }
    }, { waitTimeoutMs: 1000 });
  } catch (error) { if (!(error instanceof FileMutexTimeoutError)) throw error; }
}
export type { DesktopStartIssue };
/** Explicit start (issue #63): a database written by a newer schema than this
 * runtime supports is reported before any Hub is started. An older one is
 * upgraded by the Hub itself, as on any App upgrade. */
async function explicitStartIssue(directory: string, entrypoint: string): Promise<DesktopStartIssue | undefined> {
  if (!await stat(path.join(directory, "hub.sqlite")).then(() => true, (error: NodeJS.ErrnoException) => { if (error.code === "ENOENT") return false; throw error; })) return undefined;
  const selected = await (await import("../host-cli/update.js")).resolveHostRuntime(directory, entrypoint);
  try { await (await import("../host-cli/schema-guard.js")).assertHostRuntimeCompatible(directory, selected.entrypoint, { allowMigration: true }); }
  catch (error) {
    const incompatible = error instanceof Error && /^host_schema_incompatible:(\d+):runtime_(\d+)-(\d+)$/.exec(error.message);
    if (incompatible) return { code: "schema_incompatible", schema: Number(incompatible[1]), minHubSchema: Number(incompatible[2]), maxHubSchema: Number(incompatible[3]) };
    throw error;
  }
  return undefined;
}
/** Work that a restart of this computer's host would interrupt. No Bot counted:
 * other work, or a host that cannot prove it is idle. */
export type DesktopHostBusy = { bots: number; needsAnswer: boolean };
class DesktopHostBusyError extends Error { constructor(readonly busy: DesktopHostBusy) { super("desktop_host_busy"); } }
/** Restarts only an idle host. The drain lease closes the gap between looking
 * and stopping; running work is reported, and nothing about it changes. */
function idleRestart(directory: string) {
  let drainId: string | undefined, lease: { stop(): void; check(): void } | undefined;
  return {
    async before(): Promise<DrainedStopGuard | undefined> {
      const { waitForHostIdle, keepHostDrainLease, captureDrainedStopGuard } = await import("../host-cli/lifecycle.js");
      try {
        drainId = await waitForHostIdle(directory, 30_000, undefined, 2000);
        lease = drainId ? keepHostDrainLease(directory, drainId) : undefined;
        const guard = await captureDrainedStopGuard(directory, drainId);
        lease?.check(); return guard;
      } catch (error) {
        if (!error || typeof error !== "object" || !("code" in error) || !["host_drain_busy", "host_drain_owned", "host_drain_unsupported"].includes(String(error.code))) throw error;
        const blockers = ("blockers" in error && Array.isArray(error.blockers) ? error.blockers as DrainBlocker[] : []).filter(item => item.type !== "worker");
        throw new DesktopHostBusyError({ bots: new Set(blockers.map(item => item.botId)).size, needsAnswer: blockers.some(item => ["approval", "async_question", "native_choice"].includes(item.type)) });
      }
    },
    /** A restarted host knows nothing of this lease; one that stayed resumes work. */
    async finish(): Promise<void> {
      lease?.stop();
      if (drainId) await inspectHubService(directory, "drain-cancel", { drainId }).catch(() => undefined);
    },
  };
}
/** Called by native desktop IPC and the local host CLI. No public HTTP bootstrap or
 * first-device auto-approval: owning the local OS account is the authority. */
export interface DesktopHostNetworkHooks {
  selectAddress?: (addresses: readonly string[]) => string;
  beforeRestart?: () => Promise<DrainedStopGuard | undefined>;
}
export async function desktopHost(action: string, directory: string, entrypoint: string, input?: unknown, networkHooks?: DesktopHostNetworkHooks) {
  const command = actionSchema.parse(action);
  try {
    await guardHostDirectory(directory, command === "stop");
    if (command !== "stop") await assertHostStateIntegrity(directory);
  } catch (error) {
    if ((command === "status" || command === "resume") && error instanceof HostDirectoryError) {
      // A blocked launch is not proof that an already-running host is stopped.
      if (["conflict", "shadow_only", "incomplete"].includes(error.issue)) {
        try { await guardHostDirectory(directory, true); return { available: true, ...await inspectHubService(directory), directoryState: error.issue }; }
        catch { /* No authenticated live status; do not guess an identity. */ }
      }
      return { available: true, running: false as const, directoryState: error.issue };
    }
    throw error;
  }
  const directoryState = await hostDirectoryState(directory);
  const setup = command === "start" ? startSchema.parse(input ?? {}) : undefined;
  const rawStopOptions = ["stop", "network", "tailscale"].includes(command)
    ? z.object({
        drainedStop: drainedStopGuardSchema.optional(),
        requireDrained: z.boolean().optional(),
        force: z.boolean().optional(),
        reallocatePort: z.boolean().optional(),
        ifBusy: z.literal("report").optional(),
        tailscaleAddress: z.string().optional(),
      }).strict().parse(input ?? {})
    : {};
  if (rawStopOptions.force && command !== "stop") throw new Error("host_force_only_explicit_stop");
  if (rawStopOptions.reallocatePort && command === "stop") throw new Error("host_reallocate_port_only_network");
  if (rawStopOptions.ifBusy && command === "stop") throw new Error("host_if_busy_only_network");
  if (rawStopOptions.tailscaleAddress !== undefined && command !== "tailscale") throw new Error("host_tailscale_address_only_tailscale");
  const requestedTailscaleAddress = rawStopOptions.tailscaleAddress !== undefined
    ? parseManualTailscaleAddress(rawStopOptions.tailscaleAddress)
    : undefined;
  if (rawStopOptions.tailscaleAddress !== undefined && !requestedTailscaleAddress) {
    throw new Error("desktop_host_invalid_tailscale_address");
  }
  const { reallocatePort, ifBusy, tailscaleAddress: _tailscaleAddress, ...stopOptions } = rawStopOptions;
  const enabledFile = path.join(directory, "desktop-enabled.json");
  if (command === "status") return { available: true, ...(directoryState === "missing" ? { directoryState } : {}), ...await inspectHubService(directory), hostName: await existingHostName(directory) };
  // Resume of a host without the enabled flag never starts anything; it reports
  // a Hub that is nevertheless running (an explicit start whose Hub came up
  // after its readiness wait, before the flag was saved).
  const stoppedResume = async () => {
    const live = directoryState === "missing" ? { running: false as const } : await inspectHubService(directory).catch(() => ({ running: false as const }));
    return { available: true, ...(live.running ? live : { running: false as const }), directoryState, hostEnabled: false, hostName: await existingHostName(directory) };
  };
  if (command === "resume" && !await readFile(enabledFile).then(() => true, (error: NodeJS.ErrnoException) => { if (error.code === "ENOENT") return false; throw error; })) return stoppedResume();
  if (command === "stop") {
    if (directoryState === "missing") return { available: true, running: false as const, directoryState };
    return withFileMutex(path.join(directory, "desktop-start"), async () => {
      if ((await (await import("../host-cli/service-manager.js")).managedServiceStatus(directory)).configured) {
        // The manager disarms supervision before issuing the guarded stop. Old
        // Windows launchers interpret an early false flag as an unguarded stop.
        await hubServiceCommand("stop", directory, entrypoint, stopOptions);
        return { available: true, ...await inspectHubService(directory), hostName: await existingHostName(directory) };
      }
      const previousEnabled = await readFile(enabledFile, "utf8").catch(() => "false\n");
      await writeFile(enabledFile, "false\n", { mode: 0o600 });
      try { await hubServiceCommand("stop", directory, entrypoint, stopOptions); }
      catch (error) {
        if (error && typeof error === "object" && "stopRejected" in error && error.stopRejected === true) await writeFile(enabledFile, previousEnabled, { mode: 0o600 });
        throw error;
      }
      // Only an explicit start re-enables it (App action or `tarobot start`).
      return { available: true, ...await inspectHubService(directory), hostEnabled: false, hostName: await existingHostName(directory) };
    });
  }
  if (command === "resume" && (await readFile(enabledFile, "utf8")).trim() !== "true") return stoppedResume();
  if (command === "start" || command === "resume") {
    // Initialize only through the shared, admitted setup path. In particular,
    // never leave a DB for a child Hub to invent an identity for.
    if (command === "start" && directoryState !== "ready") await (await import("../host-cli/setup.js")).initializeHost(directory, setup?.hostName ?? defaultHostName());
    if (process.platform === "darwin" && directoryState === "ready") {
      // A DMG copy does not run the in-App installer handshake. Reuse its guarded
      // lifecycle before pairing; this acquires desktop-start itself, never nest it.
      const { desktopUpdateSession } = await import("./desktop-update.js");
      const recovery = await desktopUpdateSession({ directory, entrypoint, signal: AbortSignal.timeout(60_000),
        ready() {}, finished: Promise.resolve(), timeoutMs: 1000, reconcileInstalled: true })
        .catch(error => ({ runtimeIssue: error instanceof FileMutexTimeoutError || error instanceof Error && /^hub_control_(?:timeout|closed)$/.test(error.message)
          ? "runtime_waiting" as const : "runtime_recovery_failed" as const }));
      if ("runtimeIssue" in recovery) return { available: true, ...await inspectHubService(directory), hostName: await existingHostName(directory), runtimeIssue: recovery.runtimeIssue };
    }
    if (command === "resume") {
      // Fast path: when the Hub is already running, resume has nothing to start
      // or mutate. Return immediately without taking the desktop-start file
      // mutex (which spawns two PowerShell process-epoch checks on Windows on
      // every 60 s recovery interval).
      const live = await inspectHubService(directory).catch(() => ({ running: false as const }));
      if (live.running) return { available: true, ...live, hostName: await existingHostName(directory) };
    }
    await mkdir(directory, { recursive: true, mode: 0o700 }); await chmod(directory, 0o700);
    return withFileMutex(path.join(directory, "desktop-start"), async () => {
      const manager = await (await import("../host-cli/service-manager.js")).managedServiceStatus(directory);
      const supervised = manager.configured;
      // Stop and resume share this mutex. Recheck intent after waiting; resume
      // never re-enables the host. Installed OS managers own their recovery and
      // must not be rearmed by a UI timer racing a service stop/uninstall.
      if (command === "resume" && (supervised || (await readFile(enabledFile, "utf8").catch(() => "false")).trim() !== "true")) return { available: true, ...await inspectHubService(directory), hostName: await existingHostName(directory) };
      if (command === "start" && !supervised && !(await inspectHubService(directory)).running) {
        const startIssue = await explicitStartIssue(directory, entrypoint);
        if (startIssue) return { available: true, running: false as const, directoryState, hostEnabled: (await readFile(enabledFile, "utf8").catch(() => "false")).trim() === "true", hostName: await existingHostName(directory), startIssue };
      }
      const config = path.join(directory, "config.json");
      if (!await readFile(config).then(() => true, (error: NodeJS.ErrnoException) => { if (error.code === "ENOENT") return false; throw error; })) {
        const port = await freeDesktopPort(); let instancePort = await freeDesktopPort(); while (instancePort === port) instancePort = await freeDesktopPort();
        await writeFile(config, JSON.stringify({ host: "127.0.0.1", port, instancePort }), { mode: 0o600, flag: "wx" });
      }
      if (!supervised && !(await inspectHubService(directory)).running) {
        const settings = await readHubConfig(directory);
        const modes = await enabledNetworks(directory, settings);
        const savedManualAddress = await readManualTailscaleAddress(directory).catch(() => {
          console.error(`[${new Date().toISOString()}] Hub: manual_tailscale_address_read_failed`);
          return undefined;
        });
        if (savedManualAddress !== undefined) modes.tailscale = false;
        let manualAddress = savedManualAddress;
        let manualPortReadFailed = false;
        if (manualAddress !== undefined) {
          try {
            await readSavedDesktopNetworkPortStrict(directory);
          } catch {
            console.error(`[${new Date().toISOString()}] Hub: manual_tailscale_port_read_failed`);
            manualAddress = undefined;
            manualPortReadFailed = true;
          }
        }
        const hadManualListener = settings.tlsListeners.some(
          listener => listener.tls.cert === desktopTlsFiles(directory, "tailscale-manual").cert,
        );
        if (modes.lan || modes.tailscale || manualAddress || hadManualListener) {
          // Retain each opted-in endpoint even if its interface is unavailable.
          const addresses = networkAddresses(modes);
          const planned = await prepareManagedTlsListeners(directory, settings, addresses, manualAddress, {
            toleratePortAllocationError: true,
            ...(manualPortReadFailed ? { skipPortFile: true } : {}),
          });
          // Stale Wi-Fi or VPN addresses must not prevent local desktop startup.
          await saveNetworks(directory, modes, { disableOfficialTailscale: savedManualAddress !== undefined });
          if (JSON.stringify(planned.tlsListeners) !== JSON.stringify(settings.tlsListeners)) {
            settings.tlsListeners = planned.tlsListeners;
            await writeFile(config, JSON.stringify(settings), { mode: 0o600 });
          }
        }
      }
      let hostName: string;
      if (await stat(path.join(directory, "hub.sqlite")).then(() => true, (error: NodeJS.ErrnoException) => { if (error.code === "ENOENT") return false; throw error; })) hostName = await existingHostName(directory);
      else {
        const lock = await acquireInstanceLock(directory);
        try {
          const db = await HubDatabase.open(directory);
          try { hostName = (await new HostProfile(db, setup?.hostName).read()).name; }
          finally { await db.close(); }
        } finally { await lock.release(); }
      }
      await hubServiceCommand("start", directory, entrypoint);
      const status = await inspectHubService(directory);
      if (!status.running) throw new Error("desktop_host_start_failed");
      if (command === "start") await writeFile(enabledFile, "true\n", { mode: 0o600 });
      return { available: true, ...status, hostName };
    });
  }
  if (command === "network" || command === "tailscale") {
    return withFileMutex(path.join(directory, "desktop-start"), async () => {
      const config = await readHubConfig(directory);
      const modes = await enabledNetworks(directory, config);
      const configFile = path.join(directory, "config.json");
      const portFile = path.join(directory, "desktop-network-port.json");
      const manualFile = manualTailscaleAddressFile(directory);
      const lanEnabledFile = desktopNetworkFile(directory, "lan");
      const tailscaleEnabledFile = desktopNetworkFile(directory, "tailscale");
      const serverFiles = desktopTlsFiles(directory, "server");
      const manualFiles = desktopTlsFiles(directory, "tailscale-manual");

      // Snapshot all files before mutating anything; abort on any non-ENOENT read error.
      const previousConfig = await readFile(configFile);
      const previousListeners = JSON.stringify(config.tlsListeners);
      const previousManualFile = await readOptionalSnapshot(manualFile);
      const savedManualAddress = (() => {
        if (!previousManualFile) return undefined;
        try {
          const parsed: unknown = JSON.parse(previousManualFile.toString("utf8"));
          return typeof parsed === "string" ? parseManualTailscaleAddress(parsed) : undefined;
        } catch {
          return undefined;
        }
      })();
      if (savedManualAddress !== undefined) modes.tailscale = false;
      const previousPortFile = savedManualAddress !== undefined
        ? await readOptionalSnapshot(portFile)
        : await readFile(portFile).catch(() => undefined);
      if (savedManualAddress !== undefined && previousPortFile !== undefined) {
        parseSavedPortStrict(previousPortFile);
      }
      const previousLanEnabled = await readOptionalSnapshot(lanEnabledFile);
      const previousTailscaleEnabled = await readOptionalSnapshot(tailscaleEnabledFile);
      const previousServerCert = await readOptionalSnapshot(serverFiles.cert);
      const previousServerKey = await readOptionalSnapshot(serverFiles.key);
      const previousManualCert = await readOptionalSnapshot(manualFiles.cert);
      const previousManualKey = await readOptionalSnapshot(manualFiles.key);

      let serverAddresses: string[];
      let desiredManualAddress: string | undefined;
      let selected: string[];
      let isManualRoute = false;

      if (command === "network") {
        modes.lan = true;
        const lanCandidates = desktopLanAddresses();
        if (!lanCandidates.length) throw new Error("desktop_host_no_lan");
        selected = [...lanCandidates];
        desiredManualAddress = savedManualAddress;
        serverAddresses = [...new Set([...lanCandidates, ...(modes.tailscale ? desktopTailscaleAddresses() : [])])];
      } else {
        const officialTailscale = desktopTailscaleAddresses();
        if (officialTailscale.length > 0) {
          if (requestedTailscaleAddress !== undefined) {
            const matchedOfficial = officialTailscale.find(host => host.toLowerCase() === requestedTailscaleAddress);
            if (!matchedOfficial) throw new Error("desktop_host_tailscale_interface_present");
            selected = [matchedOfficial];
          } else {
            selected = [...officialTailscale];
          }
          modes.tailscale = true;
          desiredManualAddress = undefined;
          serverAddresses = [...new Set([...(modes.lan ? desktopLanAddresses() : []), ...officialTailscale])];
        } else {
          const manualTarget = requestedTailscaleAddress ?? savedManualAddress;
          if (!manualTarget) throw new Error("desktop_host_no_tailscale");
          selected = [manualTarget];
          modes.tailscale = false;
          desiredManualAddress = manualTarget;
          serverAddresses = [...new Set([...(modes.lan ? desktopLanAddresses() : [])])];
          isManualRoute = true;
        }
      }

      if (networkHooks?.selectAddress) {
        const address = networkHooks.selectAddress(selected);
        if (!selected.includes(address)) throw new Error("desktop_host_invalid_network_address");
        selected = [address];
      }

      const previousServerPort = config.tlsListeners.find((l) => l.tls.cert === serverFiles.cert)?.port;
      const previousEffectivePort = previousServerPort ?? parseSavedPort(previousPortFile);

      const restoreAllSnapshots = async () => {
        await writeFileAtomic(configFile, previousConfig);
        await restoreFileSnapshot(portFile, previousPortFile);
        await restoreFileSnapshot(manualFile, previousManualFile);
        await restoreFileSnapshot(lanEnabledFile, previousLanEnabled);
        await restoreFileSnapshot(tailscaleEnabledFile, previousTailscaleEnabled);
        await restoreFileSnapshot(serverFiles.cert, previousServerCert);
        await restoreFileSnapshot(serverFiles.key, previousServerKey);
        await restoreFileSnapshot(manualFiles.cert, previousManualCert);
        await restoreFileSnapshot(manualFiles.key, previousManualKey);
      };

      let planned: PlannedManagedTlsListeners;
      try {
        planned = await prepareManagedTlsListeners(directory, config, serverAddresses, desiredManualAddress, {
          ...(reallocatePort ? { reallocatePort: true } : {}),
          ...(savedManualAddress !== undefined ? { strictPortRead: true } : {}),
        });
      } catch (error) {
        await restoreAllSnapshots();
        throw error;
      }

      const port = planned.port!;
      config.tlsListeners = planned.tlsListeners;
      const configChanged = JSON.stringify(config.tlsListeners) !== previousListeners;
      const needsRestart = planned.renewed
        || configChanged
        || desiredManualAddress !== savedManualAddress
        || port !== previousEffectivePort;

      if (needsRestart) {
        let restartAttempted = false;
        const idle = ifBusy && !networkHooks?.beforeRestart ? idleRestart(directory) : undefined, beforeRestart = networkHooks?.beforeRestart ?? idle?.before;
        try {
          // CLI callers acquire their drain lease only after the locked
          // listener/certificate comparison proves a restart is necessary.
          const restartOptions = beforeRestart ? { ...stopOptions, drainedStop: await beforeRestart(), requireDrained: true } : stopOptions;
          await saveNetworks(directory, modes, { disableOfficialTailscale: desiredManualAddress !== undefined });
          await writeManualTailscaleAddress(directory, desiredManualAddress);
          if (configChanged) {
            await writeFile(configFile, JSON.stringify(config), { mode: 0o600 });
          }
          restartAttempted = true;
          await hubServiceCommand("restart", directory, entrypoint, restartOptions);
        }
        catch (error) {
          // A failed network change or busy host must restore every snapshot byte-for-byte.
          await restoreAllSnapshots();
          if (restartAttempted && !(error && typeof error === "object" && "drainedStopFailure" in error)) await hubServiceCommand("start", directory, entrypoint);
          if (error instanceof DesktopHostBusyError) return { available: true, ...await inspectHubService(directory), busy: error.busy };
          throw error;
        } finally { await idle?.finish(); }
      } else {
        try {
          await saveNetworks(directory, modes, { disableOfficialTailscale: desiredManualAddress !== undefined });
          await writeManualTailscaleAddress(directory, desiredManualAddress);
          await hubServiceCommand("start", directory, entrypoint);
        } catch (error) {
          await restoreAllSnapshots();
          throw error;
        }
      }
      const status = await inspectHubService(directory);
      if (!status.running) throw new Error("desktop_host_not_running");
      const certificateAuthority = isManualRoute
        ? planned.manualTls!.certificateAuthority
        : planned.serverTls!.certificateAuthority;
      const routes = selected.map((host) => ({ name: command === "tailscale" ? "Tailscale" as const : "Direct" as const, url: `https://${host.includes(":") ? `[${host}]` : host}:${port}`, certificateAuthority }));
      // Optional listeners may fail to bind without stopping the local Host.
      // Verify the real endpoint, including the close-to-bind race and old Hosts,
      // before returning an invite; never silently change a previously saved port.
      // Candidates are checked independently: one absent interface must not hide
      // the others, and a route that failed its own check is never returned. An
      // explicit CLI address is the only candidate here, so it cannot fall back.
      const checks = await Promise.allSettled(routes.map(route =>
        isManualRoute
          ? verifyNetworkRoute(route.url, route.certificateAuthority, status.publicKey, { name: "Tailscale", dialHost: "127.0.0.1" })
          : verifyNetworkRoute(route.url, route.certificateAuthority, status.publicKey),
      ));
      const failed = checks.filter((check): check is PromiseRejectedResult => check.status === "rejected");
      const routeConflicts = failed.map(entry => extractRouteConflict(entry.reason)).filter((item): item is HostRouteSelfCheckEntry => !!item);
      const verified = routes.filter((_, index) => checks[index]!.status === "fulfilled");
      if (!verified.length) {
        const conflictFailure = failed.find(entry => !!extractRouteConflict(entry.reason));
        if (conflictFailure) throw conflictFailure.reason;
        throw new Error(command === "tailscale" ? "desktop_host_tailscale_not_listening" : "desktop_host_lan_not_listening", { cause: failed[0]?.reason });
      }
      const ranked = await annotateAndRankRoutes(verified);
      const primaryAddress = ranked.candidates.find(candidate => !candidate.demoted)?.address ?? ranked.candidates[0]?.address;
      const windowsFirewall = command === "network"
        ? await inspectWindowsMobileFirewall(port, primaryAddress)
        : undefined;
      return {
        available: true,
        ...status,
        routes: ranked.routes,
        candidates: ranked.candidates,
        ...(isManualRoute ? { manualTailscale: true as const } : {}),
        ...(windowsFirewall?.supported ? { windowsFirewall } : {}),
        ...(failed.length ? { unavailableRouteCount: failed.length } : {}),
        ...(routeConflicts.length ? { routeConflicts } : {}),
      };
    });
  }
  const { nativeProof, ...device } = pairingSchema.extend({ nativeProof: desktopControllerProofSchema.optional() }).parse(input);
  const status = await inspectHubService(directory);
  if (!status.running) throw new Error("desktop_host_not_running");
  if (!status.controlCapabilities?.includes("enroll-desktop-controller")) throw new Error("desktop_host_update_required");
  if (command === "pair-challenge") {
    const challenge = await inspectHubService(directory, "desktop-controller-challenge", { controller: device, expectedPublicKey: status.publicKey });
    if (!challenge.running || challenge.controlError || !challenge.desktopControllerChallenge) throw new Error(challenge.running ? challenge.controlError ?? "desktop_controller_challenge_unavailable" : "desktop_host_not_running");
    return { available: true, ...challenge };
  }
  if (!nativeProof) throw new Error("desktop_controller_proof_required");
  const enrolled = await inspectHubService(directory, "enroll-desktop-controller", { controller: device, nativeProof, expectedPublicKey: status.publicKey });
  if (!enrolled.running || enrolled.controlError) throw new Error(enrolled.running ? enrolled.controlError : "desktop_host_update_required");
  return { available: true, ...enrolled };
}

export async function runDesktopHostCli(args: string[]) {
  const [action, directory, ...extra] = args;
  if (!action || !directory || extra.length || !path.isAbsolute(directory)) throw new Error("invalid_desktop_host_arguments");
  let body = "";
  for await (const chunk of process.stdin) { body += String(chunk); if (body.length > 4096) throw new Error("desktop_host_input_too_large"); }
  // Empty EOF means the owning native helper died before authorizing this call.
  if (!body.trim()) throw new Error("desktop_host_input_missing");
  const input: unknown = JSON.parse(body);
  const entrypoint = fileURLToPath(new URL("../index.js", import.meta.url));
  if (action === "status" || action === "stop") {
    console.log(JSON.stringify(await desktopHost(action, directory, entrypoint))); return;
  }
  try { await guardHostDirectory(directory); }
  catch (error) {
    if (action === "resume" && error instanceof HostDirectoryError) { console.log(JSON.stringify(await desktopHost("status", directory, entrypoint))); return; }
    throw error;
  }
  const selected = await (await import("../host-cli/update.js")).resolveHostRuntime(directory, entrypoint);
  await assertWindowsRuntimeAdmission(selected.entrypoint);
  if (!await isCurrentHostRuntime(selected, entrypoint)) {
    // JavaScript and Node/native-addon ABI are one frozen runtime.
    const run = async (request: string) => {
      const child = spawn(selected.executable, [selected.entrypoint, "desktop-host", action, directory], { stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
      let out = "", err = "";
      const limit = 2 * 1024 * 1024;
      child.stdout.on("data", chunk => { out += String(chunk); if (out.length > limit) child.kill(); });
      child.stderr.on("data", chunk => { err += String(chunk); if (err.length > limit) child.kill(); });
      child.stdin.on("error", () => undefined); child.stdin.end(request);
      const code = await new Promise<number | null>((resolve, reject) => { child.once("error", reject); child.once("exit", resolve); });
      return { code, out, err: err.trim() };
    };
    let result = await run(body);
    const rejectsTailscaleAddress = (err: string) =>
      (err.includes("unrecognized_keys") || /unrecognized key/i.test(err)) && err.includes("tailscaleAddress");
    if (result.code !== 0 && rejectsTailscaleAddress(result.err)) {
      throw new Error("desktop_host_update_required");
    }
    // A separately installed runtime from before `ifBusy` refuses it before it
    // touches anything. It does know the guarded restart this one can prepare.
    if (result.code !== 0 && result.err.includes("unrecognized_keys") && result.err.includes("ifBusy")) {
      const { ifBusy: _ifBusy, ...rest } = input as Record<string, unknown>, idle = idleRestart(directory);
      try { const drainedStop = await idle.before(); result = await run(JSON.stringify({ ...rest, ...drainedStop ? { drainedStop, requireDrained: true } : {} })); }
      catch (error) {
        if (!(error instanceof DesktopHostBusyError)) throw error;
        console.log(JSON.stringify({ available: true, ...await inspectHubService(directory), busy: error.busy })); return;
      } finally { await idle.finish(); }
    }
    if (result.code !== 0 && rejectsTailscaleAddress(result.err)) {
      throw new Error("desktop_host_update_required");
    }
    if (result.code !== 0) throw new Error(result.err || "desktop_host_selected_runtime_failed");
    console.log(JSON.stringify(JSON.parse(result.out))); return;
  }
  console.log(JSON.stringify(await desktopHost(action, directory, selected.entrypoint, input)));
}
