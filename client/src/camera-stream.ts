import { nativePlatform } from "./native.js";

const CAMERA_CONSTRAINTS: readonly MediaStreamConstraints[] = [
  { video: { facingMode: { ideal: "environment" }, width: { ideal: 1920 }, height: { ideal: 1080 }, frameRate: { ideal: 24, max: 30 } }, audio: false },
  { video: { facingMode: { ideal: "environment" } }, audio: false },
  { video: true, audio: false },
];

export async function requestCameraStream(active: () => boolean): Promise<MediaStream> {
  if (!navigator.mediaDevices?.getUserMedia) throw new Error("camera_unavailable");
  let lastError: unknown;
  for (let index = 0; index < CAMERA_CONSTRAINTS.length; index++) {
    try {
      return await navigator.mediaDevices.getUserMedia(CAMERA_CONSTRAINTS[index]!);
    } catch (error) {
      lastError = error;
      const name = typeof error === "object" && error !== null ? (error as { name?: unknown }).name : undefined;
      if (!active() || name !== "OverconstrainedError" || index === CAMERA_CONSTRAINTS.length - 1) throw error;
    }
  }
  throw lastError;
}

export const isPhone = (): boolean => { const platform = nativePlatform(); return platform === "ios" || platform === "android"; };

/** A camera asked for in the tap that opens the scanner, while the scanner is
 * still loading. Whoever takes it owns the stream; one nobody took is stopped
 * as soon as it arrives. */
export type CameraRequest = { take: (active: () => boolean) => Promise<MediaStream>; release: () => void };
export function requestPhoneCamera(): CameraRequest | undefined {
  if (!isPhone()) return undefined;
  let state: "open" | "taken" | "released" = "open";
  const pending = requestCameraStream(() => state !== "released");
  pending.catch(() => undefined); // The scanner that takes it reports the failure.
  return {
    take: active => { if (state !== "open") return requestCameraStream(active); state = "taken"; return pending; },
    release: () => { if (state !== "open") return; state = "released"; void pending.then(stream => stream.getTracks().forEach(track => track.stop()), () => undefined); },
  };
}
