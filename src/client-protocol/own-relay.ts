import { z } from "zod";
import { isLoopbackOrUnspecified } from "./loopback-address.js";
import { routeUrlSchema } from "./routes.js";

/** Advertised by Hosts that can prepare the relay on the owner's own server:
 * one line to run there, everything else happens on this Host. */
export const OWN_RELAY_CAPABILITY = "own-relay.v1";
/** GET reads the state, POST changes it. Both answer with `ownRelayViewSchema`. */
export const OWN_RELAY_PATH = "/api/network/own-relay";

const privateIpv4 = /^(?:0|10|127)\.|^169\.254\.|^192\.168\.|^172\.(?:1[6-9]|2\d|3[01])\.|^100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.|^(?:22[4-9]|2[3-5]\d)\./;

/** The public IPv4 address or domain name in whatever was pasted: with or
 * without https://, a port or a path. Anything a certificate authority on the
 * internet cannot reach has no result. */
export function ownRelayAddress(input: string): string | undefined {
  const host = input.trim().replace(/^[a-z]+:\/\//i, "").replace(/[/?#].*$/s, "").replace(/:\d{1,5}$/, "").replace(/\.$/, "").toLowerCase();
  if (/^[\d.]+$/.test(host)) {
    const parts = host.split(".");
    return parts.length === 4 && parts.every(part => /^(?:0|[1-9]\d{0,2})$/.test(part) && Number(part) <= 255) && !privateIpv4.test(host) ? host : undefined;
  }
  const labels = host.split(".");
  return host.length <= 253 && labels.length > 1 && labels.every(label => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label)) && /[a-z]/.test(labels.at(-1)!)
    && !isLoopbackOrUnspecified(host) && !/\.(?:local|lan|internal|home\.arpa|ts\.net)$/.test(host) ? host : undefined;
}

const addressSchema = z.string().max(253).refine(value => ownRelayAddress(value) === value, "invalid_own_relay_address");
export const ownRelayCommandSchema = z.discriminatedUnion("action", [
  z.object({ action: z.literal("prepare"), address: addressSchema }).strict(),
  z.object({ action: z.literal("remove") }).strict(),
]);
export type OwnRelayCommand = z.infer<typeof ownRelayCommandSchema>;

/** Stable, domain-separated signed intent. */
export function ownRelayProofText(raw: OwnRelayCommand): string {
  const command = ownRelayCommandSchema.parse(raw);
  return JSON.stringify(["tarobot/own-relay/v1", command.action, command.action === "prepare" ? command.address : null]);
}

/** server: nothing answers on port 80 of the server yet. certificate: the server
 * runs and requests the certificate. connecting: the tunnel or the outside check
 * is still missing. ready: devices reach this Host through `url`, and `url` is
 * on the list they get. */
export const ownRelayStepSchema = z.enum(["server", "certificate", "connecting", "ready"]);
export type OwnRelayStep = z.infer<typeof ownRelayStepSchema>;
export const ownRelayProblemSchema = z.enum([
  /** The certificate authority did not get an answer, or refused. */
  "certificate_failed",
  /** Too many certificates for this address. The server tries again later. */
  "certificate_limited",
  /** The server is there, but no relay listens on the tunnel port. */
  "tunnel_closed",
  /** The public port of the server does not lead back to this computer. */
  "public_closed",
  /** Something else answers at the address. */
  "wrong_server",
  /** The way in works, but the address could not be put on the list for devices. */
  "not_saved",
]);
export type OwnRelayProblem = z.infer<typeof ownRelayProblemSchema>;
const port = z.number().int().min(1).max(65535);
export const ownRelayViewSchema = z.object({
  v: z.literal(1),
  relay: z.object({
    address: z.string(),
    step: ownRelayStepSchema,
    /** The line for the server. It contains the key of the tunnel there. */
    line: z.string(),
    ports: z.object({ public: port, tunnel: port }).strict(),
    url: routeUrlSchema.optional(),
    problem: ownRelayProblemSchema.optional(),
    /** Ports of the server that swallow every attempt, as the firewall of a
     * cloud provider does until the owner opens them. */
    blocked: z.array(port).min(1).max(3).optional(),
  }).strict().optional(),
}).strict();
export type OwnRelayView = z.infer<typeof ownRelayViewSchema>;
