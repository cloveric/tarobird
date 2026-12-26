import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import type { BotCommItem } from "../../src/client-protocol/workspace-comms.js";
import { commNoteRecord, nextCommNote, type CommNote, type CommNoteRecord } from "./comm-note.js";

type Flight = CommNote & { key: number };
let flights = 0;

/** Watches the readings of one conversation's Bot messages and returns the note in the air. */
export function useCommNote(scope: string, items: readonly BotCommItem[] | undefined, enabled: boolean, serverTimeOffset = 0): [Flight | undefined, () => void] {
  const [flight, setFlight] = useState<Flight>();
  const last = useRef<{ scope: string; record: CommNoteRecord }>(undefined);
  useEffect(() => { setFlight(undefined); }, [scope, enabled]);
  useEffect(() => {
    if (!items) return;
    const note = nextCommNote(last.current?.scope === scope ? last.current.record : undefined, items, Date.now() + serverTimeOffset);
    last.current = { scope, record: commNoteRecord(items) };
    if (note && enabled && !document.hidden && !matchMedia("(prefers-reduced-motion: reduce)").matches) setFlight({ ...note, key: ++flights });
  }, [scope, items]);
  const done = useRef(() => setFlight(undefined)).current;
  return [flight, done];
}

const THROW = 260, FLY = 1700, CATCH = 640, STEPS = 28;
const SPARKS = ["#f58bb2", "#ffc02e", "#5fb2ff", "#a98bf5", "#58c08a"];

/** A single flight between the two pictures of the message's card, over the
 * section and outside its layout. It takes no clicks and removes itself. */
export function CommNoteFlight({ note, section, done }: { note: Flight; section: RefObject<HTMLElement | null>; done: () => void }) {
  const layer = useRef<HTMLSpanElement>(null);
  useLayoutEffect(() => {
    const root = section.current, own = layer.current;
    const card = root && [...root.querySelectorAll<HTMLElement>("[data-comm-id]")].find(node => node.dataset.commId === note.id);
    const [source, target] = card ? [...card.querySelectorAll<HTMLElement>(".workspace-comm-route .profile-avatar")] : [];
    if (!root || !own || !source || !target) { done(); return; }
    const [from, to] = note.back ? [target, source] : [source, target];
    const box = root.getBoundingClientRect(), centre = (node: HTMLElement) => { const r = node.getBoundingClientRect(); return { x: r.left + r.width / 2 - box.left, y: r.top + r.height / 2 - box.top }; };
    const a = centre(from), b = centre(to), side = b.x < a.x ? -1 : 1, rise = 15, loop = Math.min(6, Math.abs(b.x - a.x) / 9);
    // An arc with one small loop at its top.
    const at = (p: number) => {
      const turn = Math.min(1, Math.max(0, (p - .36) / .28)), angle = turn * Math.PI * 2;
      return { x: a.x + (b.x - a.x) * p + side * Math.sin(angle) * loop, y: a.y + (b.y - a.y) * p - Math.sin(p * Math.PI) * rise - (1 - Math.cos(angle)) * loop * .8 };
    };
    const points = Array.from({ length: STEPS + 1 }, (_, i) => at(i / STEPS));
    const heading = points.map((point, i) => { const next = points[Math.min(STEPS, i + 1)]!, prev = points[Math.max(0, i - 1)]!; return Math.atan2(next.y - prev.y, next.x - prev.x) * 180 / Math.PI; });
    // Keep turning the same way through the loop instead of snapping by 360°.
    for (let i = 1; i < heading.length; i++) while (Math.abs(heading[i]! - heading[i - 1]!) > 180) heading[i]! += heading[i]! < heading[i - 1]! ? 360 : -360;
    const animations: Animation[] = [], [plane, ...rest] = [...own.children] as HTMLElement[], trail = rest.slice(0, 7), sparks = rest.slice(7);
    const run = (node: HTMLElement, frames: Keyframe[], options: KeyframeAnimationOptions) => { const animation = node.animate(frames, { fill: "both", ...options }); animations.push(animation); return animation; };
    const pose = (i: number, scale = 1) => `translate(${points[i]!.x}px,${points[i]!.y}px) rotate(${heading[i]!}deg) scale(${scale})`;
    run(plane!, [{ transform: pose(0, 0) }, { transform: pose(0) }], { duration: THROW, easing: "cubic-bezier(.3,1.7,.55,1)" });
    run(plane!, points.map((_, i) => ({ transform: pose(i) })), { duration: FLY, delay: THROW, easing: "cubic-bezier(.45,.1,.5,.95)", fill: "forwards" });
    run(plane!, [{ transform: pose(STEPS), opacity: 1 }, { transform: pose(STEPS, .2), opacity: 0 }], { duration: 160, delay: THROW + FLY, fill: "forwards" });
    trail.forEach((dot, i) => {
      const step = Math.round((i + 1) / (trail.length + 1) * STEPS), point = points[step]!, begins = THROW + FLY * step / STEPS;
      dot.style.transform = `translate(${point.x}px,${point.y}px)`;
      run(dot, [{ opacity: 0 }, { opacity: .8, offset: .15 }, { opacity: 0 }], { duration: 900, delay: begins });
    });
    // The sender leans into the throw; the receiver catches it with a small jelly bounce.
    run(from, [{ transform: "none" }, { transform: `rotate(${-10 * side}deg)`, offset: .45 }, { transform: `rotate(${12 * side}deg)`, offset: .7 }, { transform: "none" }], { duration: THROW * 2, easing: "ease-in-out", fill: "none" });
    run(to, [{ transform: "none" }, { transform: "scale(1.16,.84)", offset: .18 }, { transform: "translateY(-4px) scale(.95,1.08)", offset: .42 }, { transform: "scale(1.08,.93)", offset: .66 }, { transform: "scale(.98,1.02)", offset: .84 }, { transform: "none" }], { duration: CATCH, delay: THROW + FLY, fill: "none" });
    sparks.forEach((spark, i) => {
      const angle = -Math.PI * (.14 + .72 * i / (sparks.length - 1)), x = b.x + Math.cos(angle) * 9, y = b.y + Math.sin(angle) * 9;
      run(spark, [{ transform: `translate(${x}px,${y}px) scale(1)`, opacity: 1 }, { transform: `translate(${b.x + Math.cos(angle) * 21}px,${b.y + Math.sin(angle) * 19}px) scale(.3)`, opacity: 0 }], { duration: CATCH * .8, delay: THROW + FLY, easing: "ease-out", fill: "forwards" });
    });
    const timer = window.setTimeout(done, THROW + FLY + CATCH + 60);
    return () => { window.clearTimeout(timer); for (const animation of animations) animation.cancel(); };
  }, [note]);
  return <span ref={layer} className="workspace-comm-note" data-back={note.back || undefined} aria-hidden="true">
    <svg viewBox="-9 -9 18 18"><path d="M-7.5-5L8 0-7.5 5.5-4.6.5z" fill="#fff" stroke="#5fb2ff" strokeWidth="1.3" strokeLinejoin="round"/><path d="M-4.6.5L8 0-3 3.9z" fill="#cfe6ff"/></svg>
    {Array.from({ length: 7 }, (_, i) => <i key={i} className="is-trail"/>)}
    {SPARKS.map(color => <i key={color} className="is-spark" style={{ background: color }}/>)}
  </span>;
}
