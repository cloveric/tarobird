import { useState, type RefObject } from "react";
import googleMark from "./assets/google-g.svg";
import phoenix from "./assets/calendar/phoenix.webp";
import { CreationDialog } from "./CreationDialog.js";
import type { HubConnection } from "./connection.js";
import { isDesktop, openDesktopUrl } from "./desktop-bridge.js";
import { browserOnHost, googleErrorText, useGoogleAccount } from "./google-account.js";
import { t, useLocale } from "./i18n.js";
import "./calendar-paper.css";

/** Google's page opens in the system browser; a plain web page needs a click on a link for that. */
const openGooglePage = async (url: string): Promise<void> => { if (isDesktop()) await openDesktopUrl(url); else window.open(url, "_blank", "noopener,noreferrer"); };
export const GoogleMark = ({ size = 16 }: { size?: number }) => <img src={googleMark} width={size} height={size} alt="" draggable={false}/>;

/** The Host's Google sign-in as the person meets it. `local` says whether this device is the Host's computer,
 * the only place where Google's page can report back. */
export function useGoogleSignIn(connection: HubConnection, hostName: string, local: boolean) {
  const { account, available, status, url, busy, error: failed } = useGoogleAccount(connection), here = local || browserOnHost(connection);
  const error = failed ?? (status?.connecting ? undefined : status?.error);
  /** Why there is nothing to click. */
  const blocked = !available ? t("主机不在线，连上后再登录 Google。")
    : !status ? error ? googleErrorText(error) : t("正在读取…")
      : !here ? t("请在「{0}」这台电脑上登录 Google，之后这里就能直接用。", hostName)
        : error === "google_platform_unsupported" || !status.configured ? googleErrorText(error ?? "google_not_configured") : undefined;
  return {
    calendar: !!status?.calendar, docs: !!status?.docs, blocked, available,
    /** The answer of the Host is still on its way. */
    reading: available && !status && !error,
    waiting: here && !!status?.connecting, url,
    error: blocked || !error ? undefined : googleErrorText(error),
    busy: busy !== undefined && busy !== "read",
    connect: () => { void account.connect(openGooglePage); },
    cancel: () => { void account.cancel(); },
    disconnect: () => account.disconnect(),
  };
}
export type GoogleSignIn = ReturnType<typeof useGoogleSignIn>;

export function GoogleButton({ google, again }: { google: GoogleSignIn; again?: boolean }) {
  return <button type="button" className="paper-button is-ink" disabled={!!google.blocked || google.busy} onClick={google.connect}><span className="paper-logo"><GoogleMark size={18}/></span>{again ? t("重新登录 Google") : t("用 Google 登录")}</button>;
}
/** Google's page is open in the browser. */
export function GoogleWaiting({ google }: { google: GoogleSignIn }) {
  return <section className="paper-waiting" role="status" aria-label={t("去浏览器点一下「允许」")}>
    <h2>{t("去浏览器点一下「允许」")}</h2><p>{t("Google 的页面已经打开，点完会自动回来。")}</p>
    <img src={phoenix} alt="" draggable={false}/>
    <div className="paper-buttons">
      {google.url && <a className="paper-button is-white" href={google.url} target="_blank" rel="noopener noreferrer">{t("重新打开浏览器")}</a>}
      <button type="button" className="paper-button is-dim" onClick={google.cancel}>{t("取消")}</button>
    </div>
  </section>;
}
/** Asks before the Host forgets the sign-in, which documents use too. */
export function GoogleLeave({ google, close }: { google: GoogleSignIn; close: () => void }) {
  return <div className="paper-confirm" role="group" aria-label={t("断开 Google 账号？")}>
    <p>{t("断开后，日历和文档都会停止使用这个账号。Google 里的内容不受影响。")}</p>
    <div><button type="button" autoFocus disabled={google.busy} onClick={close}>{t("取消")}</button>
      <button type="button" className="is-danger" disabled={google.busy} onClick={() => { void google.disconnect().then(close); }}>{google.busy ? t("正在断开…") : t("断开")}</button></div>
  </div>;
}

/** The Google account in Settings: signing in, what it is used for, signing out. */
export function GoogleDialog({ connection, hostName, local, returnFocus, close }: { connection: HubConnection; hostName: string; /** The App runs on this Host's computer. */ local: boolean; returnFocus?: RefObject<HTMLElement | null>; close: () => void }) {
  useLocale();
  const google = useGoogleSignIn(connection, hostName, local), [leaving, setLeaving] = useState(false);
  const connected = google.calendar || google.docs;
  return <CreationDialog title={t("Google 账号")} subtitle={connected ? t("已连接到「{0}」", hostName) : undefined} close={close} closeLabel={t("关闭")} showHost={false} returnFocus={returnFocus} className="google-dialog">
    <div className="paper google-panel">
      {google.waiting ? <GoogleWaiting google={google}/> : <>
        {connected ? <ul className="paper-cards">
          <li className={`paper-card is-google${google.calendar ? "" : " is-off"}`}><span className="paper-logo"><GoogleMark size={21}/></span><span><strong>{t("Google 日历")}</strong><small>{google.calendar ? t("在工作区查看和修改你的日程") : t("还没有允许使用日历")}</small></span></li>
          <li className={`paper-card is-google${google.docs ? "" : " is-off"}`}><span className="paper-logo"><GoogleMark size={21}/></span><span><strong>{t("Google 文档")}</strong><small>{google.docs ? t("把消息导出为 Google 文档") : t("还没有允许使用文档")}</small></span></li>
        </ul> : <><div className="paper-sky"><img src={phoenix} alt="" draggable={false}/></div><p>{t("登录一次，日历和文档就都能用。")}</p></>}
        {(google.blocked ?? google.error) && <p className={google.error ? "paper-alert" : "paper-note"} role={google.error ? "alert" : undefined}>{google.blocked ?? google.error}</p>}
        {leaving ? <GoogleLeave google={google} close={() => setLeaving(false)}/> : <div className="paper-buttons">
          {!(google.calendar && google.docs) && !google.blocked && <GoogleButton google={google} again={connected}/>}
          {connected && <button type="button" className="paper-button is-plain" disabled={google.busy} onClick={() => setLeaving(true)}>{t("断开")}</button>}
        </div>}
        <p className="paper-note">{t("登录信息只存在「{0}」的系统钥匙串里，TaroBird 不经手你的 Google 密码。", hostName)}</p>
      </>}
    </div>
  </CreationDialog>;
}
