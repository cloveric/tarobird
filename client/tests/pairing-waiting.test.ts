import { afterEach, describe, expect, it } from "vitest";
import { routeFacts } from "../src/route-facts.js";
import { PairingLog, pairingReport } from "../src/pairing-log.js";
import { parsePairingLink } from "../src/pairing-link.js";
import { setLocale } from "../src/i18n.js";
import type { Route } from "../../src/client-protocol/routes.js";

afterEach(() => setLocale("zh"));

describe("what the waiting page says about a route", () => {
  it("names each route and what protects it, without claiming more", () => {
    const facts = (name: Route["name"], url: string) => Object.values(routeFacts({ name, url }));
    expect(facts("Direct", "https://192.168.10.20:8788")).toEqual(["局域网", "TLS 加密"]);
    expect(facts("Direct", "https://host.example")).toEqual(["直连", "TLS 加密"]);
    expect(facts("Direct", "https://127.0.0.1:8788")).toEqual(["本机", "TLS 加密"]);
    expect(facts("Direct", "http://127.0.0.1:8788")).toEqual(["本机", "只在本机内，不经过网络"]);
    expect(facts("Direct", "http://192.168.10.20:8788")).toEqual(["局域网", "未加密"]);
    expect(facts("Tailscale", "https://100.64.0.1:8788")).toEqual(["Tailscale", "TLS 加密"]);
    expect(facts("VPS", "https://relay.example")).toEqual(["VPS 中转", "TLS 加密（中转不解密）"]);
    expect(facts("Cloudflare", "https://tunnel.example")).toEqual(["Cloudflare Tunnel", "TLS 加密（经 Cloudflare 边缘）"]);
    for (const locale of ["zh", "en", "ja"] as const) {
      setLocale(locale);
      for (const name of ["Direct", "Tailscale", "VPS", "Cloudflare"] as const) expect(facts(name, "https://host.example").join(" ")).not.toMatch(/端到端|end-to-end|エンドツーエンド|Wi-?Fi/i);
    }
  });
});

describe("the connection log", () => {
  it("keeps route types and codes, never an address, key, certificate or code", () => {
    const log = new PairingLog(), secret = ["192.168.10.20", "relay.private.example", "A".repeat(120), "12345678", "i".repeat(43), "MCowBQYDK2VwAyEA"];
    const routes: Route[] = [{ name: "Direct", url: `https://${secret[0]}:8788`, certificateAuthority: secret[2] }, { name: "VPS", url: `https://${secret[1]}`, label: "Private label" }];
    log.imported(1, routes.length);
    log.started("check", routes, routes[0]!);
    log.failed("check", routes, routes[0]!, new Error("native_request_timeout"));
    log.failed("check", routes, routes[1]!, new Error(`connect failed ${secret.join(" ")}`));
    log.failed("check", routes, routes[1]!, new Error("tls_identity_mismatch"));
    log.failed("request", routes, routes[1]!, new Error("refused"), "pairing_invite_expired");
    log.failed("request", routes, routes[1]!, new Error("refused"), `<b>${secret[1]}</b>`);
    // The native transport's numbers are kept; anything else it might attach is not.
    log.failed("check", routes, routes[0]!, Object.assign(new Error("native_tls_handshake_interrupted"), { data: { diagnostic: "step=identity trust=none url=-1200 ssl=-9816 ms=21" } }));
    log.failed("check", routes, routes[1]!, Object.assign(new Error("native_tls_untrusted"), { data: { diagnostic: `step=identity host=${secret[1]}` } }));
    log.connection("connecting", true, routes, routes[1]);
    const report = pairingReport(log.read(), "ios", true);
    for (const value of [...secret, "Private label", "8788"]) expect(report).not.toContain(value);
    expect(report.split("\n")[0]).toMatch(/^TaroBird \d+\.\d+\.\d+\S*, ios, pinned TLS$/);
    expect(log.read().map(line => line.replace(/^\d\d:\d\d:\d\d /, ""))).toEqual([
      "connection code v1, 2 route(s)",
      "check route 1 (Direct/lan): started",
      "check route 1 (Direct/lan): timeout (native_request_timeout)",
      expect.stringMatching(/^check route 2 \(VPS\): [a-z-]+$/),
      "check route 2 (VPS): identity-mismatch (tls_identity_mismatch)",
      "request route 2 (VPS): pairing_invite_expired",
      "request route 2 (VPS): request_refused",
      "check route 1 (Direct/lan): tls-interrupted (native_tls_handshake_interrupted; step=identity trust=none url=-1200 ssl=-9816 ms=21)",
      "check route 2 (VPS): tls-untrusted (native_tls_untrusted)",
      "connection connecting, waiting for approval, route 2 (VPS)",
    ]);
  });
  it("stays bounded and skips an unchanged state", () => {
    const log = new PairingLog(), route: Route = { name: "Direct", url: "https://192.168.10.20:8788" };
    for (let index = 0; index < 3; index++) log.connection("connecting", false, [route], route);
    expect(log.read()).toHaveLength(1);
    for (let index = 0; index < 200; index++) log.imported(1, index);
    expect(log.read()).toHaveLength(80);
  });
});

describe("codes that are not a connection code", () => {
  const message = (value: string) => { try { parsePairingLink(value); return ""; } catch (error) { return (error as Error).message; } };
  it("says what an App download code is and where the right one is", () => {
    for (const link of ["https://apps.apple.com/app/tarobird/id6828071641", "https://apps.apple.com/cn/app/tarobird/id6828071641?l=zh", "https://testflight.apple.com/join/ByFWEfFW",
      "https://play.google.com/store/apps/details?id=com.tarobot.client&hl=en", "https://github.com/cloveric/tarobird/releases/latest", "https://cloveric.github.io/tarobird-site/"])
      expect(message(link), link).toContain("这是下载 App 的二维码，不是连接码。");
  });
  it("does not take other pages for a download", () => {
    for (const link of ["https://apps.apple.com/app/other/id1234567890", "https://play.google.com/store/apps/details?id=com.example", "https://github.com/cloveric/tarobirdie", "https://apps.apple.com.example/app/x/id6828071641", "https://example.com", "WIFI:S:home;;", "12345678", ""])
      expect(message(link), link).toBe("这不是 TaroBird 配对码");
  });
  it("tells a browser link and a newer format apart from damage", () => {
    expect(message("https://host.example:8788/#pair=%7B%7D&invite=x")).toContain("这是给浏览器打开的配对链接");
    expect(message(`tarocub://pair?data=${encodeURIComponent(JSON.stringify({ v: 3, kind: "connect" }))}`)).toContain("请先更新这台设备上的 TaroBird");
    for (const data of ["{", "null", "{}", JSON.stringify({ v: 2, kind: "connect" }), JSON.stringify({ v: "9" })]) expect(message(`tarocub://pair?data=${encodeURIComponent(data)}`), data).toContain("配对信息不完整或已损坏");
  });
});
