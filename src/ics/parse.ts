/** The parts of iCalendar (RFC 5545) that a calendar needs, as Outlook, Google and others publish it. */
export type Property = { value: string; params: ReadonlyMap<string, string> };
export type Component = { name: string; properties: ReadonlyMap<string, readonly Property[]>; children: readonly Component[] };

const DEPTH = 8;

/** Splits `NAME;PARAM="a:b";OTHER=c:value`; a quoted parameter can contain the separators. */
function readLine(line: string): (Property & { name: string }) | undefined {
  const params = new Map<string, string>();
  let name = "", start = 0, quoted = false;
  for (let index = 0; index < line.length; index++) {
    const char = line[index];
    if (char === '"') quoted = !quoted;
    if (quoted || char !== ";" && char !== ":") continue;
    const part = line.slice(start, index);
    if (!name) name = part.toUpperCase();
    else {
      const equals = part.indexOf("=");
      if (equals > 0) params.set(part.slice(0, equals).toUpperCase(), part.slice(equals + 1).replace(/^"|"$/g, ""));
    }
    start = index + 1;
    if (char === ":") return /^[A-Z0-9-]+$/.test(name) ? { name, params, value: line.slice(start) } : undefined;
  }
  return undefined;
}

/** The calendar in a file, or undefined when it is not one. Damaged lines and components that never end are left out. */
export function parseCalendar(text: string): Component | undefined {
  // Long lines continue on the next one after a space or tab.
  const lines = text.replace(/^\uFEFF/, "").replace(/\r?\n[ \t]/g, "").split(/\r?\n|\r/);
  type Open = { name: string; properties: Map<string, Property[]>; children: Component[] };
  const stack: Open[] = [];
  let calendar: Open | undefined;
  for (const raw of lines) {
    const line = readLine(raw);
    if (!line) continue;
    const value = line.value.trim().toUpperCase();
    if (line.name === "BEGIN") {
      if (!stack.length && value !== "VCALENDAR") continue;
      if (stack.length === DEPTH) return undefined;
      stack.push({ name: value, properties: new Map(), children: [] });
    } else if (line.name === "END") {
      const index = stack.map(open => open.name).lastIndexOf(value);
      if (index < 0) continue;
      const [closed] = stack.splice(index) as [Open];
      const parent = stack.at(-1);
      if (parent) parent.children.push(closed);
      // Some files hold several calendars one after the other.
      else if (calendar) calendar.children.push(...closed.children);
      else calendar = closed;
    } else {
      const { properties } = stack.at(-1) ?? {};
      const known = properties?.get(line.name);
      if (known) known.push(line); else properties?.set(line.name, [line]);
    }
  }
  return calendar;
}

export const first = (component: Component, name: string): Property | undefined => component.properties.get(name)?.[0];
export const textOf = (property: Property | undefined): string => (property?.value ?? "").replace(/\\([\\;,nN])/g, (_, char: string) => char === "n" || char === "N" ? "\n" : char).replace(/\r/g, "").trim();
