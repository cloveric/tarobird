import { t, type SupportedLocale } from "./i18n.js";

const project = "https://github.com/cloveric/tarobird-relay";

export function relayLinks(locale: SupportedLocale) {
  return {
    project: project + ({ zh: "/blob/main/README.zh-CN.md", en: "", ja: "/blob/main/README.ja.md" })[locale],
    guide: `${project}/blob/main/docs/setup${locale === "zh" ? "" : `.${locale}`}.md`,
  };
}

/** Safe to copy between machines. No host metadata, URLs from settings or credentials. */
export function relaySetupPrompt() {
  return [
    t("请按 TaroBird Relay 官方项目的部署说明，帮我在自己的 Linux VPS 上搭建或升级中转。"),
    `${project}/blob/main/docs/agent.md`,
    t("先只读检查现有服务，保留配置、证书、配对和线路。不要在聊天中索取密码或私钥，也不要把真实主机信息写入仓库。"),
    t("新建时让我选择仅 TCP（默认）或 TCP 加实验性屏幕 UDP。升级时沿用现有设置。说明方案，等我确认再部署。"),
    t("列出要在云服务商防火墙里放行的端口，新增电脑或更换端口时也要列出。从外网逐个确认，没放行的告诉我是哪一个。"),
    t("请先用独立端口验证外网 HTTPS、主机身份、附件传输和重连。标明未验证的项目，告诉我中转地址和回退方法，等我确认后再切换。"),
  ].join("\n");
}
