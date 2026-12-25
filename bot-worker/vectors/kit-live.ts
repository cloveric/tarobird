// Answers questions about files on this disk with the original's code, for
// crates/engine-kit/tests/live.rs, which starts it and compares. One JSON
// request per line on stdin, one JSON answer per line on stdout. What it
// answers depends on inodes and file times, so nothing can be recorded.
import { createInterface } from "node:readline";
import { AdapterQuotaCache } from "../../src/codex/adapter-account-quota.ts";
import { inspectEngineCli } from "../../src/runtime/engine-cli-fingerprint.ts";
import { executableSignature } from "../../src/runtime/engine-process.ts";

function answer(request: any): unknown {
  switch (request.kind) {
    case "cli": return inspectEngineCli(request.engine, request.env);
    case "signature": return executableSignature(request.command, request.env);
    case "scope": {
      const cache = new AdapterQuotaCache(request.engine, request.executable, request.env, undefined, request.configPath, request.platform, Buffer.from(request.proofKey, "hex"));
      const { revision, ...scope } = cache.capture("worker");
      // The generation of a unified login is random.
      return { ...scope, revision: scope.antigravityUnified ? revision.slice(0, revision.length - 64) : revision };
    }
  }
  throw new Error(`Unknown request ${request.kind}`);
}

for await (const line of createInterface({ input: process.stdin })) process.stdout.write(`${JSON.stringify(answer(JSON.parse(line)))}\n`);
