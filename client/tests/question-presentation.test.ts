import { describe, expect, it } from "vitest";
import { isDuplicateStepHeader, presentQuestionOption } from "../src/question-presentation.js";

describe("isDuplicateStepHeader", () => {
  it("returns true when header is empty or whitespace", () => {
    expect(isDuplicateStepHeader({ header: "", question: "这条视频你希望控制在多长?" })).toBe(true);
    expect(isDuplicateStepHeader({ header: "   ", question: "Favorite color?" })).toBe(true);
  });

  it("returns true when trimmed header matches trimmed question", () => {
    expect(isDuplicateStepHeader({
      header: "这条视频你希望控制在多长?",
      question: "这条视频你希望控制在多长?",
    })).toBe(true);
    expect(isDuplicateStepHeader({
      header: "  主画风选哪一种？（上一条刚用过暖调书房） ",
      question: "主画风选哪一种？（上一条刚用过暖调书房）",
    })).toBe(true);
  });

  it("returns false when header is a distinct short label", () => {
    expect(isDuplicateStepHeader({
      header: "连接方式",
      question: "你希望手机怎样连接主电脑？",
    })).toBe(false);
    expect(isDuplicateStepHeader({
      header: "同步内容",
      question: "请选择两项需要优先同步的内容。",
    })).toBe(false);
  });
});

describe("presentQuestionOption", () => {
  it("extracts leading recommended marker and trailing Chinese explanation", () => {
    const option = { label: "(Recommended) 3 分钟左右（约 1250 字，信息密度高、更利于完播）" };
    const presented = presentQuestionOption(option);

    expect(presented).toEqual({
      title: "3 分钟左右",
      description: "约 1250 字，信息密度高、更利于完播",
      recommended: true,
    });
    // Never mutates the original option label.
    expect(option.label).toBe("(Recommended) 3 分钟左右（约 1250 字，信息密度高、更利于完播）");
  });

  it("handles Chinese and Japanese leading recommended markers with fullwidth or ASCII parentheses", () => {
    expect(presentQuestionOption({ label: "（推荐） 稳妥灰度发布" })).toEqual({
      title: "稳妥灰度发布",
      description: undefined,
      recommended: true,
    });
    expect(presentQuestionOption({ label: "(推奨) デフォルト設定を使う" })).toEqual({
      title: "デフォルト設定を使う",
      description: undefined,
      recommended: true,
    });
    expect(presentQuestionOption({ label: "(recommended) Keep current branch" })).toEqual({
      title: "Keep current branch",
      description: undefined,
      recommended: true,
    });
  });

  it("splits trailing Chinese parenthetical explanations when no explicit description exists", () => {
    expect(presentQuestionOption({
      label: "4 分钟左右（约 1650 字，把 5 大亮点和细节全部讲透）",
    })).toEqual({
      title: "4 分钟左右",
      description: "约 1650 字，把 5 大亮点和细节全部讲透",
      recommended: false,
    });
    expect(presentQuestionOption({
      label: "2 分钟左右（约 800 字，短平快强钩子种草）",
    })).toEqual({
      title: "2 分钟左右",
      description: "约 800 字，短平快强钩子种草",
      recommended: false,
    });
  });

  it("preserves explicit option descriptions instead of splitting trailing parentheticals", () => {
    expect(presentQuestionOption({
      label: "(Recommended) 3 分钟左右（约 1250 字，信息密度高、更利于完播）",
      description: "来自协议的官方说明",
    })).toEqual({
      title: "3 分钟左右（约 1250 字，信息密度高、更利于完播）",
      description: "来自协议的官方说明",
      recommended: true,
    });
  });

  it("does not split short technical parens, trailing recommended tags, or short titles", () => {
    expect(presentQuestionOption({ label: "Claude (Opus)" })).toEqual({
      title: "Claude (Opus)",
      description: undefined,
      recommended: false,
    });
    expect(presentQuestionOption({ label: "自动选择（推荐）" })).toEqual({
      title: "自动选择（推荐）",
      description: undefined,
      recommended: false,
    });
    expect(presentQuestionOption({ label: "模式（五字内）" })).toEqual({
      title: "模式（五字内）",
      description: undefined,
      recommended: false,
    });
    expect(presentQuestionOption({ label: "A（这是一个超过六个字符的详细说明）" })).toEqual({
      title: "A（这是一个超过六个字符的详细说明）",
      description: undefined,
      recommended: false,
    });
    expect(presentQuestionOption({ label: "测试（      ）" })).toEqual({
      title: "测试（      ）",
      description: undefined,
      recommended: false,
    });
  });

  it("does not strip a label that consists solely of a recommended marker", () => {
    expect(presentQuestionOption({ label: "(Recommended)" })).toEqual({
      title: "(Recommended)",
      description: undefined,
      recommended: false,
    });
  });
});
