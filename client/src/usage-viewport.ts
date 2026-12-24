import { useCallback, useSyncExternalStore } from "react";
import { subscribeMediaQuery } from "./global-event-hub.js";

const PHONE = "(max-width:760px)";

export function usePhoneViewport(): boolean {
  return useSyncExternalStore(
    useCallback((notify: () => void) => typeof matchMedia === "function" ? subscribeMediaQuery(PHONE, notify) : () => {}, []),
    () => typeof matchMedia === "function" && matchMedia(PHONE).matches,
    () => false,
  );
}
