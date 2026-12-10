import { Capacitor } from "@capacitor/core";
import { isDesktop, isElectron } from "./desktop-bridge.js";

/** Strict offline CSP for sandboxed standalone HTML previews when inline scripts are allowed. */
export const HTML_PREVIEW_CSP_SCRIPTS =
  "default-src 'none'; style-src 'unsafe-inline' data:; script-src 'unsafe-inline' 'unsafe-eval'; img-src data: blob:; font-src data:; media-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

/** Strict offline CSP for static-only HTML previews (zero script execution). */
export const HTML_PREVIEW_CSP_STATIC =
  "default-src 'none'; style-src 'unsafe-inline' data:; script-src 'none'; img-src data: blob:; font-src data:; media-src data:; connect-src 'none'; frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'";

const DOCTYPE_PREFIX = /^\s*<!doctype\b[^>]*>/i;
const SAFE_DOCTYPE = /^<!doctype\s+html(?:\s+(?:public|system)\s+["'][^"'<>]*["'](?:\s+["'][^"'<>]*["'])?)?\s*>$/i;
const DOCUMENT_SHELL_HINT = /<(?:html|head|body)\b/i;

/** Only explicit .html / .htm filenames route to rendered HTML preview. */
export function isHtmlFilename(name: string): boolean {
  return /\.html?$/i.test(name.trim());
}

/** Reuses the native Capacitor subframe bridge isolation guard from Widget.tsx.
 * On older native mobile builds without the native subframe guard, returns false
 * so HtmlReader degrades cleanly to sandbox="" (static HTML/CSS only). */
export function canRunSandboxedHtmlScripts(): boolean {
  if (!Capacitor.isNativePlatform()) return true;
  if (typeof document === "undefined" || !document.querySelector('meta[name="tarobot-widget-guard"][content="1"]')) {
    return false;
  }
  if (["android", "ios"].includes(Capacitor.getPlatform())) {
    try {
      return (window as unknown as { tarobotWidgetIsolation?: { supported(): boolean } })
        .tarobotWidgetIsolation?.supported() === true;
    } catch {
      return false;
    }
  }
  return true;
}

/** Resolves the fixed offline sandbox relay shell URL per runtime, matching Widget.tsx. */
export function resolveHtmlPreviewSandboxSrc(): string {
  if (isElectron()) return "tarobot-widget://sandbox/html-preview-sandbox.html";
  if (isDesktop()) {
    return typeof navigator !== "undefined" && navigator.userAgent.includes("Windows")
      ? "http://widget.localhost/html-preview-sandbox.html"
      : "widget://localhost/html-preview-sandbox.html";
  }
  return new URL("html-preview-sandbox.html", document.baseURI).href;
}

/** Wraps/prefixes untrusted HTML with our strict offline CSP and no-referrer meta tags.
 * Placing the security meta tags immediately after the leading doctype (before any user
 * markup or comments) defeats HTML comment smuggling (`<!-- <head> -->`) while letting
 * the HTML5 parser merge `<html lang="..." class="...">` attributes and preserve `<head>`. */
export function prepareHtmlPreviewDocument(rawHtml: string, options: { allowScripts: boolean }): string {
  const csp = options.allowScripts ? HTML_PREVIEW_CSP_SCRIPTS : HTML_PREVIEW_CSP_STATIC;
  const securityMeta = `<meta http-equiv="Content-Security-Policy" content="${csp}"><meta name="referrer" content="no-referrer">`;
  const cleaned = rawHtml.replace(/^\uFEFF/, "");
  const doctypeMatch = DOCTYPE_PREFIX.exec(cleaned);
  if (doctypeMatch) {
    const rawDoctype = doctypeMatch[0].trim();
    const doctype = SAFE_DOCTYPE.test(rawDoctype) ? rawDoctype : "<!doctype html>";
    const rest = cleaned.slice(doctypeMatch[0].length);
    return `${doctype}${securityMeta}\n${rest}`;
  }
  if (DOCUMENT_SHELL_HINT.test(cleaned)) {
    return `<!doctype html>${securityMeta}\n${cleaned}`;
  }
  return `<!doctype html><html><head><meta charset="utf-8">${securityMeta}<meta name="viewport" content="width=device-width,initial-scale=1"></head><body>${cleaned}</body></html>`;
}
