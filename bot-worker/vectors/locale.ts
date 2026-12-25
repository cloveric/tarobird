// Run after every change to src/locales: npx tsx bot-worker/vectors/locale.ts
//
// Writes the message table of the Rust worker (crates/locale/data/host-messages.bin,
// described in crates/locale/src/catalog.rs) and locale.json, the expected
// results for crates/locale/tests/vectors.rs.
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { withChannelProfile } from "../../src/core/channel-profile.js";
import * as core from "../../src/core/locale.js";
import { HOST_EN } from "../../src/locales/host-en.js";
import { HOST_JA } from "../../src/locales/host-ja.js";
import { HOST_MESSAGE_CATALOGS, hostT } from "../../src/locales/index.js";
import * as locale from "../../src/runtime/locale.js";

const root = path.join(import.meta.dirname, "../..");
const en: Record<string, string> = HOST_EN;
const ja: Record<string, string> = HOST_JA;

const keys = Object.keys(en);
const wrong = [
  ...keys.filter(key => !(key in ja)).map(key => `no Japanese text: ${key}`),
  ...Object.keys(ja).filter(key => !(key in en)).map(key => `no English text: ${key}`),
  ...keys.filter(key => [key, en[key], ja[key]].some(text => typeof text !== "string" || !text.trim() || !text.isWellFormed())).map(key => `not a text: ${key}`),
];
if (JSON.stringify(HOST_MESSAGE_CATALOGS.zh) !== '{"语言区块":"语言"}') wrong.push("HOST_ZH changed: update host_t in crates/locale/src/lib.rs");
if (Object.keys(HOST_MESSAGE_CATALOGS).join() !== "zh,en,ja") wrong.push("a language was added: update crates/locale");
if (wrong.length > 0) throw new Error(wrong.join("\n"));

const fnv = (text: string) => Buffer.from(text).reduce((hash, byte) => Math.imul(hash ^ byte, 0x01000193) >>> 0, 0x811c9dc5);
const sources = createHash("sha256");
for (const name of ["index.ts", "host-en.ts", "host-ja.ts"]) {
  sources.update(readFileSync(path.join(root, "src/locales", name), "utf8").replaceAll("\r\n", "\n"));
}
const rows = keys.map(key => ({ hash: fnv(key), texts: [key, en[key]!, ja[key]!].map(text => Buffer.from(text)) }))
  .sort((a, b) => a.hash - b.hash || Buffer.compare(a.texts[0]!, b.texts[0]!));
const words = (...values: number[]) => Buffer.from(Uint32Array.from(values).buffer);
const blocks = [0, 1, 2].map(field => Buffer.concat(rows.map(row => row.texts[field]!)));
const at = [0, 0, 0];
const index = rows.map(row => {
  const entry = words(row.hash, ...at);
  row.texts.forEach((text, field) => { at[field]! += text.length; });
  return entry;
});
writeFileSync(path.join(root, "bot-worker/crates/locale/data/host-messages.bin"), Buffer.concat([
  Buffer.from("TBL1"), sources.digest(), words(rows.length, ...blocks.map(block => block.length)),
  ...index, words(0xffffffff, ...at), ...blocks,
]));

const table = createHash("sha256");
for (const key of [...keys].sort((a, b) => Buffer.compare(Buffer.from(a), Buffer.from(b)))) {
  for (const tag of ["zh", "en", "ja"]) table.update(`${hostT(tag, key)}\0`);
}

const tags = [undefined, "", "  ", "zh", "en", "ja", "zh-CN", "ZH_tw", " ja-JP ", "en-US", "EN", "fr", "-zh", "zho", "x".repeat(35), "x".repeat(36), ` ${"y".repeat(35)} `];
const template = keys.find(key => key.includes("{0}") && key.includes("{1}"))!;
const calls: [string, ...(string | number | undefined)[]][] = [
  ["语言区块"], ["语言"], ["constructor"], ["__proto__"], ["not in the table {0}", "x"], ["not in the table {0}"],
  [template], [template, "a", 2], [template, "only"], [template, undefined, 1.5], ["{0}{1}{0}{01}{2}{9999999999999999999999}{x}{ 0}", "$&", "{0}"],
  ["{0}", 0], ["{0}", -0], ["{0}", 1e21], ["{0}", ""], ["{0}", undefined],
];
const status = [undefined, "", "failed", "error", "interrupted", "stopped", "cancelled", "canceled", "aborted", "done", "completed", "success", "succeeded", "running", "in_progress", " DONE ", "paused", "other"];
const reasons = [false, "qingyu", "converter", "failed", "empty", "audio"] as const;
const configs = [null, "", "{", "[]", "null", "7", '"zh"', "{}", '{"locale":"ja"}', '{"locale":"en-US","a":{"b":[1]}}', '{"locale":"fr"}', '{"locale":7}', '{"locale":"  "}', '\ufeff{"locale":"en"}'];
const directory = mkdtempSync(path.join(tmpdir(), "tb-locale-"));
const files = [];
for (const text of configs) {
  if (text !== null) writeFileSync(path.join(directory, "config.json"), text);
  const raw = await core.readRawCoreConfig(directory);
  files.push({ text, raw: Array.isArray(raw) ? {} : raw, locale: await core.resolveCoreLocale(directory) });
}
rmSync(directory, { recursive: true });

const json = {
  table: { count: keys.length, sha256: table.digest("hex") },
  tags: tags.map(tag => {
    const parsed = locale.LocaleSchema.safeParse(tag);
    return {
      tag, normal: locale.normalizeLocale(tag), zh: locale.normalizeLocale(tag, "zh"), chinese: locale.isChineseLocale(tag), supported: locale.isSupportedLocale(tag),
      ...(tag === undefined ? {} : { bcp47: locale.localeBcp47(tag), intl: locale.localeIntlTag(tag) }),
      parsed: parsed.data, error: parsed.error?.message,
    };
  }),
  calls: calls.flatMap(([key, ...values]) => tags.slice(0, 12).map(tag => ({
    tag, key, values: values.map(value => value === undefined ? null : value), count: values.length, out: hostT(tag, key, ...values),
  }))),
  headers: status.map(value => ({ status: value, out: ["zh", "en", "ja"].map(tag => core.renderCoreBackgroundTaskHeader(tag, value)) })),
  failures: reasons.map(reason => ({ reason, out: ["zh", "en", "ja"].map(tag => core.renderCoreAudioTranscriptionFailure(tag, reason)) })),
  core: Object.fromEntries(Object.entries({
    stopped: (tag: string) => core.renderCoreStopResult(true, tag), idle: (tag: string) => core.renderCoreStopResult(false, tag),
    queuedTaskSkipped: core.renderCoreQueuedTaskSkipped, conversationQueueWait: core.renderCoreConversationQueueWait, turnPoolWait: core.renderCoreTurnPoolWait,
    cronRuntimeMissing: core.renderCoreCronRuntimeMissing, approvalExpired: core.renderCoreApprovalExpired, chatAccessDenied: core.renderCoreChatAccessDenied,
    userAccessDenied: core.renderCoreUserAccessDenied, operatorAccessDenied: core.renderCoreOperatorAccessDenied,
  }).map(([name, render]) => [name, ["zh", "en", "ja"].map(tag => withChannelProfile("gateway", () => render(tag)))])),
  languages: locale.SUPPORTED_LANGUAGES, locales: locale.SUPPORTED_LOCALES,
  files,
};
writeFileSync(path.join(root, "bot-worker/vectors/locale.json"), `${JSON.stringify(json)}\n`);
