import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { AvatarPropKind } from "./avatar-prop.js";
import { observeAgentAvatar } from "./agent-avatar-visibility.js";
import { useAvatarMotion } from "./avatar-motion.js";
import "./avatar-prop.css";

/** Steps can last a few milliseconds. A prop stays at least this long, and
 * waits this long for the next step before it is put away. */
const HOLD_MS = 1200, LINGER_MS = 900, LEAVE_MS = 180;
type Held = { kind: AvatarPropKind; since: number; leaving?: true };

function useHeldProp(kind: AvatarPropKind | undefined): Held | undefined {
  const [held, setHeld] = useState<Held | undefined>(() => kind && { kind, since: performance.now() });
  useEffect(() => {
    if (held?.leaving && !kind) {
      const timer = window.setTimeout(() => setHeld(undefined), LEAVE_MS);
      return () => window.clearTimeout(timer);
    }
    if (held?.kind === kind && !held?.leaving) return;
    const rest = held && !held.leaving ? Math.max(kind ? 0 : LINGER_MS, held.since + HOLD_MS - performance.now()) : 0;
    const timer = window.setTimeout(() => setHeld(kind ? { kind, since: performance.now() } : held && { ...held, leaving: true }), rest);
    return () => window.clearTimeout(timer);
  }, [kind, held]);
  return held;
}

/** A small thing the Bot holds while it works, hung on the reply avatar's lower
 * right. Decoration only: the run's status line beside it names the step, and
 * the box never takes part in the message layout. */
export function AvatarProp({ kind }: { kind: AvatarPropKind | undefined }) {
  const animated = useAvatarMotion();
  const held = useHeldProp(animated ? kind : undefined);
  const box = useRef<HTMLSpanElement>(null), shown = animated && !!held;
  useLayoutEffect(() => { if (shown && box.current) return observeAgentAvatar(box.current); }, [shown]);
  if (!shown) return null;
  return <span ref={box} className="avatar-prop" data-prop={held.kind} data-leaving={held.leaving} aria-hidden="true">
    <span key={held.kind} className="avatar-prop-item">{ART[held.kind]}</span>
  </span>;
}

// Moving parts are their own boxes, so every loop is a plain transform or
// opacity the compositor runs without repainting the message.
const ART: Record<AvatarPropKind, React.ReactNode> = {
  read: <svg className="avatar-prop-lens" viewBox="0 0 20 20"><circle cx="8" cy="8" r="5.6" fill="#d9ecff" stroke="#a98bf5" strokeWidth="2.8"/><path d="M12.4 12.4l5 5" stroke="#a98bf5" strokeWidth="3.4" strokeLinecap="round"/></svg>,
  write: <>
    <svg viewBox="0 0 20 20"><rect x=".8" y="3.6" width="18.4" height="13" rx="3.2" fill="#f4efe7" stroke="#cbbfae" strokeWidth="1.2"/><g fill="#fff"><rect x="3" y="6" width="4" height="3.6" rx="1"/><rect x="8" y="6" width="4" height="3.6" rx="1"/><rect x="13" y="6" width="4" height="3.6" rx="1"/><rect x="3" y="10.8" width="4" height="3.6" rx="1"/><rect x="8" y="10.8" width="9" height="3.6" rx="1"/></g></svg>
    <svg className="avatar-prop-keys" viewBox="0 0 20 20"><rect x="3" y="6" width="4" height="3.6" rx="1" fill="#f58bb2"/><rect x="8" y="10.8" width="9" height="3.6" rx="1" fill="#5fb2ff"/></svg>
    <svg className="avatar-prop-keys is-second" viewBox="0 0 20 20"><rect x="13" y="6" width="4" height="3.6" rx="1" fill="#ffc02e"/><rect x="3" y="10.8" width="4" height="3.6" rx="1" fill="#a98bf5"/></svg>
  </>,
  run: <>
    <svg viewBox="0 0 20 20"><rect x="1" y="2.5" width="18" height="15" rx="3.6" fill="#2b2926" stroke="#fff" strokeWidth="1.2"/><path d="M5 7l3 3-3 3" fill="none" stroke="#7fe0a8" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round"/></svg>
    <svg className="avatar-prop-cursor" viewBox="0 0 20 20"><path d="M10.5 13.4H15" stroke="#7fe0a8" strokeWidth="2.2" strokeLinecap="round"/></svg>
  </>,
  web: <span className="avatar-prop-globe"><svg viewBox="0 0 40 20"><g fill="#58c08a"><path d="M2 6q4-4 8-1.6 1 3-3 4.2-4 1-5-2.6zM10 13q4-3 7.5-1 .5 4-4.5 5.5-3-.5-3-4.5z"/><path d="M22 6q4-4 8-1.6 1 3-3 4.2-4 1-5-2.6zM30 13q4-3 7.5-1 .5 4-4.5 5.5-3-.5-3-4.5z"/></g></svg></span>,
  paint: <>
    <svg className="avatar-prop-stroke" viewBox="0 0 20 20"><path d="M2.6 16.4q5-3.4 9.6-.6" fill="none" stroke="#f58bb2" strokeWidth="3.2" strokeLinecap="round"/></svg>
    <svg className="avatar-prop-brush" viewBox="0 0 20 20"><path d="M10.6 10.4L17 3.4" stroke="#c98a4b" strokeWidth="3" strokeLinecap="round"/><path d="M5.4 15.8q.2-4.8 4-6l2.4 2.2q-.8 4-6.4 3.8z" fill="#5fb2ff"/></svg>
  </>,
};
