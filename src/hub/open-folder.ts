import { spawn } from "node:child_process";
import { lstat } from "node:fs/promises";
import path from "node:path";

/** The systems whose file manager the Host can open. */
export const canOpenFolder = (platform: NodeJS.Platform = process.platform): boolean => platform === "darwin" || platform === "win32";

/** The program and arguments that show a folder. `open` would launch a folder that is an App, so that one is only pointed at. */
export async function openFolderCommand(folder: string, platform: NodeJS.Platform = process.platform): Promise<[string, string[]]> {
  if (platform === "win32") return ["explorer.exe", [folder]];
  const bundle = path.extname(folder) !== "" && await lstat(path.join(folder, "Contents")).then(info => info.isDirectory(), () => false);
  return ["/usr/bin/open", bundle ? ["-R", folder] : [folder]];
}

/** Opens a folder in this computer's file manager, without a shell. */
export async function openFolder(folder: string): Promise<boolean> {
  if (!canOpenFolder() || !path.isAbsolute(folder)) return false;
  const [program, args] = await openFolderCommand(folder);
  return new Promise<boolean>(resolve => {
    const child = spawn(program, args, { stdio: "ignore" });
    const timer = setTimeout(() => { child.kill(); resolve(false); }, 5000); timer.unref();
    const done = (opened: boolean) => { clearTimeout(timer); resolve(opened); };
    child.once("error", () => done(false));
    // Explorer hands over to the running shell and exits with 1 even when the window opened.
    if (process.platform === "win32") child.once("spawn", () => done(true));
    else child.once("exit", code => done(code === 0));
  });
}
