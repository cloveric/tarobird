import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { defaultNetworkName } from "../client/src/network-name.js";
import { hostNameSchema } from "../src/client-protocol/host-profile.js";
import { setLocale } from "../client/src/i18n.js";
beforeEach(() => vi.stubGlobal("document", { documentElement: { lang: "zh-CN" } }));
afterEach(() => { setLocale("zh"); vi.unstubAllGlobals(); });
it.each([["zh", "我的网络"], ["en", "My network"], ["ja", "マイネットワーク"]] as const)("names a new network after nobody's computer in %s", (locale, name) => {
  setLocale(locale);
  expect(defaultNetworkName()).toBe(name);
  expect(hostNameSchema.safeParse(name).success).toBe(true);
});
