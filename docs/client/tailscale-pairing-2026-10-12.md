# Tailscale pairing — 2026-10-12

Previously, manual HTTPS routes accepted Tailscale, but the local desktop host's
device-pairing wizard generated only LAN invites. It now offers an explicit
Tailscale choice with setup instructions, an action to detect its interface and
generate the HTTPS QR, and directions for updating an already paired phone.

The native action detects assigned 100.64/10 and `fd7a:115c:a1e0::/48`
addresses (IPv4 first) and binds only those IPs with private exposure. This is
interface discovery, not a Tailscale control-plane or reachability check. To avoid
mistaking an ISP/other VPN's CGNAT address for Tailscale, an interface must have a
Tailscale name or the accompanying Tailscale IPv6 prefix (macOS `utun`). These
address ranges follow the [Tailscale address reference](https://tailscale.com/docs/reference/reserved-ip-addresses). It
requires Tailscale's normal OS network interface; for userspace networking see
[below](#tailscale-without-a-network-interface-2026-12-28). The existing private CA and signed Hub identity flow
remain in force; nothing is installed into the system trust store. The QR does
not contain a device private key or an automatic device approval.

LAN and Tailscale opt-ins are retained independently, with one stable listener
port and CA. Creating one invite preserves the other's live listeners and any
unrelated configured listeners. Offline startup removes absent interface binds
while retaining their opt-in and port. After connecting Tailscale, refresh the
invite to enable its listener if it was absent during startup. Refreshing an
unchanged network does not restart the Hub; a failed restart restores the old
configuration and leaf certificate. Network changes can restart the Hub, which
the UI explains before the explicit action.

Already enrolled phones use the existing same-Hub QR repair with confirmation.
It replaces their direct route, preserves device identity and ordered VPS
backups, and does not send another enrollment request. Scanning a Tailscale
invite now retains its route name after saving the `computer` deployment.
Refreshing or changing connection methods hides stale QR codes; failures and
unmounted requests cannot display a previous network's invite.

## Validation

- Unit tests use synthetic interfaces and mocked service transitions for IP
  discovery, IPv6 URLs, opt-in isolation, stable ports/CA, same-origin route
  naming, offline restoration, and restart rollback. Certificates are real.
- Browser tests decode an actual rendered QR carrying that public CA, exercise
  explicit setup, failures/retry, host mismatch, 320/390/1360-pixel layouts, and
  English strings. The native IPC is a fixture, not the installed app.
- A real disposable Hub test verifies LAN/Tailscale QR repair keeps the same
  device enrollment across reload without another pairing POST. The replacement
  IP is synthetic/offline; this does not prove a physical Tailscale connection.
- Existing desktop-host tests cover real child-process startup, local approval,
  private-CA HTTPS, LAN pairing and offline port recovery.

Results: root build and full suite passed (215 files, 2,833 passing tests and one
existing skip); client production build and native desktop `cargo check` passed.
Chromium passed 38 scoped browser tests and WebKit passed 10, with the final three
invite/layout tests rerun successfully on both engines after loading the missing
pairing stylesheet. The final rendered desktop invite was visually inspected on
both engines; width checks cover 320, 390 and 1360 pixels.

This change does not
install or publish an App build, operate the user's live Hub, log into Tailscale,
or change its access rules. At implementation time no Tailscale IP was assigned
on the development host. Two-device Tailscale pairing, cellular-data chat/file
transfer, sleep/wake and real VPN reconnect remain physical-device acceptance.

## Tailscale without a network interface (2026-12-28)

Surge's built-in Tailscale and `tailscaled --tun=userspace-networking` add no OS
interface, so there is nothing to detect and nothing to bind. Both deliver a
peer's connection to the same port on this computer's loopback address
([Surge](https://manual.nssurge.com/policies/tailscale.html), Mac 6.11.0+ with
`allow-peer-access`). Only when detection finds nothing does the App ask for this
computer's Tailscale IPv4 address (100.64/10 excluding the Quad100 resolver)
or full ASCII MagicDNS name, in the form `<device>.<tailnet>.ts.net`. Omit the scheme,
port and path. Use IPv4 if the phone cannot resolve MagicDNS or a label
starts with `xn--`. The manual field accepts only plain ASCII labels to avoid
inconsistent IDNA handling across runtimes.

The CLI accepts the same input with `tarobot pair --tailscale --address HOST`.
With no interface, `tarobot pair --tailscale` reuses the saved address.
With an interface, an explicit address must match a detected IP.

- The address goes into a leaf of its own, `desktop-tls/tailnet.pem`, under the
  same private CA, and into the QR. The listener for it is `127.0.0.1` with
  private exposure and the shared port. Nothing listens on `0.0.0.0` or on a LAN
  address because of it. If an interface does hold the typed address (an official
  client that detection did not recognize), that address is bound as well.
- The leaf is also where the address is remembered. Hubs from before this change
  leave that listener alone as a hand-made one and do not mistake it for LAN
  access.
- Pairing, the signed Hub identity, device approval and the instance API boundary
  are unchanged. Peers arrive from 127.0.0.1, so the Hub labels that listener's
  callers `tailnet:shared` for rate limits and audit instead of treating them as
  this computer. Surge does not apply the tailnet's access rules to incoming
  connections; pairing is what admits a device.
- The self-check dials the loopback listener and verifies the certificate for the
  typed address and the Hub identity. It cannot tell whether the other app lets
  peers in.
- An interface found by a later explicit setup replaces the typed address.
  Background maintenance never does.

IPv6 remains available through interface discovery. Tests use a local TCP
forwarder to simulate the other app. They do not exercise Surge itself.
