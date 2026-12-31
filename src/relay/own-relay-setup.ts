import "reflect-metadata";
import { createHash, randomBytes, webcrypto, X509Certificate } from "node:crypto";
import { isIP } from "node:net";
import { gzipSync } from "node:zlib";
import {
  AuthorityKeyIdentifierExtension, BasicConstraintsExtension, ExtendedKeyUsage, ExtendedKeyUsageExtension, KeyUsageFlags, KeyUsagesExtension,
  Pkcs10CertificateRequestGenerator, SubjectAlternativeNameExtension, SubjectKeyIdentifierExtension, X509CertificateGenerator,
  type X509Certificate as PeculiarCertificate,
} from "@peculiar/x509";
import { z } from "zod";

/** Name in the private certificate of the tunnel, never resolved. */
export const OWN_RELAY_TUNNEL_NAME = "tarobot-tunnel.internal";
const SETUP_SCRIPT = "https://raw.githubusercontent.com/cloveric/tarobird-relay/main/deploy/setup.sh";
const TEN_YEARS_MS = 10 * 365 * 86_400_000;
const crypto = webcrypto as unknown as Crypto;
const algorithm = { name: "ECDSA", namedCurve: "P-256", hash: "SHA-256" };

/** Everything one relay needs. `client`, `hubKey` stay on this computer; the
 * private key of the tunnel authority is not kept at all. */
export const ownRelayKeysSchema = z.object({
  tunnelCa: z.string(), serverCertificate: z.string(), serverKey: z.string(),
  clientCertificate: z.string(), clientKey: z.string(),
  hubKey: z.string(), hubRequest: z.string(),
});
export type OwnRelayKeys = z.infer<typeof ownRelayKeysSchema>;

async function privateKeyPem(key: CryptoKey): Promise<string> {
  const body = Buffer.from(await crypto.subtle.exportKey("pkcs8", key)).toString("base64").match(/.{1,64}/g)!.join("\n");
  return `-----BEGIN PRIVATE KEY-----\n${body}\n-----END PRIVATE KEY-----\n`;
}
const newKeys = () => crypto.subtle.generateKey(algorithm, true, ["sign", "verify"]) as Promise<CryptoKeyPair>;
const text = (certificate: PeculiarCertificate) => `${certificate.toString("pem")}\n`;

/** The same material as `deploy/prepare.sh` of the relay, except that the tunnel
 * certificates last ten years: nobody renews them by hand in this setup. */
export async function createOwnRelayKeys(address: string, now = Date.now()): Promise<OwnRelayKeys> {
  const validity = { notBefore: new Date(now - 300_000), notAfter: new Date(now + TEN_YEARS_MS) };
  const serial = () => `0${randomBytes(15).toString("hex")}`;
  const authorityKeys = await newKeys(), authorityName = "CN=Private relay CA";
  const authority = await X509CertificateGenerator.createSelfSigned({
    name: authorityName, serialNumber: serial(), ...validity, signingAlgorithm: algorithm, keys: authorityKeys,
    extensions: [new BasicConstraintsExtension(true, undefined, true), new KeyUsagesExtension(KeyUsageFlags.keyCertSign | KeyUsageFlags.cRLSign, true),
      await SubjectKeyIdentifierExtension.create(authorityKeys.publicKey, false, crypto)],
  }, crypto);
  const issue = async (name: string, purpose: "server" | "client") => {
    const keys = await newKeys();
    const certificate = await X509CertificateGenerator.create({
      subject: `CN=${name}`, issuer: authorityName, serialNumber: serial(), ...validity, signingAlgorithm: algorithm,
      publicKey: keys.publicKey, signingKey: authorityKeys.privateKey,
      extensions: [new BasicConstraintsExtension(false, undefined, true), new KeyUsagesExtension(KeyUsageFlags.digitalSignature, true),
        new ExtendedKeyUsageExtension([purpose === "server" ? ExtendedKeyUsage.serverAuth : ExtendedKeyUsage.clientAuth]),
        ...(purpose === "server" ? [new SubjectAlternativeNameExtension([{ type: "dns", value: name }])] : []),
        await SubjectKeyIdentifierExtension.create(keys.publicKey, false, crypto),
        await AuthorityKeyIdentifierExtension.create(authorityKeys.publicKey, false, crypto)],
    }, crypto);
    return { certificate: text(certificate), key: await privateKeyPem(keys.privateKey) };
  };
  const [server, client, hub] = await Promise.all([issue(OWN_RELAY_TUNNEL_NAME, "server"), issue("tarobird-host", "client"), newKeys()]);
  const request = await Pkcs10CertificateRequestGenerator.create({
    keys: hub, signingAlgorithm: algorithm, extensions: [new SubjectAlternativeNameExtension([{ type: isIP(address) ? "ip" : "dns", value: address }])],
  }, crypto);
  return {
    tunnelCa: text(authority), serverCertificate: server.certificate, serverKey: server.key,
    clientCertificate: client.certificate, clientKey: client.key,
    hubKey: await privateKeyPem(hub.privateKey), hubRequest: `${request.toString("pem")}\n`,
  };
}

/** One computer keeps one place on a server, whatever keys it brings. */
export function ownRelayId(hubPublicKey: string): string {
  return createHash("sha256").update(`tarobird/own-relay/${hubPublicKey}`).digest("hex").slice(0, 16);
}

/** A plain tar archive (ustar) with short names and small text files. */
function tar(files: readonly (readonly [name: string, content: string])[]): Buffer {
  const blocks: Buffer[] = [];
  for (const [name, content] of files) {
    const body = Buffer.from(content), header = Buffer.alloc(512);
    const field = (value: string, at: number) => header.write(value, at, "latin1");
    field(name, 0); field("0000600\0", 100); field("0000000\0", 108); field("0000000\0", 116);
    field(`${body.length.toString(8).padStart(11, "0")}\0`, 124); field("00000000000\0", 136);
    field("        ", 148); field("0", 156); field("ustar\0" + "00", 257);
    field(`${header.reduce((sum, byte) => sum + byte, 0).toString(8).padStart(6, "0")}\0 `, 148);
    blocks.push(header, body, Buffer.alloc((512 - body.length % 512) % 512));
  }
  return Buffer.concat([...blocks, Buffer.alloc(1024)]);
}

/** What the owner runs on the server. The code carries the relay's settings and
 * the key of the tunnel's server side, never the key of the HTTPS certificate. */
export function ownRelayLine(id: string, address: string, keys: OwnRelayKeys): string {
  const settings = {
    serverName: address, publicPort: 8443, tunnelPort: 7443, healthPort: 19878, maxConnections: 128,
    clientFingerprint256: new X509Certificate(keys.clientCertificate).fingerprint256,
    tls: { ca: "tunnel-ca.pem", cert: "tunnel-server.pem", key: "tunnel-server.key" },
  };
  const code = gzipSync(tar([
    ["id", `${id}\n`], ["name", `${address}\n`], ["relay.json", `${JSON.stringify(settings)}\n`],
    ["tunnel-ca.pem", keys.tunnelCa], ["tunnel-server.pem", keys.serverCertificate], ["tunnel-server.key", keys.serverKey],
    ["hub.csr", keys.hubRequest],
  ]), { level: 9 }).toString("base64");
  return `curl -fsSL ${SETUP_SCRIPT} | sh -s -- ${code}`;
}
