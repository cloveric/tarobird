import { invoke } from "./desktop-bridge.js";
import { createIdentity } from "./identity.js";
import { deleteNativeIdentity, nativePlatform } from "./native.js";
import { t } from "./i18n.js";
import type { Identity } from "./storage.js";
import { linuxSecretServiceMessage } from "./connection-verification.js";
import { localControllerMessage, localHostStartIssueMessage } from "./local-controller-message.js";
import type { LocalControllerIssue } from "./local-controller.js";
import { startupAttempt } from "./startup-diagnostics.js";
import { wireDevicePlatform } from "../../src/client-protocol/device-platform.js";
import { hostNameSchema } from "../../src/client-protocol/host-profile.js";
import type { DesktopStartIssue } from "../../src/client-protocol/desktop-runtime.js";

export type DesktopHostStatus = { available: boolean; running: boolean; url?: string; publicKey?: string; hostName?: string; directoryState?: string; startIssue?: DesktopStartIssue };
export type LocalHostSetupSteps = {
  save: (identity: Identity, hostName: string) => Promise<void>;
  beforePair?: (publicKey: string) => Promise<void>;
  discard?: (identity: Identity) => Promise<void>;
};

export function localHostSetupMessage(error: unknown): string {
  const diagnostic = startupAttempt("start", error);
  const directoryIssue = diagnostic.reason?.startsWith("state_") && diagnostic.reason !== "state_validation_failed" ? diagnostic.reason.slice(6) as LocalControllerIssue : undefined;
  return linuxSecretServiceMessage(error, nativePlatform()) ?? (directoryIssue ? localControllerMessage(directoryIssue)
    : String(error).includes("runtime_missing") ? t("此安装包缺少主机组件，请下载包含主机的桌面版本。")
      : error instanceof Error && !error.message.startsWith("desktop_host_") ? error.message : t("主机未能启动，请重试。已有数据不会被覆盖。"));
}

/** Start this computer's host, pair this App with it and save the record:
 * nothing is opened and no network is created here. The automatic start and the
 * welcome buttons share one instance, so there is never a second request: a
 * click during the automatic start waits for that same result. */
export class LocalHostSetup {
  /** `device`: this session's finished setup, for use until its connection opens. */
  state: { busy: boolean; error: string; device?: Identity } = { busy: false, error: "" };
  private running?: Promise<Identity>;
  private listeners = new Set<() => void>();
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  private publish(state: LocalHostSetup["state"]) { this.state = state; this.listeners.forEach(listener => listener()); }

  run(hostName: string, steps: LocalHostSetupSteps): Promise<Identity> {
    return this.running ??= this.perform(hostName, steps).finally(() => { this.running = undefined; });
  }

  private async perform(hostName: string, { save, beforePair, discard }: LocalHostSetupSteps): Promise<Identity> {
    this.publish({ busy: true, error: "" });
    let device: Identity | undefined;
    try {
      const host = await invoke<DesktopHostStatus>("desktop_host", { action: "start", device: { hostName } });
      // A newer database is refused before any Hub starts; retrying cannot help.
      if (!host.running && host.startIssue) throw new Error(localHostStartIssueMessage(host.startIssue));
      if (!host.running || !host.url || !host.publicKey) throw new Error(`desktop_host_operation_failed${host.directoryState ? `|reason=state_${host.directoryState}` : ""}`);
      const authoritativeName = hostNameSchema.safeParse(host.hostName);
      const savedName = authoritativeName.success ? authoritativeName.data : hostName;
      await beforePair?.(host.publicKey);
      device = await createIdentity(savedName, [{ name: "Direct", url: host.url }]);
      device.hubPublicKey = host.publicKey; device.deployment = "computer";
      await invoke("desktop_host", { action: "pair", device: { deviceId: device.deviceId, keyRef: device.keyRef, name: device.name, platform: wireDevicePlatform(device.platform), publicKey: device.publicKey } });
      await save(device, savedName);
      this.publish({ busy: false, error: "", device });
      return device;
    } catch (error) {
      if (device) { if (discard) await discard(device).catch(() => undefined); else if (device.keyRef) await deleteNativeIdentity(device.keyRef).catch(() => undefined); }
      this.publish({ busy: false, error: localHostSetupMessage(error) });
      throw error;
    }
  }
}
