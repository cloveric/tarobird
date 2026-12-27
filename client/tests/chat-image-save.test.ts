import { afterEach, expect, it, vi } from "vitest";
import { Capacitor } from "@capacitor/core";
import { attachmentSaveLabel, chatImageSaveLabel } from "../src/attachment-export.js";
import { setLocale } from "../src/i18n.js";

afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); setLocale("zh"); });

it.each([
  ["zh", "保存原图", "另存为"],
  ["en", "Save original image", "Save as"],
  ["ja", "元の画像を保存", "名前を付けて保存"],
] as const)("names the authenticated original only on Electron (%s)", (locale, original, generic) => {
  setLocale(locale);
  expect(chatImageSaveLabel()).toBe(generic);
  vi.stubGlobal("window", { tarobotDesktop: { engine: "electron" } });
  expect(chatImageSaveLabel()).toBe(original);
  expect(attachmentSaveLabel()).toBe(generic);
});

it("keeps the phone save action", () => {
  setLocale("zh");
  vi.spyOn(Capacitor, "isNativePlatform").mockReturnValue(true);
  expect(chatImageSaveLabel()).toBe("保存到手机");
});
