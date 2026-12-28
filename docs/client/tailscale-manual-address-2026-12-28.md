# Manual Tailscale address for userspace proxies — 2026-12-28

When Tailscale runs inside a userspace proxy such as Surge rather than as an OS
network interface, local interface discovery finds no Tailscale adapter. Both
the desktop pairing wizard and the headless CLI now allow the owner to provide
this computer's Tailscale IPv4 address or `*.ts.net` MagicDNS hostname manually
and generate a standard private-CA pairing QR code.

## When to use

Use a manual Tailscale address only when this computer has no official
Tailscale OS network interface (for example, built-in Tailscale in Surge).

- **Desktop App:** Open Add Device, select **Remote access with Tailscale**,
  expand **Using built-in Tailscale in Surge or similar? Enter address
  manually**, enter this computer's Tailscale IPv4 address (in Tailscale's
  RFC 6598 carrier-grade NAT range, excluding the Quad100 MagicDNS resolver) or
  `*.ts.net` hostname, and generate the QR code. If no Tailscale interface is
  detected (`no_tailscale`), the disclosure expands automatically.
- **Headless CLI:** Run
  `tarobot pair --tailscale --address <IP_or_*.ts.net>` (optionally with
  `--new-port` or `--json`). Once saved, later `tarobot pair --tailscale`
  invocations reuse the saved manual address when no official interface is
  present.

## Surge prerequisites

- Requires Surge for Mac **6.11.0 or later** with `allow-peer-access` enabled in
  the Tailscale policy configuration (disabled by default); see the
  [Surge Tailscale manual](https://manual.nssurge.com/policies/tailscale.html).
- The phone or other client device must belong to the same tailnet.
- Surge forwards inbound tailnet connections to `127.0.0.1` on the same TCP port
  on this computer.
- Surge does not enforce Tailscale tailnet ACLs on inbound peer traffic; any
  source restrictions must be configured with Surge rules.

## Listener binding and certificates

- The manual Tailscale HTTPS listener binds **only** to `127.0.0.1` with
  `private` exposure; it never binds a LAN or wildcard interface.
- It shares the saved port (`desktop-network-port.json`) and private CA
  (`desktop-tls/authority.json`) with LAN listeners, while using an independent
  leaf certificate (`desktop-tls/tailscale-manual.pem` and
  `desktop-tls/tailscale-manual-key.pem`) whose SAN matches the supplied
  Tailscale IPv4 or `*.ts.net` hostname.
- The manual listener is constructed at runtime from
  `desktop-tailscale-address.json` and `desktop-network-port.json` and is never
  written into `config.json`, so an older Host binary reading the directory will
  not bind it.
- Manual and official Tailscale modes are mutually exclusive: enabling a manual
  address turns off official Tailscale listener discovery and removes any
  `server.pem` Tailscale listener from `config.json` (while preserving LAN), so
  an official interface appearing later does not automatically take over until
  the owner runs Tailscale pairing again without a manual address. If an
  official Tailscale interface is already present when preparing a manual
  address that does not match it, preparation fails with
  `desktop_host_tailscale_interface_present` (`tailscale_interface_present`).
- Changing the manual address immediately updates the route synchronized to this
  host's paired owner devices; replacing an existing signed shared route still
  requires recorded provenance from the previous desktop-managed URL and two
  consecutive observations.

## Security boundaries

- Clients still verify the pinned private CA, certificate SAN, validity window,
  and signed Hub public-key identity; nothing is added to the system trust
  store.
- Connections arriving over the loopback manual-Tailscale listener are tagged
  with the `tailscale-proxy:shared` request source rather than loopback: they do
  not receive loopback rate-limit exemptions and cannot reach local-only
  `/instance` endpoints (`instance === false`).
- Because the proxy terminates the tailnet hop and connects from `127.0.0.1`,
  all remote devices arriving through the proxy share the
  `tailscale-proxy:shared` source tag and rate-limit bucket.

## What self-check proves

Before issuing a QR code, host self-check connects to `127.0.0.1` on the shared
port while verifying the certificate against the advertised Tailscale address
and checking the Hub public key. Passing self-check proves only that this
computer's local HTTPS endpoint is ready; it does **not** prove that the proxy
forwards inbound peer traffic or that the phone can reach this computer. The
desktop UI and CLI both state this explicitly whenever `manualTailscale: true`
is returned.

## Unsupported cases

- Proxies that do not forward inbound peer connections to `127.0.0.1` (for
  example, Surge with `allow-peer-access` disabled).
- Web browsers, which do not trust TaroBird's self-signed private CA (the manual
  Tailscale note is omitted for browser targets).
- Networks where the phone cannot resolve a `*.ts.net` MagicDNS hostname; use
  the computer's Tailscale IPv4 address instead.

## Validation

- Unit and contract tests: `tests/desktop-tailscale-manual.test.ts`,
  `tests/host-cli-tailscale-manual.test.ts`, and `cargo test desktop_host`
  (covering `desktop_host_no_tailscale` and
  `desktop_host_tailscale_interface_present` error classification).
- Real child-process integration test:
  `tests/desktop-tailscale-manual-process.test.ts` starts the built `dist` Hub
  process, prepares manual IPv4 and `*.ts.net` listeners, verifies private-CA
  TLS and Hub identity over `127.0.0.1` (and failure under default system
  trust), verifies the port refuses connections on a local LAN IPv4 when one is
  present, and verifies stop/start persistence of port and CA without re-passing
  the address.
- Browser UI tests: `client/e2e/tailscale-pairing.spec.ts` and
  `client/e2e/device-invite.spec.ts` cover disclosure behavior, validation,
  error guidance, busy wait/interrupt forwarding, `DeviceInviteCode` handoff,
  320/390/1360 layouts, and English translations using fixture IPC.

Not validated here: physical mobile devices, a live Surge installation, cellular
data transfers, and OS sleep/wake reconnection remain physical-device acceptance.
