import type { MobileInboxFilter } from "./mobile-filter-swipe.js";

export type BotScope = { hostId: string; botId: string };
/** Recent is the inbox view that lists every conversation by time. */
export type MobileInboxState = {
  query: string;
  filter: MobileInboxFilter;
  botScope?: BotScope;
  botQuery?: string;
  byBot?: boolean;
  collapsedBots?: ReadonlySet<string>;
  overview?: boolean;
  recent?: boolean;
  projects?: { query: string; id?: string; section?: "chats" | "pulls" | "issues" };
};

/** Shared by the device's Host workspaces, with only the visible inbox observing changes. */
export function createMobileInboxStore() {
  let snapshot: MobileInboxState = { query: "", filter: "all" };
  const listeners = new Set<() => void>();
  return {
    getSnapshot: () => snapshot,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    update(change: (current: MobileInboxState) => MobileInboxState) {
      const next = change(snapshot);
      if (next === snapshot) return;
      snapshot = next;
      for (const listener of listeners) listener();
    },
  };
}

export type MobileInboxStore = ReturnType<typeof createMobileInboxStore>;
