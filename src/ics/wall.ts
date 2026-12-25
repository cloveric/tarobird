export const DAY = 86_400_000;
/** What a clock on the wall shows, written as if it were UTC, so that days can be counted without a time zone. */
export type Wall = number;
export type WallTime = { wall: Wall; /** A day without a time. */ date: boolean; utc: boolean };

/** `20261224`, `20261224T090000` or `20261224T010000Z`. */
export function readWall(raw: string): WallTime | undefined {
  const found = /^(\d{4})(\d{2})(\d{2})(?:T(\d{2})(\d{2})(\d{2})?(Z)?)?$/i.exec(raw.trim());
  if (!found) return undefined;
  const [year, month, day, hour, minute, second] = found.slice(1, 7).map(part => Number(part ?? 0)) as [number, number, number, number, number, number];
  if (!year || month < 1 || month > 12 || day < 1 || day > 31 || hour > 24 || minute > 59 || second > 60) return undefined;
  const date = new Date(Date.UTC(2000, 0, 1, hour, minute, second)), wall = date.setUTCFullYear(year, month - 1, day);
  // 31 February is a mistake, not the 3rd of March.
  return new Date(wall).getUTCDate() === day || hour === 24 ? { wall, date: found[4] === undefined, utc: !!found[7] } : undefined;
}
