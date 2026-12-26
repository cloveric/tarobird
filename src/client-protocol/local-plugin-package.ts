import { z } from "zod";
import { pluginManifestSchema, type PluginManifest } from "./plugins.js";

export const LOCAL_PLUGIN_PROOF_CAPABILITY = "plugins.local-file-proof.v1" as const;
export const LOCAL_PLUGIN_TRUSTED_PURPOSE = "tarobird-local-plugin-v1";
export const MAX_LOCAL_PLUGIN_FILE_BYTES = 64 * 1024 * 1024;
export const MAX_LOCAL_PLUGIN_MANIFEST_BYTES = 64 * 1024;
export const MAX_LOCAL_PLUGIN_SIGNATURE_BYTES = 4096;

const localPluginSignatureSchema = z.string().min(1).max(MAX_LOCAL_PLUGIN_SIGNATURE_BYTES).refine(
  (signature) => new TextEncoder().encode(signature).byteLength <= MAX_LOCAL_PLUGIN_SIGNATURE_BYTES,
);

const localPluginManifestJsonSchema = z.string().min(1).max(MAX_LOCAL_PLUGIN_MANIFEST_BYTES).refine(
  (manifestJson) => !/[\uD800-\uDFFF]/u.test(manifestJson)
    && new TextEncoder().encode(manifestJson).byteLength <= MAX_LOCAL_PLUGIN_MANIFEST_BYTES,
);

const packageFields = {
  schemaVersion: z.literal(1),
  bundleHtml: z.string().min(1).max(MAX_LOCAL_PLUGIN_FILE_BYTES).refine(
    (html) => !/[\uD800-\uDFFF]/u.test(html),
    "Bundle must be valid UTF-8 text",
  ),
};

const unsignedPackageSchema = z.object({
  ...packageFields,
  manifest: pluginManifestSchema,
}).strict();

const signedPackageSchema = z.object({
  ...packageFields,
  manifestJson: localPluginManifestJsonSchema,
  signature: localPluginSignatureSchema,
}).strict();

export const localPluginPackageSchema = z.union([unsignedPackageSchema, signedPackageSchema]).transform((pkg, context) => {
  if (!("manifestJson" in pkg)) return { ...pkg, manifestJson: undefined, signature: undefined };
  try {
    return { ...pkg, manifest: parseLocalPluginManifestJson(pkg.manifestJson) };
  } catch {
    context.addIssue({ code: "custom", path: ["manifestJson"], message: "Invalid plugin manifest JSON" });
    return z.NEVER;
  }
});

export const localPluginProofSchema = z.object({
  manifestJson: localPluginManifestJsonSchema,
  signature: localPluginSignatureSchema,
}).strict();

export function parseLocalPluginManifestJson(manifestJson: string) {
  return pluginManifestSchema.parse(JSON.parse(manifestJson));
}

/** Creates a publisher template. The signature covers the exact emitted bytes. */
export function localPluginManifestSigningBytes(manifest: unknown): Uint8Array {
  return new TextEncoder().encode(JSON.stringify(pluginManifestSchema.parse(manifest)));
}

/** File previews can have prerelease versions. Compare numeric identifiers as
 * integers and text identifiers in ASCII order, including hyphens inside them. */
export function compareLocalPluginVersions(left: string, right: string): number {
  const split = (version: string) => {
    const [core, ...suffix] = version.split("-");
    return { core: core!.split(".").map(BigInt), pre: suffix.length ? suffix.join("-").split(".") : [] };
  };
  const a = split(left), b = split(right);
  for (let index = 0; index < a.core.length; index++) {
    if (a.core[index] !== b.core[index]) return a.core[index]! < b.core[index]! ? -1 : 1;
  }
  if (!a.pre.length || !b.pre.length) return Number(!a.pre.length) - Number(!b.pre.length);
  for (let index = 0; index < Math.min(a.pre.length, b.pre.length); index++) {
    const x = a.pre[index]!, y = b.pre[index]!;
    if (x === y) continue;
    const xn = /^\d+$/.test(x), yn = /^\d+$/.test(y);
    if (xn && yn) {
      if (BigInt(x) === BigInt(y)) continue;
      return BigInt(x) < BigInt(y) ? -1 : 1;
    }
    if (xn !== yn) return xn ? -1 : 1;
    return x < y ? -1 : 1;
  }
  return a.pre.length - b.pre.length;
}

// An unsigned file is a deliberately small subset of the v1 package format.
// Keep this check shared by the packer, review, install and cache admission.
export const COMMUNITY_HTML_LIMIT = 2 * 1024 * 1024;
export const COMMUNITY_FILE_LIMIT = 4 * 1024 * 1024;

export function checkCommunityManifest(m: PluginManifest): void {
  if (m.official || !/^community\.[a-z0-9]+(?:[._-][a-z0-9]+)*$/.test(m.id)
    || !/^[a-zA-Z0-9_-]+\/[a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+)*$/.test(m.source.repository)
    || /^(?:cloveric|tarobird|tarobot)\//i.test(m.source.repository)
    || !m.attribution?.author
    || [m.name, m.nameZh, m.description, m.descriptionZh, m.attribution.author, m.attribution.license,
      m.contributions[0]?.title, m.contributions[0]?.titleZh].some(value => /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Cs}]/u.test(value ?? ""))
    || !/^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)$/.test(m.version)
    || !/^(?:[a-z0-9_-]+\/)*[a-z0-9_-]+\.html$/i.test(m.entry)
    || m.platforms.length !== 1 || m.platforms[0] !== "desktop"
    || m.contributions.length !== 1 || m.contributions[0]?.kind !== "side-panel"
    || m.requiresHost || m.domains.length > 12 || new Set(m.domains).size !== m.domains.length
    || m.domains.some(domain => !communityDomain(domain)) || !!m.domains.length !== m.capabilities.includes("network.domains")
    || new Set(m.capabilities).size !== m.capabilities.length
    || m.capabilities.some(cap => !["storage.device", "theme.read", "files.export", "clipboard.write", "network.domains", "bot.bridge", "runtime.wasm"].includes(cap))) {
    throw new Error("community_plugin_policy");
  }
  if (m.artifact.sizeBytes > COMMUNITY_HTML_LIMIT) throw new Error("local_plugin_too_large");
}

export function communityDomain(value: string): boolean {
  // No wildcard, IP literals, ambiguous URL spellings, custom ports or local suffixes.
  return /^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(value)
    && !/\.(?:local|localhost|internal|home|lan|onion|localdomain|arpa|invalid|test)$/.test(value);
}

const socketName = z.string().regex(/^[a-zA-Z0-9_-]{1,48}$/);
const networkUrl = z.string().min(1).max(2048);
const textPayload = z.string().max(64 * 1024);
export const communityNetworkSchema = z.discriminatedUnion("method", [
  z.object({ method: z.literal("network.fetch"), url: networkUrl, body: textPayload.optional() }).strict(),
  z.object({ method: z.literal("network.socket.open"), socket: socketName, url: networkUrl }).strict(),
  z.object({ method: z.literal("network.socket.send"), socket: socketName, text: textPayload }).strict(),
  z.object({ method: z.literal("network.socket.read"), socket: socketName }).strict(),
  z.object({ method: z.literal("network.socket.close"), socket: socketName }).strict(),
]);

export function communityNetworkUrl(raw: string, protocol: "https:" | "wss:", granted: readonly string[]): URL {
  const url = new URL(raw);
  if (url.protocol !== protocol || url.username || url.password || url.port || url.hash
    || !communityDomain(url.hostname) || !granted.includes(url.hostname)) throw new Error("network_denied");
  return url;
}
