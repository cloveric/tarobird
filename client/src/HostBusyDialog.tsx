import { LoaderCircle } from "lucide-react";
import { CreationDialog } from "./CreationDialog.js";
import type { useDesktopHostAccess } from "./useDesktopHostAccess.js";
import { t, useLocale } from "./i18n.js";
import "./desktop-host.css";

/** Opening the connection restarts this computer's host. Shown only when that
 * would interrupt work: the user decides, and nothing has changed until then. */
export function HostBusyDialog({ access, joining = false, cancelled }: {
  access: Pick<ReturnType<typeof useDesktopHostAccess>, "blocked" | "waiting" | "busy" | "prepare" | "waitForIdle" | "keepRunning">;
  /** The network join continues right after the connection is open. */
  joining?: boolean;
  cancelled?: () => void;
}) {
  useLocale();
  const { blocked, waiting, busy } = access;
  if (!blocked) return null;
  const cancel = () => { access.keepRunning(); cancelled?.(); };
  const now = <button type="button" disabled={busy} onClick={() => void access.prepare("interrupt")}>{t("不等了，现在就开启（会中断当前任务）")}</button>;
  return <CreationDialog title={waiting ? t("正在等手头任务跑完") : blocked.bots ? t("有 Bot 正在工作") : t("本机主机正忙")} close={cancel} closeLabel={t("返回")} showHost={false} busy={busy} className="network-subpage host-busy-dialog">
    {waiting ? <>
      <p role="status"><LoaderCircle className="spin" size={16} aria-hidden="true"/><span>{busy ? t("正在确认任务都已结束…") : blocked.bots
        ? joining ? t("还有 {0} 个 Bot 在工作，做完后会自动开启并加入。请让这个窗口开着。", blocked.bots) : t("还有 {0} 个 Bot 在工作，做完后会自动开启。请让这个窗口开着。", blocked.bots)
        : joining ? t("还有工作没结束，结束后会自动开启并加入。请让这个窗口开着。") : t("还有工作没结束，结束后会自动开启。请让这个窗口开着。")}</span></p>
      <p className="network-note">{t("如果有 Bot 在等你回答或批准，请先到对应的对话里处理，否则会一直等下去。")}</p>
      <footer><button type="button" disabled={busy} onClick={cancel}>{t("取消等待")}</button>{now}</footer>
    </> : <>
      <p>{blocked.bots ? t("{0} 个 Bot 正在工作。开启连接线路会短暂重启本机服务，它们手头的任务会被中断。", blocked.bots) : t("本机主机还有工作没结束，或暂时无法确认是否空闲。开启连接线路会短暂重启本机服务，没做完的任务会被中断。")}</p>
      {blocked.needsAnswer && <p className="network-note">{t("其中有提问或审批在等你处理。请先到对应的对话里回答，否则会一直等下去。")}</p>}
      <footer><button type="button" className="primary" disabled={busy} onClick={access.waitForIdle}>{t("等手头任务跑完再开启")}</button>{now}</footer>
    </>}
  </CreationDialog>;
}
