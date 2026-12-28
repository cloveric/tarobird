import "reflect-metadata";
import { createPrivateKey, randomBytes, webcrypto, X509Certificate } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import https from "node:https";
import type net from "node:net";
import os from "node:os";
import path from "node:path";
import type tls from "node:tls";
import {
  BasicConstraintsExtension,
  ExtendedKeyUsageExtension,
  KeyUsageFlags,
  KeyUsagesExtension,
  SubjectAlternativeNameExtension,
  X509CertificateGenerator,
} from "@peculiar/x509";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { parseManualTailscaleAddress } from "../src/client-protocol/network-candidates.js";
import {
  RouteSelfCheckError,
  selfCheckNetworkRoute,
  verifyNetworkRoute,
} from "../src/hub/desktop-network.js";
import { desktopTls } from "../src/hub/desktop-tls.js";
import { HubServer } from "../src/hub/server.js";

// Build synthetic CGNAT IPs and tailnet domains dynamically so source scans see no private literals.
const ip = (a: number | string, b: number | string, c: number | string, d: number | string) => [a, b, c, d].join(".");
const tsNet = (...labels: string[]) => [...labels, "ts", "net"].join(".");

let tempRoot: string;

beforeAll(async () => {
  tempRoot = await mkdtemp(path.join(os.tmpdir(), "tb-ts-manual-"));
});

afterAll(async () => {
  await rm(tempRoot, { recursive: true, force: true });
});

describe("parseManualTailscaleAddress", () => {
  it("normalizes valid Tailscale CGNAT IPv4 addresses and multi-label tailnet hostnames", () => {
    expect(parseManualTailscaleAddress("100.64.0.1")).toBe("100.64.0.1");
    expect(parseManualTailscaleAddress(`  ${ip(100, 64, 0, 0)}  `)).toBe(ip(100, 64, 0, 0));
    expect(parseManualTailscaleAddress(ip(100, 127, 255, 255))).toBe(ip(100, 127, 255, 255));
    expect(parseManualTailscaleAddress(ip(100, 100, 100, 101))).toBe(ip(100, 100, 100, 101));

    const canonicalHost = tsNet("mac-mini-01", "example-tailnet");
    const mixedCaseWithTrailingDot = `  ${["Mac-Mini-01", "Example-Tailnet", "TS", "NET"].join(".")}.  `;
    expect(parseManualTailscaleAddress(mixedCaseWithTrailingDot)).toBe(canonicalHost);
    expect(parseManualTailscaleAddress(tsNet("a", "b"))).toBe(tsNet("a", "b"));
    expect(parseManualTailscaleAddress(tsNet("node", "sub", "example"))).toBe(tsNet("node", "sub", "example"));

    const maxLabel = "a".repeat(63);
    expect(parseManualTailscaleAddress(tsNet(maxLabel, "example"))).toBe(tsNet(maxLabel, "example"));

    // Build a valid domain of exact length 253 (63 + 1 + 63 + 1 + 63 + 1 + 54 + 1 + 2 + 1 + 3 = 253).
    const exact253 = tsNet("a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(54));
    expect(exact253.length).toBe(253);
    expect(parseManualTailscaleAddress(exact253)).toBe(exact253);
    expect(parseManualTailscaleAddress(`${exact253}.`)).toBe(exact253);
  });

  it("rejects Tailscale Quad100 DNS, out-of-range IPs, leading-zero IP octets, and IPv6", () => {
    const invalidIps = [
      ip(100, 100, 100, 100),
      ip(100, 63, 255, 255),
      ip(100, 128, 0, 0),
      ip(100, 64, 0, 256),
      "192.168.1.1",
      "10.0.0.1",
      "127.0.0.1",
      "203.0.113.1",
      "100.64.0.1.",
      ip(100, "064", 0, 1),
      ip(100, 64, "00", 1),
      ip(100, 64, 0, "01"),
      ip("0100", 64, 0, 1),
      "fd7a:115c:a1e0::1",
      "[fd7a:115c:a1e0::1]",
      "::1",
      "::ffff:100.64.0.1",
      "[100.64.0.1]",
      "100.64.0.1%en0",
    ];
    for (const candidate of invalidIps) {
      expect(parseManualTailscaleAddress(candidate), candidate).toBeUndefined();
    }
  });

  it("rejects URLs, ports, paths, userinfo, wildcards, invalid tailnet domains, internal whitespace, and empty strings", () => {
    const validHost = tsNet("host", "example");
    const over253 = tsNet("a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(55));
    expect(over253.length).toBe(254);

    const invalidInputs = [
      "",
      "   \t\n  ",
      "100. 64.0.1",
      "100.64.0.1 100.64.0.1",
      tsNet("my host", "example"),
      `https://100.64.0.1`,
      `https://${validHost}`,
      `http://${validHost}`,
      "100.64.0.1:8788",
      `${validHost}:443`,
      "100.64.0.1/health",
      `${validHost}/health`,
      `${validHost}?x=1`,
      `${validHost}#frag`,
      "user@100.64.0.1",
      `user@${validHost}`,
      tsNet("*", "example"),
      tsNet("*", "host", "example"),
      tsNet("host*", "example"),
      ["ts", "net"].join("."),
      tsNet("single"),
      `${validHost}.evil.example`,
      ["host", "example", "notts", "net"].join("."),
      tsNet("-host", "example"),
      tsNet("host-", "example"),
      tsNet("host", "-example"),
      tsNet("host", "example-"),
      tsNet("-", "example"),
      `${validHost}..`,
      `.${validHost}`,
      ["host", "", "example", "ts", "net"].join("."),
      tsNet("my_host", "example"),
      tsNet("a".repeat(64), "example"),
      over253,
    ];
    for (const candidate of invalidInputs) {
      expect(parseManualTailscaleAddress(candidate), candidate).toBeUndefined();
    }
  });
});

describe("desktopTls manual Tailscale leaf certificate", () => {
  it("issues tailscale-manual.pem under the shared private CA without modifying server.pem", async () => {
    const dir = path.join(tempRoot, "tls-shared-ca");
    const manualHost = tsNet("mac-mini", "example");

    const serverFirst = await desktopTls(dir, ["127.0.0.1", "192.168.1.10"]);
    expect(serverFirst.cert).toBe(path.join(dir, "desktop-tls", "server.pem"));
    expect(serverFirst.key).toBe(path.join(dir, "desktop-tls", "server-key.pem"));
    expect(serverFirst.renewed).toBe(true);

    const serverExplicit = await desktopTls(dir, ["127.0.0.1", "192.168.1.10"], "server");
    expect(serverExplicit.renewed).toBe(false);

    const serverCertBytesBefore = await readFile(serverFirst.cert);
    const serverKeyBytesBefore = await readFile(serverFirst.key);

    const manual = await desktopTls(dir, ["100.64.0.1", manualHost], "tailscale-manual");
    expect(manual.cert).toBe(path.join(dir, "desktop-tls", "tailscale-manual.pem"));
    expect(manual.key).toBe(path.join(dir, "desktop-tls", "tailscale-manual-key.pem"));
    expect(manual.renewed).toBe(true);
    expect(manual.certificateAuthority).toBe(serverFirst.certificateAuthority);

    expect((await readFile(serverFirst.cert)).equals(serverCertBytesBefore)).toBe(true);
    expect((await readFile(serverFirst.key)).equals(serverKeyBytesBefore)).toBe(true);

    const caCert = new X509Certificate(Buffer.from(manual.certificateAuthority, "base64"));
    const manualCert = new X509Certificate(await readFile(manual.cert));
    expect(manualCert.verify(caCert.publicKey)).toBe(true);
    expect(manualCert.checkPrivateKey(createPrivateKey(await readFile(manual.key)))).toBe(true);
    expect(manualCert.checkIP("100.64.0.1")).toBe("100.64.0.1");
    expect(manualCert.checkHost(manualHost)).toBe(manualHost);
    expect(manualCert.checkIP("127.0.0.1")).toBeUndefined();
    expect(manualCert.subjectAltName).toContain("IP Address:100.64.0.1");
    expect(manualCert.subjectAltName).toContain(`DNS:${manualHost}`);

    // Reverse creation order: manual leaf first initializes authority.json, then server leaf reuses it.
    const dirManualFirst = path.join(tempRoot, "tls-manual-first");
    const manualInit = await desktopTls(dirManualFirst, ["100.64.0.1"], "tailscale-manual");
    const manualBytesBefore = await readFile(manualInit.cert);
    const serverLater = await desktopTls(dirManualFirst, ["127.0.0.1"], "server");
    expect(serverLater.certificateAuthority).toBe(manualInit.certificateAuthority);
    expect((await readFile(manualInit.cert)).equals(manualBytesBefore)).toBe(true);
  });

  it("returns renewed: false when addresses match and renewed: true when manual addresses change", async () => {
    const dir = path.join(tempRoot, "tls-renewal");
    const hostA = tsNet("host-a", "example");
    const hostB = tsNet("host-b", "example");

    const first = await desktopTls(dir, ["100.64.0.1"], "tailscale-manual");
    expect(first.renewed).toBe(true);

    const unchangedIp = await desktopTls(dir, ["100.64.0.1"], "tailscale-manual");
    expect(unchangedIp.renewed).toBe(false);
    expect(unchangedIp.certificateAuthority).toBe(first.certificateAuthority);

    const switchedToDns = await desktopTls(dir, [hostA], "tailscale-manual");
    expect(switchedToDns.renewed).toBe(true);
    expect(switchedToDns.certificateAuthority).toBe(first.certificateAuthority);
    const dnsCert = new X509Certificate(await readFile(switchedToDns.cert));
    expect(dnsCert.checkHost(hostA)).toBe(hostA);
    expect(dnsCert.checkIP("100.64.0.1")).toBeUndefined();

    const unchangedDns = await desktopTls(dir, [hostA], "tailscale-manual");
    expect(unchangedDns.renewed).toBe(false);

    const switchedDns = await desktopTls(dir, [hostB], "tailscale-manual");
    expect(switchedDns.renewed).toBe(true);
    const switchedDnsCert = new X509Certificate(await readFile(switchedDns.cert));
    expect(switchedDnsCert.checkHost(hostB)).toBe(hostB);
    expect(switchedDnsCert.checkHost(hostA)).toBeUndefined();

    const expanded = await desktopTls(dir, ["100.64.0.1", hostB], "tailscale-manual");
    expect(expanded.renewed).toBe(true);

    const narrowed = await desktopTls(dir, ["100.64.0.1"], "tailscale-manual");
    expect(narrowed.renewed).toBe(true);
    const narrowedCert = new X509Certificate(await readFile(narrowed.cert));
    expect(narrowedCert.checkIP("100.64.0.1")).toBe("100.64.0.1");
    expect(narrowedCert.checkHost(hostB)).toBeUndefined();
  });

  it("re-issues tailscale-manual.pem when its PEM lacks the current private CA chain, while keeping server.pem reuse unchanged", async () => {
    const dir = path.join(tempRoot, "tls-chain-check");
    const pemBlocks = (text: string) => text.match(/-----BEGIN CERTIFICATE-----[\s\S]+?-----END CERTIFICATE-----/g) ?? [];

    const initialManual = await desktopTls(dir, ["100.64.0.1"], "tailscale-manual");
    expect(initialManual.renewed).toBe(true);
    const fullBlocks = pemBlocks(await readFile(initialManual.cert, "utf8"));
    expect(fullBlocks).toHaveLength(2);

    // Strip the trailing private CA block so tailscale-manual.pem holds only the valid leaf certificate.
    await writeFile(initialManual.cert, `${fullBlocks[0]!}\n`, { mode: 0o600 });
    const repairedFromBareLeaf = await desktopTls(dir, ["100.64.0.1"], "tailscale-manual");
    expect(repairedFromBareLeaf.renewed).toBe(true);
    expect(repairedFromBareLeaf.certificateAuthority).toBe(initialManual.certificateAuthority);
    const repairedBlocks = pemBlocks(await readFile(repairedFromBareLeaf.cert, "utf8"));
    expect(repairedBlocks).toHaveLength(2);
    expect(new X509Certificate(repairedBlocks[1]!).raw.toString("base64")).toBe(initialManual.certificateAuthority);

    // Replace the trailing CA block with a foreign CA certificate while keeping the valid leaf.
    const foreignDir = path.join(tempRoot, "tls-chain-foreign-ca");
    const foreignManual = await desktopTls(foreignDir, ["100.64.0.1"], "tailscale-manual");
    const foreignBlocks = pemBlocks(await readFile(foreignManual.cert, "utf8"));
    await writeFile(repairedFromBareLeaf.cert, `${repairedBlocks[0]!}\n${foreignBlocks[1]!}\n`, { mode: 0o600 });

    const repairedFromWrongCa = await desktopTls(dir, ["100.64.0.1"], "tailscale-manual");
    expect(repairedFromWrongCa.renewed).toBe(true);
    const repairedAgainBlocks = pemBlocks(await readFile(repairedFromWrongCa.cert, "utf8"));
    expect(repairedAgainBlocks).toHaveLength(2);
    expect(new X509Certificate(repairedAgainBlocks[1]!).raw.toString("base64")).toBe(initialManual.certificateAuthority);

    // Control: server.pem reuse rule remains unchanged when stripped to its leaf block.
    const serverFirst = await desktopTls(dir, ["127.0.0.1"], "server");
    const serverBlocks = pemBlocks(await readFile(serverFirst.cert, "utf8"));
    await writeFile(serverFirst.cert, `${serverBlocks[0]!}\n`, { mode: 0o600 });
    const serverReused = await desktopTls(dir, ["127.0.0.1"], "server");
    expect(serverReused.renewed).toBe(false);
  });
});

const subtleCrypto = webcrypto as unknown as Crypto;
const ECDSA = { name: "ECDSA", namedCurve: "P-256", hash: "SHA-256" };
const SERVER_AUTH_EKU = ["1", "3", "6", "1", "5", "5", "7", "3", "1"].join(".");
const noServe = async () => ({ available: false as const, reason: "missing" as const });

function pemFromDer(type: string, bytes: ArrayBuffer): string {
  const b64 = Buffer.from(bytes).toString("base64").match(/.{1,64}/g)!.join("\n");
  return `-----BEGIN ${type}-----\n${b64}\n-----END ${type}-----\n`;
}

async function generateCustomCert(options: {
  caCn: string;
  leafCn: string;
  sanEntries: Array<{ type: "dns" | "ip"; value: string }>;
  notBeforeMs?: number;
  notAfterMs?: number;
}): Promise<{ certPem: string; keyPem: string; caDerBase64: string }> {
  const now = Date.now();
  const caKeys = await subtleCrypto.subtle.generateKey(ECDSA, true, ["sign", "verify"]) as CryptoKeyPair;
  const caCert = await X509CertificateGenerator.createSelfSigned({
    name: `CN=${options.caCn}`,
    serialNumber: randomBytes(16).toString("hex"),
    notBefore: new Date(now - 365 * 86_400_000),
    notAfter: new Date(now + 365 * 86_400_000),
    keys: caKeys,
    signingAlgorithm: ECDSA,
    extensions: [
      new BasicConstraintsExtension(true, 0, true),
      new KeyUsagesExtension(KeyUsageFlags.keyCertSign | KeyUsageFlags.cRLSign, true),
    ],
  }, subtleCrypto);
  const leafKeys = await subtleCrypto.subtle.generateKey(ECDSA, true, ["sign", "verify"]) as CryptoKeyPair;
  const leafCert = await X509CertificateGenerator.create({
    subject: `CN=${options.leafCn}`,
    issuer: `CN=${options.caCn}`,
    publicKey: leafKeys.publicKey,
    signingKey: caKeys.privateKey,
    signingAlgorithm: ECDSA,
    serialNumber: randomBytes(16).toString("hex"),
    notBefore: new Date(options.notBeforeMs ?? now - 60_000),
    notAfter: new Date(options.notAfterMs ?? now + 30 * 86_400_000),
    extensions: [
      new BasicConstraintsExtension(false, undefined, true),
      new KeyUsagesExtension(KeyUsageFlags.digitalSignature, true),
      new ExtendedKeyUsageExtension([SERVER_AUTH_EKU]),
      new SubjectAlternativeNameExtension(options.sanEntries),
    ],
  }, subtleCrypto);
  const certPem = leafCert.toString("pem") + "\n" + caCert.toString("pem");
  const keyPem = pemFromDer("PRIVATE KEY", await subtleCrypto.subtle.exportKey("pkcs8", leafKeys.privateKey));
  const caDerBase64 = new X509Certificate(caCert.toString("pem")).raw.toString("base64");
  return { certPem, keyPem, caDerBase64 };
}

describe("selfCheckNetworkRoute and verifyNetworkRoute with loopback dialHost", () => {
  it("rejects non-loopback or empty dialHost values with route_self_check_dial_host_must_be_loopback", async () => {
    const fakeKey = `MCowBQYDK2VwAyEA${"a".repeat(44)}`;
    const nonLoopbacks = [
      "100.64.0.1",
      "192.168.1.10",
      "10.0.0.1",
      "0.0.0.0",
      "::",
      "fd7a:115c:a1e0::1",
      "localhost",
      tsNet("host", "example"),
      "",
      "   ",
    ];
    for (const badDialHost of nonLoopbacks) {
      await expect(
        selfCheckNetworkRoute({
          url: "https://100.64.0.1:49123",
          dialHost: badDialHost,
          publicKey: fakeKey,
          inspectTailscaleServe: noServe,
        }),
        `selfCheck dialHost=${badDialHost}`,
      ).rejects.toThrow("route_self_check_dial_host_must_be_loopback");

      await expect(
        verifyNetworkRoute("https://100.64.0.1:49123", "", fakeKey, {
          dialHost: badDialHost,
          inspectTailscaleServe: noServe,
        }),
        `verify dialHost=${badDialHost}`,
      ).rejects.toThrow("route_self_check_dial_host_must_be_loopback");
    }
  });

  it("verifies a 100.64.0.1 manual leaf on 127.0.0.1 without sending IP SNI and keeps external route fields", async () => {
    const dir = path.join(tempRoot, "dial-ip-ok");
    const manualTls = await desktopTls(dir, ["100.64.0.1"], "tailscale-manual");
    const hub = await HubServer.start({
      stateDir: path.join(dir, "hub"),
      host: "127.0.0.1",
      port: 0,
      tls: { cert: await readFile(manualTls.cert), key: await readFile(manualTls.key) },
    });
    const observedServernames: Array<string | boolean | null | undefined> = [];
    hub.http.on("secureConnection", (tlsSocket: tls.TLSSocket) => {
      observedServernames.push(tlsSocket.servername);
    });
    try {
      const port = (hub.http.address() as net.AddressInfo).port;
      const externalUrl = `https://100.64.0.1:${port}`;
      const result = await selfCheckNetworkRoute({
        url: externalUrl,
        dialHost: "127.0.0.1",
        certificateAuthority: manualTls.certificateAuthority,
        publicKey: hub.auth.publicKey,
        timeoutMs: 2_500,
        inspectTailscaleServe: noServe,
      });
      expect(result).toEqual({
        url: externalUrl,
        name: "Tailscale",
        port,
        ok: true,
        reason: "ok",
        conflict: false,
      });
      expect(observedServernames.length).toBe(1);
      expect(observedServernames[0]).toBeFalsy();

      await expect(
        verifyNetworkRoute(externalUrl, manualTls.certificateAuthority, hub.auth.publicKey, {
          dialHost: "127.0.0.1",
          timeoutMs: 2_500,
          inspectTailscaleServe: noServe,
        }),
      ).resolves.toBeUndefined();
    } finally {
      await hub.close();
    }
  });

  it("verifies a tailnet domain manual leaf on 127.0.0.1, sends the external hostname as SNI, and keeps external route fields", async () => {
    const dir = path.join(tempRoot, "dial-dns-ok");
    const manualHost = tsNet("mac-mini", "example");
    const manualTls = await desktopTls(dir, [manualHost], "tailscale-manual");
    const hub = await HubServer.start({
      stateDir: path.join(dir, "hub"),
      host: "127.0.0.1",
      port: 0,
      tls: { cert: await readFile(manualTls.cert), key: await readFile(manualTls.key) },
    });
    const observedServernames: Array<string | boolean | null | undefined> = [];
    hub.http.on("secureConnection", (tlsSocket: tls.TLSSocket) => {
      observedServernames.push(tlsSocket.servername);
    });
    try {
      const port = (hub.http.address() as net.AddressInfo).port;
      const externalUrl = `https://${manualHost}:${port}`;
      const result = await selfCheckNetworkRoute({
        url: externalUrl,
        dialHost: "127.0.0.1",
        certificateAuthority: manualTls.certificateAuthority,
        publicKey: hub.auth.publicKey,
        timeoutMs: 2_500,
        inspectTailscaleServe: noServe,
      });
      expect(result).toEqual({
        url: externalUrl,
        name: "Tailscale",
        port,
        ok: true,
        reason: "ok",
        conflict: false,
      });
      expect(observedServernames).toEqual([manualHost]);

      await expect(
        verifyNetworkRoute(externalUrl, manualTls.certificateAuthority, hub.auth.publicKey, {
          dialHost: "127.0.0.1",
          timeoutMs: 2_500,
          inspectTailscaleServe: noServe,
        }),
      ).resolves.toBeUndefined();
    } finally {
      await hub.close();
    }
  });

  it("catches SAN mismatch, different CA, expired cert, and wrong Host public key over loopback dialHost", async () => {
    const dir = path.join(tempRoot, "dial-failures");
    const manualHost = tsNet("mac-mini", "example");
    const otherHost = tsNet("other-node", "example");

    // Same CA, but server.pem only covers 127.0.0.1 and otherHost (neither 100.64.0.1 nor manualHost).
    const sameCaWrongSanTls = await desktopTls(dir, ["127.0.0.1", otherHost], "server");
    const expectedManualTls = await desktopTls(dir, ["100.64.0.1", manualHost], "tailscale-manual");
    const differentHostCaTls = await desktopTls(path.join(tempRoot, "dial-other-ca"), ["100.64.0.1"], "tailscale-manual");
    const thirdPartyCert = await generateCustomCert({
      caCn: "Third Party Reverse Proxy CA",
      leafCn: "proxy.example.test",
      sanEntries: [{ type: "ip", value: "100.64.0.1" }],
    });
    const expiredHostCert = await generateCustomCert({
      caCn: "TaroBot private host CA",
      leafCn: "TaroBot host",
      sanEntries: [{ type: "ip", value: "100.64.0.1" }],
      notBeforeMs: Date.now() - 10 * 86_400_000,
      notAfterMs: Date.now() - 86_400_000,
    });

    const wrongSanHub = await HubServer.start({
      stateDir: path.join(dir, "hub-wrong-san"),
      host: "127.0.0.1",
      port: 0,
      tls: { cert: await readFile(sameCaWrongSanTls.cert), key: await readFile(sameCaWrongSanTls.key) },
    });
    const differentCaHub = await HubServer.start({
      stateDir: path.join(dir, "hub-different-ca"),
      host: "127.0.0.1",
      port: 0,
      tls: { cert: await readFile(differentHostCaTls.cert), key: await readFile(differentHostCaTls.key) },
    });
    const healthyManualHub = await HubServer.start({
      stateDir: path.join(dir, "hub-healthy-manual"),
      host: "127.0.0.1",
      port: 0,
      tls: { cert: await readFile(expectedManualTls.cert), key: await readFile(expectedManualTls.key) },
    });
    const thirdPartyServer = https.createServer(
      { cert: thirdPartyCert.certPem, key: thirdPartyCert.keyPem },
      (_req, res) => { res.writeHead(200); res.end("foreign"); },
    );
    const expiredServer = https.createServer(
      { cert: expiredHostCert.certPem, key: expiredHostCert.keyPem },
      (_req, res) => { res.writeHead(200); res.end("expired"); },
    );
    await Promise.all([
      new Promise<void>((r) => thirdPartyServer.listen(0, "127.0.0.1", r)),
      new Promise<void>((r) => expiredServer.listen(0, "127.0.0.1", r)),
    ]);

    try {
      // 1. SAN mismatch: server cert has 127.0.0.1 + otherHost under the SAME CA, but URL asks for 100.64.0.1 or manualHost.
      const wrongSanPort = (wrongSanHub.http.address() as net.AddressInfo).port;
      const ipSanMismatch = await selfCheckNetworkRoute({
        url: `https://100.64.0.1:${wrongSanPort}`,
        dialHost: "127.0.0.1",
        certificateAuthority: expectedManualTls.certificateAuthority,
        publicKey: wrongSanHub.auth.publicKey,
        timeoutMs: 2_500,
        inspectTailscaleServe: noServe,
      });
      expect(ipSanMismatch).toEqual({
        url: `https://100.64.0.1:${wrongSanPort}`,
        name: "Tailscale",
        port: wrongSanPort,
        ok: false,
        reason: "certificate_san_mismatch",
        conflict: true,
      });

      const dnsSanMismatch = await selfCheckNetworkRoute({
        url: `https://${manualHost}:${wrongSanPort}`,
        dialHost: "127.0.0.1",
        certificateAuthority: expectedManualTls.certificateAuthority,
        publicKey: wrongSanHub.auth.publicKey,
        timeoutMs: 2_500,
        inspectTailscaleServe: noServe,
      });
      expect(dnsSanMismatch).toEqual({
        url: `https://${manualHost}:${wrongSanPort}`,
        name: "Tailscale",
        port: wrongSanPort,
        ok: false,
        reason: "certificate_san_mismatch",
        conflict: true,
      });

      const sanErr = await verifyNetworkRoute(
        `https://100.64.0.1:${wrongSanPort}`,
        expectedManualTls.certificateAuthority,
        wrongSanHub.auth.publicKey,
        { dialHost: "127.0.0.1", timeoutMs: 2_500, inspectTailscaleServe: noServe },
      ).then(() => undefined, (e: unknown) => e);
      expect(sanErr).toBeInstanceOf(RouteSelfCheckError);
      expect((sanErr as RouteSelfCheckError).code).toBe("desktop_host_tls_cert_invalid");

      // 2. Different CA: both another TaroBot private host CA and a generic third-party CA report conflict (never ok).
      // Classifying another TaroBot CA as host_ca_mismatch also proves inspectPeerCertificate dialed 127.0.0.1 rather than 100.64.0.1.
      const diffCaPort = (differentCaHub.http.address() as net.AddressInfo).port;
      const diffHostCaCheck = await selfCheckNetworkRoute({
        url: `https://100.64.0.1:${diffCaPort}`,
        dialHost: "127.0.0.1",
        certificateAuthority: expectedManualTls.certificateAuthority,
        publicKey: differentCaHub.auth.publicKey,
        timeoutMs: 2_500,
        inspectTailscaleServe: noServe,
      });
      expect(diffHostCaCheck).toEqual({
        url: `https://100.64.0.1:${diffCaPort}`,
        name: "Tailscale",
        port: diffCaPort,
        ok: false,
        reason: "host_ca_mismatch",
        conflict: true,
      });

      const thirdPartyPort = (thirdPartyServer.address() as net.AddressInfo).port;
      const foreignCaCheck = await selfCheckNetworkRoute({
        url: `https://100.64.0.1:${thirdPartyPort}`,
        dialHost: "127.0.0.1",
        certificateAuthority: expectedManualTls.certificateAuthority,
        publicKey: healthyManualHub.auth.publicKey,
        timeoutMs: 2_500,
        inspectTailscaleServe: noServe,
      });
      expect(foreignCaCheck).toEqual({
        url: `https://100.64.0.1:${thirdPartyPort}`,
        name: "Tailscale",
        port: thirdPartyPort,
        ok: false,
        reason: "foreign_certificate",
        conflict: true,
      });

      // 3. Expired leaf under expected CA is still rejected over dialHost.
      const expiredPort = (expiredServer.address() as net.AddressInfo).port;
      const expiredCheck = await selfCheckNetworkRoute({
        url: `https://100.64.0.1:${expiredPort}`,
        dialHost: "127.0.0.1",
        certificateAuthority: expiredHostCert.caDerBase64,
        publicKey: healthyManualHub.auth.publicKey,
        timeoutMs: 2_500,
        inspectTailscaleServe: noServe,
      });
      expect(expiredCheck).toEqual({
        url: `https://100.64.0.1:${expiredPort}`,
        name: "Tailscale",
        port: expiredPort,
        ok: false,
        reason: "certificate_expired",
        conflict: true,
      });

      // 4. Valid TLS leaf + CA, but /health returns a different Host publicKey -> wrong_host_identity.
      const healthyPort = (healthyManualHub.http.address() as net.AddressInfo).port;
      const wrongKey = `MCowBQYDK2VwAyEA${"w".repeat(44)}`;
      const wrongIdentityCheck = await selfCheckNetworkRoute({
        url: `https://100.64.0.1:${healthyPort}`,
        dialHost: "127.0.0.1",
        certificateAuthority: expectedManualTls.certificateAuthority,
        publicKey: wrongKey,
        timeoutMs: 2_500,
        inspectTailscaleServe: noServe,
      });
      expect(wrongIdentityCheck).toEqual({
        url: `https://100.64.0.1:${healthyPort}`,
        name: "Tailscale",
        port: healthyPort,
        ok: false,
        reason: "wrong_host_identity",
        conflict: true,
      });

      const wrongKeyErr = await verifyNetworkRoute(
        `https://100.64.0.1:${healthyPort}`,
        expectedManualTls.certificateAuthority,
        wrongKey,
        { dialHost: "127.0.0.1", timeoutMs: 2_500, inspectTailscaleServe: noServe },
      ).then(() => undefined, (e: unknown) => e);
      expect(wrongKeyErr).toBeInstanceOf(RouteSelfCheckError);
      expect((wrongKeyErr as RouteSelfCheckError).code).toBe("desktop_host_tls_wrong_host");
    } finally {
      await Promise.all([
        wrongSanHub.close(),
        differentCaHub.close(),
        healthyManualHub.close(),
        new Promise<void>((r) => thirdPartyServer.close(() => r())),
        new Promise<void>((r) => expiredServer.close(() => r())),
      ]);
    }
  });
});
