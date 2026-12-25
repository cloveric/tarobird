# iOS: a failed handshake is not an untrusted certificate (2026-12-25)

The iPhone app reported every `URLSession` "secure connection failed" error
(`NSURLErrorSecureConnectionFailed`, -1200) as `native_tls_untrusted`, so the
pairing page said "证书不受信任" when the connection was reset before any
certificate arrived, when the peer refused the handshake, and when the port was
not a TLS service at all. People then replaced certificates that were never
judged. This change separates the cases and adds the system's own numbers to
the collapsed technical details. It does not change any trust decision.

Host and CLI: not applicable. The codes come from the iOS transport and are
read by the shared client pages.

## Classification

Observed with the same Swift sources on macOS 27.2 Foundation and in an
iOS 27.1 Simulator, against loopback peers that fail in one known way each.

| What the peer does | URL / handshake status | Before | Now |
|---|---|---|---|
| Resets or closes during the handshake, no alert | -1200 / -9816 | `native_tls_untrusted` | `native_tls_handshake_interrupted` |
| Sends `handshake_failure` | -1200 / -9824 | `native_tls_untrusted` | `native_tls_handshake_failed` |
| Sends `protocol_version`, offers only old TLS, or answers plain HTTP | -1200 / -9836 | `native_tls_untrusted` | `native_tls_handshake_failed` |
| Sends `internal_error` | -1200 / -9838 | `native_tls_untrusted` | `native_tls_handshake_failed` |
| Refuses the connection | -1004, errno 61 in the stream keys only | `native_host_unreachable` | `native_connection_refused` |
| Presents a chain the route's CA does not cover | trust callback rejects | `native_tls_untrusted` | unchanged |
| Presents a certificate for another name | trust callback rejects | `native_tls_hostname_mismatch` | unchanged |
| Resets after the handshake | -1005 | `native_connection_reset` | unchanged |
| Never answers | timeout | `native_request_timeout` | unchanged |

A rejected certificate does not arrive as a bare -1200: the session's own trust
callback records the verdict and that verdict is what is reported. -1200 with a
certificate status in the handshake keys keeps its certificate code.

`native_tls_handshake_interrupted` maps to the route reason `tls-interrupted`
("TLS 握手中断"). It is treated like any other route that can be retried: no
new pairing code is asked for, and the copy says that no certificate was judged.

## Technical details

A failure from the iOS transport may carry a `diagnostic` string in the
rejection data: space-separated tokens from a fixed list.

- `step=lookup|identity`: the certificate lookup of a compact pairing code, or
  the Host identity check
- `trust=none|seen|ok|failed`: no server-trust callback, callback without a
  verdict, accepted, rejected
- `url=`, `ssl=`, `posix=`, `sec=`: `NSURLError`, handshake, errno and Security
  status numbers
- `ms=`: time from the start of the attempt

Example: `step=identity trust=none url=-1200 ssl=-9816 ms=21`.

The string never holds a host, address, URL, name, certificate or key. Swift
builds it from fixed words and integers only, and
`connectionDiagnosticDetail` accepts nothing but that exact shape, so text from
any other source is dropped. The pairing page shows it under "技术诊断" with a
plain sentence for the trust step, and the copyable pairing report adds it to
the failed line.

The certificate lookup always cancels the handshake after reading the chain.
That is by design and shows on the Host as a reset; `trust=seen` on the phone
is the matching record.

## Checks

- `node client/scripts/ios-transport-audit.mjs`: real sockets for each row
  above plus the plugin type-check, on macOS Foundation and Security.
- The same sources as a command-line probe in an iOS 27.1 Simulator, before and
  after the change.
- `tests/ios-pairing-tls-diagnostics.test.ts`,
  `client/tests/route-diagnostics.test.ts`,
  `client/tests/pairing-waiting.test.ts`: copy in three languages, sanitising,
  the pairing report.
- `client/e2e/android-transport.spec.ts`: the rejection data reaches the page
  code through the Capacitor bridge contract, and an unsafe value is dropped.

## Not verified

- No build of the app ran in a Simulator or on an iPhone. The Swift-to-page
  payload shape follows Capacitor's source and the bridge contract test, not a
  WebView run.
- No physical iPhone, no live Tailscale tailnet and no Windows Host took part.
  The loopback peers show how each failure is named; they do not show which one
  a given network produces.
- A Host log line that shows a reset shortly after accept fits a path that
  resets the connection, and also the phone cancelling after its own trust
  check. Before this change the phone could not tell them apart; the `trust=`
  token now does.
- Android has the same collapse (`SSLHandshakeException` becomes
  `native_tls_untrusted` in `HubTls.classifyError`). It is not changed here.
