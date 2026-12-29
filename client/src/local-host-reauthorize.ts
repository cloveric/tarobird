import { invoke } from "./desktop-bridge.js";
import type { HostRegistry } from "./host-registry.js";
import { createIdentity } from "./identity.js";
import { deleteNativeIdentity } from "./native.js";
import { wireDevicePlatform } from "../../src/client-protocol/device-platform.js";

type NativeRequest = (args: { action: "resume" | "pair"; device?: Record<string, unknown> }) => Promise<{ running?: boolean; publicKey?: string }>;

/** Give this computer's App a new device key for its own Host, after the old
 * one was revoked from another device or lost. Only the user's click calls it.
 * The Host admits it over the same local, owner-only path as a first setup; the
 * revoked device stays revoked. Nothing saved here is removed. */
export async function reauthorizeLocalHost(registry: HostRegistry, publicKey: string, request: NativeRequest = args => invoke("desktop_host", args)): Promise<void> {
  const status = await request({ action: "resume" });
  if (!status.running || status.publicKey !== publicKey) throw new Error("local_host_unavailable");
  const host = (await registry.list()).find(item => item.publicKey === publicKey && item.state === "ready");
  if (!host) throw new Error("host_not_ready");
  const handle = await registry.open(host.id), previous = handle.identity; handle.cache.close();
  const { pendingPairing: _pending, privateKey: _key, ...kept } = previous;
  const next = { ...kept, ...await createIdentity(previous.name, previous.routes) };
  try {
    await request({ action: "pair", device: { deviceId: next.deviceId, keyRef: next.keyRef, name: next.name, platform: wireDevicePlatform(next.platform), publicKey: next.publicKey } });
    await registry.replaceIdentity(host.id, host.registrationId, previous, next);
  } catch (error) {
    // Once the registry holds the new key, the next start finishes with it.
    if (next.keyRef && !(await registry.list()).some(item => item.deviceId === next.deviceId)) await deleteNativeIdentity(next.keyRef).catch(() => undefined);
    throw error;
  }
  if (previous.keyRef && previous.keyRef !== next.keyRef) await deleteNativeIdentity(previous.keyRef).catch(() => undefined);
}
