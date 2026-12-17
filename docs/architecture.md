# Architecture and design decisions

Tileception is a Wayland compositor written in Rust on Smithay. It reimplements the
window model of TrellisWM 0.9.3 for macOS: windows never overlap, they live in a
nested tree of tiles, and you zoom between levels of that tree. This is a clean-room
reimplementation: it copies behaviour, not code or assets (icons, copy text).

## Decisions

| Topic            | Decision                                                                                                                                                                                                                                     |
| ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Name             | Tileception (binary `tileception`); chosen for findability.                                                                                                                                                                                  |
| Display server   | Wayland compositor. X11 apps run through Xwayland. No native X11 WM.                                                                                                                                                                         |
| Foundation       | Written from scratch on Smithay. niri and anvil are reading material only.                                                                                                                                                                   |
| Design           | **Tide**: flat graphite surfaces, small radii (6px tiles, 10px popups), a teal to blue accent with a soft glow on focus, no blur by default (`[theme] frost = true` blurs behind Tileception's own panels and behind windows that ask for it). Reference in `docs/design.html`. |
| Shell components | Tide defaults for the launcher, top bar, notifications, power menu and lock screen. Each stays optional and swappable through `[shell]` for external tools such as fuzzel, waybar, swaync, wlogout and swaylock.                             |
| Configuration    | One TOML file, `~/.config/tileception/config.toml`, reloaded on save; bindings are key combinations mapped to commands.                                                                                                                      |
| Licensing        | Dropped. No trial or license code; updates use APT rather than an in-app updater.                                                                                                                                                            |
| Distribution     | Native `.deb` packages through `apt.tileception.space`, with CI publishing to a separate APT host backed by object storage and a CDN. The website and `/install` script deploy separately to the small OVH host.                             |
| File manager     | Thunar, recommended by `tileception-desktop`. On Ubuntu 26.04, Nautilus pulls in GNOME Shell and GDM, and GDM competes with greetd. The ISO removes Ubuntu's Nautilus along with GNOME Shell. Folders open in Thunar first, and in Nautilus where only Nautilus is installed. |
| App appearance   | Tileception signals light or dark mode through its portal backend (`color-scheme`). GTK3 ignores that, so the session also switches the GSettings `gtk-theme` key to its installed `-dark` variant and restores the previous value (`gtk_theme.rs`). `GTK_USE_PORTAL=1` is not used because it also moves GTK3 file dialogs to the portal and GTK3 waits on the portal at startup. |
| Memory           | Systemd drop-ins set `MemoryLow=256M` on `user.slice`, `user-.slice`, and `session-.scope` (shared across login sessions) to keep the compositor out of swap. Launched apps run in `app-tileception-*.scope` under `app.slice` (`systemd-run --user --scope`) so they don't consume that budget; the compositor, Xwayland, plugins, helpers, and power/lock commands stay in logind's session scope for polkit, session tracking, and backlight access. |
| File actions     | The drag reel is the compositor's; what its actions do is not. The catalog, the jobs and LocalSend are the `tileception-files` crate, and the compositor starts its program for every job, device search and receiving session, so a conversion that hangs or a device that misbehaves on the network stays out of the process that draws the desktop, and the same actions work from a shell or a file manager's menu. It is a Debian package of its own, `tileception-files`, which the session recommends at its own version and does not need. The compositor keeps what only it can do: the reel during a drag, dropping a result on the target window, the picture editor and the password prompt. Conversions and tools run installed programs (FFmpeg, ImageMagick, LibreOffice, Pandoc, Poppler, qpdf and others) in the background instead of linking their libraries; a missing one dims its rows with the reason and the package only suggests them. Tools that need a value are preset rows, not dialogs. Originals are never changed: a result is dropped on the window the files were released over, by a drag the compositor starts itself, and is saved beside the original when that window refuses it. Editors reuse what Tileception has (the screenshot picker for pictures, the password prompt for PDFs), and the one built for file actions is small: the range selector for trimming and bleeping (`range_pick.rs`) asks the files program for the length and a strip of frames or a waveform (`tileception-files probe`), so the compositor decodes no media itself, and its part becomes an ordinary job. Trimming copies streams where that is exact (from the beginning, and sound) and encodes a video again where a copy would start at an earlier keyframe. Cropping and redacting video pick their areas in the same picker, on a still frame the files program takes, in a mode that only picks; the areas go to the program in the frame's own pixels, which are the ones FFmpeg's filters see because both turn the video upright, rounded to even numbers. Redaction pixelates with blocks of the average colour, like the picture editor, for the whole clip, without tracking anything that moves. Sending to a nearby device speaks the LocalSend protocol over its own HTTPS client, which holds the device to the certificate it announced. Receiving is never on by itself: a command starts it for a folder, everything sent is taken without asking, and it stops after an idle while (`crates/tileception-files`, and `drag_actions.rs` and `file_delivery.rs` in the compositor). |
| File shelf       | The shelf keeps paths, not copies: a file moved or deleted is left out of it when it is opened, dragged from or listed, rather than kept as a stale copy. Dragging an item out is a drag the compositor starts itself, held by the real button, offering `text/uri-list` and plain paths with the copy action only, so the program that takes the drop copies and the original stays. The item stays on the shelf after a drop, so the same files can go to several places; removing is explicit. Kept between sessions as `file://` URIs in `$XDG_STATE_HOME/tileception/shelf`, at most 12 items. At the right edge, folded to a tab until the pointer is over it, so it does not cover the edge of the windows there (`shelf.rs`, `shelf_strip.rs`). |

## Workspace

A Cargo workspace:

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
  tileception-updates/ # pending APT updates, kernels, release checks, apt history
  tileception-files/   # file actions and LocalSend: a library and the tileception-files program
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
- Retiring `tileception msg home`; it stays as a shorthand for the home
  plugin's `command` tool, beside `tileception msg plugin home ...`.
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
