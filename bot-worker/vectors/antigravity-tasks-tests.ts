// Runs tests/antigravity-tasks.test.ts and records what it reads from the brain
// folder and what comes back, so that its fixtures check the Rust version too.
// Run with
//   npx vitest run tests/antigravity-tasks.test.ts --config bot-worker/vectors/antigravity-tasks-tests.ts
// Replayed by crates/engine-antigravity/tests/vectors.rs.
import { lstatSync, readFileSync, readdirSync, readlinkSync, realpathSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const self = fileURLToPath(import.meta.url);
const root = path.resolve(path.dirname(self), "../..");

export default {
  root,
  test: { setupFiles: ["./tests/setup-instance-env.ts", "./tests/setup-tmpdir.ts", "./tests/setup-gateway-guard.ts"] },
  plugins: [{
    name: "record-antigravity-tasks",
    enforce: "pre",
    resolveId(source: string, importer?: string) {
      return source.endsWith("/antigravity-tasks.js") && importer?.endsWith("tests/antigravity-tasks.test.ts") ? "\0recorded-tasks" : undefined;
    },
    load(id: string) {
      if (id !== "\0recorded-tasks") return;
      const real = JSON.stringify(path.join(root, "src/codex/antigravity-tasks.ts"));
      return `import { recorder } from ${JSON.stringify(self)}; import * as real from ${real}; export * from ${real};
const record = recorder();
${["readAntigravityTasks", "readAntigravityTaskDetail", "validateWorkflowChild"].map(name => `export const ${name} = record("${name}", real.${name});`).join("\n")}`;
    },
  }],
};

type Entry = { path: string; at: number; text?: string; link?: string };

/** Every file below the folder; a file that repeats an earlier record's is only named by its number. */
function tree(folder: string, texts: string[]): (Omit<Entry, "text"> & { text?: number })[] {
  const entries: (Omit<Entry, "text"> & { text?: number })[] = [];
  const visit = (relative: string) => {
    const full = path.join(folder, relative), info = lstatSync(full);
    const entry = { path: relative, at: info.mtimeMs };
    if (info.isSymbolicLink()) entries.push({ ...entry, link: path.relative(realpathSync(folder), path.resolve(path.dirname(full), readlinkSync(full))) });
    else if (info.isDirectory()) { for (const name of readdirSync(full).sort()) visit(path.join(relative, name)); entries.push(entry); }
    else {
      const text = readFileSync(full, "utf8").replaceAll(folder, "{{brain}}").replaceAll("later step ".repeat(100), "{{filler}}");
      let index = texts.indexOf(text);
      if (index < 0) index = texts.push(text) - 1;
      entries.push({ ...entry, text: index });
    }
  };
  visit("");
  return entries;
}

export function recorder() {
  const texts: string[] = [], records: unknown[] = [];
  return (name: string, call: (...args: any[]) => unknown) => (...args: any[]) => {
    const [brain, ...rest] = args as [string, ...unknown[]];
    const files = tree(brain, texts), now = Date.now();
    const plain = rest.map(value => value === undefined ? null : JSON.parse(JSON.stringify(value, (_, item) => item instanceof Set ? [...item] : item)));
    const result = call(...args);
    void Promise.resolve(result).then(value => {
      const { tasks, ...found } = (value ?? {}) as Record<string, unknown>;
      const kept = name === "readAntigravityTasks" ? { tasks, ...Object.fromEntries(Object.entries(found).map(([key, set]) => [key, [...set as Set<string>].sort()])) } : value ?? null;
      records.push({ name, now, args: plain, files, result: JSON.parse(JSON.stringify(kept).replaceAll(JSON.stringify(brain).slice(1, -1), "{{brain}}")) });
      writeFileSync(path.join(path.dirname(self), "antigravity-tasks-tests.json"), `${JSON.stringify({ texts, records })}\n`);
    }, () => undefined);
    return result;
  };
}
