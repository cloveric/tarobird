import type { ConnectionState } from "./connection.js";

type Directory = Pick<ConnectionState, "status" | "bots" | "dispatchWorkers">;
/** The Bots of a host that can be reached now. The workers behind tickets are
 * not in the list of Bots, but they write messages and ask questions too. */
export const onlineBots = (state: Directory): Set<string> =>
  new Set(state.status === "online" ? [...state.bots, ...(state.dispatchWorkers ?? [])].filter(bot => bot.online).map(bot => bot.id) : []);
export const isBotOnline = (state: Directory, botId: string | undefined): boolean => {
  if (state.status !== "online" || !botId) return false;
  return !!(state.bots.find(bot => bot.id === botId) ?? state.dispatchWorkers?.find(bot => bot.id === botId))?.online;
};
