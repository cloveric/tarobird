# Remote screen over UDP on a LAN: latency causes, fixes and measurements (#747)

Issue [#747](https://github.com/cloveric/tarobird/issues/747): on one local
network the UDP path felt far worse than TCP. This page records what was
measured on two real computers, the two causes found, what the fix changes and
what is still not measured.

## Method

`client/electron/tests/screen-lan-bench.mjs` starts an isolated Hub and a real
`ScreenService` with the real capture renderer on the sharing computer. The
only shared source is a hidden synthetic window. Every frame carries a
machine-readable strip with the sharing computer's clock and a frame counter,
so the viewer page (the production `RemoteScreenViewer` in a browser on the
second computer) reads, per animation frame, which frame is on screen and how
old it is. That gives presented frame rate, frame intervals, stalls and
glass-to-glass latency without a camera. A second strip echoes the last
pointer position the target received, which gives input-to-display latency.
Clock offset comes from the minimum round trip of 20 time requests. Each run
alternates TCP and UDP sessions on the same network, minutes apart.

Scenarios: `drag`, `scroll`, `video` (full-frame motion) and `pointer`, plus
`static`. The `burst` plan puts a still screen before the motion (still 6 s,
video 12 s, still 3 s, scroll, pointer), because that order is what exposed the
worst behaviour.

Set-up for every number below: sharing computer Mac mini (Apple M4, macOS,
Electron 45.2.3, VideoToolbox H.264; `client/package.json` pins Electron
45.6.1, which was not the binary measured), viewer Chrome 158 on a Windows 11 laptop
(240 Hz panel), both on the same Wi-Fi 6 access point (5 GHz, channel 36),
`balanced` preset (1920x1080) unless noted, route `tcp_lan_direct` and UDP
`lan` (host to host). Run on 2026-12-11/12.

This Wi-Fi link has a delay spike of 100-170 ms about twice a second between
the Mac mini and the access point (router ping from the Mac mini: median 3 ms,
p95 69 ms, no loss). Both transports stall on it equally; the counts are in
the tables. The Mac mini's AWDL interface was up; whether that is the cause
was not tested. A wired two-computer run was
not possible (the Mac mini has no Ethernet link), so the jitter-free reference
is a loopback run on the Mac mini alone.

## Cause 1: the receiver held every frame in its jitter buffer

`jitterBufferTarget = 0` and `playoutDelayHint = 0` only lower the minimum
delay. libwebrtc still delays each frame by its jitter estimate unless the
frame itself carries a playout delay of 0. On this Wi-Fi the buffer sat at
13-71 ms per frame in steady motion, and after one burst of late frames it
grew to 180-290 ms and stayed there for the rest of the session:

| main, `burst` plan, 2 rounds | TCP | UDP |
|---|---|---|
| scroll, glass-to-glass p50 / p95 | 25 / 120 ms | 248 / 317 ms |
| pointer, glass-to-glass p50 / p95 | 24 / 41 ms | 250 / 294 ms |
| pointer, input to display p50 / p95 | 30 / 112 ms | 260 / 301 ms |
| jitter buffer per frame (scroll / pointer) | - | 184 / 183 ms |

Fix: the desktop App forces one WebRTC field trial before Electron is ready
(`client/electron/screen-rtc-trials.mjs`).
`WebRTC-ForceSendPlayoutDelay/min_ms:0,max_ms:0/` makes the screen sender put
a playout delay of 0 on every frame, so any Chromium viewer shows the frame
when it arrives. There is no web API for this. A trial the launch command
already names is left as given.

A field trial covers the whole process and every route. Two consequences:

- Remote screen on `tailscale`, `p2p` and `relay` routes also shows frames on
  arrival. That was not measured (see "Not measured").
- Any other video the App sends over WebRTC carries the same mark, for example
  a camera in a call opened in the built-in browser; the other side then shows
  that video without its jitter buffer. Not measured either.

The matching receiver trial, `WebRTC-ForcePlayoutDelay`, is left out on
purpose. It would remove the jitter buffer from every video the App receives,
and a viewer needs it only when the sharing computer predates this change. In
the measurements a viewer with the receiver trial and a viewer without it
behaved the same once the sender marked its frames.

## Cause 2: a still screen that starts moving queued 1.5 s in the sender

When motion starts after a still screen, the hardware encoder sends two to
five times its target for one to three seconds (measured peaks: 21.8 Mbps
against a 6-8 Mbps target on main, 46.5 Mbps against a 10 Mbps target once
the estimate had room). libwebrtc paces a video send stream's packets at 1.1
times its bandwidth estimate (`kStrictPacingMultiplier` in its source; only a
field trial changes it), and the estimate was capped at the encoder ceiling
(10 Mbps for `balanced`); on real Wi-Fi it also fell to 4 Mbps. The surplus
waited in the pacer:

| main, `burst` plan, `video` right after a still screen | TCP | UDP |
|---|---|---|
| glass-to-glass p50 / p95 / max | 26 / 127 / 163 ms | 433 / 1733 / 1808 ms |
| samples over 250 ms (12 s window) | 0 | 415 |
| sender packet queue delay, max | - | 1496 ms |

Fix: on a `lan` route the sender pins the estimate (start, floor and ceiling)
at five times the encoder ceiling (`screenRtcEstimateHints` in
`src/client-protocol/screen-quality.ts`). The encoder ceiling does not change,
so on a link with room the long-run bitrate is the same; only the first
seconds of motion are sent at once instead of queued. `tailscale`, `p2p` and
`relay` keep the adaptive estimate. Three times the ceiling still left a
0.26 s queue in a loopback run; five left 20 ms.

The floor has to be pinned too. With only the start and ceiling raised and
the floor left at the budget's, two `burst` runs and a default run looked the
same as the pinned ones, but in a run of eight starts the estimate began at
11-13 Mbps, climbed 6-10 Mbps per eight seconds and fell back to 9-10 Mbps
after a spell of 100 ms round-trip times. Six of the eight starts queued
0.36-1.5 s in the sender again (glass-to-glass p95 527-1656 ms); the one
start that found the estimate above 40 Mbps was clean.

A pinned floor means libwebrtc's estimate can no longer lower the encoder on
a link that has a LAN address but is slow (weak Wi-Fi, powerline, a
site-to-site VPN). The sender therefore watches the receiver's loss reports on
a LAN route (`screenRtcLossGuardStep`): three reports in a row with 10 % loss
or more lower the encoder ceiling to 0.7 times its value, down to the budget's
floor; twenty reports in a row with 2 % or less raise it by 1.15 times, up to
the budget's ceiling. This guard is covered by unit tests only (see "Not
measured").

## Results on the two computers

`burst` plan, 2 rounds each, averages of the rounds. "Stalls" counts frame
intervals over 100 ms in the window.

The "fix" runs in this section were made with the pinned estimate and the
sender trial, before the loss guard was added, and with the receiver trial
also set in the sharing App (it does not act on what an App sends). The final
code was measured again as a whole; those runs are under "Acceptance run".

| | main TCP | main UDP | fix TCP | fix UDP |
|---|---|---|---|---|
| video: presented fps | 48.7 | 40.0 | 42.0 | 42.0 |
| video: glass p50 / p95 / max (ms) | 26 / 127 / 163 | 433 / 1733 / 1808 | 27 / 160 / 201 | 27 / 83 / 187 |
| video: stalls | 15.5 | 8.5 | 23 | 23 |
| scroll: presented fps | 47.7 | 55.3 | 44.0 | 42.7 |
| scroll: glass p50 / p95 / max (ms) | 25 / 120 / 149 | 248 / 317 / 368 | 25 / 151 / 178 | 28 / 69 / 179 |
| pointer: presented fps | 48.9 | 59.5 | 44.8 | 44.0 |
| pointer: glass p50 / p95 (ms) | 24 / 41 | 250 / 294 | 24 / 46 | 26 / 80 |
| pointer: input to display p50 / p95 (ms) | 30 / 112 | 260 / 301 | 30 / 165 | 33 / 114 |
| pointer: moves delivered per second | 30 | 102 | 30 | 88 |
| texture PSNR (dB) | 34.5 | 38-43 | 34.5 | 42-43 |
| frames dropped by the receiver (whole run) | - | 43, 44 | - | 0, 0 |
| packets lost / keyframe requests (whole run) | - | 0 / 4, 3 | - | 0, 2 / 0 |
| sender packet queue delay, max (ms) | - | 1496 | - | 10 |

On main the UDP rows show more presented frames in scroll and pointer because
the jitter buffer smooths the Wi-Fi spikes, at the price of the 250 ms delay.
With the fix UDP shows a frame when it arrives, as TCP does, and stalls on the
same spikes.

Default plan (15 s per scenario), fix, 1 round; main's default-plan run is in
the next table.

| fix | TCP fps | UDP fps | TCP glass p50 / p95 | UDP glass p50 / p95 | TCP stalls | UDP stalls |
|---|---|---|---|---|---|---|
| drag | 44.7 | 43.4 | 25 / 46 ms | 26 / 59 ms | 28 | 28 |
| scroll | 44.1 | 43.4 | 25 / 149 ms | 27 / 60 ms | 29 | 28 |
| video | 44.2 | 42.4 | 27 / 165 ms | 27 / 64 ms | 29 | 29 |
| pointer | 38.0 | 42.9 | 25 / 139 ms | 26 / 56 ms | 28 | 28 |

Pointer input to display, fix: TCP 30.9 / 170.8 ms (p50 / p95), UDP 31.7 /
65.1 ms.

| main (2 rounds, earlier build of the bench) | TCP fps | UDP fps | TCP glass p50 / p95 | UDP glass p50 / p95 | TCP stalls | UDP stalls |
|---|---|---|---|---|---|---|
| drag | 48.5 | 51.3 | 34 / 51 ms | 94 / 111 ms | 18.5 | 8.5 |
| scroll | 51.4 | 50.7 | 34 / 97 ms | 92 / 111 ms | 12 | 11.5 |
| video | 45.3 | 50.1 | 33 / 109 ms | 79 / 106 ms | 14 | 16.5 |
| pointer | 48.3 | 49.0 | 34 / 51 ms | 109 / 123 ms | 19 | 2 |

Pointer input to display, main: TCP 40.8 / 136.4 ms, UDP 116.7 / 136.8 ms. In
that run the browser window was partly covered for the first 1 min 51 s of
round 1.

Eight still-to-motion starts in a row (still 4 s, video 4 s), fix:

| 8 starts | TCP | UDP |
|---|---|---|
| glass p50, range over the 8 | 23-30 ms | 27-29 ms |
| glass p95, range | 149-174 ms | 49-164 ms |
| glass max, range | 168-212 ms | 113-251 ms |
| presented fps, mean | 43.9 | 41.9 |
| packets lost / keyframe requests | - | 0 / 0 |

`qhd` preset (2560x1440), `burst` plan, fix, 1 round: video 42.7 fps and glass
40 / 177 ms on TCP against 37.5 fps and 39 / 124 ms on UDP; scroll 42.7 fps and
35 / 166 ms against 37.7 fps and 39 / 103 ms; pointer input to display 42.4 /
170.7 ms against 41.2 / 163.0 ms.

Each fix alone, `burst` plan: the sender trial without the pinned estimate
brought scroll and pointer to 28 and 25 ms p50 but left the 1.6 s start queue.
The pinned estimate with only the viewer trial (Chrome started with
`--force-fieldtrials`) gave 26-27 ms p50 in every motion scenario; in that one
round the start coincided with a 160 ms round-trip spike, 489 packets were
lost and the picture froze for parts of the first four seconds. The fourteen
starts measured with the sender trial, before and after that round, lost at
most 8 packets in a run and needed no keyframe request.

Loopback on the Mac mini (no Wi-Fi), fix, `burst` plan: UDP video 26 / 43 ms
(p50 / p95), max 69 ms, sender queue 20 ms; scroll and pointer 25 / 27 ms at
59-60 fps. On main the same run gave 815 / 1765 ms for video.

## Acceptance run

The final code (pinned estimate, loss guard, sender trial only), merged
locally with the transport selector (#827) and the removal of "hide target
cursor" (#823), same two computers and Wi-Fi, Chrome started without any
`--force-fieldtrials`.

| `burst` plan, 2 rounds | TCP | UDP |
|---|---|---|
| video: presented fps | 44.6 | 40.6 |
| video: glass p50 / p95 / max (ms) | 24 / 159 / 187 | 27 / 84 / 195 |
| scroll: presented fps | 43.7 | 42.4 |
| scroll: glass p50 / p95 / max (ms) | 25 / 147 / 189 | 27 / 61 / 158 |
| pointer: presented fps | 45.3 | 41.6 |
| pointer: glass p50 / p95 (ms) | 24 / 43 | 26 / 73 |
| pointer: input to display p50 / p95 (ms) | 31 / 160 | 33 / 97 |
| pointer: moves delivered per second | 30 | 88 |
| stalls (video / scroll / pointer) | 23 / 22 / 22.5 | 23.5 / 22.5 / 23 |
| samples over 250 ms | 0 | 0 |
| texture PSNR (dB) | 34.5 | 42-43 |
| frames dropped by the receiver / keyframe requests | - | 0 / 0 |
| packets lost (round 1, round 2) | - | 95, 0 |
| sender packet queue delay, max (ms) | - | 3.1 |

| default plan, 1 round | TCP fps | UDP fps | TCP glass p50 / p95 | UDP glass p50 / p95 | TCP stalls | UDP stalls |
|---|---|---|---|---|---|---|
| drag | 44.5 | 43.1 | 40 / 58 ms | 25 / 57 ms | 28 | 28 |
| scroll | 44.1 | 44.1 | 39 / 168 ms | 26 / 96 ms | 29 | 28 |
| video | 43.7 | 42.4 | 39 / 172 ms | 26 / 60 ms | 29 | 29 |
| pointer | 45.4 | 44.1 | 39 / 58 ms | 26 / 64 ms | 28 | 28 |

Pointer input to display in that round: TCP 47.0 / 171.6 ms, UDP 31.8 /
62.7 ms; UDP lost 7 packets and asked for no keyframe.

| 8 starts (still 4 s, video 4 s) | TCP | UDP |
|---|---|---|
| glass p50, range over the 8 | 24-28 ms | 26-29 ms |
| glass p95, range | 156-169 ms | 68-122 ms |
| glass max, range | 181-205 ms | 159-225 ms |
| samples over 250 ms | 0 | 0 |
| presented fps, mean | 43.2 | 38.4 |
| sender packet queue delay, max | - | 11.9 ms |
| packets lost / keyframe requests | - | 0 / 0 |

Time to the first picture in these three runs: TCP 401-851 ms, UDP 280-690 ms.

## What the numbers say

- Median glass-to-glass and pointer latency on UDP are now within 1-3 ms of
  TCP on this LAN (26-28 ms against 24-27 ms), down from 250-430 ms.
- UDP's 95th percentile is lower than TCP's in most motion scenarios: after a
  Wi-Fi spike TCP plays the backlog in order, UDP shows the newest frame.
- For the same reason UDP presents from as many to 12 % fewer distinct frames
  than TCP on this spiky link (mean 41.9 against 43.9 fps over the eight
  starts). On loopback UDP reaches 59-60 fps.
- Picture quality is higher on UDP (texture PSNR 42 dB against 34.5 dB) at a
  higher bitrate (drag 4.3 Mbps against 0.4 Mbps, video 10-13 Mbps against
  8-9 Mbps).

## Not measured

- Any route other than `lan`. The playout trial applies to every route; its
  effect on `tailscale`, `p2p` and `relay` paths, where a jitter buffer may be
  worth its delay, is not measured.
- A slow or lossy link with a LAN address (weak Wi-Fi, powerline, a
  site-to-site VPN). The loss guard that lowers the encoder there was never
  exercised on a real link: packet loss in every run here stayed far below
  its threshold. Its thresholds are reasoned, not tuned.
- A call in the built-in browser with the trial on.
- A wired LAN between two computers.
- A Windows or Linux sharing computer, and encoders other than VideoToolbox.
  The start overshoot was only observed with VideoToolbox.
- The packaged desktop App, on either side. The sharing side was the
  production capture page and sender in a bench Electron that sets the switch
  the way `main.mjs` does (appended at the top of an ES-module main, before
  `ready`); the viewer was the production `RemoteScreenViewer` in Chrome.
- Sound. Lip sync with zero video delay was not checked.
- Phones as viewers.

## Also seen, not changed here

The keepalive frame the capture page repeats every 750 ms on a still screen is
not encoded on the UDP path. The sender stamps frames with a page-relative
timestamp; captured frames keep their capture time (system uptime) inside
Chromium and the canvas-made keepalive frame does not, so libwebrtc sees it as
older than the last captured frame (`Incoming frame timestamp is not
monotonically increasing` in the Electron log, once per keepalive). A fully
still screen therefore sends nothing over UDP until something changes.

## Reproduce

```
node --import tsx client/electron/tests/screen-lan-bench.mjs \
  --lab <scratch dir ending in .noindex> --electron <Electron binary> \
  --bind <this computer's LAN IPv4> --quality balanced --local-viewer none \
  --plan burst --rounds 2 --target-app-trials --label <name>
```

The command prints the URL to open in Chrome or Edge on the second computer.
Without `--target-app-trials` the target runs without the field trials;
`--local-viewer headless` runs a loopback viewer on the same computer. Results
are written to `summary.md` and `summary.json` in the run directory.
