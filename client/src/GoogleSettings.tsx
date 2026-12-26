import { useContext, useState, useSyncExternalStore } from "react";
import googleMark from "./assets/google-g.svg";
import type { HubConnection } from "./connection.js";
import { browserOnHost, googleErrorText, useGoogleAccount } from "./google-account.js";
import { GoogleDialog } from "./GoogleConnect.js";
import { t, useLocale } from "./i18n.js";
import { RuntimeHostContext } from "./RuntimeHost.js";
import { SettingsGroupHeading } from "./SettingsParts.js";
import { useDesktopLocalHost } from "./useDesktopLocalHost.js";

/** The Google sign-in of the Host for its calendar and, with a client of the owner, for documents. */
export function GoogleSettings({ connection }: { connection: HubConnection }) {
  useLocale();
  const host = useContext(RuntimeHostContext), desktop = useDesktopLocalHost(connection.identity.hubPublicKey);
  const { state } = useSyncExternalStore(notify => connection.subscribe(notify), () => connection);
  const { status, available, error } = useGoogleAccount(connection);
  const [open, setOpen] = useState(false);
  const owner = state.user?.role === "owner";
  const connected = !!status && (status.calendar || status.docs);
  const remote = !desktop.localHost && !browserOnHost(connection);
  const detail = !owner ? t("请联系主机所有者连接 Google 账号。")
    : !available ? t("请更新并连接主机后，再连接 Google 账号。")
      : !status ? error ? googleErrorText(error) : t("正在读取…")
        : status.calendar && status.docs ? t("日历和文档已连接") : status.calendar ? status.asksDocs ? t("日历已连接，文档未授权") : t("日历已连接") : status.docs ? t("文档已连接，日历未授权")
          : status.asksDocs ? t("在工作区查看日历，把消息导出为 Google 文档") : t("在工作区查看和修改你的日程");
  return <>
    <SettingsGroupHeading scope="host" host={host}>{t("Google 账号")}</SettingsGroupHeading>
    <div className="settings-group google-settings">
      <div className="settings-row">
        <img src={googleMark} width={18} height={18} alt="" draggable={false}/>
        <div className="settings-row-text"><span>{status?.asksDocs || status?.docs ? t("日历和文档") : t("日历")}</span><small role="status">{detail}</small></div>
        {owner && <button type="button" disabled={!available} onClick={() => setOpen(true)}>{connected ? t("管理") : remote ? t("登录指引") : t("连接")}</button>}
      </div>
    </div>
    {open && <GoogleDialog connection={connection} hostName={host ?? t("我的主机")} local={desktop.localHost} close={() => setOpen(false)}/>}
  </>;
}
