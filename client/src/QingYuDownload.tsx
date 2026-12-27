import { useState } from "react";
import { ExternalLink } from "lucide-react";
import { openDesktopUrl } from "./desktop-bridge.js";
import { t, useLocale } from "./i18n.js";

export function qingYuPlatform(platform?: string) {
  if (platform === "darwin") return t("推荐清语 · Apple 芯片 Mac");
  if (platform === "win32") return t("推荐清语 · Windows x64");
}

export function QingYuDownload() {
  useLocale();
  const [failed, setFailed] = useState(false);
  async function download() {
    setFailed(false);
    try { await openDesktopUrl("https://github.com/cloveric/tarovoice/releases/latest"); }
    catch { setFailed(true); }
  }
  return <>
    {failed && <small role="alert">{t("无法打开清语下载页，请重试。")}</small>}
    <button type="button" className="primary" onClick={download}>{t("下载清语")}<ExternalLink size={15} aria-hidden="true"/></button>
  </>;
}
