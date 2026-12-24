import type { ReactNode } from "react";
import { ArrowUpRight, Check } from "lucide-react";
import "./connect-steps.css";

/** A page of the service that is being connected. */
export function Outside({ href, children }: { href: string; children: ReactNode }) {
  return <a className="connect-link" href={href} target="_blank" rel="noopener noreferrer">{children}<ArrowUpRight size={13} aria-hidden="true"/></a>;
}
/** One step of a setup; a line leads from each to the next. */
export function Step({ number, state, title, children }: { number: number; state: "done" | "current" | "later"; title: string; children?: ReactNode }) {
  return <li className={`connect-step is-${state}`} aria-current={state === "current" ? "step" : undefined}>
    <span className="connect-number" aria-hidden="true">{state === "done" ? <Check size={13} strokeWidth={2.4}/> : number}</span>
    <div className="connect-step-body"><h4>{title}</h4>{children}</div>
  </li>;
}
