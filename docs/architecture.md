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
| Plugin parity    | Built-in features use the plugin formats and views: a bar chip, its popover, a panel block or a card is described in the same format whoever offers it, and drawn by the same code. When a built-in feature needs something the format cannot say, the format gets it, so plugins can do it too. Bar chips share one view (`bar.rs` `draw_chip`), and every chip's popover, the Updates, Network and calendar cards included, is a block drawn and handled by `panel/popover.rs`. |
| Plugin settings pages | A plugin's page in Settings is a block in the panel's format (`tileception://settings`), drawn by `settings/plugin_page.rs` with the shared field and button code: one column of fields (text, secret, choice), switches, buttons and notes, in cards by group. The plugin checks what is typed, in its tool's answer (`errors` by field, a `status` line); the format has no validation rules, no layout beyond one column and nothing live but the one status line (decided 2026-12). |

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
  tileception-plugin/  # the plugin formats and an MCP server over stdio, shared with plugins
  tileception-home/    # Tuya devices on the local network, and the smart home plugin, tileception-home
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
- Retiring `tileception msg home`; it stays as a shorthand for the
  `tileception-home` plugin's `command` tool, beside `tileception msg plugin
  home ...`, and `tileception home` hands its words to `tileception-home`.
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
