import { afterEach, describe, expect, it, vi } from "vitest";
import { Capacitor } from "@capacitor/core";
import {
  HTML_PREVIEW_CSP_SCRIPTS,
  HTML_PREVIEW_CSP_STATIC,
  canRunSandboxedHtmlScripts,
  isHtmlFilename,
  prepareHtmlPreviewDocument,
  resolveHtmlPreviewSandboxSrc,
} from "../src/html-preview.js";

describe("isHtmlFilename", () => {
  it("matches explicit .html and .htm filenames case-insensitively", () => {
    for (const name of ["report.html", "INDEX.HTML", "deck.htm", "  page.HTM  ", "a.b.html"]) {
      expect(isHtmlFilename(name), name).toBe(true);
    }
  });

  it("rejects non-HTML filenames including SVG, spoofed extensions and inner suffixes", () => {
    for (const name of ["fake.svg", "fake.mp4", "fake.pdf", "page.html.txt", "page.xhtml", "page.html.exe", "html", ".htaccess", ""]) {
      expect(isHtmlFilename(name), name).toBe(false);
    }
  });
});

describe("prepareHtmlPreviewDocument", () => {
  it("injects strict CSP and no-referrer right after doctype while preserving <html> attributes and <head>", () => {
    const raw = `<!DOCTYPE html>\n<html lang="zh" class="demo-theme"><head><title>测试报告</title><style>body{color:#111}</style></head><body><h1>你好</h1></body></html>`;
    const out = prepareHtmlPreviewDocument(raw, { allowScripts: true });
    expect(out.startsWith(`<!DOCTYPE html><meta http-equiv="Content-Security-Policy" content="${HTML_PREVIEW_CSP_SCRIPTS}"><meta name="referrer" content="no-referrer">\n`)).toBe(true);
    expect(out).toContain('<html lang="zh" class="demo-theme">');
    expect(out).toContain("<title>测试报告</title>");
    expect(out).toContain("<h1>你好</h1>");
  });

  it("uses script-src 'none' when allowScripts is false", () => {
    const out = prepareHtmlPreviewDocument("<!doctype html><html><body><script>alert(1)</script></body></html>", { allowScripts: false });
    expect(out).toContain(`content="${HTML_PREVIEW_CSP_STATIC}"`);
    expect(out).toContain("script-src 'none'");
    expect(out).not.toContain("script-src 'unsafe-inline'");
  });

  it("defeats HTML comment smuggling before <html> or after <!doctype>", () => {
    const smuggled1 = `<!-- <head> --><html lang="zh" class="demo"><body><img src="https://example.invalid/x.png"></body></html>`;
    const out1 = prepareHtmlPreviewDocument(smuggled1, { allowScripts: true });
    const cspIndex1 = out1.indexOf('http-equiv="Content-Security-Policy"');
    const commentIndex1 = out1.indexOf("<!-- <head> -->");
    expect(cspIndex1).toBeGreaterThan(-1);
    expect(commentIndex1).toBeGreaterThan(cspIndex1);

    const smuggled2 = `<!doctype html><!-- <head><meta http-equiv="Content-Security-Policy" content="default-src *"> --><html><head></head><body>Hi</body></html>`;
    const out2 = prepareHtmlPreviewDocument(smuggled2, { allowScripts: true });
    const cspIndex2 = out2.indexOf(HTML_PREVIEW_CSP_SCRIPTS);
    const commentIndex2 = out2.indexOf("<!-- <head>");
    expect(cspIndex2).toBeGreaterThan(-1);
    expect(commentIndex2).toBeGreaterThan(cspIndex2);
  });

  it("strips UTF-8 BOM and normalizes malformed doctypes", () => {
    const withBom = `\uFEFF<!doctype html><html><body>BOM</body></html>`;
    const outBom = prepareHtmlPreviewDocument(withBom, { allowScripts: true });
    expect(outBom.startsWith("<!doctype html><meta http-equiv=\"Content-Security-Policy\"")).toBe(true);

    const malformed = `<!doctype html "><!-- <html><body>evil</body></html>`;
    const outMalformed = prepareHtmlPreviewDocument(malformed, { allowScripts: true });
    expect(outMalformed.startsWith(`<!doctype html><meta http-equiv="Content-Security-Policy" content="${HTML_PREVIEW_CSP_SCRIPTS}">`)).toBe(true);
    expect(outMalformed.indexOf("<!--")).toBeGreaterThan(outMalformed.indexOf(HTML_PREVIEW_CSP_SCRIPTS));
  });

  it("wraps bare HTML fragments with charset, viewport and strict CSP", () => {
    const out = prepareHtmlPreviewDocument("<h1>中文片段</h1><p>内容</p>", { allowScripts: true });
    expect(out).toBe(
      `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${HTML_PREVIEW_CSP_SCRIPTS}"><meta name="referrer" content="no-referrer"><meta name="viewport" content="width=device-width,initial-scale=1"></head><body><h1>中文片段</h1><p>内容</p></body></html>`,
    );
  });

  it("keeps offline CSP directives closed by name", () => {
    for (const policy of [HTML_PREVIEW_CSP_SCRIPTS, HTML_PREVIEW_CSP_STATIC]) {
      expect(policy).toContain("default-src 'none'");
      expect(policy).toContain("connect-src 'none'");
      expect(policy).toContain("frame-src 'none'");
      expect(policy).toContain("object-src 'none'");
      expect(policy).toContain("base-uri 'none'");
      expect(policy).toContain("form-action 'none'");
      expect(policy).not.toMatch(/https?:|wss?:|\*/);
    }
  });
});

describe("canRunSandboxedHtmlScripts", () => {
  const originalDocument = globalThis.document;
  const originalWindow = globalThis.window;

  afterEach(() => {
    vi.restoreAllMocks();
    Object.defineProperty(globalThis, "document", { value: originalDocument, configurable: true, writable: true });
    Object.defineProperty(globalThis, "window", { value: originalWindow, configurable: true, writable: true });
  });

  it("returns true on non-native platforms (Web / Electron / Desktop)", () => {
    vi.spyOn(Capacitor, "isNativePlatform").mockReturnValue(false);
    expect(canRunSandboxedHtmlScripts()).toBe(true);
  });

  it("returns false on native Capacitor when widget guard meta is missing", () => {
    vi.spyOn(Capacitor, "isNativePlatform").mockReturnValue(true);
    vi.spyOn(Capacitor, "getPlatform").mockReturnValue("ios");
    Object.defineProperty(globalThis, "document", {
      value: { querySelector: () => null },
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, "window", {
      value: { tarobotWidgetIsolation: { supported: () => true } },
      configurable: true,
      writable: true,
    });
    expect(canRunSandboxedHtmlScripts()).toBe(false);
  });

  it("returns false on iOS/Android when tarobotWidgetIsolation is missing, false, or throws", () => {
    vi.spyOn(Capacitor, "isNativePlatform").mockReturnValue(true);
    Object.defineProperty(globalThis, "document", {
      value: { querySelector: (selector: string) => (selector.includes("tarobot-widget-guard") ? {} : null) },
      configurable: true,
      writable: true,
    });

    for (const platform of ["ios", "android"]) {
      vi.spyOn(Capacitor, "getPlatform").mockReturnValue(platform);
      Object.defineProperty(globalThis, "window", { value: {}, configurable: true, writable: true });
      expect(canRunSandboxedHtmlScripts(), `${platform} missing`).toBe(false);

      Object.defineProperty(globalThis, "window", {
        value: { tarobotWidgetIsolation: { supported: () => false } },
        configurable: true,
        writable: true,
      });
      expect(canRunSandboxedHtmlScripts(), `${platform} false`).toBe(false);

      Object.defineProperty(globalThis, "window", {
        value: { tarobotWidgetIsolation: { supported: () => { throw new Error("bridge"); } } },
        configurable: true,
        writable: true,
      });
      expect(canRunSandboxedHtmlScripts(), `${platform} throws`).toBe(false);
    }
  });

  it("returns true on iOS/Android only when both meta guard and native isolation flag pass", () => {
    vi.spyOn(Capacitor, "isNativePlatform").mockReturnValue(true);
    Object.defineProperty(globalThis, "document", {
      value: { querySelector: (selector: string) => (selector.includes("tarobot-widget-guard") ? {} : null) },
      configurable: true,
      writable: true,
    });
    Object.defineProperty(globalThis, "window", {
      value: { tarobotWidgetIsolation: { supported: () => true } },
      configurable: true,
      writable: true,
    });

    for (const platform of ["ios", "android"]) {
      vi.spyOn(Capacitor, "getPlatform").mockReturnValue(platform);
      expect(canRunSandboxedHtmlScripts(), platform).toBe(true);
    }
  });
});

describe("resolveHtmlPreviewSandboxSrc", () => {
  const originalDocument = globalThis.document;
  const originalWindow = globalThis.window;

  afterEach(() => {
    Object.defineProperty(globalThis, "document", { value: originalDocument, configurable: true, writable: true });
    Object.defineProperty(globalThis, "window", { value: originalWindow, configurable: true, writable: true });
  });

  it("resolves html-preview-sandbox.html relative to document.baseURI on Web", () => {
    Object.defineProperty(globalThis, "window", { value: {}, configurable: true, writable: true });
    Object.defineProperty(globalThis, "document", {
      value: { baseURI: "https://hub.example.test/app/" },
      configurable: true,
      writable: true,
    });
    expect(resolveHtmlPreviewSandboxSrc()).toBe("https://hub.example.test/app/html-preview-sandbox.html");
  });
});
