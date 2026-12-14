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
  (the root `docker-compose.yml`, which builds the wasm in Docker, installed
  with `ew remote.install-omgeving`); the
  VPS pulls, nothing is uploaded. Manual pull for now; an edwh-based setup
  was being built for this and should be used once it is ready. The same
  compose file serves tileception.space (`website/Dockerfile`), so the main
  site can move from OVH to the VPS.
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
- **Page layout** (owner, after comparing the designs): the home screen of
  `design/9-sheet.html` and the settings panel of `design/10-tile.html`, a
  split tile beside the windows on wide screens and a bottom sheet on narrow
  and touch screens.
- **Same port number, both protocols:** browsers connect over UDP on the
  handoff port (24850), machines over TCP. `[handoff] web = true` (Settings,
  Sharing, **Allow browsers**) is the default; it listens only while handoff
  runs.
- **Pairing by a code on the desktop.** The machine shows a six-digit code in
  a notification; the browser's user types it in the page. The browser then
  has an id and key of its own, kept per port in
  `~/.local/state/tileception/handoff-browsers-<port>` and removed with
  `tileception msg handoff forget`. One pairing at a time, two minutes each.
  **To rethink** (owner, after trying it): browsers pair with a code while
  machines share a passphrase, which feels inconsistent. The code stays
  for now; how machines pair (the normal handoff flow) is to be redesigned
  so both work the same way.
- **The machine places the browser.** A browser says it is arranged as soon
  as it connects; the machine's user drags its card to an edge, and a
  `Placed` message (sent only to browsers, so the protocol number stays)
  tells the page which edge it sits on. In the same session a reconnecting
  browser returns to that edge without asking.

## Proof of concept status

Done and measured (README.md): the derived certificate, WebTransport from
the public page to a LAN machine, H.264 from Tileception's encoder decoded
with WebCodecs at 1080p60, round trips and throughput, on Linux Chrome and
an Android 17 phone. The server and page in this folder use a small format
of their own, not handoff messages.

## Next steps for the real client

Steps 1 to 3 and 5 are done, step 4 mostly; the real client is in
`crates/tileception-handoff-web` (see its README), the listener in
`crates/tileception-handoff` (`bridge.rs`, `cert.rs`, `web.rs`).

1. ~~**Protocol core for wasm.**~~ Done: `tileception-handoff` without default
   features has no I/O (the handshake in `secure.rs` is sans-io) and builds
   for wasm; `service` and `web` add the machine side.
2. ~~**WebTransport listener in Tileception.**~~ Done: `bridge.rs` listens on
   UDP beside the TCP listener and swaps in each week's certificate; one
   bidirectional stream is bridged to a Unix socket that the service handles
   like a TCP connection. The port is in Settings, the firewall note in
   `docs/troubleshooting.md`.
3. ~~**Pairing for browser peers.**~~ Done, see the decision above.
4. **Client application.** Done: the page from designs 9 and 10, shared
   windows from tiles and H.264, pointer and touch (trackpad or direct),
   keys as evdev codes, wheel, typing through an on-screen keyboard, the
   clipboard both ways (paste in the page, **Paste to machine**), reconnect
   after a suspended tab with the windows resumed. Left:
   - files (drag and drop either way);
   - keyboard layouts other than US for typed text (`keys.js` `typed`);
   - following the machine's light or dark theme;
   - the switches the page shows but only stores: lower quality on slow
     networks, sending keyboard shortcuts to the machine, the clipboard
     directions;
   - a window dragged over from an X client follows the pointer on arrival
     as on machines (not checked yet);
   - browsers need the handoff passphrase set on the machine although they
     never use it, since handoff runs only with one;
   - pairing: one flow for machines and browsers (see the decision above).
   Tried in a headless Tileception with headless Chromium (pairing, linking,
   windows, H.264, typing, close, reload and resume, forget). Not tried yet:
   real tablets and phones, the on-screen keyboard, the clipboard, trackpad
   mode.
5. ~~**Decoder choice.**~~ Done: the page probes hardware and software
   decoding, times both on the first frames and keeps the quicker (the
   choice is kept per browser; Settings can force one).
6. **Firefox:** offer the global IPv6 address where the machine has one;
   watch Mozilla's Bug 2093779. The page already says so when Firefox fails
   on a private address.
7. **Release integration:** the hashes are computed in wasm now
   (`certificateHashes`), so nothing is generated. The VPS builds the page
   itself: the root `docker-compose.yml` builds
   `crates/tileception-handoff-web/Dockerfile` from the checkout on each
   `git pull; edwh setup up`, so no built files are in git and no CI job
   publishes them (decided with the owner; see the crate's README). Left:
   have the VPS follow release tags, deploying only signed commits
   (`git verify-commit`).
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
