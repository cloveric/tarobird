import { useSyncExternalStore } from "react";

/** The add-device dialog has room for two columns: the code on the left, what
 * to do with it on the right. Phones, also held sideways, and tablets keep
 * one column. */
const query = "(min-width:761px) and (min-height:521px) and (hover:hover)";
const subscribe = (change: () => void) => { const media = matchMedia(query); media.addEventListener("change", change); return () => media.removeEventListener("change", change); };
export const usePairingColumns = (): boolean => useSyncExternalStore(subscribe, () => matchMedia(query).matches);
