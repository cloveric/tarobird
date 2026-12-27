import { useId } from "react";
import { ArrowRight, AudioLines, ChevronRight, Globe, Server, Smartphone, X } from "lucide-react";
import { t, useLocale } from "./i18n.js";
import { ProjectInvitation } from "./ProjectInvitation.js";
import { QingYuDownload, qingYuPlatform } from "./QingYuDownload.js";
import "./first-chat-setup.css";

/** Optional peers in the first local chat. Nothing here polls a service,
 * prepares a pairing code or starts installation. */
export function FirstChatSetup({ platform, askBot, openMore, dismiss, phonePairing, openRelay }: {
  platform?: "darwin" | "win32" | "linux";
  askBot: (feature: "search") => void;
  openMore: () => void;
  openRelay?: () => void;
  dismiss: () => void;
  /** When given, a third card offers the existing pairing flow. Only `open`
   * starts that flow; `dismiss` puts off this card alone and leaves the rest. */
  phonePairing?: { syncing?: boolean; open: () => void; dismiss: () => void };
}) {
  useLocale(); const id = useId();
  const qingyu = qingYuPlatform(platform);
  return <section className="first-chat-setup" aria-labelledby={id}>
    <header>
      <h3 id={id}>{t("推荐顺手开启")}</h3>
      <p>{t("可选增强，不开启也能直接发消息")}</p>
      <button type="button" className="first-chat-dismiss" onClick={dismiss}>{t("收起")}<X size={14} aria-hidden="true"/></button>
    </header>
    <div className={phonePairing && qingyu ? "first-chat-cards first-chat-trio" : "first-chat-cards"}>
      {phonePairing && <article aria-labelledby={`${id}-phone`}>
        <span className="first-chat-icon" aria-hidden="true"><Smartphone size={18}/></span>
        <h4 id={`${id}-phone`}>{t("连接手机")}<small>{t("用 TaroBird 手机端扫码")}</small></h4>
        <p>{t("在手机上继续和 Bot 对话。扫码后，在电脑上输入手机显示的 8 位配对码。")}</p>
        <footer className="first-chat-pair">
          <button type="button" className="first-chat-alt" onClick={() => phonePairing.dismiss()}>{t("稍后再说")}</button>
          <button type="button" className="primary" disabled={phonePairing.syncing} onClick={() => phonePairing.open()}>
            {phonePairing.syncing ? t("正在同步…") : <>{t("连接手机")}<ArrowRight size={15} aria-hidden="true"/></>}
          </button>
        </footer>
      </article>}
      {qingyu && <article aria-labelledby={`${id}-voice`}>
        <span className="first-chat-icon" aria-hidden="true"><AudioLines size={18}/></span>
        <h4 id={`${id}-voice`}>{t("本机语音转写")}<small>{qingyu}</small></h4>
        <p>{t("在这台电脑上安装清语并启用兼容的本机识别服务，TaroBird 就能用它转写语音消息。")}</p>
        <footer className="first-chat-pair"><QingYuDownload/></footer>
      </article>}
      <article aria-labelledby={`${id}-search`}>
        <span className="first-chat-icon" aria-hidden="true"><Globe size={18}/></span>
        <h4 id={`${id}-search`}>{t("联网搜索")}<small>Tavily + Brave</small></h4>
        <p>{t("为 Bot 接入实时网页搜索，需使用你自己的 API 密钥。点击后先生成配置消息，由你确认。")}</p>
        <footer><small>{t("新建草稿，不自动发送")}</small>
          <button type="button" className="primary" onClick={() => askBot("search")}>{t("配置搜索")}<ArrowRight size={15} aria-hidden="true"/></button></footer>
      </article>
    </div>
    {openRelay && <button type="button" className="first-chat-relay" onClick={openRelay}>
      <Server size={16} aria-hidden="true"/>
      <span><strong>{t("已有云服务器？")}</strong>{" "}{t("让 Bot 帮你搭建 TaroBird Relay，外出也能连回这台电脑。")}</span>
      <ChevronRight size={15} aria-hidden="true"/>
    </button>}
    <div className="first-chat-links">
      <ProjectInvitation placement="first"/>
      <button type="button" className="first-chat-more" onClick={openMore}>{t("更多能力（通义听悟 · Skills 与 MCP）")}</button>
    </div>
  </section>;
}
