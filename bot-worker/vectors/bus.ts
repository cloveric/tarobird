// Expected results of the pure parts of src/bus, for crates/bus/tests/vectors.rs.
// Run: npx tsx bot-worker/vectors/bus.ts
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { isPeerAllowed, loadBusConfig, parseBusConfig } from "../../src/bus/bus-config.js";
import { resolveDefaultDelegationTimeoutMs } from "../../src/bus/bus-client.js";
import { BusProtocolError, createBusErrorResponse, createBusTalkRequestEnvelope, parseBusTalkRequest, parseBusTalkResponse } from "../../src/bus/bus-protocol.js";
import { deregisterInstance, readRegistry } from "../../src/bus/bus-registry.js";
import { delegationCommand, parseDelegationPlan } from "../../src/bus/delegation-plan.js";
import { busFailureDetail, describeBusFailure } from "../../src/bus/error-presentation.js";
import { withBusStageInstruction } from "../../src/bus/stage-instructions.js";
import type { Locale } from "../../src/runtime/locale.js";

const root = mkdtempSync(path.join(tmpdir(), "tb-bus-vectors-"));
const attempt = (work: () => unknown): object => { try { return { ok: work() ?? null }; } catch (error) { return { error: (error as Error).message }; } };

// --- bus-config -------------------------------------------------------------
const roles = { researcher: " r ", analyst: "a", writer: "w", reviewer: "v" };
const crew = { enabled: true, workflow: "research-report", coordinator: " lead ", roles };
const configs: unknown[] = [
  null, false, true, 0, 1, "", "*", [], ["a"], {}, { peers: "*" }, { peers: true }, { peers: false }, { peers: null }, { peers: 1 }, { peers: "x" }, { peers: {} },
  { peers: [] }, { peers: [1, null] }, { peers: ["a", 1, "b", ""] },
  ...[0, -1, 0.5, 1, 2.9, "3", null, 1e21].map(maxDepth => ({ peers: "*", secret: "s", maxDepth })),
  ...[0, -1, 0.5, 8080.7, 70000, "1"].map(port => ({ peers: "*", secret: "s", port })),
  { peers: "*", secret: "" }, { peers: "*", secret: 5 }, { peers: "*", secret: " x " },
  { peers: "*", secret: "s", parallel: ["a", 1, " b "], chain: ["c", {}], verifier: "  v " }, { peers: "*", secret: "s", parallel: "a", chain: null, verifier: "  " }, { peers: "*", secret: "s", verifier: 7 },
  ...[crew, { ...crew, enabled: 1 }, { ...crew, workflow: "other" }, { ...crew, coordinator: " " }, { ...crew, coordinator: "a" }, { ...crew, roles: null }, { ...crew, roles: [] }, { ...crew, roles: { ...roles, writer: "" } },
    { ...crew, roles: { ...roles, writer: 3 } }, { ...crew, roles: { ...roles, writer: "r" } }, { ...crew, maxResearchQuestions: 0 }, { ...crew, maxResearchQuestions: 0.5, maxRevisionRounds: 0 }, { ...crew, maxResearchQuestions: 7.9, maxRevisionRounds: 2.2 },
    { ...crew, maxRevisionRounds: -1 }, { ...crew, maxRevisionRounds: "2" }, true, [], null].map(value => ({ peers: "*", secret: "s", crew: value })),
];
const random = (config: ReturnType<typeof parseBusConfig>) => config && /^[a-f0-9]{32}$/.test(config.secret) ? { ...config, secret: "<random>" } : config;
const parsed = configs.map(raw => ({ raw, out: random(parseBusConfig(raw)), allowed: ["a", "b", ""].map(name => { const config = parseBusConfig(raw); return config ? isPeerAllowed(config, name) : null; }) }));
const files = [];
for (const text of ['{"engine":"codex","bus":{"peers":["a"],"secret":"s"}}', '{"engine":"codex"}', "{}", "", "{", "[]", '{"bus":true,"engine":"nope"}', '{"bus":{"peers":"*","secret":"s"},"unknown":1}', '{"bus":{"peers":"*","secret":"s"},"budgetUsd":"x"}', '{"bus":{"peers":"*","secret":"s"},"schemaVersion":99}', '\ufeff{"bus":true}']) {
  const dir = path.join(root, `c${files.length}`);
  mkdirSync(dir);
  writeFileSync(path.join(dir, "config.json"), text);
  files.push({ text, out: random(await loadBusConfig(dir)) });
}

// --- bus-protocol -----------------------------------------------------------
const request = { fromInstance: "a", prompt: "p", depth: 0 };
const requests = [
  "", "{", "null", "[]", "1", '"x"', "{}",
  ...[request, { ...request, fromInstance: "" }, { ...request, fromInstance: 1 }, { ...request, prompt: "" }, { ...request, prompt: null }, { ...request, depth: -1 }, { ...request, depth: 1.5 }, { ...request, depth: "1" }, { ...request, depth: 2 ** 53 }, { ...request, depth: 3.0 },
    { ...request, protocolVersion: 1 }, { ...request, protocolVersion: 2 }, { ...request, protocolVersion: null }, { ...request, capabilities: [] }, { ...request, capabilities: ["structured-errors"] }, { ...request, capabilities: ["other"] }, { ...request, capabilities: "x" },
    { ...request, ext: {} }, { ...request, ext: { a: { b: [1, null] } } }, { ...request, ext: [] }, { ...request, extra: 1 }, { depth: 1, prompt: "x\ny", fromInstance: "z" }].map(value => JSON.stringify(value)),
  '{"fromInstance":"a","prompt":"\\ud83d\\ude00","depth":-0}', '{"fromInstance":"a","prompt":"p","depth":1e0}',
].map(body => ({ body, out: parseBusTalkRequest(body) }));
const response = { success: true, text: "t" };
const responses = [
  null, [], 1, {}, response, { success: false }, { success: 1, text: "t" }, { success: true, text: 1 }, { ...response, fromInstance: "" }, { ...response, fromInstance: "a" }, { ...response, error: "" }, { ...response, errorCode: "" }, { ...response, errorCode: "c", retryable: true },
  { ...response, retryable: "yes" }, { ...response, durationMs: -1 }, { ...response, durationMs: 1.5 }, { ...response, durationMs: 0 }, { ...response, protocolVersion: 2 }, { ...response, protocolVersion: 1, capabilities: ["retryable-errors", "structured-errors"] }, { ...response, capabilities: ["x"] },
  { ...response, text: null }, { ...response, error: null }, { durationMs: 3, error: "e", success: false, fromInstance: "b" },
].map(payload => ({ payload, out: parseBusTalkResponse(payload) }));
const envelopes = {
  request: JSON.stringify(createBusTalkRequestEnvelope({ fromInstance: "a", prompt: "\u2028<\ud83d\ude00\"\n", depth: 1 })),
  error: JSON.stringify(createBusErrorResponse({ fromInstance: "a", error: "e", errorCode: "c", retryable: true, durationMs: 12 })),
  bare: JSON.stringify(createBusErrorResponse({ error: "e", errorCode: "c", retryable: false })),
};

// --- bus-registry -----------------------------------------------------------
const entry = { port: 4000, pid: 77, secret: "s", updatedAt: "2026-01-02T03:04:05.678Z" };
const registries = [];
for (const text of [
  "", "{", "null", "1", "[]", "{}", '{"instances":null}', '{"instances":"x"}', '{"instances":{}}', '{"instances":[]}', '{"instances":{"a":{}}} x',
  JSON.stringify({ instances: { b: entry, a: entry, 10: entry, 2: entry, "01": entry, "-1": entry } }), JSON.stringify({ instances: [entry, null, { ...entry, port: 5 }] }),
  JSON.stringify({ version: 2, instances: { a: { note: { x: 1 }, updatedAt: entry.updatedAt, secret: "", pid: 1, port: 65535, 7: "k" } } }),
  JSON.stringify({ instances: Object.fromEntries([{ ...entry, port: 0 }, { ...entry, port: 65536 }, { ...entry, port: 1.5 }, { ...entry, port: "1" }, { ...entry, pid: 0 }, { ...entry, pid: 2 ** 40 }, { ...entry, secret: null }, { ...entry, updatedAt: "2026-01-02" }, { ...entry, updatedAt: "2026-01-02T03:04:05Z" }, { ...entry, updatedAt: "2026-13-02T03:04:05.678Z" }, [], 1].map((value, index) => [`n${index}`, value])) }),
  "not json at all, but a longer text than usual", '\ufeff{"instances":{}}',
]) {
  const dir = path.join(root, `r${registries.length}`);
  mkdirSync(dir);
  const file = path.join(dir, ".bus-registry.json");
  writeFileSync(file, text);
  const read = await readRegistry(dir).then(data => ({ ok: data }), error => ({ error: (error as Error).message }));
  const written = await deregisterInstance(dir, "a").then(() => readFileSync(file, "utf8"), () => null);
  registries.push({ text, ...read, written });
}

// --- texts ------------------------------------------------------------------
const plans = [
  "", "plain text", " --bots=a -- x", "--bots=", "--bots=a", "--bots=a --", "--bots=a -- ", "--bots=a --  \n ", "--bots=a -- x", "--bots=a,b -- first\n\nsecond -- third ", "--bots=a,a -- x", "--bots=a,,b -- x", "--bots=, -- x", "--bots=a b -- x", "--bots=a\n--\ny", "--bots=a--x",
  "--bots=a-- x", "--bots=\u00e9 -- x", `--bots=${"a".repeat(128)} -- x`, `--bots=${"a".repeat(129)} -- x`, `--bots=${Array.from({ length: 64 }, (_, i) => `n${i}`).join()} -- x`, `--bots=${Array.from({ length: 65 }, (_, i) => `n${i}`).join()} -- x`, "--bots=a.b -- x", "--bots=a\u00a0--\u3000x\ufeff", "--botsa", "--bots=A_1-z -- /stop",
].flatMap(text => [false, true].map(repeated => ({ text, repeated, ...attempt(() => parseDelegationPlan(text, repeated)) })));
const commands = (["ask", "fan", "chain", "verify"] as const).flatMap(mode => [[], ["a"], ["a", "b"]].map(targets => ({ mode, targets, out: delegationCommand(mode, targets, "  do\n it ") })));
const stages = ["", "goal", " /compact", "\n\u3000/x", "a /b"].flatMap(prompt => [undefined, "", " \n", " task\n one "].map(instruction => ({ prompt, instruction, out: withBusStageInstruction(prompt, instruction) })));
const codes = ["agent_bus_interrupted", "agent_bus_stage_unfinished", "agent_bus_not_executed", "timeout", "cancelled", "connection_lost", "response_too_large", "request_too_large", "invalid_response", "server_busy", "instance_unavailable", "bus_disabled", ""];
const errors = ["zh", "en", "ja", "fr", "", "zh-TW", "EN"].flatMap(locale => [
  ...codes.map(code => ({ code, message: "raw detail" })), { code: "timeout", message: "[cancelled] x" },
  ...["raw", "[timeout] took long", "[timeout]x", " [timeout] x", "[Timeout] x", "[nope] x", "[] x", "agent_bus_interrupted", "agent_bus_interrupted.", "agent_bus_other", "timeout", ""].map(message => ({ code: undefined, message })),
].map(({ code, message }) => {
  const error = code === undefined ? new Error(message) : new BusProtocolError({ message, code, retryable: false });
  return { locale, code, message, detail: busFailureDetail(error), text: describeBusFailure(error, locale as Locale) };
}));
const timeouts = [undefined, "", "0", "-5", "1", " 250ms", "+7", "1.9", "abc", "0x10", "99999999999", "\u00a09", "1e3"].map(raw => ({ raw, ms: resolveDefaultDelegationTimeoutMs({ CCTB_DELEGATION_TIMEOUT_MS: raw }) }));

writeFileSync(path.join(import.meta.dirname, "bus.json"), `${JSON.stringify({ parsed, files, requests, responses, envelopes, registries, plans, commands, stages, errors, timeouts }, null, 1)}\n`);
rmSync(root, { recursive: true, force: true });
