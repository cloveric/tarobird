import { randomUUID } from "node:crypto";
import { z } from "zod";

/**
 * A conversation title is one model call made by the Harness that is already
 * running, through its own `llm` service. The Harness writes its own session
 * titles the same way (`purpose: "session-title"`), but logs each request to
 * the session; this call does not name a session and appends nothing.
 *
 * A request has tools only when the caller lists them. This one lists none, so
 * the model is offered no tool, no MCP server and no skill, and it receives
 * only this system prompt and the one message below.
 */
const SYSTEM = "You write a short title for a conversation from the excerpts you are given. You have no tools. Answer with the requested JSON only.";
/** The Harness's own ceiling for a title: a model that cannot stop reasoning spends output on it. */
const MAX_OUTPUT_TOKENS = 4_096;
const MAX_ANSWER_CHARS = 16_384;

const routeSchema = z.object({ provider: z.string().min(1).max(256), model: z.string().min(1).max(256) }).strict();
export const deepseekTitleRequestSchema = z.object({
  sessionId: z.string().min(1).max(256),
  text: z.string().min(1).max(100_000),
  /** Used when the Harness does not have the conversation loaded. */
  route: routeSchema.optional(),
}).strict();
export type DeepSeekTitleRequest = z.infer<typeof deepseekTitleRequestSchema>;

const count = z.number().int().nonnegative().safe();
const usageSchema = z.object({ inputTokens: count, outputTokens: count, cachedTokens: count }).strict();
export const deepseekTitleReplySchema = z.discriminatedUnion("outcome", [
  z.object({ outcome: z.literal("written"), text: z.string().max(MAX_ANSWER_CHARS), usage: usageSchema.optional() }).strict(),
  /** `unsupported`: this Harness has no such call, so asking again will not help. */
  z.object({ outcome: z.literal("unsupported") }).strict(),
  z.object({ outcome: z.literal("failed"), usage: usageSchema.optional() }).strict(),
]);
export type DeepSeekTitleReply = z.infer<typeof deepseekTitleReplySchema>;
type Usage = z.infer<typeof usageSchema>;

type Chunk = { type: string; text?: string; blockType?: string; block?: { type?: string }; usage?: Record<string, unknown>; reason?: { kind?: string } };
type Controls = Record<string, unknown>;
type PreparedCall = { config: Controls; stream(options: Controls): AsyncIterable<Chunk> };
/** The part of the Harness's `llm` service this call uses. */
export interface DeepSeekLlm {
  prepareCall?(
    config: Controls,
    signal: AbortSignal,
    configure: (controls: Controls, model: { reasoning?: { efforts?: readonly { id?: unknown }[] } }) => Controls,
  ): Promise<PreparedCall>;
}

function readUsage(value: Record<string, unknown> | undefined): Usage | undefined {
  const number = (key: string) => typeof value?.[key] === "number" ? value[key] : 0;
  const parsed = usageSchema.safeParse({
    inputTokens: number("inputTokens"), outputTokens: number("outputTokens"),
    cachedTokens: number("cacheReadTokens") + number("cacheWriteTokens"),
  });
  return parsed.success ? parsed.data : undefined;
}

/** The provider and model of the conversation's last request, from its own log. */
export function deepseekLoggedRoute(events: readonly { type: string; data: Record<string, unknown> }[]): z.infer<typeof routeSchema> | undefined {
  for (let index = events.length - 1; index >= 0; index--) {
    if (events[index]!.type !== "request/header") continue;
    const config = (events[index]!.data.header as { config?: { provider?: unknown; model?: unknown } } | undefined)?.config;
    return routeSchema.safeParse({ provider: config?.provider, model: config?.model }).data;
  }
  return undefined;
}

/** Runs inside the Harness process. Never throws for a model or provider error. */
export async function writeDeepSeekTitle(
  llm: DeepSeekLlm | undefined,
  input: { text: string; route: z.infer<typeof routeSchema> | undefined },
  signal: AbortSignal,
): Promise<DeepSeekTitleReply> {
  if (!llm?.prepareCall) return { outcome: "unsupported" };
  if (!input.route) return { outcome: "failed" };
  let usage: Usage | undefined;
  const failed = (): DeepSeekTitleReply => ({ outcome: "failed", ...(usage ? { usage } : {}) });
  try {
    signal.throwIfAborted();
    // Efforts are listed from least to greatest; a title needs the least.
    const call = await llm.prepareCall({ ...input.route, maxTokens: MAX_OUTPUT_TOKENS }, signal, (controls, model) => {
      const effort = model.reasoning?.efforts?.[0]?.id;
      return { ...controls, ...(typeof effort === "string" ? { reasoningEffort: effort } : {}) };
    });
    signal.throwIfAborted();
    let text = "", finish: string | undefined;
    const message = { id: randomUUID(), role: "user", content: [{ type: "text", text: input.text }], source: { kind: "tarobird-conversation-title" } };
    for await (const chunk of call.stream({ ...call.config, messages: [message], system: SYSTEM, purpose: "session-title", signal })) {
      if (chunk.type === "usage") usage = readUsage(chunk.usage) ?? usage;
      // No tool was offered. An answer that calls one anyway is not a title.
      if (chunk.type === "tool-call-delta" || chunk.blockType === "tool-call" || chunk.block?.type === "tool-call") return failed();
      if (chunk.type === "text-delta") text += chunk.text ?? "";
      if (chunk.type === "finish") finish = chunk.reason?.kind;
      if (signal.aborted || text.length > MAX_ANSWER_CHARS) return failed();
    }
    return finish === "stop" ? { outcome: "written", text, ...(usage ? { usage } : {}) } : failed();
  } catch { return failed(); }
}
