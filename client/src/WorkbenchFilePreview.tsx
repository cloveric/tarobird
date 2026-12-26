import { useEffect, useState, useSyncExternalStore } from "react";
import { FileText, Lock, RefreshCw } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import { previewAttachment, type AttachmentPreview } from "./attachment-export.js";
import { CodeBlock } from "./CodeBlock.js";
import type { HubConnection } from "./connection.js";
import { DocumentReader, SpreadsheetReader } from "./DocumentReader.js";
import { isHtmlFilename } from "./html-preview.js";
import { HubHttpError } from "./http-error.js";
import { t, useLocale } from "./i18n.js";
import { MarkdownText } from "./MarkdownText.js";
import { PdfReader } from "./PdfReader.js";
import type { AttachmentSource } from "./download-buffer.js";
import { WORKSPACE_FILES_MAX_TEXT_BYTES } from "../../src/client-protocol/workspace-files.js";
import { workbenchFileName, type WorkbenchFile } from "./workbench-file.js";
import { decodeWorkspacePreviewBlob, readWorkspacePreview } from "./workspace-preview.js";

type Preview =
  | { kind: "text" | "markdown"; text: string; truncated: boolean; language?: string }
  | { kind: "pdf" | "docx" | "spreadsheet" | "image"; blob: Blob }
  | { kind: "sensitive" | "unsupported" | "too_large" };

function passiveMarkup(name: string) {
  return isHtmlFilename(name) || /\.(svg|svgz|xhtml)$/i.test(name);
}

async function readAttachmentPreview(blob: Blob, name: string): Promise<Preview> {
  const mime = blob.type.split(";", 1)[0]!.trim().toLowerCase();
  const markup = passiveMarkup(name) || /^(text\/html|application\/xhtml\+xml|image\/svg\+xml)$/.test(mime);
  const preview: AttachmentPreview = markup
    ? { kind: "text", text: await blob.slice(0, 1024 * 1024).text(), truncated: blob.size > 1024 * 1024 }
    : await previewAttachment(blob, name);
  if (preview.kind === "text" || preview.kind === "html" || preview.kind === "markdown") {
    return { kind: preview.kind === "markdown" ? "markdown" : "text", text: preview.text, truncated: preview.truncated,
      language: markup ? mime === "image/svg+xml" || /\.svg$/i.test(name) ? "svg" : "html" : /\.txt$/i.test(name) ? "text" : undefined };
  }
  if (preview.kind === "image" || preview.kind === "docx" || preview.kind === "spreadsheet" || preview.kind === "pdf") {
    return { kind: preview.kind, blob: preview.blob };
  }
  return { kind: "unsupported" };
}

async function loadWorkspacePreview(connection: HubConnection, conversationId: string, botId: string, path: string, signal: AbortSignal, reveal: boolean): Promise<Preview> {
  const preview = await readWorkspacePreview(connection, conversationId, botId, path, signal, { reveal, passive: true });
  switch (preview.kind) {
    case "sensitive":
    case "too_large":
      return { kind: preview.kind };
    case "text":
      return { kind: preview.markdown && !passiveMarkup(preview.name) ? "markdown" : "text",
        text: preview.content, language: preview.language, truncated: preview.truncated };
    case "pdf":
      return { kind: "pdf", blob: decodeWorkspacePreviewBlob(preview.base64, preview.mime) };
    case "office": {
      const kind = /\.docx$/i.test(preview.name) ? "docx" : "spreadsheet";
      return { kind, blob: decodeWorkspacePreviewBlob(preview.base64, "application/octet-stream") };
    }
    case "image": {
      const prefix = `data:${preview.mime};base64,`;
      // Older Hosts return SVG in the image response. Decode to bounded text.
      if (preview.mime === "image/svg+xml" && preview.dataUrl.startsWith(prefix)) {
        const blob = decodeWorkspacePreviewBlob(preview.dataUrl.slice(prefix.length), preview.mime);
        return { kind: "text", text: await blob.slice(0, WORKSPACE_FILES_MAX_TEXT_BYTES).text(), truncated: blob.size > WORKSPACE_FILES_MAX_TEXT_BYTES, language: "svg" };
      }
      if (!passiveMarkup(preview.name) && /^image\/(png|jpeg|gif|webp|avif|bmp|x-icon|vnd\.microsoft\.icon)$/.test(preview.mime) && preview.dataUrl.startsWith(prefix)) {
        return { kind: "image", blob: decodeWorkspacePreviewBlob(preview.dataUrl.slice(prefix.length), preview.mime) };
      }
      return { kind: "unsupported" };
    }
    case "binary":
      return { kind: "unsupported" };
  }
}

function FileImage({ blob, name }: { blob: Blob; name: string }) {
  const [resource, setResource] = useState<{ blob: Blob; url: string }>();
  useEffect(() => {
    const url = URL.createObjectURL(blob);
    setResource({ blob, url });
    return () => URL.revokeObjectURL(url);
  }, [blob]);
  return resource?.blob === blob ? <div className="workbench-file-image"><img src={resource.url} alt={name}/></div> : null;
}

function PreviewBody({ preview, name, reveal }: { preview: Preview; name: string; reveal(): void }) {
  switch (preview.kind) {
    case "sensitive":
      return <div className="wf-state-box"><Lock size={18}/><p>{t("为避免意外暴露密钥或令牌，{0} 默认不直接预览内容。", name)}</p>
        <button type="button" className="wf-retry-btn" onClick={reveal}>{t("确认查看内容")}</button></div>;
    case "too_large":
      return <p className="workbench-file-status" role="status">{t("文件过大，暂不支持直接预览。")}</p>;
    case "unsupported":
      return <p className="workbench-file-status" role="status">{t("此文件不支持内置预览，请另存为后使用对应应用打开。")}</p>;
    case "image":
      return <FileImage blob={preview.blob} name={name}/>;
    case "pdf":
      return <PdfReader blob={preview.blob} name={name}/>;
    case "docx":
      return <DocumentReader blob={preview.blob}/>;
    case "spreadsheet":
      return <SpreadsheetReader blob={preview.blob}/>;
    case "text":
    case "markdown":
      return <div className="workbench-file-text" tabIndex={0} role="region" aria-label={t("文档内容")}>
        {preview.truncated && <p className="document-preview-note">{t("文件较大，仅显示开头部分。")}</p>}
        {preview.kind === "markdown" ? <MarkdownText text={preview.text}/> : <CodeBlock text={preview.text} language={preview.language} copyLabel={t("复制内容")}/>}
      </div>;
  }
}

export default function WorkbenchFilePreview({ connection, conversationId, file }: { connection: HubConnection; conversationId: string; file: WorkbenchFile }) {
  useLocale();
  const deleted = useSyncExternalStore(listener => connection.subscribe(listener),
    () => file.source === "attachment" && connection.attachmentDeleted(file.attachmentId));
  const [request, setRequest] = useState({ generation: 0, reveal: false });
  const name = workbenchFileName(file);
  const update = (reveal: boolean) => setRequest(old => ({ generation: old.generation + 1, reveal }));
  return <div className="workbench-file-reader">
    <header><FileText size={15} aria-hidden="true"/><span title={name}>{name}</span>
      <button type="button" className="icon-button" aria-label={t("刷新文件预览")} title={t("刷新文件预览")} onClick={() => update(false)} disabled={deleted}><RefreshCw size={16}/></button>
    </header>
    {deleted ? <p className="workbench-file-status" role="status">{t("附件已删除")}</p>
      : <FilePreviewRequest key={request.generation} connection={connection} conversationId={conversationId} file={file} name={name}
        revealed={request.reveal} reveal={() => update(true)} retry={() => update(false)}/>}
  </div>;
}

function FilePreviewRequest({ connection, conversationId, file, name, revealed, reveal, retry }: {
  connection: HubConnection; conversationId: string; file: WorkbenchFile; name: string; revealed: boolean; reveal(): void; retry(): void;
}) {
  const [result, setResult] = useState<{ preview: Preview } | { error: "deleted" | "unavailable" }>();
  const attachmentId = file.source === "attachment" ? file.attachmentId : undefined;
  const botId = file.source === "workspace" ? file.botId : undefined;
  const path = file.source === "workspace" ? file.path : undefined;
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    let source: AttachmentSource | undefined;
    const read = async () => {
      if (botId && path) return loadWorkspacePreview(connection, conversationId, botId, path, signal, revealed);
      const fetched = await connection.file(attachmentId!, { signal });
      if (signal.aborted) {
        await fetched.dispose();
        signal.throwIfAborted();
      }
      // Disk-backed attachment blobs need the file lease until the reader exits.
      source = fetched;
      return readAttachmentPreview(fetched.blob, name);
    };
    void read().then(preview => {
      if (!signal.aborted) setResult({ preview });
    }, error => {
      if (!signal.aborted) setResult({ error: error instanceof HubHttpError && error.code === "attachment_deleted" ? "deleted" : "unavailable" });
    });
    return () => { controller.abort(); void source?.dispose(); };
  }, [connection, conversationId, attachmentId, botId, path, name, revealed]);
  if (!result) return <div className="wf-state-box" role="status"><BusyMark size={18}/><span>{t("正在加载预览…")}</span></div>;
  if ("error" in result) return <div className="wf-state-box" role="alert">
    <p>{result.error === "deleted" ? t("附件已删除") : t("暂时打不开这个文件预览，可以点一下重试。")}</p>
    {result.error !== "deleted" && <button type="button" className="wf-retry-btn" onClick={retry}>{t("重试")}</button>}
  </div>;
  return <PreviewBody preview={result.preview} name={name} reveal={reveal}/>;
}
