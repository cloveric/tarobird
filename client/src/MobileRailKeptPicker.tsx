import { useId } from "react";
import { Check } from "lucide-react";
import { railPage } from "./MobileNavRail.js";
import { isMobileScreenApp } from "./mobile-screen-viewer-transport.js";
import { RAIL_KEPT_MAX, railPlaces, type RailPlace } from "./mobile-rail-kept.js";
import { t } from "./i18n.js";
import "./mobile-rail-kept-picker.css";

/** Which pages stay when the phone rail's icons are reduced. */
export function MobileRailKeptPicker({ value, onChange }: { value: readonly RailPlace[]; onChange: (value: RailPlace[]) => void }) {
  const hintId = useId();
  // Only the phone App opens a computer's screen from the rail.
  const offered = railPlaces.filter(place => place !== "screen" || isMobileScreenApp());
  const kept = offered.filter(place => value.includes(place));
  return <fieldset className="rail-kept-picker" aria-describedby={hintId}>
    <legend>{t("侧栏缩小后保留")}<small>{kept.length} / {RAIL_KEPT_MAX}</small></legend>
    <p id={hintId} className="settings-note muted">{t("点侧栏图标上方的箭头可缩小或展开。选 1 到 {0} 个留下，仅影响这台设备。", String(RAIL_KEPT_MAX))}</p>
    <div className="rail-kept-options">
      {offered.map(place => {
        const checked = kept.includes(place), { label, icon } = railPage(place, 22);
        return <label key={place}>
          <input type="checkbox" checked={checked} disabled={checked ? kept.length === 1 : kept.length >= RAIL_KEPT_MAX}
            onChange={() => onChange(offered.filter(item => item === place ? !checked : kept.includes(item)))}/>
          <span>{icon}<b>{label}</b><Check className="rail-kept-tick" size={12} strokeWidth={2.6} aria-hidden="true"/></span>
        </label>;
      })}
    </div>
  </fieldset>;
}
