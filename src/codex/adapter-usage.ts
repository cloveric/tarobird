import type { AdapterUsage } from "./adapter.js";

const tokens = (usage: AdapterUsage): number => usage.inputTokens + usage.outputTokens + (usage.cachedTokens ?? 0);

/** Whether some tokens of this usage have neither a reported amount nor an estimate. */
export function lacksAmount(usage: AdapterUsage): boolean {
  return !!usage.unpriced || (usage.costUsd === undefined && usage.estimatedCostUsd === undefined && tokens(usage) > 0);
}

/** One usage for two separate parts of a turn. A part without an amount is marked instead of counting as free. */
export function addUsage(first: AdapterUsage | undefined, second: AdapterUsage | undefined): AdapterUsage | undefined {
  if (!first || !second) return first ?? second;
  const sum = (key: "cachedTokens" | "costUsd" | "estimatedCostUsd") =>
    first[key] === undefined && second[key] === undefined ? {} : { [key]: (first[key] ?? 0) + (second[key] ?? 0) };
  const total: AdapterUsage = {
    inputTokens: first.inputTokens + second.inputTokens, outputTokens: first.outputTokens + second.outputTokens,
    ...sum("cachedTokens"), ...sum("costUsd"), ...sum("estimatedCostUsd"),
  };
  const amount = total.costUsd !== undefined || total.estimatedCostUsd !== undefined;
  return amount && (lacksAmount(first) || lacksAmount(second)) ? { ...total, unpriced: true } : total;
}

/**
 * The `usage` of an ACP `session/prompt` answer. Agents disagree on whether cache hits are part of the input and
 * thoughts part of the output, so tokens only move between the buckets when the reported total proves it. `exact`
 * says that nothing about this split was left open.
 */
export function readAcpUsage(value: unknown): { usage: AdapterUsage; cacheWrites?: number; exact: boolean } | undefined {
  if (!value || typeof value !== "object") return undefined;
  const raw = value as Record<string, unknown>;
  const keys = ["inputTokens", "outputTokens", "cachedReadTokens", "cachedWriteTokens", "thoughtTokens", "totalTokens"];
  if (keys.some(key => typeof raw[key] === "number" && (!Number.isSafeInteger(raw[key]) || (raw[key] as number) < 0))) return undefined;
  const known = (key: string) => typeof raw[key] === "number";
  const number = (key: string) => known(key) ? raw[key] as number : 0;
  const input = number("inputTokens"), output = number("outputTokens"), thoughts = number("thoughtTokens"), total = number("totalTokens");
  const cached = number("cachedReadTokens") + number("cachedWriteTokens");
  const separateThoughts = thoughts > 0 && total === input + output + cached + thoughts;
  const includedCache = cached > 0 && cached <= input && total === input + output;
  const usage: AdapterUsage = {
    inputTokens: includedCache ? input - cached : input,
    outputTokens: separateThoughts ? output + thoughts : output,
    ...(known("cachedReadTokens") || known("cachedWriteTokens") ? { cachedTokens: cached } : {}),
  };
  if (!Number.isSafeInteger(tokens(usage))) return undefined;
  return {
    usage, ...(known("cachedWriteTokens") ? { cacheWrites: number("cachedWriteTokens") } : {}),
    exact: known("inputTokens") && known("outputTokens") && (total ? total === tokens(usage) : !cached && !thoughts),
  };
}
