import type { IncomingMessage } from "node:http";
import { Readable, Writable } from "node:stream";

const LIMIT = 32 * 1024 * 1024;

/** A request of this process to one of its own routes. It has no socket, so
 * nothing can mistake it for a caller on this computer. */
export function inProcessRequest(method: string, url: string, body?: Buffer): IncomingMessage {
  return Object.assign(Readable.from(body ? [body] : []), { method, url, headers: {}, socket: {} }) as unknown as IncomingMessage;
}
/** Collects the answer of a route that expects an HTTP response. */
export class InProcessResponse extends Writable {
  statusCode = 200;
  headersSent = false;
  readonly finished: Promise<Buffer>;
  private readonly chunks: Buffer[] = [];
  private size = 0;
  constructor() {
    super();
    this.finished = new Promise((resolve, reject) => {
      this.once("finish", () => resolve(Buffer.concat(this.chunks)));
      this.once("close", () => { if (!this.writableFinished) reject(new Error("response_closed")); });
    });
    this.finished.catch(() => undefined);
    this.on("error", () => undefined);
  }
  setHeader(): this { return this; }
  getHeader(): undefined { return undefined; }
  removeHeader(): void { /* headers are not kept */ }
  flushHeaders(): void { this.headersSent = true; }
  writeHead(status: number): this { this.statusCode = status; this.headersSent = true; return this; }
  override _write(chunk: Buffer | string, encoding: BufferEncoding, done: (error?: Error | null) => void): void {
    const data = typeof chunk === "string" ? Buffer.from(chunk, encoding) : chunk;
    this.size += data.length; this.headersSent = true;
    if (this.size > LIMIT) { done(new Error("response_too_large")); return; }
    this.chunks.push(data); done();
  }
}
