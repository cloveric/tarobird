/** Runs the same scenarios with the Node worker and the native worker and
 * reports every difference: what people see, what the engine is told, what
 * both programs say to the Hub and what they leave on disk.
 *   WORKER=<binary> tsx bot-worker/tests/live/compare.ts [engine] [scenario …] */
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { Canon, LiveBot } from "./live.js";
import { engineFiles, scenarios as ownScenarios, type Scenario } from "./scenarios.js";
import { engineScenarios } from "./scenarios-engines.js";
import { hubScenarios } from "./scenarios-hub.js";

const binary = process.env.WORKER ?? "", engine = process.argv[2] ?? "codex", wanted = process.argv.slice(3);
const out = process.env.OUT ?? path.join(process.platform === "darwin" ? "/private/tmp" : os.tmpdir(), "tb-live"); mkdirSync(out, { recursive: true });

const scenarios = [...ownScenarios, ...engineScenarios, ...hubScenarios];

/** Everything one worker said, wrote and logged. */
function traces(bot: LiveBot, canon: Canon) {
  const said = bot.frames.filter(frame => frame.from === "worker" && frame.body.type === "instance.request").map(frame => frame.body.method as string);
  const count: Record<string, number> = {}; for (const method of said) count[method] = (count[method] ?? 0) + 1;
  return {
    exits: bot.exits,
    engine: canon.processes(bot.engineLines(engine)),
    hello: canon.value(bot.frames.filter(frame => frame.body.type === "instance.hello").map(({ body: { secret: _secret, ...rest } }) => rest)),
    calls: count, asked: [...new Set(bot.frames.filter(frame => frame.from === "hub" && frame.body.type === "instance.call").map(frame => frame.body.method as string))].toSorted(),
    runs: Object.fromEntries(Object.entries(canon.value(bot.runs()) as object).toSorted(([a], [b]) => a < b ? -1 : 1)),
    http: bot.requests.map(request => canon.text(`${request.method} ${request.url} ${request.status}`)),
    files: canon.value(engineFiles(bot)),
    home: canon.value(engineFiles(bot, bot.home)),
    log: existsSync(bot.output) ? canon.text(readFileSync(bot.output, "utf8")).split("\n") : [],
  };
}

async function record(kind: "node" | "native", scenario: Scenario): Promise<Record<string, unknown>> {
  const bot = await LiveBot.start(kind, { engine, binary, config: scenario.config, locale: scenario.locale, env: scenario.env, secret: scenario.secret, spawn: scenario.spawn, hub: scenario.hub });
  const canon = new Canon(bot), raw: Record<string, unknown> = {};
  try {
    if (scenario.spawn !== false && !scenario.secret) await bot.ready();
    await scenario.run(bot, (name, value) => { let key = name; for (let n = 2; key in raw; n++) key = `${name} (${n})`; raw[key] = structuredClone(value ?? null); });
  } catch (error) { raw.error = String(error); }
  await canon.learn().catch(() => undefined);
  await bot.stop(true);
  canon.chatNumbers();
  const steps = canon.value(raw) as Record<string, unknown>;
  const result = { steps, ...traces(bot, canon), ...(bot.others.length ? { others: Object.fromEntries(bot.others.toSorted((a, b) => a.id < b.id ? -1 : 1).map(other => [other.id, traces(other, canon)])) } : {}) };
  rmSync(bot.root, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
  return result;
}

function differences(left: unknown, right: unknown, at: string, into: string[]): void {
  if (JSON.stringify(left) === JSON.stringify(right)) return;
  if (left && right && typeof left === "object" && typeof right === "object" && Array.isArray(left) === Array.isArray(right)) {
    const keys = [...new Set([...Object.keys(left), ...Object.keys(right)])];
    const before = into.length;
    for (const key of keys) differences((left as any)[key], (right as any)[key], `${at}/${key}`, into);
    if (into.length === before) into.push(`${at}: other key order ${Object.keys(left).join()} | ${Object.keys(right).join()}`);
    return;
  }
  into.push(`${at}:\n    node:   ${JSON.stringify(left)?.slice(0, 600)}\n    native: ${JSON.stringify(right)?.slice(0, 600)}`);
}

const anyOrder = (value: any): any => Array.isArray(value) ? value.map(entry => anyOrder(entry)).toSorted((a, b) => JSON.stringify(a) < JSON.stringify(b) ? -1 : 1)
  : value && typeof value === "object" ? Object.fromEntries(Object.entries(value).map(([key, entry]) => [key, anyOrder(entry)]))
  : typeof value === "string" ? value.replace(/<(hash|uuid|job) \d+>/gu, "<$1>") : value;

/** Orders what has no order of its own and drops what only counts updates. */
function settle(result: Record<string, any>, loose = false): Record<string, unknown> {
  const drop = (value: any): any => Array.isArray(value) ? value.map(drop) : value && typeof value === "object"
    ? Object.fromEntries(Object.entries(value).filter(([key, entry]) => !(typeof entry === "number" && (key === "version" && "authorType" in value || key === "revision"))).map(([key, entry]) => [key, drop(entry)])) : value;
  const receipts: string[] = [], kept: Record<string, unknown> = {};
  for (const [file, value] of Object.entries(result.files as Record<string, any>)) {
    // The mark of a request covers the random folder its files are in, that of a conversation the names of its messages.
    if (file.startsWith("gateway-receipts/")) receipts.push(JSON.stringify(value).replace(/"(fingerprint|nativeHead)":"<hash \d+>"/gu, '"$1":"<hash>"'));
    // Lines are appended by whoever is ready first.
    // The original calls the channel "lark" when a job armed at the start of the
    // worker comes due: it forgets there that it serves the App.
    else if (file.endsWith(".jsonl") && Array.isArray(value)) kept[file] = value.map(line => JSON.stringify(/^cron\./u.test(line?.type) && line.channel === "lark" ? { ...line, channel: "gateway" } : line)).toSorted();
    // Numbers as names have no order of their own.
    else if (file === "chat-id-map.json" && value && typeof value === "object") kept[file] = Object.fromEntries(Object.entries(value).toSorted(([a], [b]) => a < b ? -1 : 1));
    else kept[file] = loose && value && typeof value === "object" ? anyOrder(value) : value;
  }
  const others = result.others && Object.fromEntries(Object.entries(result.others as Record<string, any>).map(([id, { calls: _calls, ...other }]) => [id, settle(other, loose)]));
  return { ...result, ...(others ? { others } : {}), ...(loose ? { runs: anyOrder(result.runs), engine: anyOrder(result.engine), http: anyOrder(result.http) } : {}), steps: drop(result.steps), files: { ...Object.fromEntries(Object.entries(kept).toSorted(([a], [b]) => a < b ? -1 : 1)), receipts: receipts.toSorted() }, log: [...new Set(result.log as string[])].toSorted() };
}

const chosen = scenarios.filter(scenario => (!wanted.length || wanted.includes(scenario.name)) && (!scenario.engines || scenario.engines.includes(engine)) && !scenario.without?.includes(engine));
let failed = 0;
const queue = [...chosen];
await Promise.all(Array.from({ length: Number(process.env.PARALLEL ?? 3) }, async () => {
  for (let scenario = queue.shift(); scenario; scenario = queue.shift()) {
    const [node, native] = await Promise.all([record("node", scenario), record("native", scenario)]);
    writeFileSync(path.join(out, `${engine}-${scenario.name}.node.json`), JSON.stringify(node, null, 1)); writeFileSync(path.join(out, `${engine}-${scenario.name}.native.json`), JSON.stringify(native, null, 1));
    const found: string[] = [], { calls: nodeCalls, ...nodeRest } = settle(node, scenario.loose), { calls: nativeCalls, ...nativeRest } = settle(native, scenario.loose);
    differences(nodeRest, nativeRest, "", found);
    if (found.length) failed++;
    console.log(`${found.length ? "DIFFERENT" : "same"}  ${engine} ${scenario.name}: ${Object.keys(node.steps as object).length} steps${(node.steps as any).error ? ` (node: ${(node.steps as any).error})` : ""}`);
    // How often a card is updated depends on the moment, so this is only a hint.
    if (JSON.stringify(nodeCalls) !== JSON.stringify(nativeCalls)) console.log(`  (calls  node ${JSON.stringify(nodeCalls)}  native ${JSON.stringify(nativeCalls)})`);
    for (const line of found.slice(0, Number(process.env.SHOW ?? 40))) console.log("  " + line);
    if (found.length > Number(process.env.SHOW ?? 40)) console.log(`  … ${found.length} in all`);
  }
}));
console.log(failed ? `${failed} of ${chosen.length} scenarios differ` : `all ${chosen.length} scenarios agree`);
process.exit(failed ? 1 : 0);
