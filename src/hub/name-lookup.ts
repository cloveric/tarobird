import { Resolver } from "node:dns/promises";

/** The name servers answered, and the name is not there (yet). */
export const nameMissing = (error: unknown): boolean => ["ENOTFOUND", "ENODATA"].includes((error as NodeJS.ErrnoException).code ?? "");
/** Asks the name servers themselves. The lookup of the operating system keeps a
 * first "does not exist" long after the name is there, for the browser too.
 * Gives up after a few seconds: not every network lets a program ask directly. */
export async function lookUpName(name: string, signal: AbortSignal): Promise<string[]> {
  const resolver = new Resolver({ timeout: 2_000, tries: 2 }), limit = AbortSignal.any([signal, AbortSignal.timeout(6_000)]), cancel = () => resolver.cancel();
  limit.addEventListener("abort", cancel, { once: true });
  try {
    return await resolver.resolve4(name).catch((error: unknown) => {
      if ((error as NodeJS.ErrnoException).code !== "ENODATA") throw error;
      return resolver.resolve6(name);
    });
  } finally { limit.removeEventListener("abort", cancel); }
}
