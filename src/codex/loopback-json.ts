import http from "node:http";

const MAX_REPLY_BYTES = 256 * 1024;

/**
 * One JSON POST to a server this process started on 127.0.0.1. Never uses a
 * proxy, never follows a redirect and never retries. Rejects when the
 * connection fails, the reply is too large, or `signal` ends the wait.
 */
export function postLoopbackJson(input: {
  port: number; path: string; body: unknown; headers?: Record<string, string>; signal: AbortSignal;
}): Promise<{ status: number; text: string }> {
  return new Promise((resolve, reject) => {
    input.signal.throwIfAborted();
    const payload = Buffer.from(JSON.stringify(input.body), "utf8");
    const request = http.request({
      host: "127.0.0.1", port: input.port, path: input.path, method: "POST", agent: false, signal: input.signal,
      headers: { ...input.headers, "content-type": "application/json", "content-length": String(payload.length) },
    }, response => {
      const chunks: Buffer[] = [];
      let bytes = 0;
      response.on("data", (chunk: Buffer) => {
        bytes += chunk.length;
        if (bytes > MAX_REPLY_BYTES) request.destroy(new Error("Loopback reply is too large"));
        else chunks.push(chunk);
      });
      response.once("error", reject);
      response.once("end", () => {
        if (response.complete) resolve({ status: response.statusCode ?? 0, text: Buffer.concat(chunks).toString("utf8") });
        else reject(new Error("Loopback reply was cut off"));
      });
    });
    request.once("error", reject);
    request.end(payload);
  });
}
