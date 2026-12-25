// Results of the pure functions in src/codex for the tests of
// bot-worker/crates/engine-codex. Synthetic data only.
// Run: npx tsx bot-worker/vectors/engine-codex/values.ts
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { boundedCodexAgentStates } from "../../../src/codex/agent-states.js";
import { normalizeCodexMcpElicitation } from "../../../src/codex/codex-mcp-elicitation.js";
import { normalizeCodexPermissions } from "../../../src/codex/codex-permissions.js";
import { normalizeCodexUserInput } from "../../../src/codex/codex-user-input.js";
import { codexCatalogFile, declaredCodexMaxModels, isCustomCodexMax } from "../../../src/codex/custom-catalog-max.js";
import { appendSavedArtifactDeliveryTags, appendUniqueSendImageTag, extractGeneratedImagePath } from "../../../src/codex/generated-files.js";
import { describeLockHolderApp, findThreadWriterLockHolder, renderThreadWriterLockDiagnosis } from "../../../src/codex/thread-writer-lock.js";

let state = 0x2f6e2b1;
const random = () => { state = (state * 1103515245 + 12345) & 0x7fffffff; return state / 0x80000000; };
const pick = <T>(from: readonly T[]): T => from[Math.floor(random() * from.length)]!;
const some = <T>(from: readonly T[], most: number): T[] => Array.from({ length: Math.floor(random() * (most + 1)) }, () => pick(from));
const maybe = (chance: number, fields: () => object): object => random() < chance ? fields() : {};
const json = (value: unknown) => value === undefined ? undefined : JSON.parse(JSON.stringify(value));

type Decision = { behavior: "allow" | "deny"; scope?: "once" | "session"; updatedInput?: Record<string, unknown> };
/** `answers`: one per question, by its text (`trim`: by its trimmed text). */
type Answered = { decision?: Decision; answers?: unknown[]; trim?: true };
type Form = { response(decision: never): unknown } & Record<string, unknown>;

/** The form and what it answers to all kinds of decisions. */
function form(normalize: (value: unknown) => unknown, input: unknown) {
  const found = normalize(input) as Form | undefined;
  if (!found) return { input };
  const { response, ...shown } = found, form = json(shown);
  const questions = (found.toolInput as { questions?: { question: string; options?: { label: string }[] }[] }).questions ?? [];
  const decisions: Answered[] = [{ behavior: "deny" }, { behavior: "allow" }, { behavior: "allow", scope: "session" }, { behavior: "allow", scope: "once" },
    { behavior: "allow", updatedInput: {} }, { behavior: "allow", updatedInput: { answers: [] } }, { behavior: "allow", updatedInput: { answers: {} } }].map(decision => ({ decision: decision as Decision }));
  if (questions.length) {
    const labels = questions.map(question => (question.options ?? []).map(option => option.label));
    const free = ["", " ", "x", "yes", "true", "false", "0", "3", "-1", "1.5", "1e3", "01", "9007199254740993", "a@b.example", "a.b+c@sub.example.org", "a@b", "https://example.org/x?y=1", "http://", "mailto:a@b.example",
      "2026-02-28", "2026-02-30", "2024-02-29", "2026-02-28T10:00:00Z", "2026-02-28T10:00:00+02:00", "2026-02-28T25:00:00Z", "2026-02-28 10:00:00Z", "🌱", "文字", "A, B", "允许本次", "本会话允许", "始终允许", "拒绝"];
    const answers = (choose: (index: number) => unknown, more: { trim?: true } = {}) => decisions.push({ answers: questions.map((_, index) => choose(index)), ...more });
    answers(index => labels[index]![0] ?? "x");
    answers(index => labels[index]!.at(-1) ?? "7");
    answers(index => labels[index]!.join(", "));
    answers(index => labels[index]!.slice(0, 2).reverse().join(", "));
    answers(index => [labels[index]![0] ?? "x"]);
    answers(index => labels[index]![0] ?? "x", { trim: true });
    if (questions.length > 1) answers(index => index ? labels[index]![0] ?? "x" : "");
    if (labels.some(options => !options.length)) for (const text of free) answers(index => labels[index]!.length && random() < 0.7 ? pick(labels[index]!) : text);
  }
  const decide = ({ decision, answers, trim }: Answered): Decision => decision ?? { behavior: "allow", updatedInput: { answers: Object.fromEntries(questions.map(({ question }, index) => [trim ? question.trim() : question, answers![index]])) } };
  return { input, form, answers: decisions.map(answered => ({ ...answered, response: json(response(decide(answered) as never)) })) };
}

// MCP forms
const words = ["a", "b", "A, B", " Choice ", "Choice", "same", "🌱", "", "__proto__", "c"];
const field = (): object => {
  const about = { ...maybe(0.3, () => ({ title: pick(["Title", "", null, "Same"]) })), ...maybe(0.3, () => ({ description: pick(["Same", "", null, "Long  text\nwith lines "]) })) };
  const options = () => some(words.filter(word => word), 4).map(word => ({ const: word, title: pick(["", word, "Same title"]) }));
  switch (pick(["string", "string", "enum", "oneOf", "boolean", "number", "integer", "array", "arrayOf", "odd"])) {
    case "string": return { type: "string", ...about, ...maybe(0.3, () => ({ format: pick(["email", "uri", "date", "date-time", null, "password"]) })), ...maybe(0.3, () => ({ minLength: pick([0, 1, 2, null, -1, 1.5]) })), ...maybe(0.3, () => ({ maxLength: pick([0, 1, 10, null]) })), ...maybe(0.2, () => ({ default: pick(["d", null, 5]) })) };
    case "enum": return { type: "string", ...about, enum: some(words, 4), ...maybe(0.4, () => ({ enumNames: pick([null, some(words, 3)]) })) };
    case "oneOf": return { type: "string", ...about, oneOf: options(), ...maybe(0.1, () => ({ enum: ["a"] })) };
    case "boolean": return { type: "boolean", ...about, ...maybe(0.3, () => ({ default: pick([true, false, null, "x"]) })) };
    case "number": return { type: "number", ...about, ...maybe(0.4, () => ({ minimum: pick([0, 1.25, -3, null]) })), ...maybe(0.4, () => ({ maximum: pick([2, 1000, null]) })), ...maybe(0.2, () => ({ default: pick([1, 1.5, null]) })) };
    case "integer": return { type: "integer", ...about, ...maybe(0.4, () => ({ minimum: pick([0, 1, -3]) })), ...maybe(0.4, () => ({ maximum: pick([2, 1000]) })), ...maybe(0.2, () => ({ default: pick([1, 1.5, null]) })) };
    case "array": return { type: "array", ...about, items: { type: "string", enum: some(words, 4) }, ...maybe(0.4, () => ({ minItems: pick([0, 1, 2, null]) })), ...maybe(0.4, () => ({ maxItems: pick([0, 1, 2, null]) })) };
    case "arrayOf": return { type: "array", ...about, items: { anyOf: options() }, ...maybe(0.4, () => ({ maxItems: pick([0, 1, 2]) })), ...maybe(0.2, () => ({ default: pick([["a"], null, "a"]) })) };
    default: return pick<object>([{ type: "object", properties: {} }, { type: "string", pattern: ".*" }, { type: "null" }, {}, { type: "array" }]);
  }
};
const elicitation = (properties: object, more: object = {}, required: unknown = Object.keys(properties)) => ({ mode: "form", serverName: "acceptance", threadId: "thread-1", turnId: "turn-1", message: "Fill the form", requestedSchema: { type: "object", properties, required }, ...more });
const consent = (meta: object, more: object = {}) => elicitation({}, { message: 'Allow Computer Use to use "Example Browser"?', _meta: { codex_approval_kind: "mcp_tool_call", connector_name: "Computer Use", persist: ["session", "always"], tool_name: "get_app", ...meta }, ...more });
const elicitations = [
  null, "x", {}, elicitation({}), elicitation({}, {}, ["missing"]), elicitation({}, {}, null), elicitation({}, { turnId: null }), elicitation({}, { turnId: "" }), elicitation({}, { threadId: "" }), elicitation({}, { serverName: "" }), elicitation({}, { serverName: "s".repeat(257) }),
  elicitation({}, { message: "" }), elicitation({}, { message: "  Lines \n here  " }), elicitation({}, { message: "x".repeat(16_001) }), elicitation({}, { extra: 1 }),
  ...["url", "openai/form", "openaiForm"].map(mode => elicitation({ color: { type: "string" } }, { mode })),
  elicitation({ color: { type: "string" } }, {}, ["absent"]), JSON.parse('{"mode":"form","serverName":"s","threadId":"t","message":"m","requestedSchema":{"type":"object","properties":{"__proto__":{"type":"string"}}}}'),
  { ...elicitation({}), requestedSchema: { type: "object", properties: {}, $schema: "s", required: [] } }, { ...elicitation({}), requestedSchema: { type: "object", properties: {}, additionalProperties: false } },
  elicitation(Object.fromEntries(Array.from({ length: 21 }, (_, index) => [`f${index}`, { type: "string" }]))),
  elicitation({ color: { type: "string", oneOf: [{ const: "blue", title: "蓝色" }, { const: "green", title: "绿色" }] }, count: { type: "integer", minimum: 1, maximum: 4 }, enabled: { type: "boolean" }, memo: { type: "string", minLength: 1, maxLength: 10 }, omitted: { type: "string" } }, {}, ["color", "count", "enabled", "memo"]),
  elicitation({ first: { type: "string", description: "Same", enum: ["a", "b"], enumNames: [" Choice ", "Choice"] }, second: { type: "string", description: "Same" } }),
  elicitation({ picks: { type: "array", minItems: 1, maxItems: 2, items: { anyOf: [{ const: "ab", title: "A, B" }, { const: "c", title: "C" }] } } }),
  elicitation({ picks: { type: "array", items: { type: "string", enum: ["A", "B", "A, B"] } } }),
  elicitation({ long: { type: "string", enum: ["x".repeat(1000), "y"] } }), elicitation({ long: { type: "string", enum: ["x".repeat(1001), "y"] } }),
  elicitation({ email: { type: "string", format: "email" }, unicode: { type: "string", maxLength: 1 } }),
  ...[{}, { persist: [] }, { persist: ["session"] }, { persist: ["always"] }, { persist: ["forever"] }, { persist: "always" }, { persist: ["always", "always"] }, { persist: undefined }, { codex_approval_kind: "other" }, { codex_approval_kind: undefined },
    { subtitle: "Explanation with trailing whitespace \n" }, { subtitle: "This grants access.", tool_params_display: [{ name: "app", display_name: "App", value: "Example Browser" }] },
    { tool_params_display: [{ display_name: "Text", value: "hello\n" }, { display_name: "Object", value: { b: 1, a: [1.5, null] } }, { display_name: "Number", value: 12.5 }, { display_name: "Null", value: null }, { display_name: "Long", value: "v".repeat(1000) }] }, { tool_params_display: [{ display_name: "Missing" }] }, { tool_params_display: [{ display_name: "Long", value: "v".repeat(16_000) }] },
    { riskLevel: "low \n" }, { riskLevel: "high", connector_name: "" }, { connector_name: undefined }, { connector_name: undefined, tool_name: undefined }, { tool_name: 5 }, { subtitle: null }, { more: { nested: true } }].map(meta => consent(json(meta) as object)),
  consent({}, { requestedSchema: { type: "object", properties: { name: { type: "string" } }, required: [] } }),
  ...Array.from({ length: 160 }, () => {
    const properties = Object.fromEntries(Array.from({ length: 1 + Math.floor(random() * 3) }, (_, index) => [pick([`field${index}`, `field ${index}`, `字段${index}`]), field()]));
    return elicitation(properties, {}, random() < 0.6 ? Object.keys(properties) : some(Object.keys(properties), 2));
  }),
];

// Questions
const question = { id: "color", header: "Color", question: "Choose a color", options: [{ label: "Blue", description: "Calm" }, { label: "Green", description: "Fresh" }] };
const asking = { threadId: "thread-1", turnId: "turn-1", itemId: "question-1", isBlocking: true, questions: [question] };
const askings = [
  null, [], {}, asking, { ...asking, isBlocking: false }, { ...asking, isBlocking: undefined }, { ...asking, isBlocking: null }, { ...asking, turnId: null }, { ...asking, itemId: "" }, { ...asking, more: 1 },
  { ...asking, questions: [] }, { ...asking, questions: [question, question] }, { ...asking, questions: Array.from({ length: 21 }, (_, index) => ({ ...question, id: `q${index}` })) },
  { ...asking, questions: [{ ...question, isSecret: true }] }, { ...asking, questions: [{ ...question, isSecret: null }] }, { ...asking, questions: [{ ...question, options: [{}] }] }, { ...asking, questions: [{ ...question, options: [] }] },
  { ...asking, questions: [question, { ...question, id: "other", isOther: true }, { ...question, id: "text", options: null }] },
  { ...asking, questions: [{ ...question, id: "__proto__" }] }, { ...asking, questions: [{ ...question, question: "  Trimmed? \n" }, { ...question, id: "b", question: "Trimmed?", header: "" }] },
  { ...asking, questions: [{ ...question, question: " " }] }, { ...asking, questions: [{ ...question, options: [{ label: " Blue ", description: "x" }, { label: "Blue", description: "y" }] }] },
  { ...asking, questions: [{ ...question, options: [{ label: "A, B", description: "" }, { label: "🌱", description: "" }], isOther: true }] },
];

// Permissions
const permission = { threadId: "thread", turnId: "turn", itemId: "item", cwd: "/workspace", startedAtMs: 123, reason: "Read the requested fixture", environmentId: "local" };
const profile = { network: { enabled: true }, fileSystem: { read: ["/tmp/legacy"], write: null, globScanMaxDepth: 4, entries: [
  { access: "read", path: { type: "path", path: "/tmp/a b.txt" } }, { access: "deny", path: { type: "glob_pattern", pattern: "/tmp/**/*.key" } },
  { access: "write", path: { type: "special", value: { kind: "project_roots", subpath: "reports" } } }] } };
const special = (value: object) => ({ fileSystem: { entries: [{ access: "read", path: { type: "special", value } }] } });
const permissions = [
  null, {}, { ...permission }, { ...permission, permissions: null }, { ...permission, permissions: {} }, { ...permission, permissions: profile }, { ...permission, turnId: null, permissions: profile }, { ...permission, itemId: undefined, permissions: profile },
  { ...permission, reason: null, environmentId: null, permissions: profile }, { ...permission, reason: undefined, environmentId: undefined, permissions: { network: null, fileSystem: null } }, { ...permission, unknown: true, permissions: profile }, { ...permission, cwd: "", permissions: profile }, { ...permission, startedAtMs: "x", permissions: profile },
  ...[{ network: { enabled: true, hosts: ["*"] } }, { network: { enabled: null } }, { network: {} }, { network: { enabled: "yes" } }, { fileSystem: { read: ["/tmp/one"], futureRestriction: true } }, { fileSystem: { read: [] } }, { fileSystem: {} }, { fileSystem: { globScanMaxDepth: 0 } }, { fileSystem: { globScanMaxDepth: 2.5 } }, { fileSystem: { globScanMaxDepth: null } },
    { fileSystem: { entries: [{ access: "execute", path: { type: "path", path: "/tmp/a" } }] } }, { fileSystem: { entries: [{ access: "write", path: { type: "future", path: "/" } }] } }, { shell: true },
    { fileSystem: { read: ["/tmp/one"] } }, { fileSystem: { read: Array(20).fill(`/${"中".repeat(300)}`) } }, { fileSystem: { read: Array(10).fill(`/${"a".repeat(1300)}`) } },
    ...["root", "minimal", "tmpdir", "slash_tmp", "future"].map(kind => special({ kind })), special({ kind: "root", subpath: "x" }), special({ kind: "project_roots" }), special({ kind: "project_roots", subpath: null }), special({ kind: "unknown", path: "native-scope", subpath: null }), special({ kind: "unknown" }), special({ kind: "unknown", path: "p", subpath: "s", more: 1 }),
  ].map(entry => ({ ...permission, permissions: entry })),
];

// States of child agents
const states = (entries: object) => ({ input: entries });
const agentStates = [
  undefined, null, [], "x", {}, { a: null }, { a: "completed" }, { a: { status: "completed", message: "done" } }, { a: { status: "running" } }, { a: { status: { completed: "text" } } }, { b: { status: "errored", message: "x".repeat(9000) }, a: { status: "shutdown", message: null, extra: [1, 2.5] } },
  Object.fromEntries(Array.from({ length: 120 }, (_, index) => [`agent-${index}`, { status: pick(["completed", "running", "interrupted"]), message: "word ".repeat(index * 3) }])),
  Object.fromEntries(Array.from({ length: 140 }, (_, index) => [`agent-${index}`, { status: "completed", message: `m${index}` }])),
  { big: { status: "completed", message: '🌱 "quoted" \n'.repeat(6000) } }, { big: { status: "completed", message: "\u0001é".repeat(12000), note: "n".repeat(3000) }, ["id ".repeat(300)]: { status: "running" } }, { ["k".repeat(70000)]: { status: "running" } },
  { "🌱": { status: "completed", message: "🌱".repeat(5000) } }, { a: { status: "completed", message: 'quotes " and \\ and \n lines '.repeat(400) } }, { 2: { status: "x" }, 1: { status: "y" }, a: { status: "z" } },
].map(value => ({ ...states(value as object), output: json(boundedCodexAgentStates(value)) }));

// Images in tool results
const images = [
  null, 5, "/tmp/a.png", {}, { path: "/tmp/a.png" }, { type: "image_generation", path: "/tmp/a.png" }, { type: "imageGeneration", savedPath: "/tmp/a.png" }, { type: "imageGeneration", saved_path: "/tmp/a.webp" }, { generated: { image: "/tmp/x.jpg" } },
  { type: "mcpToolCall", tool: "image_gen", result: { content: [{ type: "text", text: "/tmp/y.png" }] } }, { type: "dynamicToolCall", name: "generate_image", output: "/tmp/z.jpeg" }, { result: { generatedImage: { path: "relative.png" } } }, { generatedImagePath: "/tmp/g.gif" }, { generated_image_path: "/tmp/g.txt" },
  { image_generation: { a: { b: { c: { d: { e: { f: "/deep.png" } } } } } } }, { type: "imageGeneration", result: ["no", "/tmp/first.png", "/tmp/second.png"] }, { type: "imageView", path: "/tmp/a.png" }, { type: "imageGeneration", path: "C:\\images\\a.png" }, { type: "imageGeneration", path: "/tmp/a.PNG" }, { type: "imageGeneration", path: "/tmp/a.png?x=1" },
].map(input => ({ input, output: extractGeneratedImagePath(input) }));
const tags = [["", "/a.png"], ["Text", "/a.png"], ["Text\n[send-image:/a.png]", "/a.png"], ["Text  \n", "/b c.png"], ["see /a.png", "/a.png"]].map(([text, file]) => ({ text, file, output: appendUniqueSendImageTag(text!, file!) }));

const root = mkdtempSync(path.join(os.tmpdir(), "tb-codex-values-"));
const workspace = path.join(root, "workspace");
for (const file of ["workspace/chart.png", "workspace/report data.csv", "workspace/.private/secret.png", "outside.png", "workspace/state.json", "workspace/deep/文档.pdf", "workspace/a.docx", "workspace/movie.mp4", "workspace/empty.png"]) {
  mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
  writeFileSync(path.join(root, file), file.includes("empty") ? "" : "x");
}
const savedTexts = ["saved @chart.png", "Saved image to @chart.png", 'wrote file "@report data.csv"', "结果已保存到：@chart.png", "报告已生成 @report data.csv", "saved @.private/secret.png", "saved @../outside.png", "saved @state.json", "saved @missing.pdf", "traceback referenced @chart.png",
  "File saved: `@deep/文档.pdf`", "exported to '@a.docx'.", "Created @movie.mp4", "已导出 @a.docx", "写入 @report data.csv。", "输出文件：@deep/文档.pdf", "saved @chart.png\r\nsaved @a.docx", "saved chart.png", "saved @empty.png", "[send-image:@chart.png]\nsaved @chart.png", "  saved   to   @chart.png  ", "Generated: @chart.png", "- saved @chart.png (12 KB)", "**saved** @chart.png"];
const saved = await Promise.all(savedTexts.map(async text => ({ text, output: (await appendSavedArtifactDeliveryTags(text.replaceAll("@", `${workspace}/`), workspace)).replaceAll(`${workspace}/`, "@") })));
rmSync(root, { recursive: true, force: true });

// Who holds the lock
const commands = ["/Applications/ChatGPT.app/Contents/Resources/codex -c features.code_mode_host=true app-server", "node /opt/homebrew/bin/codex app-server", "/usr/bin/vim notes.txt", "codex resume abc", "/Applications/Codex.app/Contents/MacOS/Codex", "Codex Desktop app-server", "", "C:\\Program Files\\Codex\\codex.exe app-server", "codex", "code /x/codex/app"].map(command => ({ command, label: describeLockHolderApp(command) }));
const probes = [["77164\n", commands[0]!.command], ["999\n77164\n", commands[0]!.command], ["999\n", commands[1]!.command], ["", ""], ["abc\n-1\n0\n12x\n", "x"], ["5\n6\n", ""], ["12\n", "  vim  \nsecond line"], ["12\n", null], [null, ""]] as const;
const holders = await Promise.all(probes.map(async ([pids, command]) => {
  const holder = await findThreadWriterLockHolder({ codexHome: "/home/a/.codex", threadId: "thread-1", ownPid: 999, execFileFn: (async (file: string) => {
    const stdout = file === "lsof" ? pids : command;
    if (stdout === null) throw new Error("spawn ENOENT");
    return { stdout, stderr: "" };
  }) as never });
  return { pids, command, holder: json(holder), text: renderThreadWriterLockDiagnosis(holder) };
}));

// Catalogs that extend the known models
const catalogs = [
  undefined, 'model_catalog_json = "models.json"', 'model_catalog_json = " "', "model_catalog_json = 5", "broken = ", '[profiles.x]\nmodel_catalog_json = "models.json"', 'model_catalog_json = "missing.json"',
];
const level = (...efforts: string[]) => ({ supported_reasoning_levels: efforts.map(effort => ({ effort })) });
const models = [{ slug: "custom-one", visibility: "list", ...level("low", "max") }, { slug: "custom-hidden", visibility: "hide", ...level("max") }, { slug: "custom-low", visibility: "list", ...level("low") }, { slug: "custom-twice", visibility: "list", ...level("max") }, { slug: "custom-twice", visibility: "list", ...level("max") },
  { slug: "with space", visibility: "list", ...level("max") }, { slug: 5 }, null, { slug: "gpt-5.4", visibility: "list", ...level("max") }, { slug: "x".repeat(129), visibility: "list", ...level("max") }, { slug: "custom-odd", visibility: "list", supported_reasoning_levels: [null, { effort: "max" }] }];
const declared = [];
for (const [index, config] of catalogs.entries()) for (const catalog of index === 1 ? [{ models }, { models: {} }, null, [], "text", undefined] : [{ models }]) {
  const home = mkdtempSync(path.join(os.tmpdir(), "tb-codex-catalog-"));
  if (config !== undefined) writeFileSync(path.join(home, "config.toml"), config);
  if (catalog !== undefined) writeFileSync(path.join(home, "models.json"), JSON.stringify(catalog));
  const env = { CODEX_HOME: home, HOME: home };
  declared.push({ config, catalog, file: (await codexCatalogFile(env))?.replace(home, "<HOME>"), models: [...await declaredCodexMaxModels(env)] });
  rmSync(home, { recursive: true, force: true });
}
const customMax = [["custom", "max"], ["custom", "high"], [undefined, "max"], ["", "max"], ["custom", undefined], ["gpt-5.4", "max"], ["gpt-6-astra", "max"], ["a\u00a0b", "max"], ["a\u0085b", "max"], ["x".repeat(128), "max"], ["x".repeat(129), "max"], ["🌱".repeat(64), "max"]].map(([model, effort]) => ({ model, effort, output: isCustomCodexMax(model, effort) }));

const results = {
  elicitations: elicitations.map(input => form(normalizeCodexMcpElicitation, input)), questions: askings.map(input => form(normalizeCodexUserInput, input)), permissions: permissions.map(input => form(normalizeCodexPermissions, input)),
  agentStates, images, tags, saved, commands, holders, declared, customMax,
};
writeFileSync(path.join(import.meta.dirname, "../engine-codex.json"), `${JSON.stringify(results)}\n`);
console.log(Object.entries(results).map(([name, list]) => `${name} ${list.length}`).join(", "));
