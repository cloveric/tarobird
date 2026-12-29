import { KeyRound } from "lucide-react";
import { BusyMark } from "./BusyMark.js";
import { t } from "./i18n.js";

/** One shared state for every entry, like LocalHostStartControl. */
export type LocalHostReauthorizeControl = { busy: boolean; error: string; start: () => void };

export function LocalHostReauthorizeButton({ control, className = "" }: { control: LocalHostReauthorizeControl; className?: string }) {
  return <button type="button" className={`local-host-start ${className}`.trim()} aria-disabled={control.busy || undefined} aria-busy={control.busy || undefined} onClick={() => { if (!control.busy) control.start(); }}>
    {control.busy ? <BusyMark size={15}/> : <KeyRound size={15} aria-hidden="true"/>}
    {control.busy ? t("正在重新授权…") : t("重新授权这台电脑")}
  </button>;
}
export function LocalHostReauthorizeError({ control }: { control: LocalHostReauthorizeControl }) {
  return control.error && !control.busy ? <p className="error-text local-host-start-error" role="alert">{control.error}</p> : null;
}
