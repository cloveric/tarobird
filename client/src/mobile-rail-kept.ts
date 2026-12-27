/** Every page of the phone rail, in its order. */
export const railPlaces = ["chats", "byBot", "projects", "recent", "overview", "teamwork", "screen", "me"] as const;
export type RailPlace = typeof railPlaces[number];

/** How many pages stay when the rail's icons are reduced. */
export const RAIL_KEPT_MAX = 4;
export const defaultRailKept: readonly RailPlace[] = ["chats", "recent", "teamwork", "me"];

export function normalizeRailKept(value: unknown): readonly RailPlace[] {
  const kept = Array.isArray(value) ? railPlaces.filter(place => value.includes(place)).slice(0, RAIL_KEPT_MAX) : [];
  return kept.length ? kept : defaultRailKept;
}
