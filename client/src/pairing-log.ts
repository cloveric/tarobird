import { version } from "../package.json";
import type { Route } from "../../src/client-protocol/routes.js";
import { connectionDiagnosticCode, connectionDiagnosticDetail, connectionVerificationFailure } from "./connection-verification.js";
import { classifyRouteKind, classifyRouteTransportFailure } from "./route-diagnostics.js";

const MAX_LINES = 80;
type RouteLike = Pick<Route, "name" | "url">;
/** What happened while this device tried to connect, kept in memory only. Every
 * line is built from fixed words, route types and known codes. Addresses, host
 * keys, certificates, invitations and pairing codes never enter it, so there is
 * nothing to strip when someone copies it. */
export class PairingLog {
  private lines: { at: number; text: string }[] = [];
  private listeners = new Set<() => void>();
  private snapshot: readonly string[] = [];
  private add(text: string) {
    if (this.lines.at(-1)?.text === text) return;
    this.lines = [...this.lines, { at: Date.now(), text }].slice(-MAX_LINES);
    this.snapshot = this.lines.map(line => `${clock(line.at)} ${line.text}`);
    for (const listener of this.listeners) listener();
  }
  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  read = () => this.snapshot;
  imported(payloadVersion: number, routes: number) { this.add(`connection code v${payloadVersion}, ${routes} route(s)`); }
  started(step: "check" | "request", routes: readonly RouteLike[], route: RouteLike) { this.add(`${step} ${tag(routes, route)}: started`); }
  answered(step: "check" | "request", routes: readonly RouteLike[], route: RouteLike) { this.add(`${step} ${tag(routes, route)}: ok`); }
  failed(step: "check" | "request", routes: readonly RouteLike[], route: RouteLike, error: unknown, hostCode?: string) {
    const code = hostCode !== undefined ? /^pairing_[a-z_]{1,40}$|^rate_limited$/.test(hostCode) ? hostCode : "request_refused"
      : connectionVerificationFailure(error) ?? classifyRouteTransportFailure(error, route);
    // The transport's own known code and its numbers, where it gave any: both
    // come through fixed lists, so the line still holds nothing to strip.
    const native = hostCode === undefined ? [connectionDiagnosticCode(error), connectionDiagnosticDetail(error)].filter(Boolean).join("; ") : "";
    this.add(`${step} ${tag(routes, route)}: ${code}${native ? ` (${native})` : ""}`);
  }
  connection(status: string, awaitingApproval: boolean, routes: readonly RouteLike[], route: RouteLike | undefined) {
    this.add(`connection ${status}${awaitingApproval ? ", waiting for approval" : ""}${route ? `, ${tag(routes, route)}` : ""}`);
  }
}
const clock = (at: number) => { const date = new Date(at); return [date.getHours(), date.getMinutes(), date.getSeconds()].map(part => String(part).padStart(2, "0")).join(":"); };
function tag(routes: readonly RouteLike[], route: RouteLike) {
  const index = routes.findIndex(item => item.url === route.url);
  return `route ${index < 0 ? "?" : index + 1} (${route.name}${route.name === "Direct" ? `/${classifyRouteKind(route)}` : ""})`;
}
export function pairingReport(lines: readonly string[], platform: string, pinned: boolean): string {
  return [`TaroBird ${version}, ${platform}, ${pinned ? "pinned TLS" : "browser TLS"}`, ...lines].join("\n");
}
