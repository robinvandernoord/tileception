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
  compose file serves tileception.space (`website/Dockerfile`); the OVH
  deploy is gone on this branch, so DNS for `tileception.space` and `www`
  must point at the VPS when it is merged.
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
  **Kept as it is** (owner, after weighing a redesign): machines pair by
  the shared passphrase, browsers by a code. They are different situations:
  machines are your own devices that find each other on the network, while
  a browser is a web page that should never hold the passphrase.
- **The machine places the browser.** A browser says it is arranged as soon
  as it connects; the machine's user drags its card to an edge, and a
  `Placed` message (sent only to browsers, so the protocol number stays)
  tells the page which edge it sits on. In the same session a reconnecting
  browser returns to that edge without asking.

## Proof of concept status

Done and measured (README.md): the derived certificate, WebTransport from
the public page to a LAN machine, H.264 from Tileception's encoder decoded
with WebCodecs at 1080p60, round trips and throughput, on Linux Chrome and
an Android 17 phone. Its server and page used a small format of their own,
not handoff messages, and were removed once the real client existed (see
README.md).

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
     never use it, since handoff runs only with one.
   Tried in a headless Tileception with headless Chromium (pairing, linking,
   windows, H.264, typing, close, reload and resume, forget) and by the
   owner on a laptop and an Android phone (pairing, windows, typing, the
   clipboard both ways once paste keys let the browser paste first).
   After the phone test, touch became gestures (direct touch, now the
   default: tap clicks, drag scrolls, hold and drag selects, two fingers
   right-click; trackpad: a finger moves the pointer, tap and hold drags),
   a keyboard button sits across from the gear on touch screens, and the
   windows slide up so the place being typed into stays above the
   on-screen keyboard. These were tried in headless Chromium with phone
   emulation (the keyboard's size simulated), not yet on the phone.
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

## Mirror mode (investigated, December 2026)

The request: besides today's "extend" mode (the device sits beside the
machine and receives shared windows), a "mirror" mode that shows the
machine's whole screen on the device and controls it from there, for
example from a phone on the sofa or, over Tailscale, from elsewhere.
Wanted from day 1 if it is doable.

**It is doable, mostly from parts that exist.** What each half needs:

- **The picture.** `mirroring.rs` already draws a screen's whole frame,
  pointer, bar and lock screen included, into a texture every frame, for a
  projector mirroring a screen. `handoff/stream.rs` already turns a
  texture into pictures for another machine: it reads back what changed,
  sends it as LZ4 tiles, finds the part that plays video and sends that as
  H.264, and waits for each picture to arrive before the next (so a slow
  network lowers the rate). A mirrored screen is one more source for that
  stream, shown in the browser like a window that fills the page.
  Pictures are limited to 16384 pixels a side, far above a screen.
- **Input.** Input from another machine is already used as local input
  (`handoff/forward.rs`: `remote_motion`, `remote_button`, `remote_key`,
  `remote_scroll`), with the browser's keys as evdev codes and its own
  keymap. What is missing is placing the pointer at a point of the screen
  (today it enters at an edge and then moves relatively): one new message,
  sent only to and from browsers like `Placed`.
- **The page.** The windows' view already draws pictures, H.264 and the
  pointer; mirror adds zooming and panning (a 2560x1440 screen on a phone is
  unreadable without pinch-to-zoom), and touch that drives the machine's
  pointer at the finger, as the direct touch mode now does for windows.

**What is new, or harder than extend mode:**

- **Bandwidth.** In extend mode only a window's damage travels; a mirrored
  screen changes in bigger areas (scrolling a page, switching
  workspaces). Tiles alone are too slow for that over Wi-Fi, so a mirrored
  screen should go as H.264 whenever much of it changes, not only for
  areas that play video. The encoder handled 1080p60 in the proof of
  concept; a larger screen may need a lower rate or a scaled-down picture.
- **Which screen.** A machine with several screens mirrors one at a time,
  chosen in the page (the one the pointer is on to start with).
- **Consent and visibility.** Mirror shows everything and controls
  everything, including what was never shared. The machine has to show
  that it is being watched for as long as it is (a mark in the bar, like
  screen sharing), and the user must be able to end it from the machine.
- **Remote use.** From elsewhere (Tailscale), nobody may be at the machine
  to approve anything, and the screen may be locked: mirror shows the lock
  screen and unlocking works by typing. Browsers already treat Tailscale
  addresses as private, as LAN addresses.

**Rough size:** the machine side (screen as a stream source, H.264 for
large changes, absolute pointer, the watched mark and ending it) is about
as much as the browser listener was; the page side (a mirror view with zoom
and pan, picking a screen) is smaller than the windows' view was.

**Decided by the owner:**

1. Any paired browser may mirror; nothing has to be approved on the
   machine each time, so it also works from elsewhere.
2. Which mode a browser starts in (extend or mirror) is picked on the
   machine in the pairing prompt, the notification that shows the code,
   and can be changed later in the settings.
3. Machines mirror each other too, not only browsers. On a machine, the
   other machine's screen opens as a window (tile it, resize it, make it
   full screen); while it has focus, the pointer and keys go to the other
   machine, as in a remote desktop viewer.

4. A mirrored screen shows it the whole time: a mark in the bar naming who
   watches ("Pixel 9 is watching"; clicking it opens a menu with Stop) and
   a thin coloured border around the mirrored screen.

Mirror mode is wanted from day 1, so it is part of this branch's work.

**Status: built (December 2026).**
How it turned out, where it differs from the investigation above:

- The screen is one more shared window with a reserved id (`MIRROR`,
  2^53 - 1), so the stream, tiles, video, absolute pointer (`WindowPointer`,
  in picture pixels) and input need no new message. The only new message is
  `Mirror { wanted }` between machines, sent only to machines with
  `Features::MIRROR`; browsers switch through the pairing mode the machine
  keeps for them. The protocol number stays 10.
- The picture is the screen drawn into a `zoom::Frame` and scaled to the
  size the viewer asks for (its area in device pixels, times its zoom),
  never larger than the screen. A phone gets a small picture until it zooms
  in. Large changes go through the existing video detection; H.264 for
  every large change was not added.
- The screen mirrored is the one in use when the mirror starts; picking a
  screen in the page is not built.
- Pairing prompt: the notification says "It will extend this screen" or "It
  will show this screen", with **Mirror instead** / **Extend instead**. The
  mode is stored per browser (`extend|mirror` in the browsers file; old
  lines load as extend). Settings, Sharing has a button per peer; the page
  has an Extend/Mirror switch; `handoff mode <name> mirror|extend`.
- Machines: `handoff mirror|unmirror <name>` or **Show its screen** in
  Settings opens the other screen as a letterboxed window; closing it stops.
  Mirroring does not depend on the edge card.
- Watched: the bar mark ("X is watching", "2 are watching") opens a
  notification with Stop and Keep; a 2px red line runs inside the screen.
  `handoff unwatch [name]` stops from a terminal. A browser stopped this way
  is dismissed until `handoff retry`, and the page says the machine stopped
  showing its screen.
- Page: the screen fills the page, letterboxed; pinch or Ctrl+wheel zooms
  (up to 6x) with two-finger pan, and the page asks for a sharper picture
  after a zoom.

Tried in two headless instances linked over localhost and a headless
Chromium page (with phone emulation): mirroring both ways between machines,
clicks and typing through the mirror, pairing as mirror from the prompt,
pinch zoom with a sharper picture, the keyboard button, switching between
extend and mirror from the page, from Settings and by command, reload and
reconnect, Stop from the bar mark, `unwatch` and `retry`, and the lock
screen (shown, input ignored until unlocked). Not tried on a real phone or
over Wi-Fi.

## Ideas, not investigated yet

- **Mark what screen sharing shares** (owner, not part of this work):
  sharing a screen or a window through the portal (ext-image-copy-capture,
  Ubuntu 26.04 and later) shows nothing today. The mirror mark and border
  could show it too: a mark naming the program that captures, and the
  border around the shared window or screen.

- **Remote use over Tailscale.** When both the machine and the client device
  are on the same tailnet, the client could connect to the machine's
  Tailscale address from anywhere, not only on the same network. It needs
  mirror mode (above). Already known from the Firefox tests: browsers treat
  Tailscale addresses (100.64.0.0/10) as private, like LAN addresses.

A roadmap issue for this work has not been filed yet.
