# Handoff on tablets and in browsers: findings

What was researched and measured for the request to add an Android tablet
and a web browser as handoff clients. Decisions and the plan built on these
are in [PLAN.md](PLAN.md); measurements of this proof of concept are in
[README.md](README.md). Statements marked "verified" were checked in code or
by a test; the rest come from documentation and research, with sources.

## The handoff protocol (verified in code)

Read in `crates/tileception-handoff` and `crates/tileception/src/handoff` on
`feature/handoff-video` (issue #145).

- **Discovery:** mDNS service `_tileception._tcp.local.` with a TXT `id`, or
  fixed `peers` addresses; default port 24850. A browser can do neither
  mDNS nor raw TCP.
- **Session:** symmetric SPAKE2 over Ed25519 (`spake2` 0.4) proves the
  passphrase; its key is the PSK of `Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s`
  (`snow` 0.10). Frames are a 2-byte length plus one Noise message of at most
  65535 bytes. Messages are `postcard` (serde). The hello carries `PROTOCOL`
  (10 on that branch) and, since #145, a `Features` bit set.
- **Portability:** `wire.rs`, `secure.rs`, `picture.rs` and `held.rs` have no
  I/O and should build for wasm32 and Android; `service.rs` (std::net,
  threads) and `mdns-sd` cannot build for wasm. A feature gate is needed to
  build the protocol core without them. Reimplementing in JS or Kotlin is
  risky mainly for SPAKE2, which must match the Rust crate byte for byte;
  reusing the Rust code through wasm is the safer route.
- **Input:** pointer motion is relative only (`Motion`), keys are evdev codes,
  layouts are xkb names sent as `Keymap`; the receiver decides the layout. A
  client that only sends input needs no protocol change.
- **Windows:** a shared window keeps running on its owner, which sends the
  changed parts as 128x64 LZ4 RGBA tiles (one picture in flight per window,
  acknowledged), and since #145 an H.264 stream for the part that plays
  video. The viewer sends pointer, key and resize input back. So a browser
  can show and control Tileception windows without owning any.
- **No standard remote desktop path:** `remote_desktop.rs` is a keyboard-only
  RemoteDesktop portal (for KeePassXC auto-type); there is no VNC or RDP
  server and no virtual pointer, so existing remote desktop apps cannot
  drive Tileception.

Bandwidth measured in #145 at 1920x1080, 30 fps (`docs/handoff-video-poc.md`):

| Content | LZ4 tiles | H.264 |
| --- | ---: | ---: |
| Still UI | 5 Mbit/s | 0.7 to 3.8 Mbit/s |
| Scrolling text | 134 Mbit/s | 1 to 4 Mbit/s |
| Full motion | 825 Mbit/s | 9 Mbit/s |

Tiles alone are fine for still windows and too much for video or scrolling
over Wi-Fi, so both new clients depend on the #145 H.264 path.

## Android (research)

- A Play Store app cannot inject input into other apps. The real "pointer
  crosses onto the tablet's own apps" experience needs Shizuku (ADB, re-armed
  after every reboot) with a virtual HID device as scrcpy does, or root. An
  AccessibilityService can only fake taps and is risky under Play policy.
  Pointer crossing outside the client is out of scope.
- Inside its own window an app or page can do everything that matters here:
  send touch, stylus and keyboard input, show the shared windows, receive the
  desktop's pointer, and handle files.
- Clipboard: since Android 10 only the app in front (or the default IME) can
  read the clipboard; writing works in the background.
- Background running needs a foreground service of type `connectedDevice`.
  Apps targeting Android 17 need the local network permission
  (`ACCESS_LOCAL_NETWORK`).
- Chrome on Android supports WebTransport with certificate hashes and
  WebCodecs, so a web client covers the tablet; see the Vivaldi results in
  the README.

## Browsers (research)

- No raw TCP and no mDNS. Direct Sockets exist only for Isolated Web Apps.
- WebCodecs, the async Clipboard API and Wake Lock need a secure context.
  Plain `http://` on the LAN is not one, so it cannot decode the H.264.
- The browser can never control its own device's OS: a pointer crossing onto
  a browser only moves a cursor inside the page.
- Clipboard: a paste inside the page delivers its contents without a prompt
  in every browser; reading on demand needs permission (Chromium) or shows a
  paste prompt each time (Firefox, Safari).
- Hidden tabs are throttled or suspended; iPadOS drops the connection.
- Firefox on Android has no WebCodecs (verified on the phone). Safari is left
  out on purpose.

## Getting a secure context without hosting or setup

Requirements set by the product owner: WebCodecs must work; no relay or
tunnel that user traffic passes through; users never touch DNS, router or
certificate settings and install nothing; no QR codes.

Rejected, and why:

| Option | Why not |
| --- | --- |
| Plain `http://` page served by the machine | not a secure context, so no WebCodecs |
| Self-signed certificate with the warning clicked through | "kinda doable but cursed"; unclear whether WebCodecs stays available |
| Local CA installed on each device | users must not touch certificate stores |
| Public name pointing at the LAN address, ACME DNS-01 | DNS setup, router rebind protection (Fritz!Box blocks it by default) |
| Tailscale certificates | needs Tailscale on the client |
| Chrome flags, Direct Sockets, `localhost` | per-user setup, Isolated Web Apps only, same machine only |

Chosen, on advice from Fable 5.2 and Astra 6.3 (asked independently):

- **The client is static files on a public HTTPS origin**
  (`web.tileception.space`), so the page is a secure context. Only the files
  come from there; no connection passes through it.
- **The page connects straight to the machine over WebTransport** (HTTP/3 over
  QUIC, UDP) with `serverCertificateHashes`, which accepts a self-signed
  certificate whose SHA-256 the page knows (ECDSA P-256, valid at most 14
  days).
- **The certificate is derived on both sides** (Fable's idea), so no QR code or
  fingerprint is exchanged: key from a public seed, dates and serial from the
  week, deterministic ECDSA (RFC 6979). See
  `crates/tileception-handoff/src/cert.rs`. It authenticates
  nothing on purpose; the SPAKE2 and Noise handshake inside does.
- Fallback for browsers without certificate hashes: signalling-free WebRTC
  ("WebRTC Direct", as libp2p does). Not needed so far.
- Chromium's `ws://` exemption for private addresses works only in Chromium.

Verified on the way: Chromium refuses a pinned certificate without
extensions, so the certificate carries a subjectAltName.

Browser support for the chosen route: Chrome and Edge 100+ (local network
prompt since 147), Firefox desktop 130+ in principle (but see below),
Safari 26.4+ (untested, out of scope), not Firefox on Android.

## The Android decoder (verified)

On the test phone (model A069P, Android 17, Vivaldi on Chromium 156), the
hardware H.264 decoder takes 29 ms a frame against 12 ms in software, and a
frame reaches the screen 17 ms sooner in software, both at 60 fps. The stream
is not the cause: OpenH264 already declares no reordering
(`max_num_reorder_frames` 0, `max_dec_frame_buffering` 1; checked with
`handoff-web-poc frames` and ffmpeg's `trace_headers`). The real client
should try both decoders and keep the quicker, weighed against battery use.
Chromium on Android reports every device as "Android 10; K"; read the real
version through `navigator.userAgentData`.

The phone's Wi-Fi round trip is about 23 ms against 1 ms on the desktop, most
likely Wi-Fi power saving, which only a native app can switch off
(`WIFI_MODE_FULL_LOW_LATENCY`).

## Firefox (verified, Firefox 162 on Linux)

Firefox desktop rejects the connection from `web.tileception.space` to a
private address within milliseconds, without a prompt, even when the site's
local network permission is granted. The tools that showed it (a test page
and a headless Firefox runner against the proof of concept's server) were
removed with that server; they are in the git history under
`poc/handoff-web/firefox-test/`.

| Page counted as | Settings | 127.0.0.1 | 192.168.x.x |
| --- | --- | --- | --- |
| local | defaults | connects | connects |
| public | defaults | waits for a prompt | rejected |
| public | `network.lna.enabled` false | connects | connects |
| public | `network.lna.blocking` false | waits | rejected |
| public | local network permissions granted | connects | rejected |
| public | permissions granted, `network.lna.defer_https_check` false | connects | connects |
| public | permissions granted, a `fetch()` to the address first | | fetch answered, WebTransport rejected |
| public | no permissions, a `fetch()` to the address first | | the fetch waits for a prompt |
| the real page | defaults | | rejected |

Other targets from a public page: a docker bridge (172.18.0.1), Tailscale
(100.64/10), an IPv6 ULA and a `.local` name are all private and rejected;
the machine's global IPv6 address counts as public and connects, both the
stable address (`mngtmpaddr`) and the temporary privacy one (on the real
page: 9 ms to connect, 57.8 of 60 fps, 0 errors). A client should offer the
stable one; the temporary address changes every day or so.

So Firefox does prompt for a `fetch()` to a LAN address, and a grant lets
the fetch through, but WebTransport ignores both. A fetch first does not
help.

Cause, from Firefox's HTTP log and source: for a private target the local
network check is deferred until after the QUIC handshake
(`network.lna.defer_https_check`, Bug 2017712).
`HttpConnectionUDP::OnConnected` then denies it and closes the HTTP/3
session, which closes the WebTransport session before the error reaches the
channel. `nsHttpChannel::ProcessLNAActions`, the only place that reads the
stored permission or shows a prompt, never runs. The closest bug is
Mozilla's 2093779 (an LNA denial on an HTTP/2 or HTTP/3 session never
reaches the channel); its fix landed and was backed out on 2026-12-11.

So today Firefox desktop users can connect only through the machine's global
IPv6 address (both devices need IPv6, the firewall must allow UDP 4433 over
IPv6, and if the router does not filter incoming IPv6 the port is reachable
from the internet), or by setting `network.lna.defer_https_check` to false.

## Hosting (decided with the owner)

- OVH's web hosting has no room for another domain ("Attached Domains
  limit"), so `web.tileception.space` runs on the owner's VPS behind
  caddy-docker-proxy, installed with `ew remote.install-omgeving`
  (`docker-compose.yml`). The VPS serves a git checkout; it pulls, nothing is
  uploaded. The main site moved there later too (the root
  `docker-compose.yml`).
- Browsers cannot verify a signature on the page they load, so whoever
  controls `web.tileception.space` could serve JavaScript that reads the
  passphrase and the screen. Ideas that only partly help: subresource
  integrity (the HTML itself is unverified), a service worker that accepts
  only signed updates (the browser replaces the worker itself within a day),
  signed web bundles (Isolated Web Apps, Chrome on ChromeOS and managed
  devices only), the desktop checking the hosted files against hashes in its
  signed release (a server can target one victim). What limits the damage:
  a boring static host with its own user and key, deploying only commits
  signed with the release key (`git verify-commit` before checkout), and
  pairing web clients with a one-time code approved on the desktop, so the
  page never holds the passphrase that links the machines.
