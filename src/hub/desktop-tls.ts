import "reflect-metadata";
import { randomBytes, webcrypto, X509Certificate, createPrivateKey } from "node:crypto";
import { readFile, writeFile, mkdir } from "node:fs/promises";
import { isIP } from "node:net";
import { networkInterfaces } from "node:os";
import path from "node:path";
import { AuthorityKeyIdentifierExtension, BasicConstraintsExtension, ExtendedKeyUsageExtension, KeyUsagesExtension, KeyUsageFlags, SubjectAlternativeNameExtension, SubjectKeyIdentifierExtension, X509Certificate as PeculiarX509, X509CertificateGenerator } from "@peculiar/x509";
import { z } from "zod";
import { isTailscaleAddress } from "./network.js";

const crypto = webcrypto as unknown as Crypto;
const SERVER_AUTH_EKU_OID = ["1", "3", "6", "1", "5", "5", "7", "3", "1"].join(".");
const algorithm = { name: "ECDSA", namedCurve: "P-256", hash: "SHA-256" };
const authoritySchema = z.object({ certificate: z.string(), privateKey: z.string() }).strict();
const pem = (type: string, bytes: ArrayBuffer) => `-----BEGIN ${type}-----\n${Buffer.from(bytes).toString("base64").match(/.{1,64}/g)!.join("\n")}\n-----END ${type}-----\n`;
export function desktopLanAddresses(): string[] {
  // Discover every eligible interface before the owner chooses an address.
  // Bridge/VPN entries can precede Wi-Fi; the client route limit must not hide
  // later candidates from either desktop pairing or CLI --address selection.
  return [...new Set(Object.values(networkInterfaces()).flat().filter((v) => v && !v.internal && v.family === "IPv4" && /^(10\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.)/.test(v.address)).map((v) => v!.address))];
}
export function desktopTailscaleAddresses(interfaces = networkInterfaces()): string[] {
  // CGNAT IPv4 alone can belong to an ISP or another VPN. macOS uses utun names,
  // so recognize its Tailscale interface by the accompanying private IPv6 prefix.
  const candidates = Object.entries(interfaces).filter(([name, addresses]) => /tailscale/i.test(name) || addresses?.some(v => !v.internal && v.family === "IPv6" && isTailscaleAddress(v.address))).flatMap(([, addresses]) => addresses ?? []);
  return [...new Set(candidates.filter(v => !v.internal && isTailscaleAddress(v.address)).map(v => v.address))]
    .sort((a, b) => Number(a.includes(":")) - Number(b.includes(":")) || a.localeCompare(b)).slice(0, 4);
}
export type DesktopTlsLeaf = "server" | "tailscale-manual";

export function desktopTlsFiles(directory: string, leaf: DesktopTlsLeaf = "server"): { cert: string; key: string } {
  if (leaf !== "server" && leaf !== "tailscale-manual") {
    throw new Error(`Invalid desktop TLS leaf: ${String(leaf)}`);
  }
  const root = path.join(directory, "desktop-tls");
  return { cert: path.join(root, `${leaf}.pem`), key: path.join(root, `${leaf}-key.pem`) };
}

export function isDesktopManagedTlsCert(directory: string, certPath: string): boolean {
  return certPath === desktopTlsFiles(directory, "server").cert
    || certPath === desktopTlsFiles(directory, "tailscale-manual").cert;
}

/** Private CA stays in the host directory. Only its public DER is shared by QR;
 * clients trust it for this route and still verify the signed Hub identity. */
export async function desktopTls(directory: string, addresses: string[], leaf: DesktopTlsLeaf = "server") {
  const { cert, key } = desktopTlsFiles(directory, leaf);
  const root = path.dirname(cert); await mkdir(root, { recursive: true, mode: 0o700 });
  const file = path.join(root, "authority.json");
  let authority = await readFile(file, "utf8").then((v) => authoritySchema.parse(JSON.parse(v)), (e: NodeJS.ErrnoException) => { if (e.code === "ENOENT") return undefined; throw e; });
  const now = Date.now();
  if (!authority) {
    const keys = await crypto.subtle.generateKey(algorithm, true, ["sign", "verify"]) as CryptoKeyPair;
    const ski = await SubjectKeyIdentifierExtension.create(keys.publicKey, false, crypto);
    const certificate = await X509CertificateGenerator.createSelfSigned({ name: "CN=TaroBot private host CA", serialNumber: randomBytes(16).toString("hex"), notBefore: new Date(now - 300_000), notAfter: new Date(now + 10 * 365 * 86400_000), keys, signingAlgorithm: algorithm, extensions: [new BasicConstraintsExtension(true, 0, true), new KeyUsagesExtension(KeyUsageFlags.keyCertSign | KeyUsageFlags.cRLSign, true), ski] }, crypto);
    authority = { certificate: certificate.toString("pem"), privateKey: Buffer.from(await crypto.subtle.exportKey("pkcs8", keys.privateKey)).toString("base64") };
    await writeFile(file, JSON.stringify(authority), { mode: 0o600, flag: "wx" });
  }
  const certificateAuthority = new X509Certificate(authority.certificate).raw.toString("base64");
  const normalizedAddresses = [...new Set(addresses.map((v) => {
    const stripped = v.trim().replace(/^\[|\]$/g, "");
    return leaf === "tailscale-manual" && isIP(stripped) === 0 ? stripped.toLowerCase() : stripped;
  }).filter(Boolean))];
  try {
    const rawCert = await readFile(cert, "utf8");
    const authorityCert = new X509Certificate(authority.certificate);
    const existing = new X509Certificate(rawCert);
    const hasValidChain = leaf === "server" || (() => {
      const blocks = rawCert.match(/-----BEGIN CERTIFICATE-----[\s\S]+?-----END CERTIFICATE-----/g) ?? [];
      return blocks.length === 2
        && existing.checkIssued(authorityCert)
        && new X509Certificate(blocks[1]!).raw.equals(authorityCert.raw);
    })();
    const coversAll = normalizedAddresses.every((entry) => isIP(entry) !== 0 ? existing.checkIP(entry) === entry : Boolean(existing.checkHost(entry)));
    const sanMatches = leaf === "server"
      ? coversAll
      : coversAll && (new PeculiarX509(existing.raw).getExtension(SubjectAlternativeNameExtension)?.names.items.length ?? 0) === normalizedAddresses.length;
    if (hasValidChain
      && Date.parse(existing.validTo) > now + 7 * 86400_000 && sanMatches
      && existing.verify(authorityCert.publicKey)
      && existing.checkPrivateKey(createPrivateKey(await readFile(key)))) {
      return { cert, key, certificateAuthority, renewed: false };
    }
  } catch { /* Missing, expired or mismatched leaves are renewed under the host mutex. */ }
  const signingKey = await crypto.subtle.importKey("pkcs8", Uint8Array.from(Buffer.from(authority.privateKey, "base64")), algorithm, false, ["sign"]);
  const caCert = new PeculiarX509(authority.certificate);
  const caPublicKey = await caCert.publicKey.export(algorithm, ["verify"], crypto);
  const keys = await crypto.subtle.generateKey(algorithm, true, ["sign", "verify"]) as CryptoKeyPair;
  const leafSki = await SubjectKeyIdentifierExtension.create(keys.publicKey, false, crypto);
  const leafAki = await AuthorityKeyIdentifierExtension.create(caPublicKey, false, crypto);
  const sanEntries = normalizedAddresses.map((value) => (isIP(value) !== 0 ? { type: "ip" as const, value } : { type: "dns" as const, value }));
  const certificate = await X509CertificateGenerator.create({ subject: "CN=TaroBot host", issuer: "CN=TaroBot private host CA", publicKey: keys.publicKey, signingKey, signingAlgorithm: algorithm, serialNumber: randomBytes(16).toString("hex"), notBefore: new Date(now - 300_000), notAfter: new Date(now + 90 * 86400_000), extensions: [new BasicConstraintsExtension(false, undefined, true), new KeyUsagesExtension(KeyUsageFlags.digitalSignature, true), new ExtendedKeyUsageExtension([SERVER_AUTH_EKU_OID]), leafSki, leafAki, new SubjectAlternativeNameExtension(sanEntries)] }, crypto);
  await writeFile(cert, certificate.toString("pem") + "\n" + authority.certificate, { mode: 0o600 });
  await writeFile(key, pem("PRIVATE KEY", await crypto.subtle.exportKey("pkcs8", keys.privateKey)), { mode: 0o600 });
  return { cert, key, certificateAuthority, renewed: true };
}
