import { useCallback, useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type RefObject } from "react";
import type { EngineTask } from "../../src/client-protocol/engine-tasks.js";
import { AgentAvatarContext } from "./AgentAvatar.js";
import { observeAgentAvatar } from "./agent-avatar-visibility.js";
import { leaveCrew, nextCrew, type Crew, type CrewMember } from "./helper-crew.js";
import { WorkspaceBotAvatar } from "./workspace-visuals.js";

const NOBODY: Crew = [];

/** The small copies of the Bot in the helper row, kept in step with its running helpers. */
export function useHelperCrew(scope: string, tasks: readonly EngineTask[], running: readonly EngineTask[], ready: boolean, enabled: boolean): [Crew, (id: string) => void] {
  const [state, setState] = useState<{ scope: string; crew: Crew }>({ scope, crew: NOBODY });
  const read = useRef<string>(undefined);
  useEffect(() => {
    if (!ready) return;
    const first = read.current !== scope; read.current = scope;
    setState(old => {
      const before = old.scope === scope ? old.crew : NOBODY, crew = enabled ? nextCrew(before, tasks, running.map(task => task.id), first) : NOBODY;
      return old.scope === scope && crew === old.crew ? old : { scope, crew };
    });
  }, [scope, tasks, running, ready, enabled]);
  const leave = useCallback((id: string) => setState(old => ({ ...old, crew: leaveCrew(old.crew, id) })), []);
  return [enabled && state.scope === scope ? state.crew : NOBODY, leave];
}

/** Copies of the Bot jump out of the row's icon when it asks for help and stay
 * while the helpers work; each one that finishes jumps back. Decoration only:
 * the row's title counts the helpers. */
export function HelperCrew({ crew, botId, name, icon, leave }: { crew: Crew; botId: string; name: string; icon: RefObject<HTMLElement | null>; leave: (id: string) => void }) {
  return <span className="workspace-helper-crew" style={{ "--crew": crew.length } as CSSProperties} aria-hidden="true">
    {crew.map((member, i) => <Helper key={member.id} member={member} order={i} place={crew.length - 1 - i} botId={botId} name={name} icon={icon} leave={leave}/>)}
  </span>;
}

function Helper({ member, order, place, botId, name, icon, leave }: { member: CrewMember; order: number; place: number; botId: string; name: string; icon: RefObject<HTMLElement | null>; leave: (id: string) => void }) {
  const seat = useRef<HTMLSpanElement>(null), body = useRef<HTMLSpanElement>(null), reduced = useRef(matchMedia("(prefers-reduced-motion: reduce)").matches);
  const { id, ended } = member;
  // Where the icon is, seen from this seat.
  const home = () => {
    const from = icon.current?.getBoundingClientRect(), own = seat.current?.getBoundingClientRect();
    return from && own ? { x: from.left + from.width / 2 - own.left - own.width / 2, y: from.top + from.height / 2 - own.top - own.height / 2 } : { x: 0, y: 0 };
  };
  useLayoutEffect(() => {
    if (member.settled || reduced.current || !body.current) return;
    const { x, y } = home();
    const animation = body.current.animate([
      { transform: `translate(${x}px,${y}px) scale(.3)`, opacity: 0, easing: "cubic-bezier(.3,.5,.6,1)" },
      { transform: `translate(${x * .5}px,-9px) scale(.95)`, opacity: 1, offset: .5, easing: "cubic-bezier(.4,0,.8,.6)" },
      { transform: "none", offset: .74 }, { transform: "scale(1.16,.84)", offset: .82 }, { transform: "scale(.95,1.06)", offset: .91 }, { transform: "none", opacity: 1 },
    ], { duration: 720, delay: order * 170, fill: "backwards" });
    return () => animation.cancel();
  }, []);
  useLayoutEffect(() => { if (!ended && seat.current) return observeAgentAvatar(seat.current); }, [ended]);
  useEffect(() => {
    if (!ended) return;
    const gone = () => leave(id);
    if (reduced.current || !body.current) { gone(); return; }
    const { x, y } = home();
    const animation = ended === "left" ? body.current.animate([{ transform: "none", opacity: 1 }, { transform: "scale(.3)", opacity: 0 }], { duration: 240, easing: "ease-in", fill: "forwards" })
      : body.current.animate([
        { transform: "none", offset: 0 }, { transform: "scale(1.12,.86)", offset: .12 }, { transform: "translateY(-6px) scale(.97,1.05)", offset: .24 }, { transform: "scale(1.1,.88)", offset: .36 },
        { transform: "translateY(-5px) scale(.98,1.04)", offset: .47 }, { transform: "none", offset: .58 }, { transform: "none", opacity: 1, offset: .68, easing: "cubic-bezier(.3,.5,.6,1)" },
        { transform: `translate(${x * .5}px,-9px) scale(.9)`, opacity: 1, offset: .84, easing: "cubic-bezier(.4,0,.8,.6)" }, { transform: `translate(${x}px,${y}px) scale(.3)`, opacity: 0, offset: 1 },
      ], { duration: 1700, delay: order * 120, fill: "both" });
    animation.finished.then(gone, () => undefined);
    // A page in the background may never finish the animation.
    const timer = window.setTimeout(gone, 3000);
    return () => { window.clearTimeout(timer); animation.cancel(); };
  }, [ended]);
  return <span ref={seat} className="workspace-helper-seat" data-ended={ended} style={{ transform: `translateX(${place * -16}px)`, "--sway": `${order * -1.1}s` } as CSSProperties}>
    <span ref={body} className="workspace-helper-body">
      {/* The finished one smiles, like a finished row in the list. */}
      <AgentAvatarContext.Provider value={ended === "done" ? { state: "done" } : undefined}><span className="workspace-helper-picture" data-agent-state={ended === "done" ? "done" : undefined}><WorkspaceBotAvatar botId={botId} name={name} size={20}/></span></AgentAvatarContext.Provider>
      {ended === "done" && <svg className="workspace-helper-tick" viewBox="0 0 12 12"><circle cx="6" cy="6" r="6" fill="#1fa85b"/><path d="M3.3 6.2 5.2 8l3.5-3.9" fill="none" stroke="#fff" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round"/></svg>}
    </span>
  </span>;
}
