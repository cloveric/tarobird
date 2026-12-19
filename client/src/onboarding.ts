/** First use of this computer's own host that is not finished yet:
 * - `welcome`: the host is set up, 「开始使用」 has not been chosen. The welcome
 *   page comes back on the next launch.
 * - `network`: 「开始使用」 was chosen, the host's own network does not exist yet.
 * - `later`: another computer was connected instead. Only 「添加设备」 still
 *   creates the network.
 * Removed as soon as the host belongs to a network, so a user who leaves a
 * network later never gets one back without asking. */
export type Onboarding = { hostKey: string; step: "welcome" | "network" | "later" };
const KEY = "tarobird:onboarding:v1";
const steps = new Set(["welcome", "network", "later"]);

export function readOnboarding(): Onboarding | undefined {
  try {
    const value = JSON.parse(localStorage.getItem(KEY) ?? "null") as Partial<Onboarding> | null;
    if (value && typeof value.hostKey === "string" && value.hostKey && steps.has(value.step ?? "")) return { hostKey: value.hostKey, step: value.step! };
  } catch { /* Without storage only the current window remembers it. */ }
}
export function writeOnboarding(value?: Onboarding): void {
  try { if (value) localStorage.setItem(KEY, JSON.stringify(value)); else localStorage.removeItem(KEY); } catch { /* see above */ }
}
