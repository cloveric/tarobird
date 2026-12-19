import { useSyncExternalStore } from "react";

// One record per device: the chat opened by the first local Bot. It is written
// once, by that creation, so a later Bot or chat can never qualify for it.
const KEY = "tarobird:first-chat:v1";
const listeners = new Set<() => void>();
const subscribe = (listener: () => void) => { listeners.add(listener); return () => { listeners.delete(listener); }; };
const read = () => { try { return localStorage.getItem(KEY); } catch { return null; } };
const write = (value: string | null) => {
  // A blocked store only loses an optional suggestion.
  try { if (value === null) localStorage.removeItem(KEY); else localStorage.setItem(KEY, value); } catch { return; }
  for (const listener of listeners) listener();
};
const recordOf = (hostKey: string, conversationId: string) => JSON.stringify({ hostKey, conversationId });

export const rememberFirstChat = (hostKey: string | undefined, conversationId: string) => { if (hostKey) write(recordOf(hostKey, conversationId)); };
export const forgetFirstChat = () => write(null);
export function useIsFirstChat(hostKey: string | undefined, conversationId: string | undefined) {
  const saved = useSyncExternalStore(subscribe, read);
  return !!hostKey && !!conversationId && saved === recordOf(hostKey, conversationId);
}
