import { lookUpName, nameMissing } from "./name-lookup.js";

/** Whether a domain of the owner really ends at this Host, as seen from here. */
export async function domainLeadsHere(origin: string, signal: AbortSignal, resolve = lookUpName): Promise<boolean> {
  // A name that is not there yet is not asked for through the system: see lookUpName.
  try { await resolve(new URL(origin).hostname, signal); } catch (error) { if (nameMissing(error)) return false; }
  try {
    const response = await fetch(`${origin}/.well-known/oauth-protected-resource/mcp`, { redirect: "manual", signal: AbortSignal.any([signal, AbortSignal.timeout(10_000)]) });
    if (response.status !== 200) { await response.body?.cancel(); return false; }
    return (await response.json() as { resource?: unknown } | null)?.resource === `${origin}/mcp`;
  } catch { return false; }
}
