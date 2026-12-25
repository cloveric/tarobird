import { afterEach, expect, it } from "vitest";
import { titleUnavailableReasonSchema } from "../../src/client-protocol/conversation-title.js";
import { HubHttpError } from "../src/http-error.js";
import { setLocale } from "../src/i18n.js";
import { titleGenerationError, titleGenerationUnsupported, titleGenerationUnsupportedNote } from "../src/title-generation.js";

afterEach(() => setLocale("system"));

it("withholds a generated title only when the connected Bot says its engine cannot write one", () => {
  expect(titleGenerationUnsupported({ titleGeneration: false })).toBe(true);
  expect(titleGenerationUnsupported({ titleGeneration: true })).toBe(false);
  // An offline Bot, or a Host or worker that does not report it: the request gives the answer.
  expect(titleGenerationUnsupported({})).toBe(false);
  expect(titleGenerationUnsupported(undefined)).toBe(false);
});

it("gives each refusal its own sentence and never shows a code or the worker's words", () => {
  setLocale("zh");
  const unavailable = (detail?: unknown) => titleGenerationError(new HubHttpError(409, "conversation_title_unavailable", detail));
  const generic = unavailable();
  expect(generic).toBe("当前主机或 Bot 暂时无法生成标题。");
  const sentences = titleUnavailableReasonSchema.options.map(reason => unavailable({ reason }));
  expect(new Set(sentences).size).toBe(sentences.length);
  for (const sentence of sentences) {
    expect(sentence).not.toBe(generic);
    expect(sentence).not.toMatch(/[a-z]_[a-z]/);
  }
  // The limits a retry cannot lift point at renaming by hand.
  for (const reason of ["engine_unsupported", "budget", "turn_limit", "bot_offline", "no_title"])
    expect(unavailable({ reason })).toContain("重命名");
  for (const detail of [{ reason: "disk /private/path is missing" }, { reason: 7 }, "engine_unsupported", null, { other: "budget" }])
    expect(unavailable(detail)).toBe(generic);
  expect(titleGenerationError(new HubHttpError(409, "conversation_title_busy"))).toBe("Bot 或标题生成操作正在忙，请稍后重试。");
  expect(titleGenerationError(new HubHttpError(409, "conversation_title_stale"))).toBe("对话已更新，请核对当前标题后重试。");
  expect(titleGenerationError(new HubHttpError(503, "bot_offline"))).toBe("未能生成标题，请稍后重试。");
  expect(titleGenerationError(new Error("offline"))).toBe("未能生成标题，请稍后重试。");
});

it("has every sentence in English and Japanese", () => {
  const all = () => [
    ...titleUnavailableReasonSchema.options.map(reason => titleGenerationError(new HubHttpError(409, "conversation_title_unavailable", { reason }))),
    titleGenerationUnsupportedNote(),
  ];
  setLocale("zh");
  const chinese = all();
  for (const locale of ["en", "ja"] as const) {
    setLocale(locale);
    all().forEach((sentence, index) => expect(sentence, chinese[index]).not.toBe(chinese[index]));
  }
});
