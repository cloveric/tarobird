import { useEffect, useId, useState, type ReactNode } from "react";
import type { RunSummary } from "../../src/client-protocol/run.js";
import { BusyMark } from "./BusyMark.js";
import { runStep, type RunStep } from "./run-step.js";
import "./run-step-mark.css";

/** Steps can last a few milliseconds. A drawing stays at least this long, and
 * waits this long for the next step before the sweets come back. */
const HOLD_MS = 800, LINGER_MS = 900;

function useHeldStep(step: RunStep | undefined): RunStep | undefined {
  const [held, setHeld] = useState(() => ({ step, since: performance.now() }));
  useEffect(() => {
    if (held.step === step) return;
    const rest = held.step ? Math.max(step ? 0 : LINGER_MS, held.since + HOLD_MS - performance.now()) : 0;
    const timer = window.setTimeout(() => setHeld({ step, since: performance.now() }), rest);
    return () => window.clearTimeout(timer);
  }, [step, held]);
  return held.step;
}

/** In front of a running reply's status text: a drawing of the current step, or
 * the sweets for thinking and every other step. All take the same 20px, so the
 * text beside them never moves. Decoration only; the text names the step. */
export function RunStepMark({ run }: { run: RunSummary }) {
  const step = useHeldStep(runStep(run));
  const id = `step-mark-${useId().replace(/\W/g, "")}`;
  if (!step) return <BusyMark size={16} className="step-mark-idle"/>;
  return <svg key={step} className="step-mark" data-step={step} width={20} height={20} viewBox="0 0 24 24" aria-hidden="true">{ART[step](id)}</svg>;
}

const PINK = "#f58bb2", YELLOW = "#ffc02e", ORANGE = "#ff8a3c", BLUE = "#5fb2ff", PURPLE = "#a98bf5", LINE = "#d9d2c7";
const LAND = [[2.6, 8.6, 4.6, 3.1], [7, 15.4, 3, 3.6], [14.6, 7.2, 4, 2.3], [17.6, 14.6, 4.4, 2.7]] as const;

const ART: Record<RunStep, (id: string) => ReactNode> = {
  // A page under a magnifier.
  read: () => <>
    <rect className="step-mark-paper" x="2.6" y="1" width="16.4" height="21.6" rx="2.8"/>
    <g strokeWidth="2.2" strokeLinecap="round"><path stroke={LINE} d="M6.7 5.7H14.1M6.7 18.3H10.5"/><path stroke={YELLOW} d="M6.7 9.9H12.5"/><path stroke={PINK} d="M6.7 14.1H14.1"/></g>
    <g className="step-mark-lens"><path d="M3.2 3.2L7 7" stroke={PURPLE} strokeWidth="2.8" strokeLinecap="round"/><circle r="4.5" fill="#cfe6ff" fillOpacity=".72" stroke={PURPLE} strokeWidth="2.2"/></g>
  </>,
  // The globe turns; its moon passes behind it and in front of it.
  web: id => <>
    <g transform="rotate(-16 12 12)"><path d="M.8 12A11.2 3.4 0 0 1 23.2 12" fill="none" stroke={YELLOW} strokeWidth="1.7"/><circle className="step-mark-moon is-behind" r="2" fill={PINK}/></g>
    <clipPath id={id}><circle cx="12" cy="12" r="8"/></clipPath>
    <circle cx="12" cy="12" r="8" fill="#8fd0ff"/>
    <g clipPath={`url(#${id})`}><g className="step-mark-land" fill="#58c08a">{[0, 20].flatMap(shift => LAND.map(([x, y, rx, ry]) => <ellipse key={x + shift} cx={x + shift} cy={y} rx={rx} ry={ry}/>))}</g></g>
    <g transform="rotate(-16 12 12)"><path d="M.8 12A11.2 3.4 0 0 0 23.2 12" fill="none" stroke={YELLOW} strokeWidth="1.7"/><circle className="step-mark-moon" r="2.2" fill={PINK}/></g>
  </>,
  // Lines written one after the other.
  write: () => <g fill="none" strokeWidth="4.2" strokeLinecap="round">
    <path stroke={PINK} d="M3.4 5H14"/><path className="step-mark-line" stroke={ORANGE} d="M3.4 12H20.6"/><path className="step-mark-line is-last" stroke={YELLOW} d="M3.4 19H11"/>
  </g>,
  // A terminal with a blinking cursor.
  run: () => <g transform="scale(1.2)" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" stroke="#7fe0a8" fill="none">
    <rect className="step-mark-terminal" x="1" y="2.5" width="18" height="15" rx="3.6"/><path d="M5 7l3 3-3 3"/><path className="step-mark-cursor" d="M10.5 13.4H15"/>
  </g>,
  // Three strokes and the brush that paints them.
  paint: () => <>
    <rect className="step-mark-paper" x="1" y="3.4" width="22" height="18.6" rx="3"/>
    <g fill="none" strokeWidth="3.3" strokeLinecap="round"><path className="step-mark-stroke" stroke={PINK} d="M4.6 9Q12 4.6 19.4 8.6"/><path className="step-mark-stroke is-second" stroke={YELLOW} d="M4.6 13.7Q12 10 19.4 13.5"/><path className="step-mark-stroke is-third" stroke={BLUE} d="M4.6 18.4Q12 15.4 19.4 18.2"/></g>
    <g className="step-mark-brush"><path d="M.8-.8L7.4-8" stroke="#c98a4b" strokeWidth="2.4" strokeLinecap="round"/><path d="M-1.4 1.6Q-1.2-1.8 1.6-2.6L3.2-1Q2.6 2-1.4 1.6z" fill="#6a4a2c"/></g>
  </>,
};
