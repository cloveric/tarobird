import { useContext, useState, useSyncExternalStore } from "react";
import googleMark from "./assets/google-g.svg";
import type { HubConnection } from "./connection.js";
import { browserOnHost, googleErrorText, useGoogleAccount } from "./google-account.js";
import { GoogleDocsDialog } from "./GoogleConnect.js";
import { t, useLocale } from "./i18n.js";
import { RuntimeHostContext } from "./RuntimeHost.js";
import { SettingsGroupHeading } from "./SettingsParts.js";
import { useDesktopLocalHost } from "./useDesktopLocalHost.js";

/** Docs uses the owner's export client, independently of Calendar. */
export function GoogleSettings({ connection }: { connection: HubConnection }) {
  useLocale();
  const host = useContext(RuntimeHostContext), desktop = useDesktopLocalHost(connection.identity.hubPublicKey);
  const { state } = useSyncExternalStore(notify => connection.subscribe(notify), () => connection);
  const { status, available, error } = useGoogleAccount(connection, "docs");
  const [open, setOpen] = useState(false);
  const owner = state.user?.role === "owner";
  const connected = !!status?.docs;
  const remote = !desktop.localHost && !browserOnHost(connection);
  const detail = !owner ? t("请联系主机所有者连接 Google 账号。")
    : !available ? t("请更新并连接主机后，再连接 Google 账号。")
      : !status ? error ? googleErrorText(error) : t("正在读取…")
        : connected ? t("已连接") : status.error ? googleErrorText(status.error)
          : status.configured ? t("未连接") : t("主机尚未配置 Google 文档。");
  return <>
    <SettingsGroupHeading scope="host" host={host}>{t("Google 文档")}</SettingsGroupHeading>
    <div className="settings-group google-settings">
      <div className="settings-row">
        <img src={googleMark} width={18} height={18} alt="" draggable={false}/>
        <div className="settings-row-text"><span>{t("把消息导出为 Google 文档")}</span><small role="status">{detail}</small></div>
        {owner && <button type="button" disabled={!available} onClick={() => setOpen(true)}>{connected ? t("管理") : remote ? t("登录指引") : status && !status.configured ? t("如何配置") : t("连接")}</button>}
      </div>
    </div>
    {open && <GoogleDocsDialog connection={connection} hostName={host ?? t("我的主机")} local={desktop.localHost} close={() => setOpen(false)}/>}
  </>;
}
