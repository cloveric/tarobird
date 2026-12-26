import { afterEach, expect, it } from "vitest";
import { setLocale } from "../src/i18n.js";
import { scheduleBlockReason } from "../src/schedule-block.js";

afterEach(() => setLocale("zh"));

it.each([
  ["zh", "预算已用尽，任务未执行。"],
  ["en", "Budget exhausted. Task did not run."],
  ["ja", "予算を使い切ったため、タスクは実行されませんでした。"],
] as const)("localizes a blocked run in %s without replacing other errors", (locale, expected) => {
  setLocale(locale);
  expect(scheduleBlockReason("budget_exhausted")).toBe(expected);
  for (const other of [null, "", "legacy failure", "budget_exhausted: details", "BUDGET_EXHAUSTED"]) {
    expect(scheduleBlockReason(other)).toBeUndefined();
  }
});
