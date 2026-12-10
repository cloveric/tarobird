import { useCallback, useContext, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { Code2, Eye, RotateCw } from "lucide-react";
import {
  canRunSandboxedHtmlScripts,
  prepareHtmlPreviewDocument,
  resolveHtmlPreviewSandboxSrc,
} from "./html-preview.js";
import { RuntimeHostActiveContext } from "./RuntimeHost.js";
import { t, useLocale } from "./i18n.js";
import "./html-reader.css";

export type HtmlPreviewMode = "preview" | "source";

const HTML_PREVIEW_ALLOW =
  "camera 'none'; microphone 'none'; geolocation 'none'; clipboard-read 'none'; clipboard-write 'none'";

export function HtmlReader({
  text,
  truncated,
  name,
  mode,
  onModeChange,
  hideToolbar = false,
  reloadVersion = 0,
  active = true,
  sourceRenderer,
}: {
  text: string;
  truncated: boolean;
  name: string;
  mode?: HtmlPreviewMode;
  onModeChange?: (mode: HtmlPreviewMode) => void;
  hideToolbar?: boolean;
  reloadVersion?: number;
  active?: boolean;
  sourceRenderer?: ReactNode;
}) {
  useLocale();
  const hostActive = useContext(RuntimeHostActiveContext);
  const frameActive = active && hostActive;
  const [internalMode, setInternalMode] = useState<HtmlPreviewMode>("preview");
  const [internalReload, setInternalReload] = useState(0);
  const activeMode = mode ?? internalMode;
  const setMode = (next: HtmlPreviewMode) => {
    if (mode === undefined) setInternalMode(next);
    onModeChange?.(next);
  };

  const allowScripts = canRunSandboxedHtmlScripts();
  const srcDoc = useMemo(() => prepareHtmlPreviewDocument(text, { allowScripts }), [text, allowScripts]);
  const relaySrc = useMemo(() => (allowScripts ? resolveHtmlPreviewSandboxSrc() : ""), [allowScripts]);
  const frameTitle = t("HTML 预览：{0}", name);

  const instanceRef = useRef<{
    id: number;
    srcDoc: string;
    allowScripts: boolean;
    reloadVersion: number;
    internalReload: number;
  } | null>(null);
  if (
    !instanceRef.current
    || instanceRef.current.srcDoc !== srcDoc
    || instanceRef.current.allowScripts !== allowScripts
    || instanceRef.current.reloadVersion !== reloadVersion
    || instanceRef.current.internalReload !== internalReload
  ) {
    instanceRef.current = {
      id: (instanceRef.current?.id ?? 0) + 1,
      srcDoc,
      allowScripts,
      reloadVersion,
      internalReload,
    };
  }
  const frameKey = instanceRef.current.id;

  const frameRef = useRef<HTMLIFrameElement>(null);
  const deliveredFrameRef = useRef<HTMLIFrameElement | null>(null);

  const deliverDocument = useCallback(() => {
    if (!allowScripts || activeMode !== "preview" || !frameActive) return;
    const frame = frameRef.current;
    if (!frame || deliveredFrameRef.current === frame) return;
    const target = frame.contentWindow;
    if (!target) return;
    deliveredFrameRef.current = frame;
    target.postMessage({ type: "tarobird-html-preview-init", document: srcDoc, title: frameTitle }, "*");
  }, [activeMode, allowScripts, frameActive, frameTitle, srcDoc]);

  useLayoutEffect(() => {
    if (!allowScripts || activeMode !== "preview" || !frameActive) {
      deliveredFrameRef.current = null;
      return;
    }
    const onMessage = (event: MessageEvent) => {
      if (event.source !== frameRef.current?.contentWindow) return;
      if (
        event.data
        && typeof event.data === "object"
        && (event.data as { type?: unknown }).type === "tarobird-html-preview-shell-ready"
      ) {
        deliverDocument();
      }
    };
    window.addEventListener("message", onMessage);
    return () => window.removeEventListener("message", onMessage);
  }, [activeMode, allowScripts, frameActive, deliverDocument]);

  return (
    <div className="html-reader">
      {!hideToolbar && (
        <div className="html-reader-toolbar">
          <div className="html-reader-segmented" role="group" aria-label={t("HTML 预览视图")}>
            <button
              type="button"
              className={activeMode === "preview" ? "is-active" : undefined}
              aria-pressed={activeMode === "preview"}
              onClick={() => setMode("preview")}
            >
              <Eye size={14} aria-hidden="true"/>
              <span>{t("预览")}</span>
            </button>
            <button
              type="button"
              className={activeMode === "source" ? "is-active" : undefined}
              aria-pressed={activeMode === "source"}
              onClick={() => setMode("source")}
            >
              <Code2 size={14} aria-hidden="true"/>
              <span>{t("源码")}</span>
            </button>
          </div>
          {activeMode === "preview" && (
            <button
              type="button"
              className="html-reader-reload"
              onClick={() => setInternalReload((value) => value + 1)}
            >
              <RotateCw size={14} aria-hidden="true"/>
              <span>{t("刷新")}</span>
            </button>
          )}
        </div>
      )}

      {truncated && (
        <p className="document-preview-note html-preview-note">
          {t("预览显示前 1 MB，另存为可查看完整文件。")}
        </p>
      )}

      {activeMode === "preview" ? (
        <div className="html-preview-stage">
          {frameActive && (allowScripts ? (
            <iframe
              key={frameKey}
              ref={frameRef}
              className="html-preview-frame"
              title={frameTitle}
              src={relaySrc}
              sandbox="allow-scripts"
              referrerPolicy="no-referrer"
              allow={HTML_PREVIEW_ALLOW}
              onLoad={deliverDocument}
            />
          ) : (
            <iframe
              key={frameKey}
              className="html-preview-frame"
              title={frameTitle}
              srcDoc={srcDoc}
              sandbox=""
              referrerPolicy="no-referrer"
              allow={HTML_PREVIEW_ALLOW}
            />
          ))}
        </div>
      ) : sourceRenderer ? (
        <div className="html-preview-source-wrap">{sourceRenderer}</div>
      ) : (
        <pre className="html-preview-source" tabIndex={0}>{text}</pre>
      )}
    </div>
  );
}
