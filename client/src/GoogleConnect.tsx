import { useRef, useState, type RefObject } from "react";
import { Check, FileJson, LoaderCircle } from "lucide-react";
import googleMark from "./assets/google-g.svg";
import { Outside, Step } from "./ConnectSteps.js";
import { CreationDialog } from "./CreationDialog.js";
import type { HubConnection } from "./connection.js";
import { isDesktop, openDesktopUrl } from "./desktop-bridge.js";
import { browserOnHost, googleErrorText, useGoogleAccount, type GoogleAccountView } from "./google-account.js";
import { t, useLocale } from "./i18n.js";

/** Google Cloud pages of the setup. */
export const CONSOLE = {
  // Google's own type for one person: no review, no warning page and no weekly sign-in.
  personal: "https://console.cloud.google.com/auth/overview/personal",
  calendar: "https://console.cloud.google.com/flows/enableapi?apiid=calendar-json.googleapis.com",
  docs: "https://console.cloud.google.com/flows/enableapi?apiid=docs.googleapis.com",
  clients: "https://console.developers.google.com/auth/clients",
};

/** Google's page opens in the system browser; a plain web page needs a click on a link for that. */
export const openGooglePage = async (url: string): Promise<void> => { if (isDesktop()) await openDesktopUrl(url); else window.open(url, "_blank", "noopener,noreferrer"); };

function Waiting({ view, cancel }: { view: GoogleAccountView; cancel: () => void }) {
  return <div className="connect-waiting" role="status">
    <LoaderCircle size={15} className="spin" aria-hidden="true"/>
    <span>{t("请在浏览器里完成登录，完成后这里会自动更新。")}</span>
    <span className="connect-actions">
      {view.url && <Outside href={view.url}>{t("重新打开页面")}</Outside>}
      <button type="button" className="connect-quiet" onClick={cancel}>{t("取消")}</button>
    </span>
  </div>;
}

/** Everything about the Host's Google account in one place: setting up, signing in, what it is used for, signing out.
 * `local` says whether this device is the Host's computer, the only place where Google's page can report back. */
function GoogleConnect({ connection, hostName, local }: { connection: HubConnection; hostName: string; local: boolean }) {
  useLocale();
  const { account, available, ...view } = useGoogleAccount(connection), { status, busy } = view;
  const file = useRef<HTMLInputElement>(null);
  const [leaving, setLeaving] = useState(false);
  const connect = () => { void account.connect(openGooglePage); };
  const cancel = () => { void account.cancel(); };
  const working = busy !== undefined && busy !== "read";

  if (!available) return <p className="connect-note">{t("请更新并连接主机后，再连接 Google 账号。")}</p>;
  if (!status) return <p className="connect-note" role="status">{view.error ? <>{googleErrorText(view.error)} <button type="button" className="connect-quiet" onClick={() => { void account.refresh(); }}>{t("重试")}</button></> : t("正在读取…")}</p>;
  const connected = status.docs || status.calendar;
  const error = view.error ?? (status.connecting ? undefined : status.error);
  const alert = error && <p className="connect-error" role="alert">{googleErrorText(error)}</p>;

  if (connected) return <div className="connect">
    <ul className="connect-list">
      <li><span>{t("Google 日历")}<small>{t("在工作区查看和修改你的日程")}</small></span>{status.calendar ? <em><Check size={13} aria-hidden="true"/>{t("已连接")}</em> : <em className="is-off">{t("未授权")}</em>}</li>
      <li><span>{t("Google 文档")}<small>{t("把消息导出为 Google 文档")}</small></span>{status.docs ? <em><Check size={13} aria-hidden="true"/>{t("已连接")}</em> : <em className="is-off">{t("未授权")}</em>}</li>
    </ul>
    {status.connecting ? <Waiting view={view} cancel={cancel}/>
      : leaving ? <div className="connect-confirm" role="group" aria-label={t("断开 Google 账号？")}>
        <p>{t("断开后，日历和文档都会停止使用这个账号。Google 里的内容不受影响。")}</p>
        <div className="connect-actions"><button type="button" onClick={() => setLeaving(false)}>{t("取消")}</button>
          <button type="button" className="text-danger" disabled={working} onClick={() => { void account.disconnect().then(() => setLeaving(false)); }}>{busy === "disconnect" ? t("正在断开…") : t("断开")}</button></div>
      </div>
        : <div className="connect-actions">
          {local && !(status.docs && status.calendar) && <button type="button" className="primary" disabled={working} onClick={connect}>{status.calendar ? t("授权文档") : t("授权日历")}</button>}
          {local && status.docs && status.calendar && <button type="button" disabled={working} onClick={connect}>{t("换个账号")}</button>}
          <button type="button" disabled={working} onClick={() => setLeaving(true)}>{t("断开")}</button>
        </div>}
    {alert}
  </div>;

  if (!local) return <div className="connect"><p className="connect-note">{t("Google 要求在主机所在的电脑上登录。请在「{0}」上打开 TaroBird，再到这里连接；之后其他设备都能直接使用。", hostName)}</p>{alert}</div>;
  if (status.error === "google_platform_unsupported") return <div className="connect">{alert}</div>;
  const { configured } = status;
  return <div className="connect">
    <ol className="connect-steps">
      <Step number={1} state={configured ? "done" : "current"} title={t("在 Google Cloud 准备登录")}>
        {!configured && <>
          <p>{t("只需做一次，大约五分钟。选「个人」类型，不用审核，也不会过期。")}</p>
          <ul className="connect-list-steps">
            <li><Outside href={CONSOLE.personal}>{t("新建个人应用")}</Outside></li>
            <li>{t("启用接口")}<Outside href={CONSOLE.calendar}>{t("Google 日历")}</Outside><Outside href={CONSOLE.docs}>{t("Google 文档")}</Outside></li>
            <li><Outside href={CONSOLE.clients}>{t("创建客户端")}</Outside><span>{t("类型选「桌面应用」，再下载 JSON 文件")}</span></li>
          </ul>
        </>}
      </Step>
      <Step number={2} state={configured ? "done" : "current"} title={configured ? t("登录配置已导入") : t("选择下载的 JSON 文件")}>
        <input ref={file} type="file" accept=".json,application/json" hidden aria-label={t("选择 JSON 文件")} onChange={event => {
          const [chosen] = event.target.files ?? []; event.target.value = "";
          if (chosen) void account.importClient(chosen);
        }}/>
        {configured ? <button type="button" className="connect-quiet" disabled={working} onClick={() => file.current?.click()}>{t("换一个文件")}</button>
          : <div className="connect-actions"><button type="button" className="primary" disabled={working} onClick={() => file.current?.click()}><FileJson size={15} aria-hidden="true"/>{busy === "import" ? t("正在导入…") : t("选择文件")}</button></div>}
      </Step>
      <Step number={3} state={configured ? "current" : "later"} title={t("登录 Google")}>
        {configured && (status.connecting ? <Waiting view={view} cancel={cancel}/> : <>
          <p>{t("日历和文档共用这一次登录，在 Google 页面上可以只勾选其中一项。")}</p>
          <div className="connect-actions"><button type="button" className="primary" disabled={working} onClick={connect}><img src={googleMark} width={15} height={15} alt="" draggable={false}/>{busy === "connect" ? t("正在打开…") : t("连接 Google 账号")}</button></div>
        </>)}
      </Step>
    </ol>
    {alert}
    <p className="connect-note">{t("登录信息只存在「{0}」的系统钥匙串里，TaroBird 不经手你的 Google 密码。", hostName)}</p>
  </div>;
}

export function GoogleDialog({ connection, hostName, local, returnFocus, close }: { connection: HubConnection; hostName: string; /** The App runs on this Host's computer. */ local: boolean; returnFocus?: RefObject<HTMLElement | null>; close: () => void }) {
  useLocale();
  const { status } = useGoogleAccount(connection), connected = !!status && (status.calendar || status.docs);
  return <CreationDialog title={t("Google 账号")} subtitle={connected ? t("已连接到「{0}」", hostName) : t("连接后，日历会显示你的 Google 日程")} close={close} closeLabel={t("关闭")} showHost={false} returnFocus={returnFocus} className="connect-dialog google-dialog">
    <GoogleConnect connection={connection} hostName={hostName} local={local || browserOnHost(connection)}/>
  </CreationDialog>;
}
