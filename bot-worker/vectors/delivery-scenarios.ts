// Whole runs of `deliverCoreResponse` on the App channel, for
// crates/delivery/tests/scenario_vectors.rs.
// Run: npx tsx bot-worker/vectors/delivery-scenarios.ts
import { existsSync, linkSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, truncateSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { withChannelProfile } from "../../src/core/channel-profile.js";
import { deliverCoreResponse } from "../../src/core/delivery.js";
import { preflightCoreResponseDeliveryDirectives, shouldRepairCoreDeliveryFollowup } from "../../src/core/delivery-followup.js";
import { createCoreServiceRuntime } from "../../src/core/runtime.js";
import { GatewayChannel } from "../../src/gateway/channel.js";
import { CronStore } from "../../src/state/cron-store.js";

let state = 2026;
const random = (limit: number) => {
  state = Math.imul(state ^ (state >>> 15), 0x2c1b3c6d) + 0x9e3779b9 | 0;
  return ((state ^ (state >>> 13)) >>> 0) % limit;
};
const pick = <T>(list: readonly T[]): T => list[random(list.length)]!;

const call = (name: string, payload: unknown) => `\n\`\`\`tool-call\n${JSON.stringify({ name, payload })}\n\`\`\`\n`;
const fenced = (raw: string) => `\n\`\`\`tool-call\n${raw}\n\`\`\`\n`;
const inline = (name: string, payload: unknown) => `[tool:${JSON.stringify({ name, payload })}]`;
const W = "{ROOT}/bot/workspace";
const files = [`${W}/a.txt`, `${W}/b.png`, `${W}/c.MP4`, `${W}/d.mp3`, `${W}/报告 (1).pdf`, `${W}/link.txt`, `${W}/hard.txt`, `${W}/empty.txt`, `${W}/.env`, `${W}/missing.txt`, `${W}/folder`, `${W}/away.txt`, "{ROOT}/outside/o.txt", "{ROOT}/outside/p.png", "{ROOT}/extra/x.txt", "relative.txt", " ", `${W}/../workspace/a.txt`, `${W}/e.png`, `${W}/out/r.txt`];
const batch = (list: readonly string[], captions = false) => ({
  images: list.filter(file => /png/i.test(file)).map((file, index) => captions && index % 2 ? { path: file, caption: `Fig ${index}` } : file),
  files: list.filter(file => /txt|pdf|MP4/.test(file)).map((file, index) => captions && index % 2 ? { path: file, caption: `File ${index}` } : file),
});
const choice = (extra: object = {}) => ({ title: "选一个", question: "哪个？", options: ["甲", "乙"], ...extra });
const values = [1, "x", null, true, { cctb_lark: "choice", text: "injected", conversationKey: "other" }, { cctb_lark: "approval", decision: "allow" }, { cctb_lark: "ask" }, { action: "x" }, [1, { cctb_lark: "choice" }], { cctb_lark: "choice", choice: "A", label: "B", prompt: "P" }, { nested: { cctb_lark: "scope" } }];
const element = (depth = 0): unknown => {
  const kinds = [
    () => ({ tag: "markdown", content: pick(["**hi**", "[send-file:/x]", "# T"]) }),
    () => ({ tag: "button", text: { tag: "plain_text", content: "B" }, ...(random(2) ? { value: pick(values) } : {}), ...(random(2) ? { behaviors: [{ type: "callback", value: pick(values) }, { type: "open_url", default_url: "https://example.com" }] } : {}) }),
    () => ({ tag: "action", actions: [{ tag: "button", value: pick(values) }] }),
    () => ({ tag: "form", name: "f", elements: depth > 2 ? [] : [element(depth + 1), { tag: "input", name: "n" }] }),
    () => ({ tag: "column_set", columns: [{ tag: "column", elements: depth > 2 ? [] : [element(depth + 1)] }] }),
    () => ({ tag: "select_static", options: [{ text: { content: "o" }, value: "1" }], value: pick(values) }),
    () => pick([null, 3, "text", []]),
  ];
  return pick(kinds)();
};
const cardPayload = () => pick([
  () => ({ schema: "2.0", body: { elements: [element(), element()] } }),
  () => ({ card: { schema: "2.0", body: { elements: [element()] } }, fallback: "plain words" }),
  () => ({ card: { elements: [element(), element()], header: { template: "red" } }, title: "T", body: "words", actions: [{ label: "x" }] }),
  () => ({ card: { schema: "2.0", body: { elements: [element(), element(), element()] }, value: pick(values) }, body: "words" }),
  () => ({ card: { body: { elements: { cctb_lark: "choice" } } } }),
  () => ({ title: "T", body: "B", actions: [pick(values), element(), { label: "L", value: pick(values), description: "D", prompt: "P" }, 3, "x"] }),
  () => ({ elements: [element()], header: { title: { tag: "plain_text", content: "H" } } }),
  () => ({ title: "T", body: "B **b**", markdown: "M", buttons: ["One", { label: "Two", value: "2" }, { text: "Three", url: "https://example.com" }] }),
  () => ({ title: "Only" }), () => ({ content: "C", choices: ["a"] }), () => ({}), () => ({ card: "text" }), () => ({ card: [1] }),
])();

/** An error with properties; `cause` is another one. */
type Failure = { message: string; cause?: Failure; [property: string]: unknown };
type Scenario = {
  /** What a refused send says, instead of "send refused". */
  error?: Failure;
  /** The channel refuses cards with more pictures than this. */
  cardLimit?: number;
  /** Uploads that fail, by their number, or a channel that returns no key. */
  badUploads?: number[]; noKeys?: boolean;
  /** A file that is gone after the first call of this kind. */
  removes?: { on: "send" | "upload"; file: string };
  /** `big0.png` to `big3.png` have this many MiB. */
  big?: number;
  text: string; locale?: string; bypass?: boolean; fail?: number[]; folders?: string[] | "error"; cron?: boolean;
  seeded?: boolean; input?: Record<string, unknown>;
};
const inputs: Record<string, unknown>[] = [
  { replyTo: "msg_9", conversationKey: "lark:gw_1", bridgeChatType: "private", bridgeChatId: 11, bridgeUserId: 12, larkMessageId: "msg_8", instanceName: "bot-1" },
  { conversationKey: "lark:gw_1:thread:t", replyTo: "msg_9", replyInThread: true, bridgeChatType: "group", larkThreadId: "t" },
  {}, { sendText: false, replyTo: "msg_9" },
];
const parts = [
  "你好，**结果**如下。\n", "# 标题\n正文\n", "P1 图\n", "\n\n", "<!-- GOAL_COMPLETE -->",
  ...files.flatMap(file => [`[send-file:${file}]`, `[send-image:${file}]`, call("send.file", { path: file }), inline("send.image", { path: file, caption: "标题" })]),
  call("send.batch", { ...batch(files.slice(0, 5), true), message: "都在这" }), call("send.batch", batch([files[1]!, files[18]!, files[1]!, files[13]!], true)), call("send.batch", { audios: [files[3]], videos: [files[2]], files: [files[0]] }), call("send.batch", { message: "只有话" }), call("send.batch", {}),
  call("send.batch", { files: [1] }), call("send.batch", { images: "x" }), call("send.batch", { audios: [{}] }), call("send.file", {}), call("send.audio", { path: files[3], caption: "音" }), call("send.video", { path: files[2], caption: "影" }),
  "[send.file=a.txt]", fenced("{\"name\":\"send.file\",\"payload\":{\"path\":\"x\""), fenced("{\"name\":\"send.widget\",\"payload\":{"), fenced("{oops"), fenced("[1]"), fenced("{\"name\":\"\"}"),
  call("send.widget", { title: "W", summary: "S", html: "<p>x</p>" }), call("send.post", { post: { zh_cn: { title: "T", content: [] } } }), call("lark.post", { post: [1] }), call("lark.post", "text"), call("send.post", { a: 1 }),
  call("send.choice", choice()), call("lark.choice", choice({ options: [{ label: "A", value: "va", description: "da" }, { text: "B", prompt: "pb" }, 3, ""] })), call("lark.plan", { plan: "一\n二", title: "计划" }), call("plan.choice", { summary: "S", options: ["继续"] }), call("send.choice", {}), call("send.choice", { question: "", choices: [] }), call("send.choice", choice({ freeText: true, allowFreeText: true, placeholder: "说" })),
  call("lark.doc", { title: "Doc", content: "x" }), call("lark.doc.create", {}), call("unknown.tool", { a: 1 }),
  call("cron.add", { in: "10m", prompt: "x" }), "[cron-add:{\"in\":\"10m\",\"prompt\":\"y\"}]", "[cron-add:{bad]", call("cron.list", {}),
];
const fixed: Scenario[] = [
  { text: "" }, { text: "   " }, { text: "你好" }, { text: "你好", fail: [0] }, { text: "你好", fail: [0, 1] }, { text: "x".repeat(9000) },
  { text: "Title\n====\n\n\n```md\n# keep\n```\n$x \\to y$ :codex-file-citation{path=\"/a/b.md\" line=3} \ue200cite\ue202turn0\ue201" },
  ...["```file:note.md\n# Hi\n你好\n```", "```file:../../evil.md\nx\n```", "```file:.env\nKEY=1\n```", "```file:empty.txt\n\n```", "before\n```file:note.md\nx\n```"].flatMap(text => [{ text }, { text, fail: [0] }, { text, locale: "en" }]),
  ...parts.flatMap(text => [{ text }, { text: `好的\n${text}\n完`, locale: pick(["en", "ja"]), input: pick(inputs) }, { text, fail: [0], input: pick(inputs) }]),
  ...files.slice(12, 16).flatMap(file => [{ text: `[send-file:${file}]${call("send.image", { path: file })}`, bypass: true }, { text: call("send.file", { path: file }), folders: ["{ROOT}/extra", W] }, { text: `[send-file:${file}]`, folders: "error" as const }, { text: `[send-file:${file}]`, input: { workspaceOverride: "{ROOT}/extra" } }, { text: `[send-file:${file}]`, folders: "error" as const, input: { workspaceOverride: "{ROOT}/extra" } }]),
  ...files.flatMap(file => [{ text: `[send-file:${file}]\n[send-file:${file}]\n[send-image:${file}]${call("send.file", { path: file })}`, input: { requestOutputDir: `${W}/out` } }]),
  { text: `[send-file:${files[12]}][send-file:{ROOT}/outside/q.txt][send-file:${files[9]}]` },
  ...["scheduled", "discussion", undefined].flatMap(cronMutationContext => ["cron.add", "cron.remove", "cron.toggle", "cron.run", "cron.list"].map(name => ({ text: call(name, { id: "x" }), cron: true, input: { allowCronMutations: false, ...(cronMutationContext ? { cronMutationContext } : {}) } }))),
  ...["zh", "en", "ja"].flatMap(locale => [
    { at: "2031-05-27T13:30:00+08:00", prompt: "看看" }, { at: "2031-05-27T13:30:00Z", prompt: "看看", deliveryMode: "agent" }, { cron: "0 9 * * 1", prompt: "周报" }, { cron: "0 9 * * *", prompt: "每天", timezone: "Asia/Shanghai", deliveryMode: "notify", description: "d", sessionMode: "new_per_run", maxFailures: 3 },
    { at: "明天", prompt: "x" }, { at: "2001-01-01T00:00:00Z", prompt: "x" }, { in: "10 minutes", prompt: "x" }, { in: "0m", prompt: "x" }, { in: "10m" }, { prompt: "x" }, { in: "5m", at: "2031-05-27T13:30:00Z", prompt: "x" }, { cron: "bad", prompt: "x" }, { cron: "0 9 * * *", prompt: "x", timezone: "Mars/Base" }, { cron: 5, prompt: "x" }, { at: null, prompt: "x" }, "text", null, { cron: "0 9 * * *", prompt: "x", deliveryMode: "other" }, { in: "10m", prompt: " " }, { cron: " ", prompt: "x" },
  ].map(payload => ({ text: call("cron.add", payload), cron: true, locale, input: pick(inputs) }))),
  ...["zh", "en"].flatMap(locale => [["cron.list", {}], ["cron.remove", { id: "{JOB}" }], ["cron.remove", { id: "nope" }], ["cron.remove", {}], ["cron.toggle", { id: "{JOB}" }], ["cron.toggle", { id: "{JOB}", enabled: true }], ["cron.toggle", { id: "nope" }], ["cron.toggle", { id: 3 }], ["cron.run", { id: "{JOB}" }], ["cron.run", { id: "nope" }], ["cron.run", null], ["cron.other", {}]].map(([name, payload]) => ({ text: call(name as string, payload), cron: true, seeded: true, locale, input: inputs[0] }))),
  ...["cron.list", "cron.remove", "cron.toggle", "cron.run", "cron.add"].map(name => ({ text: call(name, { id: "x", in: "5m", prompt: "x" }) })),
  ...Array.from({ length: 160 }, () => ({ text: call(pick(["send.card", "lark.card"]), cardPayload()), locale: pick(["zh", "en"]), input: pick(inputs), ...(random(6) ? {} : { fail: [0] }) })),
  ...Array.from({ length: 60 }, () => ({ text: call("send.choice", pick([
    () => ({ question: pick(["Q", "", 3]), options: [pick(["a", 1, null, { label: "L" }, { value: "V" }, { label: "L", value: "V", description: "D", prompt: "P" }, { text: "T", style: "danger" }]), "b"] }), () => ({ title: pick(["T", " "]), body: "B", actions: Array.from({ length: random(14) }, (_, index) => `c${index}`) }), () => ({ prompt: "M", options: [element(), pick(values), { label: "x", style: "primary", url: "https://example.com", kind: "k" }] }), () => ({ options: "x" }),
  ])()), locale: pick(["zh", "en", "ja"]), input: pick(inputs) })),
  ...Array.from({ length: 420 }, () => ({ text: Array.from({ length: 1 + random(6) }, () => pick(parts)).join(pick(["", "\n", " "])), locale: pick(["zh", "en", "ja"]), input: pick(inputs), ...(random(3) ? {} : { fail: [random(5), random(8)] }), ...(random(8) ? {} : { bypass: true }) })),
];

// Pictures: the cards they arrive in, and what happens when one is refused.
const [B, E, P] = [files[1]!, files[18]!, files[13]!];
const three = `P1 图\n[send-image:${B}]\n\n## P2 **图**\n[send-image:${E}]\n[send-image:${W}/f.jpg]\n完`;
const batched = call("send.batch", { images: [{ path: B, caption: "一" }, E, { path: `${W}/f.jpg`, caption: "三" }], files: [files[0]], message: "都在这" });
const titled = call("send.image", { path: B, caption: "标题" });
const failures: Failure[] = [
  { message: "message is too large" }, { message: "Request payload exceeds the size limit" }, { message: "oversized entity" }, { message: "ENTITY TOO LARGE" }, { message: "too-large" }, { message: "message_too_large" }, { message: "too large" }, { message: "card\ntoo large" },
  { message: `card ${"x".repeat(48)}too large` }, { message: `card${"x".repeat(47)} too large` }, { message: `card${"图".repeat(48)}too large` }, { message: `card${"图".repeat(49)}too large` },
  { message: "refused", status: 413 }, { message: "refused", statusCode: "413" }, { message: "refused", statusCode: 400, status: 413 }, { message: "refused", statusCode: null, status: 413 }, { message: "refused", status: 500 },
  { message: "refused", code: "PAYLOAD too large" }, { message: "card", msg: "is", error: "too large" }, { message: "refused", response: { data: { msg: "card is oversize" } } }, { message: "refused", response: { status: 413 } }, { message: "refused", error: { error: { error: { status: 413 } } } },
  { message: "outer", cause: { message: "inner", cause: { message: "message exceeds the limit" } } }, { message: "outer", cause: { message: "x", status: 413 } }, { message: "0", cause: { message: "1", cause: { message: "2", cause: { message: "3", cause: { message: "4", cause: { message: "5", cause: { message: "6", cause: { message: "7", cause: { message: "8", status: 413 } } } } } } } } },
  { message: "0", cause: { message: "1", cause: { message: "2", cause: { message: "3", cause: { message: "4", cause: { message: "5", cause: { message: "6", cause: { message: "7", status: 413 } } } } } } } },
  { message: `socket hang up ${"token"}=abcdefghijklmnop1234`, code: "ECONNRESET" }, { message: "gateway_request_timeout" }, { message: "" },
];
const pictures: Scenario[] = [
  ...[three, batched, titled, `[send-image:${B}]`, call("send.batch", { images: [B, E], captions: 1 }), call("send.batch", { images: [{ path: B, caption: " " }, { path: E, caption: "" }] })].flatMap((text): Scenario[] => [
    { text }, { text, noKeys: true }, { text, input: inputs[1], locale: "en" },
    ...[[0], [1], [0, 1], [0, 1, 2]].map(badUploads => ({ text, badUploads })), { text, badUploads: [1], fail: [0] }, { text, badUploads: [0], fail: [0, 1, 2] },
    ...[0, 1, 2].flatMap(cardLimit => [{ text, cardLimit, error: failures[0]! }, { text, cardLimit, error: failures[0]!, input: inputs[0] }, { text, cardLimit, error: failures[0]!, badUploads: [1] }, { text, cardLimit }]),
    ...[[0], [1], [2], [3], [0, 1], [1, 2], [0, 1, 2], [0, 1, 2, 3], [1, 2, 3, 4], [0, 1, 2, 3, 4, 5, 6]].flatMap(fail => [{ text, fail }, { text, fail, error: failures[0]! }]),
    ...(["send", "upload"] as const).flatMap(on => [B, E].flatMap(file => [{ text, removes: { on, file } }, { text, removes: { on, file }, cardLimit: 0, error: failures[0]! }, { text, removes: { on, file }, cardLimit: 0, error: failures[0]!, fail: [3, 4, 5, 6] }])),
  ]),
  ...failures.flatMap(error => [{ text: three, cardLimit: 1, error }, { text: titled, cardLimit: 0, error, input: inputs[0] }]),
  { text: `[send-image:${P}]\n[send-image:${B}]\n[send-image:${files[9]}]\n[send-image:${files[8]}]\n[send-image:${E}]` }, { text: call("send.batch", { images: [P, B, files[9], E] }) }, { text: call("send.batch", { images: [P, files[9]] }) }, { text: call("send.batch", { images: [P, B] }), fail: [0] },
  { text: Array.from({ length: 5 }, (_, index) => `图 ${index}\n[send-image:${W}/big${index % 4}.png]`).join("\n"), big: 50 }, { text: call("send.batch", { images: [0, 1, 2, 3].map(index => `${W}/big${index}.png`) }), big: 40 }, { text: call("send.batch", { images: [0, 1].map(index => `${W}/big${index}.png`) }), big: 121, badUploads: [1] },
  ...Array.from({ length: 120 }, (): Scenario => ({
    text: Array.from({ length: 1 + random(7) }, () => pick(["P 图\n", "\n", "# 题\n", "文字 ", ...[B, E, P, `${W}/f.jpg`, `${W}/g.webp`, files[9]!].map(file => `[send-image:${file}]`), titled, batched])).join(pick(["", "\n"])),
    locale: pick(["zh", "en", "ja"]), input: pick(inputs), ...(random(2) ? { cardLimit: random(3), error: pick(failures) } : {}), ...(random(3) ? {} : { badUploads: [random(3), random(5)] }), ...(random(3) ? {} : { fail: [random(5), random(8)] }), ...(random(5) ? {} : { bypass: true }),
  })),
];
fixed.push(...pictures);
const asError = ({ message, cause, ...properties }: Failure): Error => Object.assign(new Error(message), properties, cause ? { cause: asError(cause) } : {});

const base = realpathSync(mkdtempSync(path.join(os.tmpdir(), "delivery-scenarios-")));
function prepare(root: string, scenario: Scenario): string {
  const bot = path.join(root, "bot");
  const workspace = path.join(bot, "workspace");
  for (const folder of [path.join(workspace, "folder"), path.join(workspace, "out"), path.join(root, "outside"), path.join(root, "extra")]) mkdirSync(folder, { recursive: true });
  const png = Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), Buffer.from("png")]);
  for (const [name, body] of [["a.txt", "A"], ["b.png", png], ["c.MP4", "mp4"], ["d.mp3", "mp3"], ["报告 (1).pdf", "pdf"], ["empty.txt", ""], [".env", "K=1"], ["e.png", "e"], ["f.jpg", "f"], ["g.webp", "g"], ["out/r.txt", "r"]] as const) writeFileSync(path.join(workspace, name), body);
  writeFileSync(path.join(root, "outside", "o.txt"), "o"); writeFileSync(path.join(root, "outside", "p.png"), "p"); writeFileSync(path.join(root, "extra", "x.txt"), "x");
  for (const index of scenario.big ? [0, 1, 2, 3] : []) { writeFileSync(path.join(workspace, `big${index}.png`), ""); truncateSync(path.join(workspace, `big${index}.png`), scenario.big! * 1024 * 1024); }
  symlinkSync(path.join(workspace, "a.txt"), path.join(workspace, "link.txt"));
  symlinkSync(path.join(root, "outside", "o.txt"), path.join(workspace, "away.txt"));
  linkSync(path.join(workspace, "a.txt"), path.join(workspace, "hard.txt"));
  writeFileSync(path.join(bot, "config.json"), JSON.stringify({ engine: "codex", timezone: "Asia/Tokyo", locale: scenario.locale ?? "zh", ...(scenario.bypass ? { approvalMode: "bypass" } : {}) }));
  return bot;
}
const TIMES = /\d{4}-\d\d-\d\dT[\d:.]+Z/g;
const cases = [];
try {
  for (const [index, scenario] of fixed.entries()) {
    const root = path.join(base, `r${index}`);
    const stateDir = prepare(root, scenario);
    const store = new CronStore(stateDir, { defaultTimezone: "Asia/Tokyo" });
    let job = "";
    if (scenario.seeded) {
      const about = { channel: "lark" as const, chatId: 11, userId: 12, chatType: "private" as const, larkChatId: "gw_1", conversationKey: "lark:gw_1", locale: "zh" as const };
      job = (await store.add({ ...about, cronExpr: "0 9 * * *", prompt: "每天的事", deliveryMode: "agent" } as never)).id;
      await store.add({ ...about, cronExpr: "30 13 27 5 *", targetAt: "2031-05-27T04:30:00.000Z", runOnce: true, prompt: "一次的事", description: "说明", deliveryMode: "notify", enabled: false } as never);
      await store.add({ ...about, chatId: 99, conversationKey: "lark:gw_2", larkChatId: "gw_2", cronExpr: "0 9 * * *", prompt: "别人的" } as never);
    }
    const real = <T>(value: T): T => JSON.parse(JSON.stringify(value ?? null).replaceAll("{ROOT}", root).replaceAll("{JOB}", job)) as T;
    const sent: unknown[] = [];
    const scheduler = { refresh: async () => { sent.push({ scheduler: "refresh" }); }, runJobNow: async (id: string) => { sent.push({ scheduler: "run", id }); return true; } };
    let calls = 0, uploads = 0;
    const content = (body: Buffer) => body.length > 100 ? `<${body.length} bytes>` : body.toString("utf8");
    const happened = (kind: "send" | "upload", count: number) => { if (count === 0 && scenario.removes?.on === kind) rmSync(real(scenario.removes.file), { force: true }); };
    const known = {
      profile: "gateway",
      send: async (to: string, message: Record<string, unknown>, options?: unknown) => {
        const call = calls++;
        happened("send", call);
        const images = ((message.card as { body?: { elements?: unknown } })?.body?.elements as { tag?: string }[] | undefined);
        const tooMany = scenario.cardLimit !== undefined && Array.isArray(images) && images.filter(element => element?.tag === "img").length > scenario.cardLimit;
        if (tooMany || scenario.fail?.includes(call)) { sent.push({ refused: Object.keys(message) }); throw asError(scenario.error ?? { message: "send refused" }); }
        const shown = Object.fromEntries(Object.entries(message).map(([key, value]) => [key, Buffer.isBuffer((value as { source?: unknown })?.source) ? { ...(value as object), source: content((value as { source: Buffer }).source) } : value]));
        sent.push({ to, content: shown, options: options ?? {} });
        return { messageId: `msg_${call + 1}` };
      },
      uploadImage: async (body: Buffer) => {
        const upload = uploads++;
        happened("upload", upload);
        sent.push({ upload: content(body) });
        if (scenario.badUploads?.includes(upload)) throw new Error("upload_failed");
        return scenario.noKeys ? "" : `att_${upload + 1}`;
      },
      groupWorkspaces: async () => { if (scenario.folders === "error") throw new Error("offline"); return real(scenario.folders ?? []); },
    };
    // Core asks which optional methods a channel has. The answer must be the one
    // of the App's channel, and no call may go unnoticed.
    const channel = new Proxy(known, {
      get: (target, name) => Reflect.get(target, name) ?? (typeof name === "string" && Object.hasOwn(GatewayChannel.prototype, name)
        ? () => { sent.push({ unexpected: name }); throw new Error(`unexpected ${name}`); } : undefined),
    });
    const runtime = createCoreServiceRuntime({
      ...(scenario.cron ? { cronRuntime: { store, scheduler } as never } : {}),
      createDocument: async () => { throw new Error("gateway_native_operation_required"); },
    });
    const text = real(scenario.text);
    const input = { channel: channel as never, runtime, chatId: "gw_1", text, stateDir, ...real(scenario.input ?? {}) } as never;
    const outcome = await withChannelProfile("gateway", () => deliverCoreResponse(input)).then(result => ({ result }), (error: Error) => ({ error: `${error.name}: ${error.message}` }));
    const context = { stateDir, ...real({ requestOutputDir: scenario.input?.requestOutputDir, workspaceOverride: scenario.input?.workspaceOverride }) } as never;
    const preflight = await withChannelProfile("gateway", () => preflightCoreResponseDeliveryDirectives(text, context));
    const repair = await withChannelProfile("gateway", () => shouldRepairCoreDeliveryFollowup("好了吗", `已经发送了\n${text}`, context));
    const log = path.join(stateDir, "timeline.log.jsonl");
    const timeline = existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").map(line => { const { timestamp: _, ...event } = JSON.parse(line); return event; }) : [];
    const jobs = scenario.cron ? (await store.list()).map(({ createdAt: _c, updatedAt: _u, ...record }: Record<string, unknown>) => record) : [];
    let ids: string[] = scenario.cron ? jobs.map(record => String(record.id)) : [];
    if (job && !ids.includes(job)) ids = [job, ...ids];
    let shown = JSON.stringify({ outcome, sent, preflight, timeline, jobs, choices: [...runtime.choiceCards.values()].map(({ createdAt: _, ...card }) => card) }).replaceAll(JSON.stringify(root).slice(1, -1), "{ROOT}");
    ids.forEach((id, at) => { shown = shown.replaceAll(id, `{JOB${at}}`); });
    // The pattern of a one-time job is in the timezone of this computer.
    for (const record of jobs) if (record.runOnce) shown = shown.replaceAll(`"cronExpr":"${record.cronExpr}"`, "\"cronExpr\":\"{ONCE}\"");
    if (/"in":/.test(scenario.text)) shown = shown.replace(TIMES, "{TIME}").replace(/\d{4}-\d\d-\d\d \d\d:\d\d/g, "{WHEN}");
    const { sent: s, ...rest } = JSON.parse(shown.replace(/"fileIdentity":"[^"]*"/g, '"fileIdentity":"#"'));
    cases.push({ ...scenario, repair, sent: s, ...rest });
    rmSync(root, { recursive: true, force: true });
  }
} finally { rmSync(base, { recursive: true, force: true }); }
writeFileSync(new URL("./delivery-scenarios.json", import.meta.url), JSON.stringify(cases));
console.log(cases.length, cases.filter(item => item.outcome.error).length);
