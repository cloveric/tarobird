import { useEffect, useId, useRef } from "react";
import type { useDesktopHostAccess } from "./useDesktopHostAccess.js";
import { t } from "./i18n.js";

/** For a Tailscale that adds no network interface (Surge, userspace tailscaled):
 * its address cannot be detected, so the owner types it. Shown only once
 * detection has found nothing, or while a typed address is in use. */
export function TailscaleAddressField({ access, disabled = false, error }: {
  access: Pick<ReturnType<typeof useDesktopHostAccess>, "method" | "operationBusy" | "prepare" | "tailscaleAddress" | "tailscaleAddressNeeded" | "setTailscaleAddress">;
  disabled?: boolean;
  /** Shown here instead of by the caller, next to what can be done about it. */
  error?: string;
}) {
  const id = useId(), input = useRef<HTMLInputElement>(null);
  const shown = access.method === "tailscale" && access.tailscaleAddressNeeded;
  // The field appears in answer to a button further down: bring all of it into view.
  const empty = !access.tailscaleAddress;
  useEffect(() => { if (!shown || !empty) return; input.current?.focus({ preventScroll: true }); input.current?.parentElement?.scrollIntoView({ block: "center" }); }, [shown]); // eslint-disable-line react-hooks/exhaustive-deps
  if (!shown) return null;
  return <div className="tailscale-typed-address">
    <label htmlFor={id}>{t("这台电脑的 Tailscale 地址")}</label>
    <input ref={input} id={id} type="text" inputMode="url" autoCapitalize="none" autoComplete="off" spellCheck={false} placeholder={t("100.64.0.1 或完整的 MagicDNS 名称")}
      aria-invalid={!!error || undefined} aria-describedby={`${id}-hint`} disabled={access.operationBusy || disabled} value={access.tailscaleAddress}
      onChange={event => access.setTailscaleAddress(event.target.value)}
      onKeyDown={event => { if (event.key === "Enter" && !event.nativeEvent.isComposing) { event.preventDefault(); void access.prepare(); } }}/>
    {error && <p className="error-text" role="alert">{error}</p>}
    <p id={`${id}-hint`}>{t("用的是 Surge 等软件自带的 Tailscale？填写它分配给这台电脑的地址，并在该软件里允许其他设备访问本机（Surge 的选项叫 allow-peer-access，需 Mac 版 6.11 或更新）。")}</p>
  </div>;
}
