/** Colours of the agenda and of the dots in the month; `calendar-paper.css` has a tint and a text for each. */
export const HUES = ["blue", "coral", "amber", "violet", "green", "pink"] as const;
export type Hue = typeof HUES[number];
type Titled = { title: string };
const nameOf = ({ title }: Titled) => title.trim().toLowerCase();
function hash(name: string): number {
  let value = 0x811c9dc5;
  for (const char of name) value = Math.imul(value ^ char.codePointAt(0)!, 0x01000193);
  return (value ^ value >>> 15) >>> 0;
}
/** The same title has the same colour, wherever the entry is kept, and keeps it while the App is open.
 * What occurs most is served first, so that the titles seen every week differ as long as there are colours. */
export function titleHues() {
  const given = new Map<string, Hue>(), uses = HUES.map(() => 0);
  const give = (name: string): Hue => {
    const least = Math.min(...uses), begin = hash(name) % HUES.length;
    let index = begin;
    while (uses[index] !== least) index = (index + 1) % HUES.length;
    uses[index]!++;
    given.set(name, HUES[index]!);
    return HUES[index]!;
  };
  return {
    of: (entry: Titled): Hue => given.get(nameOf(entry)) ?? give(nameOf(entry)),
    meet(entries: readonly Titled[]): void {
      const counts = new Map<string, number>();
      for (const entry of entries) { const name = nameOf(entry); if (!given.has(name)) counts.set(name, (counts.get(name) ?? 0) + 1); }
      for (const [name] of [...counts].sort(([a, x], [b, y]) => y - x || (a < b ? -1 : 1))) give(name);
    },
  };
}
