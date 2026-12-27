import "fake-indexeddb/auto";
import { openDB } from "idb";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { applyAppearance, restoreAppearance } from "../src/appearance.js";
import { DEFAULT_DESKTOP_LAYOUT, normalizeDesktopLayout, type DesktopLayout } from "../src/desktop-layout.js";
import { HostRegistry } from "../src/host-registry.js";
import { defaultRailKept, normalizeRailKept } from "../src/mobile-rail-kept.js";
import { ClientCache, defaultPreferences } from "../src/storage.js";

const desktopLayouts: readonly DesktopLayout[] = ["modern", "classic"];
const mirrorKey = "tarocub-appearance";

describe("device-local desktop layout preferences", () => {
  it.each(["registry", "legacy cache"] as const)("round-trips desktopLayout and both collapsed rails in the %s", async store => {
    const databaseName = "desktop-layout-" + crypto.randomUUID();
    const preferences = store === "registry" ? new HostRegistry(databaseName) : new ClientCache(databaseName);
    try {
      const initial = await preferences.preferences();
      expect(initial.desktopLayout).toBe(DEFAULT_DESKTOP_LAYOUT);
      expect(initial.desktopRailCollapsed).toBe(false);
      expect(initial.mobileRailCollapsed).toBe(false);
      expect(initial.mobileRailReduced).toBe(false);
      expect(initial.mobileRailKept).toEqual(["chats", "recent", "teamwork", "me"]);

      for (const layout of desktopLayouts) {
        await preferences.savePreferences({ ...defaultPreferences, desktopLayout: layout, desktopRailCollapsed: layout === "modern", mobileRailCollapsed: layout === "classic", mobileRailReduced: layout === "classic", mobileRailKept: ["projects", "me"] });
        const loaded = await preferences.preferences();
        expect(loaded.desktopLayout).toBe(layout);
        expect(loaded.desktopRailCollapsed).toBe(layout === "modern");
        expect(loaded.mobileRailCollapsed).toBe(layout === "classic");
        expect(loaded.mobileRailReduced).toBe(layout === "classic");
        expect(loaded.mobileRailKept).toEqual(["projects", "me"]);
      }

      const db = await openDB(databaseName);
      try {
        const older = { theme: "dark", fontSize: 16 };
        for (const stored of [
          older,
          { ...older, desktopLayout: "retired", desktopRailCollapsed: "yes", mobileRailCollapsed: "yes", mobileRailReduced: "yes", mobileRailKept: "chats" },
          { ...older, desktopLayout: null, desktopRailCollapsed: null, mobileRailCollapsed: null, mobileRailReduced: null, mobileRailKept: [] },
        ]) {
          if (store === "registry") await db.put("meta", JSON.stringify(stored), "preferences");
          else await db.put("settings", stored, "preferences");
          expect(await preferences.preferences()).toMatchObject({
            ...older,
            desktopLayout: DEFAULT_DESKTOP_LAYOUT,
            desktopRailCollapsed: false,
            mobileRailCollapsed: false,
            mobileRailReduced: false,
            mobileRailKept: defaultRailKept,
          });
        }
      } finally {
        db.close();
      }
    } finally {
      preferences.close();
    }
  });
});

it("keeps up to four known phone rail pages, in the rail's order", () => {
  expect(normalizeRailKept(["me", "retired", "chats"])).toEqual(["chats", "me"]);
  expect(normalizeRailKept(["me", "screen", "teamwork", "overview", "recent"])).toEqual(["recent", "overview", "teamwork", "screen"]);
  expect(normalizeRailKept(["retired"])).toEqual(defaultRailKept);
});

describe("startup desktop layout mirror", () => {
  const dataset: DOMStringMap = {};
  const mirror = new Map<string, string>();
  beforeEach(() => {
    mirror.clear();
    vi.stubGlobal("document", { documentElement: { dataset }, querySelector: () => null });
    vi.stubGlobal("getComputedStyle", () => ({ getPropertyValue: () => "" }));
    vi.stubGlobal("localStorage", {
      getItem: (key: string) => mirror.get(key) ?? null,
      setItem: (key: string, value: string) => mirror.set(key, value),
    });
  });
  afterEach(() => vi.unstubAllGlobals());

  it("normalizes unknown layout values to modern", () => {
    expect(normalizeDesktopLayout("classic")).toBe("classic");
    expect(normalizeDesktopLayout("modern")).toBe("modern");
    expect(normalizeDesktopLayout(undefined)).toBe("modern");
    expect(normalizeDesktopLayout("legacy")).toBe("modern");
  });

  it("applies and restores every desktop layout choice on startup", () => {
    for (const choice of desktopLayouts) {
      applyAppearance({ ...defaultPreferences, desktopLayout: choice });
      expect(dataset.desktopLayout).toBe(choice);
      expect(JSON.parse(mirror.get(mirrorKey)!)).toMatchObject({ desktopLayout: choice });
      delete dataset.desktopLayout;
      restoreAppearance();
      expect(dataset.desktopLayout).toBe(choice);
    }
  });

  it.each([
    ["Android", "Linux armv8l", 5, "classic"],
    ["iPhone", "iPhone", 5, "classic"],
    ["Macintosh", "MacIntel", 5, "classic"], // iPad using a desktop user agent
    ["Macintosh", "MacIntel", 0, "modern"],
    ["Windows NT", "Win32", 10, "modern"], // touch laptop
  ] as const)("protects the existing layout on %s / %s with %i touch points", (userAgent, platform, maxTouchPoints, expected) => {
    vi.stubGlobal("navigator", { userAgent, platform, maxTouchPoints });
    restoreAppearance();
    expect(dataset.desktopLayout).toBe(expected);
    applyAppearance({ ...defaultPreferences, desktopLayout: "modern" });
    expect(dataset.desktopLayout).toBe(expected);
    delete dataset.desktopLayout;
    restoreAppearance();
    expect(dataset.desktopLayout).toBe(expected);
  });

  it("falls back cleanly for absent, legacy, invalid, or blocked startup data", () => {
    for (const saved of [null, '{"theme":"dark"}', '{"theme":"light","desktopLayout":"retired"}', "invalid JSON"]) {
      if (saved !== null) mirror.set(mirrorKey, saved);
      dataset.desktopLayout = "classic";
      restoreAppearance();
      expect(dataset.desktopLayout).toBe("modern");
    }
    vi.stubGlobal("localStorage", {
      getItem: () => { throw new Error("storage blocked"); },
      setItem: () => { throw new Error("storage blocked"); },
    });
    applyAppearance({ ...defaultPreferences, desktopLayout: "classic" });
    expect(dataset.desktopLayout).toBe("classic");
    restoreAppearance();
    expect(dataset.desktopLayout).toBe("modern");
  });
});
