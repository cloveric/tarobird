import { useId } from "react";
import { ArrowRight, AudioLines, Globe, X } from "lucide-react";
import { t, useLocale } from "./i18n.js";
import "./first-chat-setup.css";

/** Two optional capabilities, offered once in the first local Bot's empty chat.
 * It reads no host state: installing and checking stay in voice settings and in
 * the prepared setup message, so nothing here polls or claims a result. */
export function FirstChatSetup({ windows, openVoice, askBot, openMore, dismiss }: {
  /** The one-click voice installer does not support Windows hosts. */
  windows: boolean;
  openVoice: () => void;
  askBot: (feature: "asr" | "search") => void;
  openMore: () => void;
  dismiss: () => void;
}) {
  useLocale(); const id = useId();
  return <section className="first-chat-setup" aria-labelledby={id}>
    <header>
      <h3 id={id}>{t("推荐顺手开启")}</h3>
      <p>{t("可选增强，不开启也能直接发消息")}</p>
      <button type="button" className="first-chat-dismiss" onClick={dismiss}>{t("收起")}<X size={14} aria-hidden="true"/></button>
    </header>
    <div className="first-chat-cards">
      <article aria-labelledby={`${id}-voice`}>
        <span className="first-chat-icon" aria-hidden="true"><AudioLines size={18}/></span>
        <h4 id={`${id}-voice`}>{t("本地语音转写")}<small>{t("千问 Qwen3-ASR 0.6B")}</small></h4>
        <p>{windows ? t("Windows 暂不支持一键安装此服务，可让 Bot 协助检查兼容环境。") : t("在本机部署千问模型，发语音自动转文字。约 2 GB，需 Python 3.12 与 ffmpeg。")}</p>
        <footer><small>{windows ? t("新建草稿，不自动发送") : t("前往「设置 → 语音转写」")}</small>
          <button type="button" className="primary" onClick={windows ? () => askBot("asr") : openVoice}>{windows ? t("让 Bot 协助配置") : t("前往部署")}<ArrowRight size={15} aria-hidden="true"/></button></footer>
      </article>
      <article aria-labelledby={`${id}-search`}>
        <span className="first-chat-icon" aria-hidden="true"><Globe size={18}/></span>
        <h4 id={`${id}-search`}>{t("联网搜索")}<small>Tavily + Brave</small></h4>
        <p>{t("为 Bot 接入实时网页搜索，需使用你自己的 API 密钥。点击后先生成配置消息，由你确认。")}</p>
        <footer><small>{t("新建草稿，不自动发送")}</small>
          <button type="button" className="primary" onClick={() => askBot("search")}>{t("配置搜索")}<ArrowRight size={15} aria-hidden="true"/></button></footer>
      </article>
    </div>
    <button type="button" className="first-chat-more" onClick={openMore}>{t("更多能力（通义听悟 · Skills 与 MCP）")}</button>
  </section>;
}
