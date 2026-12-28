# Tailscale IPv4 and the iOS transport policy (#1288)

When a Tailscale IPv4 route reports `native_tls_handshake_failed` at the
identity step with `trust=ok url=-1200 ssl=-9802`, check the iOS App
Transport Security (ATS) decision as well as the certificate. This error
alone does not identify the cause.

A UIKit app on the iOS 27.1 simulator reproduced this exact diagnostic
and logged an ATS system trust rejection. The same Hub, port and leaf
certificate worked on LAN. The leaf included both addresses. A standalone
command-line probe passed on both routes because it did not run under the
app's Info.plist policy.

## Scope and App Review rationale

Pairing a self-hosted computer uses the private CA included with the route
and a signed proof of the host key. A public CA cannot issue a certificate
for the host's shared IPv4 address. The iOS app opts into
[manual trust evaluation](https://developer.apple.com/documentation/bundleresources/information-property-list/nsexceptionallowsinsecurehttploads)
for the RFC 6598 block used by Tailscale. Apple documents
[IP address and CIDR entries](https://developer.apple.com/documentation/bundleresources/information-property-list/nsapptransportsecurity/nsallowslocalnetworking)
starting with iOS 17. Include this rationale with the App Store submission.

The exception covers other uses of the same shared address space. It also
permits HTTP at the ATS layer for this block, so every app network entry
point must continue to enforce secure transport. HubTLS accepts HTTPS
origins only, uses WSS for sockets and rejects redirects. It validates the
certificate chain and address, verifies the signed host identity and binds
subsequent requests to the certificate. The plist retains TLS 1.2 as the
minimum and requires forward secrecy. There is no global ATS exception.

## How to verify

1. Use a disposable Hub identity and an isolated simulator. Serve the
   identity proof and health endpoint on LAN and Tailscale IPv4 with the
   same port, certificate and key. Offer one route at a time.
2. Run the production HubTLS code inside a UIKit app. With the original
   plist, both IPv4 attempts failed before HTTP and LAN succeeded. Enabling
   local networking alone also failed. With the scoped plist both IPv4
   attempts and LAN reached the health endpoint over TLS 1.3.
3. Exercise the wrong private CA, missing CA, incorrect address in the
   certificate, different host key and a cleartext origin. Each failed
   before the health request. The cleartext origin failed before dialing.
4. Run `node client/scripts/ios-transport-audit.mjs` on macOS for the
   plist scope and transport guards. Its Foundation tests do not apply
   iOS ATS. Build the simulator app with `npm run ios:build -- --mode simulator`
   in `client`, verify its packaged plist, then repeat from the pairing UI.
   In an isolated simulator the full app opened an IPv4-only connection
   link and reached the test host's "update this host" response. With
   only the ATS entry removed from a local copy, the same UI test showed
   "TLS handshake failed" before the identity request. Reinstalling the
   unmodified build reached the signed identity and HTTP 200 over TLS 1.3
   again. Each launch used a fresh temporary identity. The fixture did
   not offer pairing or any fallback route.
5. On a physical iPhone use a signed candidate, an independent Tailscale
   peer and a single IPv4 route. Confirm the signed identity and health
   request before completing any pairing. The same-host simulator does
   not exercise a cross-device tunnel. iOS 15 and 16 remain untested.
