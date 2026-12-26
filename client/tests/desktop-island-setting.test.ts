import { afterEach, expect, it, vi } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

afterEach(() => { vi.unstubAllGlobals(); vi.resetModules(); });

it.each(["win32", "darwin", "linux"])("follows the shared desktop island switch on %s", async platform => {
  const initial = platform === "win32", on = vi.fn();
  const invoke = vi.fn().mockResolvedValue({ supported: true, enabled: initial });
  vi.stubGlobal("window", { tarobotDesktop: { version: 1, engine: "electron", platform, invoke, on, openSocket: vi.fn() } });
  const { loadDesktopIsland, useDesktopIsland } = await import("../src/desktop-island-setting.js");
  function Switch() {
    const { supported, enabled } = useDesktopIsland();
    return supported ? String(enabled) : "unavailable";
  }
  const read = () => renderToStaticMarkup(createElement(Switch));
  await loadDesktopIsland();
  if (platform === "linux") {
    expect(on).not.toHaveBeenCalled();
    expect(invoke).not.toHaveBeenCalled();
    expect(read()).toBe("unavailable");
    return;
  }
  await loadDesktopIsland();
  expect(on).toHaveBeenCalledOnce();
  expect(on).toHaveBeenCalledWith("desktop-island", expect.any(Function));
  expect(invoke).toHaveBeenCalledWith("desktop_island", { action: "get" });
  expect(read()).toBe(String(initial));
  on.mock.calls[0]![1]({ type: "enabled", enabled: !initial });
  expect(read()).toBe(String(!initial));
});
