// Shared by `opencode.ts` and `opencode-turns.ts`.
import { mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { readFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";

export const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../..");

/** The real module together with functions it keeps to itself. */
export async function exposed(file: string, names: readonly string[]): Promise<Record<string, any>> {
  const entry = path.join(root, file);
  const { outputFiles } = await build({
    entryPoints: [entry], bundle: true, platform: "node", format: "esm", write: false, logLevel: "error",
    banner: { js: `import { createRequire as __createRequire } from "node:module"; const require = __createRequire(${JSON.stringify(import.meta.url)});` },
    plugins: [{
      name: "expose",
      setup(builder) {
        builder.onLoad({ filter: /\.ts$/ }, async ({ path: loaded }) => loaded !== entry ? undefined
          : { loader: "ts", contents: `${await readFile(loaded, "utf8")}\nexport { ${names.join(", ")} };\n` });
      },
    }],
  });
  const dir = mkdtempSync(path.join(os.tmpdir(), "opencode-vectors-"));
  try {
    writeFileSync(path.join(dir, "module.mjs"), outputFiles[0]!.contents);
    return await import(pathToFileURL(path.join(dir, "module.mjs")).href);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

export const tempDir = () => realpathSync(mkdtempSync(path.join(os.tmpdir(), "opencode-vectors-")));

let seed = 20_261_225;
export const reseed = (value: number) => { seed = value; };
export const random = (below: number) => { seed = (Math.imul(seed, 1_103_515_245) + 12_345) & 0x7fffffff; return (seed >>> 8) % below; };
export const chance = (percent: number) => random(100) < percent;
export const pick = <T>(list: readonly T[]) => list[random(list.length)]!;
/** An object with some of the fields, each with one of its values. */
export const some = (fields: Record<string, readonly unknown[]>, percent = 50): Record<string, unknown> =>
  Object.fromEntries(Object.entries(fields).filter(() => chance(percent)).map(([key, values]) => [key, pick(values)]));

/** Writes the results, one row per line; nothing of this computer may be in them. */
export function save(name: string, data: Record<string, unknown[]> | unknown[]): void {
  const rows = (list: unknown[]) => `[\n${list.map(row => JSON.stringify(row)).join(",\n")}\n]`;
  const text = Array.isArray(data) ? `${rows(data)}\n`
    : `{\n${Object.entries(data).map(([key, list]) => `${JSON.stringify(key)}: ${rows(list)}`).join(",\n")}\n}\n`;
  for (const own of [os.homedir(), os.tmpdir(), realpathSync(os.tmpdir()), root]) {
    if (text.includes(own)) throw new Error("A path of this computer is in the results");
  }
  writeFileSync(path.join(here, `${name}.json`), text);
  const count = Array.isArray(data) ? data.length : Object.values(data).reduce((sum, list) => sum + list.length, 0);
  console.log(`${name}: ${count} results, ${text.length} characters`);
}
