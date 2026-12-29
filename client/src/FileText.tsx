import { Check, Copy } from "lucide-react";
import { useEffect, useState } from "react";
import { writeClipboardText } from "./clipboard-write.js";
import { t } from "./i18n.js";

/** Lines as an editor counts them: the newline that ends the file does not start another one. */
export const textLines = (text: string): number => text === "" ? 0 : text.split("\n").length - (text.endsWith("\n") ? 1 : 0);

/** A file's text beside its line numbers. The numbers are neither selected nor copied. */
export function NumberedCode({ text }: { text: string }) {
  return <div className="wf-numbered">
    <span aria-hidden="true">{Array.from({ length: textLines(text) }, (_, index) => index + 1).join("\n")}</span>
    <pre><code>{text}</code></pre>
  </div>;
}

export function CopyFileButton({ text }: { text: string }) {
  const [result, setResult] = useState<"copied" | "failed">();
  useEffect(() => setResult(undefined), [text]);
  useEffect(() => {
    if (!result) return;
    const timer = setTimeout(() => setResult(undefined), 2000);
    return () => clearTimeout(timer);
  }, [result]);
  return <button type="button" className="wf-mini-btn" aria-label={t("复制内容")} onClick={() => void writeClipboardText(text).then(() => setResult("copied"), () => setResult("failed"))}>
    {result === "copied" ? <Check size={13}/> : <Copy size={13}/>}<span role="status">{result === "copied" ? t("已复制") : result === "failed" ? t("复制失败") : t("复制")}</span>
  </button>;
}
