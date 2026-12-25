import { rename as renameOnce } from "node:fs/promises";

/** The codes Windows gives while another process has one of the files open. */
const OPEN_ELSEWHERE = new Set(["EPERM", "EACCES", "EBUSY"]);

/** `rename()` that waits, for little more than a second, until nobody has the
 * target open. Windows refuses to replace a file while somebody reads it, and
 * several Bots read and replace the same files when they start together. */
export async function rename(from: string, to: string, attempt = renameOnce as (from: string, to: string) => Promise<void>, platform = process.platform): Promise<void> {
  for (let wait = 10; ; wait *= 2) {
    try { return await attempt(from, to); }
    catch (error) {
      if (platform !== "win32" || wait > 640 || !OPEN_ELSEWHERE.has((error as NodeJS.ErrnoException).code ?? "")) throw error;
    }
    await new Promise(resolve => setTimeout(resolve, wait));
  }
}
