# Architecture and design decisions

Tileception is a Wayland compositor written in Rust on Smithay. It reimplements the
window model of TrellisWM 0.9.3 for macOS: windows never overlap, they live in a
nested tree of tiles, and you zoom between levels of that tree. This is a clean-room
reimplementation: it copies behaviour, not code or assets (icons, copy text).

## Decisions

| Topic                 | Decision                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Name                  | Tileception (binary `tileception`); chosen for findability.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| Display server        | Wayland compositor. X11 apps run through Xwayland. No native X11 WM.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Foundation            | Written from scratch on Smithay. niri and anvil are reading material only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Design                | **Tide**: flat graphite surfaces, small radii (6px tiles, 10px popups), a teal to blue accent with a soft glow on focus, no blur by default (`[theme] frost = true` blurs behind Tileception's own panels and behind windows that ask for it). Reference in `docs/design.html`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Shell components      | Tide defaults for the launcher, top bar, notifications, power menu and lock screen. Each stays optional and swappable through `[shell]` for external tools such as fuzzel, waybar, swaync, wlogout and swaylock.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Configuration         | One TOML file, `~/.config/tileception/config.toml`, reloaded on save; bindings are key combinations mapped to commands.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Licensing             | Dropped. No trial or license code; updates use APT rather than an in-app updater.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Distribution          | Native `.deb` packages through `apt.tileception.space`, with CI publishing to a separate APT host backed by object storage and a CDN. The website, `/install` script and browser client are served from a checkout on a VPS (`docker-compose.yml`). The smart home plugin is a separate package, `tileception-home`, built and published alongside `tileception`, which only suggests it (decided 2026-12). It ships a system manifest and a program that uses only the plugin protocol, so `tileception` does not depend on it.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| File manager          | Thunar, recommended by `tileception-desktop`. On Ubuntu 26.04, Nautilus pulls in GNOME Shell and GDM, and GDM competes with greetd. The ISO removes Ubuntu's Nautilus along with GNOME Shell. Folders open in Thunar first, and in Nautilus where only Nautilus is installed.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| App appearance        | Tileception signals light or dark mode through its portal backend (`color-scheme`). GTK3 ignores that, so the session also switches the GSettings `gtk-theme` key to its installed `-dark` variant and restores the previous value (`gtk_theme.rs`). `GTK_USE_PORTAL=1` is not used because it also moves GTK3 file dialogs to the portal and GTK3 waits on the portal at startup.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| Launcher rows         | Plugin results, built-in answers and commands use `plugins::Row`. Rows support keycaps, swatches, character tiles and larger titles. Plugins can opt into ranking by use with a row `id`. They can also opt into answering queries without a prefix. The launcher shows its own results immediately. It inserts plugin answers for the current query if they arrive within 100 ms of the keystroke (`ANSWER_BUDGET`, decided 2026-12-17). Timers answers through the same plugin interface.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| Plugin formats        | Built-in on-screen displays, panel blocks and cards use the same formats and rendering code as plugins. On-screen displays include levels and messages. Extend the shared format when a built-in feature needs something new so plugins can use it too. Panel block commands (`tileception msg plugin <id> panel`) work for any plugin.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| Lock screen           | Plugins can display readings on the lock screen (decided 2026-12-17). Plugin buttons and actions would let anyone at the machine run plugin code with the session user's permissions without unlocking. The media strip's play and pause buttons are the only controls. They send commands only to the media player.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Memory                | Systemd drop-ins set `MemoryLow=256M` on `user.slice`, `user-.slice`, and `session-.scope` (shared across login sessions) to keep the compositor out of swap. Launched apps run in `app-tileception-*.scope` under `app.slice` (`systemd-run --user --scope`) so they don't consume that budget; the compositor, Xwayland, plugins, helpers, and power/lock commands stay in logind's session scope for polkit, session tracking, and backlight access.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Handoff video         | Handoff sends windows as exact tiles. It sends moving video as H.264 and returns to exact tiles when the picture is still. Tileception loads the distribution's OpenH264 (`libopenh264`) at run time to encode and decode video. It never links or bundles the library, and the package only recommends it. Browser clients decode with WebCodecs. Handoff stays on tiles if a Tileception computer lacks OpenH264. x264 and GPL builds of libavcodec stay out.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Computer use          | One MCP server, `tileception computer-mcp`, for any agent: the Wizard, Claude Code, Codex or others. Its `act` takes a list of actions and answers with one screenshot, so an agent does several things per turn. After each action the compositor waits until no window draws more than 32x32 pixels for 150 ms (a blinking caret does not count), at most 3 s, instead of a fixed sleep; a window opening or closing stops the list. Pictures fit 1280x800 by default and coordinates are the picture's pixels. Actions go to a second `wl_seat` of the agent's own, so it works in windows alongside the person without moving their pointer, focus or layout. Tileception's own panels, bar and key bindings, plus single-seat programs (X11, Chromium), use the person's seat instead, putting the person's pointer back after a click; logging out, restarting and switching consoles are refused. A notification asks the person before an agent first looks or acts in a session, and only the person's click on it allows it: nothing an agent asks for runs before. |
| Plugin parity         | Built-in features use the plugin formats and views: a bar chip, its popover, a panel block or a card is described in the same format whoever offers it, and drawn by the same code. When a built-in feature needs something the format cannot say, the format gets it, so plugins can do it too. Bar chips share one view (`bar.rs` `draw_chip`), and every chip's popover, the Updates, Network and calendar cards included, is a block drawn and handled by `panel/popover.rs`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| Plugin settings pages | Settings renders each `tileception://settings` panel block in `settings/plugin_page.rs` with shared field and button code. It lays out groups as cards in one column, with text, secret and choice fields, switches, buttons and notes. Settings tracks field, choice and switch edits in the same draft as built-in settings. Clicking Apply sends each changed page to the plugin's `settings_apply` tool. Discarding drops the edits. Pages use these shared controls, with their own buttons reserved for separate actions. The plugin validates inputs and can return field `errors` and a `status` line. Field errors preserve the draft. The format has no validation rules. Only the status line updates live (decided 2026-12).                                                                                                                                                                                                                                                                                                                                      |
| Game recognition | `game.rs` uses **strong** and **weak** signals. A strong signal identifies a game. Game mode starts when that window is fullscreen or locks the pointer. Strong signals include a window rule, the Wayland game content type, Wine, and a `Game` desktop entry for the program or an ancestor. Examples include Steam, Lutris and its `lutris-wrapper`, Heroic, Bottles and a Flatpak launcher's app. FMOD, Steamworks, the GameMode client library and registration with Feral GameMode also count. Weak signals occur in ordinary programs. All Unity builds ship the Unity player, including walkthroughs and kiosks. Programs built on FFmpeg's libavdevice, such as mpv and VLC, map SDL and OpenAL, as does Blender. SDL sets `_NET_WM_BYPASS_COMPOSITOR` on every window, and players and browsers set it when fullscreen. With any number of weak signals, game mode requires fullscreen and a **locked** pointer (relative motion, as in mouse-look). The cursor may stay visible. A **confined** pointer is insufficient. FreeRDP's SDL client confines it in fullscreen, and a false positive would send local shortcuts to the remote session. Tileception ignores weak signals for known remote desktop and virtual machine app IDs. Any fullscreen window with a locked pointer and a hidden cursor still qualifies under the mouse-look rule. Tileception listens to `gamemoded` without starting it or claiming its bus name. It stores process start times (field 22 of `/proc/<pid>/stat`) with registrations and ancestry records to rule out reused process IDs. A worker reads `_NET_WM_BYPASS_COMPOSITOR` per X11 window. The compositor uses the latest result, with no hint until the first response. Tileception reads `/proc` (up to 8 MiB of `maps`) once per window and app ID and retries up to twice while the window has yet to be classified as a game. It never scans per frame. |
| X11 key grabs | Tileception accepts keyboard grabs via `zwp_xwayland_keyboard_grab_v1`, which it advertises only to Xwayland. Only a window recognised as a game by a rule, content type or process identification can use a grab to receive Super shortcuts. Game mode can be off. Menus that grab the keyboard leave Super shortcuts available. Tileception records the game's grab without changing the seat's keyboard grab. Like keyboard shortcuts inhibition, it routes all keys to the game only while it has keyboard focus. Pointer and command focus changes still work. Press Super+Caps Lock to restore Tileception shortcuts until the game releases its grab (`x11_keyboard_grab.rs`). |
| Redrawing | No idle polling. A screen redraws when requested (input, a program commit, a Wayland or X11 request, a command or a state change calling `schedule_render`), for a few grace frames after a change, or when drawn content is due to update on its own. `Tileception::next_due` (`redraw.rs`) tracks animations, timeouts, carets and the clock's next minute. A still desktop with nothing due wakes about once a minute for the clock. Any time-based visual change must be scheduled in `next_due` or trigger a frame request when it changes; `TILECEPTION_REDRAW_CHECK=1` on a headless instance and a warning on DRM report changes that do neither. After an unchanged frame, frame callbacks wait for the next refresh so a program committing without damage runs at the refresh rate rather than in a busy loop. A frame that fails to render or queue is retried after one frame, doubling the delay on each consecutive failure up to one second so changes are not left undisplayed on a still screen. Smithay treats the failed frame as drawn. Tileception resets the output's buffer ages so the retry redraws the entire screen, even if the scene stays still.                                                      |

## Workspace

All crates belong to the root Cargo workspace, except `tileception-handoff-web`,
which targets WebAssembly and has a workspace of its own.

```
crates/
  tileception-core/    # pure layout engine, no Smithay; unit-tested
  tileception/         # the compositor binary
  tileception-auth/    # PAM password checks for the lock screen
  tileception-apps/    # desktop file index, icons and desktop actions
  tileception-notify/  # org.freedesktop.Notifications service
  tileception-media/   # volume (PulseAudio protocol), MPRIS, backlight
  tileception-acp/     # ACP Registry, agent installs and the ACP client
  tileception-handoff/ # handoff protocol: discovery, handshake, wire format
  tileception-handoff-web/ # browser handoff client and WebAssembly bindings
  tileception-updates/ # pending APT updates, kernels, release checks, apt history
  tileception-launcher-example/ # example launcher plugin, an MCP server over stdio
resources/             # session launcher, login screen entry, power menu, portal config
packaging/             # Debian packaging
website/               # tileception.space and the /install script
```

`tileception-core` is deterministic with no I/O, driven the same way by the
compositor and the tests: the node tree (splits with weights, tiles with tabs,
the Desktop with floating windows), layout in the unit square, the camera
transform, and the world (camera animation, focus, history, saved views, drop
targets, keyboard moves and resizes).

`tileception` has DRM/KMS, winit (nested) and headless backends; a scene drawn
from live client buffers, scaled while the camera moves and 1:1 once settled;
a configure policy that resizes windows to where the camera is heading; and an
IPC socket per session (`tileception msg <command>`) using the same command
language as the bindings.

IPC connections run on the main loop as non-blocking event sources, without a
thread of their own, because commands need the compositor's state. A slow
client therefore must never be waited for: replies are buffered, a connection
gets 5 seconds to send its command and 5 to read the reply, and at most 64 are
open at once. New connections are accepted a few at a time, so a flood of them
does not hold up the loop either.

A reply ends when the connection closes, including on a read timeout.
`tileception msg` appends a form feed to its command to request a length
header line before the reply, and reports an error if the reply is truncated.
Commands without the form feed receive only the reply.

### Why the compositor stays one crate

In December 2026, we moved about 4,800 lines out of `tileception` to measure
the effect on rebuild times. The new crate held the plugin host, panel block
format, plugin confinement and plugin dashboard items. It had no Smithay
dependency. The compositor kept only the integration code.
([#211](https://github.com/robinvandernoord/tileception/issues/211))

We alternated builds with and without the extra crate on a local builder with
32 threads and Rust 1.100. Each result is the median wall time of three
incremental `cargo plane build -p tileception --timings` runs after changing
one string inside a function.

| Profile       | Edited file   | One crate | Plugins split off | Change |
| ------------- | ------------- | --------- | ----------------- | ------ |
| `dev-install` | plugin host   | 7.4 s     | 7.4 s             | 0%     |
| `dev`         | plugin host   | 6.2 s     | 7.3 s             | +18%   |
| `dev-install` | `settings.rs` | 24.7 s    | 25.1 s            | +2%    |
| `dev`         | `settings.rs` | 23.7 s    | 23.4 s            | -1%    |

The extra public interface is worth maintaining only if changes to the extracted
code rebuild at least 20% faster and changes elsewhere in the compositor, such
as in `settings.rs`, rebuild at least as fast.

The plugin split fell short of the 20% target, so we kept it and the other
compositor code in one crate. The `settings.rs` differences were smaller than
the variation between runs.

Cargo rebuilds the compositor after any dependency changes. After a plugin edit,
rebuilding the compositor still took 5 to 7 seconds, about as long as the
entire rebuild before the split. Building the plugin crate added to that time.

`doctor.rs` embeds documentation. Editing `docs/usage.md` triggers a compositor
rebuild that takes about 6 seconds with `dev-install`, similar to a small code edit.

## Handoff

A window shown on another machine keeps running on its owner, which sends
pictures of it and receives input for it (`crates/tileception/src/handoff`,
with the wire format in `tileception-handoff`).

- Pictures travel as LZ4-compressed tiles of what changed, exact and cheap
  for ordinary windows.
- The sender keeps what the other side shows (`picture::Shown`) and sends only
  pixels that differ. Damage alone is not enough: programs redraw a whole window
  without changing it, for example when the pointer enters a part of it, and on
  Wi-Fi each resend made the pointer stutter.
- The sender reads only the damaged regions of a window back from the GPU,
  grouping nearby ones (`capture::regions_to_read`), and its thread patches them
  into a frame kept for the lifetime of the stream. The whole window is read
  back only for the first picture, after a resize, or after a dropped picture.
  The compositor still waits for the GPU before reading: reading a frame later
  would avoid blocking, but would also delay display by a frame.
- For each update, the receiver copies changed tiles and video regions into the
  render buffer, then uploads and redraws the damaged regions (`Unshown` in
  `windows.rs`). It allocates a buffer on first use or when the dimensions
  differ. The receiver groups damage into up to four rectangles and uploads
  each separately before drawing. Grouping all damage into a single upload
  would make two changes in opposite corners span the whole window. Smithay
  redraws the full buffer if it falls more than four commits behind.
- Up to six pictures, or about 64 KiB, may wait for an answer at once
  (`InFlight` in `stream.rs`). With one at a time, nothing follows a lost packet
  to reveal it, so the picture stands still until a timeout.
- A change too large for the link's measured speed goes as video at once, without
  waiting for a steady frame rate: sent as tiles, such changes keep the rate too
  low to ever count as video, and megabytes pile up until the page is given up.
  When the area stands still it is sent exactly, in pieces with room for newer
  pictures between them. The sender drops pending tiles only where new video
  covers them. If only part of the area keeps moving, the sender streams video
  for that part and sends lossless tiles for the rest.
- When a browser screen changes size, for example after zooming, the browser
  scales the last image to fit until an image at the new size arrives. The tile
  buffer holds only tile pixels. The browser redraws from that buffer only
  where it received tiles, leaving any video visible.
- The bridge to browsers keeps at most 512 KiB on its way (`SEND_WINDOW`). Data
  already handed to QUIC can no longer be replaced by a newer picture.
- Menus and other popups are part of their window's picture, placed from the
  window's corner. An X11 program's windows sit on a stand-in screen where the
  other machine shows them; when a window's place there changes, its open X11
  menus are moved by the same amount, so they stay with their window in the
  picture and under the pointer.
- Tileception usually detects video from repeated changes. It may also encode
  a large change immediately if sending tiles would take too long. For each
  picture, the sender marks the 32-pixel cells with changes. It looks for a
  nearly rectangular patch of at least 256 by 144 pixels. Its cells must change
  in at least three quarters of the pictures in the last second. The sender uses
  the most frequent edges of those changes for the video area. Detection takes
  most of a second, so typing, short scrolls and spinners usually stay on tiles.
  A lossless update becomes due after 300 ms without a change covering at least
  half the video area. The sender drops the encoder after 2 s without such a
  change. Each window has at most one video area. The thresholds and their tests
  are in `tileception-handoff/src/video/detect.rs`.
- The area's edges are made even, which 4:2:0 needs, and not aligned to
  16-pixel macroblocks: the codec pads to those inside, and exact edges keep
  the lossy picture from reaching into the text beside a video. An odd edge
  is rounded inward, never outward: the pixel at it stays with the tiles, so
  no pixel of a border or a button beside the video becomes lossy.
- H.264 carries colour and no alpha, and the receiver's decoder only
  writes colour. So an area is video only while every pixel of it is fully
  opaque (`colour::opaque`); otherwise it stays on tiles, which carry alpha.
  This was chosen over sending alpha as a second stream (more code, a second
  encoder and decoder, and a window with see-through pixels in a moving area
  is rare). When an overlay fades in over a video that was playing, the
  whole area goes out as tiles in that picture and video may start again
  once it is opaque and steady.
- Nothing captured before a pause or lock is sent afterwards, including video:
  the thread checks the stream's round before every video part and every tile
  message. The first picture after a pause is read back in full, so the frame
  kept from before the pause is never sent.
- The encoder's bitrate target stays fixed for a given area at 4 bits per
  second per pixel, between 1 and 16 Mbit/s (8.3 Mbit/s for 1920x1080).
  The encoder uses no B-frames and buffers no frames. Several pictures can
  be in flight at once. When the sender reaches its limit on unacknowledged
  pictures or bytes, it waits for acknowledgments. This can lower the frame
  rate on slow links. The sender starts with a key frame and sends
  another if the receiver reports a lost frame. After a pause or a new
  connection, the window starts over with tiles.
- Machines advertise capabilities in their hello message after the legacy
  fields (`Features` in `tileception-handoff/src/wire.rs`). Video is sent
  only to peers that advertise video support, keeping machines with OpenH264,
  without it, and on older builds compatible on the same protocol version.
- OpenH264 is loaded at run time through a small custom binding
  (`video/codec.rs`), the only FFI code in handoff. Its struct layouts
  changed in 2.6 (`libopenh264.so.8`), so Tileception picks the layout from
  the library's reported version. Versions 2.3 to 2.7 are accepted and others
  are rejected. Struct sizes, offsets and vtable order were verified with a
  C++ compiler against headers for 2.3.0, 2.3.1, 2.4.0, 2.4.1, 2.5.0, 2.6.0
  and 2.7.0 (identical across 2.3.0-2.5.0 and across 2.6.0-2.7.0). Codec
  tests ran against 2.3.1 (Debian 12), 2.4.1 (Ubuntu 24.04) and 2.6.0
  (Debian 13); 2.5 and 2.7 are accepted based on their headers. Key frame
  requests pass -1 explicitly for the layer argument
  (`ForceIntraFrame(bool, int iLayerId = -1)`), since C++ default arguments
  do not apply through function pointers.
- Known limits: frames are decoded and converted on the receiving
  compositor's main thread, which a large area at a high frame rate will
  feel; and the rate is not adapted to the link.

### Browsers as handoff clients

A phone, tablet or another computer can be an extra screen in a browser, from the
static page at `web.tileception.space` (`crates/tileception-handoff-web`).

- The page is only files: the browser connects straight to the machine on
  the local network, never through a relay. A page from a public HTTPS
  origin is a secure context, which WebCodecs needs.
- Browsers can do neither TCP nor mDNS, so the machine also listens for
  WebTransport (HTTP/3 over QUIC) on UDP, on the same port number as its TCP
  listener (`tileception-handoff/src/bridge.rs`). One bidirectional stream
  carries the frames a TCP connection carries; the bridge copies it to a
  Unix socket, so handshake, threads and queues are those of machines.
- The certificate is derived on both sides from a public seed and the week
  (`cert.rs`), ECDSA P-256 with deterministic signatures, valid nine days.
  The page pins it with `serverCertificateHashes`, offering the previous,
  current and next week's hash, so nothing is exchanged beforehand. It
  authenticates nothing on purpose: the handshake inside the stream does.
  The machine swaps in the next certificate as each week starts.
- The page never gets the machines' passphrase, since whoever controls the
  page's host could read it. A browser pairs once: the machine shows a
  six-digit code, the user types it in the page, and the handshake runs with
  the code as its password (one attempt per code, counted with the
  passphrase failures). The machine then gives the browser an id and a key of
  its own (`web.rs`), kept in `~/.local/state/tileception/handoff-browsers-<port>`
  and removable with `tileception msg handoff forget`.
- The page runs the same protocol code as machines: `tileception-handoff`
  without its default features has no I/O and builds for wasm. Pictures are
  put together in wasm; H.264 is decoded by WebCodecs, trying the hardware
  and the software decoder and keeping the quicker.
- A browser has no edges of its own to choose. It reports itself as arranged
  immediately on connect so only the machine's user places it. The machine
  then sends its assigned edge in a browser-only `Placed` message, keeping
  the protocol version unchanged for machine peers. When a browser reconnects
  in the same session (for example, after its tab slept), it returns to its
  edge automatically.
- The page pings every two seconds and the machine answers each ping at once
  (`Features::ANSWERS`), instead of pinging on its own as it does for
  machines. What the page sends can stop arriving while what the machine
  sends still does, as when the browser's packets with data are lost while
  its QUIC acknowledgements still get through. Chromium has no stream
  statistics to show this, and a write resolves once the browser buffers
  it. Without answers, the machine's pictures stood still until its 20 s
  silence limit ended the link. With them, a page whose ping goes unanswered
  for 6 s after the browser took it connects again. The time counts from
  then, not from when the ping was written, because pings wait behind a large
  paste on the same stream. The answer, in turn, follows what the machine
  already sent: while that keeps coming, the page waits until 1 MiB came
  after the ping (the bridge's 512 KiB QUIC send window and the socket
  buffers before it) before it calls the ping unanswered, so a slow
  download from the machine does not end the link. The checks are in
  `public/liveness.js`, which `tests/liveness.test.mjs` runs against a
  simulated link. The page waits for answers only when its wasm says it
  reports them (`hearsAnswers`): the service worker fetches the page's files
  one by one, so an older wasm may run with a newer page, and it takes the
  answers without a word. A page also connects again when a write to its
  stream fails or the browser takes nothing it writes for 5 s, and its
  connection report says what waits to be sent and when the machine last
  answered.

### A browser as a screen

A browser that extends the desktop is an output of the machine
(`crates/tileception/src/handoff/browser_screen.rs`), not a place that windows
are sent to. Windows one by one needed the page to have its own focus, layout,
resizing and zooming, which never matched the desktop's. As an output, all of that
is the compositor's own, and the page only shows a picture and passes input on.

- A browser advertising `Features::SCREEN` gets a virtual output named
  `browser-` plus the start of its ID, centred beside its assigned edge.
  Tileception renders and streams it like a mirrored screen using the
  `MIRROR` window ID. Pages and machines without that feature continue
  sharing individual windows.
- The page sets the output's size and scale with `WindowSize` (its area in
  physical pixels and in logical pixels). When an on-screen keyboard shrinks
  the area, the layout adjusts. Use `[outputs."browser-..."]` to fix the
  scale.
- Fingers arrive as `WindowTouch` and become touches of the machine's seat, so
  gestures and programs see a touchscreen.
- `touch.rs` adds two-finger scrolling to applications in `TOUCH_SCROLL_APPS`
  on both handoff pages and touchscreens. A `touch_scroll` window rule overrides
  the list.
  - Tileception cannot detect touch scrolling support at runtime. GTK takes touch
    focus even if the widget under the finger ignores touch.
  - We tried detecting two-finger pans in every window. Browsers interpreted
    two touches as a right-click, and browsers and terminals needed different
    scroll speeds.
  - The scroll distance varies by terminal. VTE for GTK 3 scrolls a tenth of its
    rows per 10 units, so the distance depends on window height. GTK 4's scrolled
    window moves 2.5 pixels per unit.
  - When scrolling starts, Tileception sends a release for the first finger.
    VTE keeps the button pressed and continues selecting after `wl_touch.cancel`.
    If a third finger starts a gesture first, Tileception cancels the touch
    because a release could click a button such as Close.
- **The pointer must never be lost.** It may enter a browser's output only
  while the page is actively rendering that output. The page acknowledges
  each frame after drawing it, not on arrival, so a frozen or hidden tab or
  a dead link leaves frames unacknowledged. After 1.5 seconds without an
  acknowledgement, the pointer is blocked from entering and the next mouse
  event returns it to the local screen. Connection state alone is not
  trusted, because it can appear healthy while the page shows nothing.
- A touch on the page makes its output the active one without taking the mouse
  along: the next mouse event continues where the mouse was.
- A browser that loses its connection keeps its output for 15 seconds, so a
  short drop moves no windows. After that the output goes as an unplugged monitor
  does, and its windows return when the browser is back.
- The bar uses an accent-coloured chip for browsers extending the desktop.
  These browsers see only their own output. The red chip and the line around the
  screen indicate that someone is watching a local screen. Click either chip and
  choose Stop to end sharing, including during the 15-second reconnect window. To stop an
  extending browser with `handoff unwatch`, specify the browser. With no
  argument, the command stops all viewers of local screens.
- The machine sends something at least every two seconds, so a page that hears
  nothing for six connects again itself. QUIC's own timeout, which browsers do
  not let a page set, can take much longer.

### Mirroring a screen

A browser or a machine can show a whole screen of another machine instead of
taking its windows (`crates/tileception/src/handoff/mirror.rs`).

- The screen travels as one more shared window, with the reserved id `MIRROR`
  (2^53 - 1, the largest id JavaScript holds exactly), through the same
  stream, tiles, video and input messages as other windows. For that window,
  sizes and pointer positions are in pixels of the picture. Only two
  messages are new, both sent only to machines that said `Features::MIRROR`
  in their hello: `Mirror`, with which a machine asks for (or stops
  watching) the other's screen, and `ScreenGesture`. That one carries three
  or more fingers on the viewer's touchscreen, recognised there with the
  thresholds of `touch.rs`, which the watched machine runs as the same
  gesture on its own touchscreen (`TouchSwipe3Left` and the others), or
  on its touchpad (`Swipe4Up`) when the touchscreen has no binding for it.
- The watched machine renders its screen with the pointer into an offscreen
  buffer and scales it to the viewer's requested size (matching the viewer's
  area in physical pixels, preserving aspect ratio and capped at native
  resolution). Zooming in on a browser requests a larger frame.
- Whether a browser extends or mirrors is chosen in the pairing prompt and
  kept with the browser (`handoff-browsers-<port>`). Pairing stays valid
  indefinitely. The local user can approve mirroring by pairing, choosing
  **Allow** in the notification when the browser connects or requests
  mirroring, or choosing Mirror on the machine. Approval lasts while the
  browser is connected and for 15 minutes after it disconnects
  (`ALLOWED_AFTER` in `mirror.rs`). Extending requires no mirroring approval
  and shows only the windows the user drags to the browser. A machine mirrors on
  request and shows the picture letterboxed in an ordinary window.
- Mirroring does not need an edge: watchers receive input and clipboard
  access while connected, even if the edge card is dismissed. The watched
  machine always indicates active mirroring with a bar indicator naming the
  watchers and a red border around the screen. Either side can stop it.
- Nothing is captured for watchers while the session is locked, and pictures
  not sent yet are dropped as it locks.
- A browser stopped from the machine stays stopped across reconnects and its
  own Extend/Mirror toggle until the machine's user re-enables it. Because a
  browser reports itself as arranged on every connection, reconnecting does
  not count as a new request, unlike another machine.

## Out of scope

- App-matched layout restoration across logins.
- The wlr foreign-toplevel management protocol for external taskbars.
- Window rules for saved views; views stay purely about the camera.
- Updates of machines linked through handoff in the update manager: what
  waits on each, and installing there from here.
- The update manager in the Super+X power menu, such as a "Restart and
  install" action; updates stay in the update manager.
- Picking the Wizard's agent during `tileception-setup`.
- Plugins on the welcome screen or the login screen, for events (window
  opened, screen added), or for layout, input or placement. The instant
  launcher sources (calculations, conversions, times, colours, characters),
  those needing compositor state (apps, windows, commands, app details, `>`,
  the colour picker) and the capture, Do not disturb and media chips stay
  built in.
- Plugins installed from GitHub release archives; `plugins add` installs
  Python packages with uv(env) only.
- Putting a tiled Wizard window back in its old place in the layout when it
  opens again; like any new window, it comes back as a new tile.
- Bindings that repeat while held, pass through to the app or work while
  locked (beyond the media keys); click-to-kill.
- Input methods (text-input and input-method protocols).
- A built-in clipboard history.
- Restyling after LunariaOS (floating bar, pills, capsules and the like);
  Tide's look stays (decided 2026-11-02).
- Cutting off part of a window, for sharper text or any other reason. A
  window too big for its tile is scaled down; slightly soft text is far more
  usable than a hidden edge.
- Glass: blur behind every window. Blur is redone most frames while the
  camera moves, so only windows that ask for it get it (decided 2026-11-02,
  narrowed 2026-11-18).

## Testing approach

- `tileception-core`: unit tests for tree invariants (including random edit
  sequences), layout, camera, navigation, drops, floats and resizing.
- `tileception`: unit tests for config and commands, and scripted runs of the
  headless backend with screenshots. Tests never touch the live session: only
  an instance started for the test, through the socket from its own log.
- Never trigger locking or suspend during automated verification.
