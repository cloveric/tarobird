import type { IncomingHttpHeaders } from "node:http";

/** Revision 2026-07-28 carries its version on every request; the older ones
 * start with `initialize`. Assistants of both kinds connect today. */
export const MCP_MODERN_VERSION = "2026-07-28";
export const MCP_HANDSHAKE_VERSIONS = ["2025-11-25", "2025-06-18", "2025-03-26"] as const;
const META = "io.modelcontextprotocol/";

export type McpTool = { name: string; title: string; description: string; inputSchema: Record<string, unknown>; annotations: Record<string, boolean> };
export type McpContent = { type: "text"; text: string } | { type: "image"; data: string; mimeType: string };
export type McpToolResult = { content: McpContent[]; structuredContent?: unknown; isError?: true };
export type McpServer = {
  version: string; instructions: string; tools(): readonly McpTool[];
  /** Undefined for a name that is not offered. */
  call(name: string, input: Record<string, unknown>): Promise<McpToolResult | undefined>;
};
export type McpAnswer = { status: number; body?: Record<string, unknown> };

const record = (value: unknown): Record<string, unknown> | undefined => value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : undefined;
const text = (value: string | string[] | undefined): string | undefined => typeof value === "string" ? value : undefined;
function headerValue(raw: string | undefined): string | undefined {
  const encoded = raw === undefined ? null : /^=\?base64\?([A-Za-z0-9+/=]*)\?=$/.exec(raw);
  return encoded ? Buffer.from(encoded[1]!, "base64").toString("utf8") : raw;
}

/** Answers one JSON-RPC message of an assistant that is already signed in. */
export async function answerMcp(raw: unknown, headers: IncomingHttpHeaders, server: McpServer): Promise<McpAnswer> {
  const message = record(raw);
  const fail = (status: number, code: number, reason: string, data?: unknown, id: unknown = null): McpAnswer =>
    ({ status, body: { jsonrpc: "2.0", id, error: { code, message: reason, ...(data === undefined ? {} : { data }) } } });
  if (!message || message.jsonrpc !== "2.0") return fail(400, -32600, "Send one JSON-RPC 2.0 message per request.");
  // Notifications, and answers to requests this server never sends.
  if (typeof message.method !== "string" || message.id === undefined) return { status: 202 };
  const id = message.id, method = message.method;
  if (typeof id !== "string" && typeof id !== "number") return fail(400, -32600, "Invalid request ID.");
  const params = record(message.params) ?? {}, meta = record(params._meta), requested = meta?.[`${META}protocolVersion`], modern = typeof requested === "string";
  if (modern) {
    if (requested !== MCP_MODERN_VERSION) return fail(400, -32022, "Unsupported protocol version", { supported: [MCP_MODERN_VERSION, ...MCP_HANDSHAKE_VERSIONS], requested }, id);
    const named = method === "tools/call" ? params.name : undefined;
    if (text(headers["mcp-protocol-version"]) !== requested || text(headers["mcp-method"]) !== method || named !== undefined && headerValue(text(headers["mcp-name"])) !== named)
      return fail(400, -32020, "Request headers do not match the message.", undefined, id);
  }
  const identity = { name: "tarobird", title: "TaroBird", version: server.version };
  const ok = (result: Record<string, unknown>): McpAnswer => ({ status: 200, body: { jsonrpc: "2.0", id, result: modern ? { resultType: "complete", ...result, _meta: { [`${META}serverInfo`]: identity } } : result } });
  const cache = modern ? { ttlMs: 60_000, cacheScope: "private" } : {};
  if (method === "tools/list") return ok({ tools: server.tools(), ...cache });
  if (method === "tools/call") {
    if (typeof params.name !== "string") return fail(modern ? 400 : 200, -32602, "A tool name is required.", undefined, id);
    const result = await server.call(params.name, record(params.arguments) ?? {});
    return result ? ok(result) : fail(modern ? 400 : 200, -32602, `Unknown tool: ${params.name.slice(0, 80)}`, undefined, id);
  }
  if (modern && method === "server/discover") return ok({ supportedVersions: [MCP_MODERN_VERSION, ...MCP_HANDSHAKE_VERSIONS], capabilities: { tools: {} }, instructions: server.instructions, ...cache });
  if (!modern && method === "initialize") {
    const wanted = MCP_HANDSHAKE_VERSIONS.find(version => version === params.protocolVersion);
    return ok({ protocolVersion: wanted ?? MCP_HANDSHAKE_VERSIONS[0], capabilities: { tools: {} }, serverInfo: identity, instructions: server.instructions });
  }
  if (!modern && method === "ping") return ok({});
  return fail(modern ? 404 : 200, -32601, `Method not found: ${method.slice(0, 80)}`, undefined, id);
}
