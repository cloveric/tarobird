// Loads src/core/commands.ts, or a file beside it, with its private functions
// exported and with chosen imports replaced, so that recordings use the real code without a real
// home folder, engine program or model list.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../..");

export type CommandsModule = Record<string, (...args: any[]) => any>;

/** `stubs`: module path below `src` without extension → names it takes from `globalThis.stubs`; the rest of the module stays real. */
export async function loadCommands(stubs: Record<string, readonly string[]> = {}, name = "commands"): Promise<{ commands: CommandsModule; source: string }> {
  const folder = mkdtempSync(join(tmpdir(), "commands-vectors-"));
  try {
    writeFileSync(join(folder, "package.json"), '{"type":"module"}');
    const file = join(root, `src/core/${name}.ts`);
    const source = readFileSync(file, "utf8");
    const stubFiles = new Map(Object.entries(stubs).map(([module, names], index) => {
      const real = pathToFileURL(join(root, "src", `${module}.ts`)).href;
      const stub = join(folder, `stub-${index}.ts`);
      writeFileSync(stub, `export * from ${JSON.stringify(real)};\n${names.map(name => `export const ${name} = (...args: any[]) => (globalThis as any).stubs.${name}(...args);`).join("\n")}\n`);
      return [module, pathToFileURL(stub).href];
    }));
    const locate = (relative: string) => {
      const module = resolve(dirname(file), relative).slice(join(root, "src/").length).replace(/\.js$/, "");
      return stubFiles.get(module) ?? pathToFileURL(join(root, "src", `${module}.ts`)).href;
    };
    const own = [...source.matchAll(/^(?:async )?function (\w+)/gm)].map(match => match[1]!);
    const copy = join(folder, "commands.ts");
    writeFileSync(copy, `${source.replace(/(from |import\()"(\.{1,2}\/[^"]+)"/g, (_, before: string, relative: string) => `${before}${JSON.stringify(locate(relative))}`)}\nexport { ${own.join(", ")} };\n`);
    return { commands: await import(pathToFileURL(copy).href), source };
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
}

let seed = 20_261_225;
export const random = (below: number) => { seed = (Math.imul(seed, 1_103_515_245) + 12_345) & 0x7fffffff; return (seed >>> 8) % below; };
export const pick = <T>(list: readonly T[]) => list[random(list.length)]!;
