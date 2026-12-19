import { useId } from "react";
import { ChevronRight, ShieldAlert } from "lucide-react";
import type { PermissionChoice, PermissionOption } from "../../src/state/permission-options.js";
import { t } from "./i18n.js";
import "./phone-bot-role.css";

export function PermissionSelect({ value, choices, defaultChoice, disabled, change, phone, brief }: {
  value: PermissionChoice; choices: PermissionOption[]; defaultChoice: PermissionChoice; disabled?: boolean; change: (value: PermissionChoice) => void; phone?: boolean;
  /** One line under the field instead of two, for the first-Bot card. */
  brief?: boolean;
}) {
  const descriptionId = useId();
  const selected = choices.find(option => option.id === value);
  const options = choices.map(option => <option key={option.id} value={option.id}>{t(option.label)}{option.id === defaultChoice ? ` · ${t("默认")}` : ""}</option>);

  if (phone) {
    const label = t("权限与批准");
    const fullLabel = selected ? t(selected.label) : "";
    const compactLabel = fullLabel.split(" · ", 1)[0];
    const hasOtherMatch = choices.some(option =>
      option.id !== selected?.id && t(option.label).split(" · ", 1)[0] === compactLabel);
    const description = selected?.description === "跳过工具权限确认，并允许工作区以外的访问。"
      ? t("跳过工具确认，可访问工作区外文件。")
      : selected && t(selected.description);
    return <div className="phone-bot-permission">
      <label className="phone-bot-permission-row">
        <span>{label}</span>
        <span className="phone-bot-permission-value" aria-hidden="true">
          <span>{hasOtherMatch ? fullLabel : compactLabel}</span>
          <ChevronRight size={16}/>
        </span>
        <select aria-label={label} aria-describedby={description ? descriptionId : undefined} value={value} disabled={disabled} onChange={event => change(event.target.value as PermissionChoice)}>
          {options}
        </select>
      </label>
      {description && <p id={descriptionId} className="phone-bot-permission-note" data-bypass={selected?.id === "bypass" || undefined} role="note">
        {selected?.id === "bypass" && <ShieldAlert size={17} aria-hidden="true"/>}
        <span>{description}</span>
      </p>}
    </div>;
  }

  return <div className="permission-select">
    <label>{t("权限与批准")}<select aria-label={t("权限与批准")} value={value} disabled={disabled} onChange={event => change(event.target.value as PermissionChoice)}>
      {options}
    </select></label>
    <p className="muted" role="note">{selected && (brief && selected.id !== "normal" ? t("{0}想更严格可在上面改。", t(selected.description)) : t(selected.description))}</p>
    {!brief && <p className="muted">{t("默认：{0}。可按需选择更严格的审批方式。", t(choices.find(option => option.id === defaultChoice)?.label ?? ""))}</p>}
  </div>;
}
