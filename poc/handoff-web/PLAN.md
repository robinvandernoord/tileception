# Handoff on tablets and in browsers: plan

The request: the main user besides the owner wants handoff clients for an
Android tablet and the web. This file records what was decided and what
comes next. The reasons are in [FINDINGS.md](FINDINGS.md), the measurements
in [README.md](README.md), the design work in [design/](design/README.md).

## Decisions

- **Web client first.** Chromium on Android supports everything it needs, so
  the tablet uses the web client in a Chromium browser (Chrome, Vivaldi,
  Edge). A native Android app may follow later, as a thin shell around the
  same web UI, only if the web client falls short in daily use.
- **No root and no Shizuku.** The desktop's pointer crosses onto the tablet
  only inside the client, never into the tablet's other apps.
- **Base on #145** (`feature/handoff-video`): the H.264 path for video areas
  is what makes the client usable over Wi-Fi. This branch,
  `feature/handoff-web`, starts from it.
- **WebCodecs is required.** Every option that loses it was dropped.
- **No relay, no tunnel, no setup on the client.** The client is static files
  on `web.tileception.space`; the browser connects straight to the machine
  over WebTransport with a certificate both sides derive from the week. No
  QR code, no certificate install, no DNS or router changes.
- **Hosting:** the owner's VPS serves a git checkout behind caddy-docker-proxy
  (`docker-compose.yml`, installed with `ew remote.install-omgeving`); the
  VPS pulls, nothing is uploaded. Manual pull for now; an edwh-based setup
  was being built for this and should be used once it is ready. The main
  site stays on OVH for now.
- **Versions:** the site serves the client of the latest release, and the VPS
  follows release tags, so the client changes when a release is published.
  A mismatch shows the existing "different version" notice. No versioned
  paths.
- **Clipboard from the client to Tileception** comes from a paste inside the
  page (and an explicit action where needed), since browsers do not let a
  page read the clipboard in the background.
- **Firefox desktop:** blocked by a Firefox bug for private addresses (see
  FINDINGS.md). Offer the machine's global IPv6 address as a fallback where
  it has one; otherwise tell Firefox users to use a Chromium browser until
  Mozilla fixes it. Firefox on Android has no WebCodecs. Safari is out of
  scope.

## Proof of concept status

Done and measured (README.md): the derived certificate, WebTransport from
the public page to a LAN machine, H.264 from Tileception's encoder decoded
with WebCodecs at 1080p60, round trips and throughput, on Linux Chrome and
an Android 17 phone. The server and page in this folder use a small format
of their own, not handoff messages.

## Next steps for the real client

1. **Protocol core for wasm.** A feature in `tileception-handoff` that builds
   `wire`, `secure`, `picture` (and the video receiver) without `service.rs`
   and `mdns-sd`, so the client runs the same SPAKE2, Noise and message code.
2. **WebTransport listener in Tileception**, next to the TCP listener: QUIC on
   a UDP port, the derived certificate rotated weekly (the POC server does
   not rotate), one bidirectional stream carrying the existing frames. Expose
   the port in Settings and the firewall notes.
3. **Pairing for browser peers.** Instead of typing the machine's passphrase
   into a web page, pair with a one-time code that the user approves on the
   desktop; the client gets its own key, which the desktop can revoke.
4. **Client application:** the chosen design (design/README.md), shared
   windows from tiles and H.264, input (touch as trackpad or direct touch,
   keyboard as evdev codes from `KeyboardEvent.code`), clipboard, files,
   reconnect after the tab was suspended.
5. **Decoder choice:** try hardware and software decoding on connect and keep
   the quicker (on the test phone software was 17 ms faster).
6. **Firefox:** offer the global IPv6 address where the machine has one;
   watch Mozilla's Bug 2093779.
7. **Release integration:** generate `hashes.js` (or compute the hashes in
   wasm), build the client in the release workflow, and have the VPS follow
   release tags, deploying only signed commits (`git verify-commit`).
8. **Later, if needed:** a native Android shell (background connection,
   mDNS, clipboard on focus, notifications, low-latency Wi-Fi lock).

## Ideas, not investigated yet

- **Remote use over Tailscale.** When both the machine and the client device
  are on the same tailnet, the client could connect to the machine's
  Tailscale address from anywhere, not only on the same network. That needs
  a "mirror" mode (show the machine's whole screen and control it) next to
  today's "extend" mode (the device sits beside the machine and receives
  shared windows). Already known from the Firefox tests: browsers treat
  Tailscale addresses (100.64.0.0/10) as private, like LAN addresses.

A roadmap issue for this work has not been filed yet.
