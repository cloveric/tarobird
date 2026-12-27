# Remote phone access: Agent-assisted or manual setup

[中文](remote-access.md) · [Manual commands](vps-relay-manual.md) · [Home](../../README.md)

An address entered in the app does not deploy a relay. Set up a reachable route
first, then save it on the phone and complete device pairing if needed.

| What you want | Deployment | Keep online |
| --- | --- | --- |
| Access your computer's existing Bots, files, logins and history | Computer runs the Hub and Bots; VPS relays encrypted traffic | Computer and VPS |
| Connect without operating a VPS | Tailscale on both devices, plus TaroBot pairing | Computer and both Tailscale connections |
| Run Bots while your computer is off | [Full Hub and engine deployment on a VPS](host-deployment.md) | Host VPS |

This guide defaults to the first option. Creating a new Hub on the VPS creates a
separate host; it does not recover the computer's existing history or pairing.

## Ask an Agent to configure it

For a new relay, use [TaroBird Relay](https://github.com/cloveric/tarobird-relay). You can [copy the short prompt](../../README.md#relay-prompt)
or follow the [Rust setup guide](https://github.com/cloveric/tarobird-relay/blob/main/docs/setup.en.md). For existing relays, shared servers or
experimental screen UDP, fill in the full prompt below. Your agent needs terminal
access on your computer and authorized SSH access to your VPS. Keep passwords,
private keys and pairing links out of chat.

```text
Configure TaroBird remote phone access through my VPS to my existing computer.
Repository: https://github.com/cloveric/tarobird
Rust relay guide: https://github.com/cloveric/tarobird-relay/blob/main/docs/agent.md
Bot host OS and app/source path: <fill in>
Existing Hub state directory: <path, or inspect the running host to find it>
VPS SSH alias and local private-key path: <paths only; never paste key contents>
VPS OS/public IPv4 and existing services: <fill in, or inventory services first>
This project's relay already on the VPS: <yes / no; inspect if unsure>
Public entry: <existing domain, or IPv4 with a trusted IP certificate>
Screen transport for a new relay: <TCP only (default) / TCP + experimental screen UDP; ask me if blank>

Read AGENTS.md, docs/entrypoint-map.md and docs/client/remote-access.en.md first.
The VPS is only a relay. Preserve the existing Hub identity, Bots, history and
device enrollment. Do not create a replacement Hub or migrate the Bots.

Inventory and back up the existing configuration. Verify SSH host identity.
For an existing relay, identify the implementation first. Add a host using
docs/operations.md in the relay repository for Rust or step 8 in this repository's
docs/client/vps-relay-manual.md for Node. Stop and ask about managed or unknown services.
Reuse the tunnel port, add one public port, install no second relay and
leave the existing computers' configuration, ports and routes unchanged.
Otherwise use unused public HTTPS and mutual-TLS tunnel ports. On a shared VPS,
preserve existing services and do not run the dedicated-VPS firewall installer.
Before creating a relay, ask me to choose TCP only (default, regular connections
and screen viewing) or TCP + experimental screen UDP. Wait for my answer before
deploying. Retain the existing transport settings when adding a host to a relay.
Use docs/setup.en.md in the Rust relay repository for new relays. For screen UDP,
follow docs/screen-udp.md there. Check the VPS IPv4, Host list and UDP port mapping.
For localTls follow docs/client/vps-relay-manual.md and docs/client/relay-deployment.md
in the main repository instead. Ask before migrating any existing relay.
If I choose UDP, allow IPv4 UDP on the shared tunnel port in the VPS firewall
and cloud security group. Per-host HTTPS and the existing mTLS tunnel still use
TCP. Compatible endpoints can negotiate UDP at 720p/1080p. 2K and Up to 3K
require HD UDP support from the Host, capture App and viewer. Otherwise
they use H.264/TCP. Follow the UDP section of the manual for a shared relay pilot.
Keep the Hub identity/TLS private keys, API credentials and chat data on the
original computer. Only the explicit relay server credentials belong on the VPS.
Configure a trusted public certificate, renewal, safe delivery and loading on
the host, service startup and recovery. Certificate issuance alone is not renewal.
Verify public TLS, certificate-bound Hub identity, signed device authentication,
history sync, test attachment transfer and rejection of unauthorized requests.
Test restart recovery only on an isolated instance. Never send test jobs to real Bots.
Explain rollback and ask before switching live routes. A successful /health response is not completion.
With several computers on one relay, confirm that each public port answers as its
own host and that the other computers stay connected.
Provide the actual phone HTTPS address and settings steps, required online
machines, verified results and remaining physical-device checks.
Report the relay configuration result, the network used to check UDP reachability
on the shared tunnel port, and whether screen UDP media was connected. For UDP,
show me Screen control → UDP boost (experimental) on the controlled computer,
then … → Performance overlay → Active route in the authorized viewer on a
different network. Check for UDP · VPS relay while frames render. Mark untested
items as unverified. If the external screen-udp-check only got a STUN reply,
report reachability alone. For TCP only, mark UDP checks as not applicable.
Keep secrets and real infrastructure configuration out of GitHub. Ask only for
missing inputs needed to finish the authorized deployment.
```

The built-in `hub relay deploy` command installs a **dedicated** relay server and
manages its firewall. It is not a safe default for a VPS already running a website
or other service. The [manual guide](vps-relay-manual.md) covers a separate service
without that dedicated-server firewall policy.

**Several computers on one VPS.** One relay process serves several computers. They
all connect to the same tunnel port and the relay tells them apart by their tunnel
certificates; each computer still has its own public port for its phones. Use the
same prompt for the next computer and specify your existing relay. Follow the
[Rust operations guide](https://github.com/cloveric/tarobird-relay/blob/main/docs/operations.md) or [step 8 for Node](vps-relay-manual.md#8-add-another-computer-to-an-existing-relay).

## Set it up manually

For a new relay, follow the [Rust setup guide](https://github.com/cloveric/tarobird-relay/blob/main/docs/setup.en.md).
For screen acceleration, see the [Rust screen UDP guide](https://github.com/cloveric/tarobird-relay/blob/main/docs/screen-udp.md).
For Node relays or localTls, follow the [Node guide](vps-relay-manual.md).
In both cases, locate the existing
Hub, verify SSH, create separate tunnel and public TLS credentials, install the
VPS relay, append the host listener/tunnel configuration, arrange renewal and
verify the phone connection. Commands are labelled by the machine that runs them.
The examples target macOS/Linux hosts and a Debian/Ubuntu VPS. Windows requires
its native service/task setup instead of the Unix service commands. To add a
computer to an existing relay, follow the instructions for that implementation above.

## Configure an already-paired phone

Earlier versions use **Me → Connection status & routes → Edit routes**.

1. Open **Me → Devices & network** and tap the computer.
2. Under **Connection routes**, tap **Your own server**. The other routes stay as
   they are; none has to be removed first.
3. Enter the deployed HTTPS address such as
   `https://192.0.2.10:8443`, and choose **Save routes**. The address here is only
   an example; use the one returned by your deployment.
4. Wait for **Connected** and the VPS route name. Turn off Wi-Fi to check cellular
   access. Routes are saved per device, not automatically pushed to other clients.

Do not remove/re-pair an already trusted host just to add a route. Phones need
neither the SSH private key nor engine API credentials. A new device still needs
the trusted Hub identity from the original host's **Settings → Devices & network
→ Add device**, then owner approval of its pairing code. Update a LAN-only QR
address to the deployed public endpoint in the pairing form before connecting;
never trust a new Hub key merely because an unverified `/health` returned it.

Multiple hosts can share a cloud server, one relay process and one tunnel port,
but each still needs its own relay endpoint (its own public port). An endpoint
forwarding to your Mac cannot also identify your Windows host.

## Common failures and security

- Relay `connected: false`: the service runs but has no host tunnel. Check the
  host, tunnel port, certificate name and allowed client fingerprint.
- TLS error: check hostname/IP, validity, chain, clock and both renewal stages.
  Do not disable certificate checking.
- Wrong Hub identity: correct the route; do not reset trusted identity to bypass it.
- Works on Wi-Fi only: check cloud and OS firewalls, the route and host tunnel.
- Computer off: a relay cannot run its Bots or serve an offline history/file copy.

In the examples, 8443 is the phone HTTPS port, 7443 is the host's tunnel port and
22 is SSH. Several computers on one relay share the tunnel port and each has its
own phone port. The public address is not a password: unfamiliar devices still need
approval and device signatures. Do not approve unknown requests. Public services
remain exposed to traffic attacks and software vulnerabilities despite limits.
Separate process health, authenticated Internet access and physical-phone
acceptance; see [the live IP relay evidence](ip-relay-2026-10-12.md).
