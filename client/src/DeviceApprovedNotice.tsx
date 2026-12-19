import { useEffect, useLayoutEffect, useState } from "react";
import { createPortal } from "react-dom";
import { Check, X } from "lucide-react";
import { t, useLocale } from "./i18n.js";
import "./device-approved-notice.css";

/** What the person just approved. `computer` is unknown for hosts that do not
 * list who is waiting. */
export type ApprovedDevice = { hostKey: string; hostName: string; deviceId?: string; name?: string; computer?: boolean };
const topDialog = () => [...document.querySelectorAll<HTMLElement>("dialog:modal")].at(-1) ?? document.body;
const VISIBLE_MS = 30_000;

/** Receipt for a new device, after the dialog that approved it has closed. The
 * page it returns to may be a modal one, outside which nothing can be seen or
 * clicked, so the receipt lives in the topmost dialog. */
export function DeviceApprovedNotice({ device, revoke, close }: { device: ApprovedDevice; revoke?: () => void; close: () => void }) {
  useLocale();
  const [root, setRoot] = useState<HTMLElement>(topDialog);
  useLayoutEffect(() => {
    const place = () => setRoot(topDialog());
    place();
    const observer = new MutationObserver(place);
    observer.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["open"] });
    return () => observer.disconnect();
  }, []);
  useEffect(() => { const timer = setTimeout(close, VISIBLE_MS); return () => clearTimeout(timer); }, [device]);
  return createPortal(<div className="device-approved-notice">
    <span className="device-approved-mark" aria-hidden="true"><Check size={15}/></span>
    <p role="status"><strong>{device.name ? t("已在「{0}」确认新设备「{1}」", device.hostName, device.name) : t("已在「{0}」确认新设备", device.hostName)}</strong>
      {device.computer !== false && <small>{device.computer ? t("那台电脑的 Bot 要加入网络，还需在那台电脑上确认加入。") : t("如果是新电脑，它的 Bot 要加入网络，还需在那台电脑上确认加入。")}</small>}</p>
    {revoke && <button type="button" onClick={revoke}>{t("撤销授权")}</button>}
    <button type="button" className="icon-button" aria-label={t("关闭提示")} title={t("关闭提示")} onClick={close}><X size={16}/></button>
  </div>, root);
}
