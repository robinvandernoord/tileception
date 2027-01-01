# Tileception

**Tile it. Nest it. Zoom it.** · [tileception.space](https://tileception.space)

Tileception is a Wayland compositor for Linux where windows live in a nested tree
of tiles. Keep related windows together, zoom in to focus on one window or a
group, and zoom back out to see the bigger picture.

Written in Rust on [Smithay](https://smithay.github.io/), with Xwayland support
for X11 applications.

https://github.com/user-attachments/assets/c50f14f1-2a80-40f7-99ce-b32fb67fa9fa

![Four views of the same Tileception workspace, zooming from seven nested windows into a project preview, build log and review notes.](docs/assets/nested-workspace.png)

_One workspace, four zoom levels. Captured in a nested session with fictional demo content._

<a id="installing-as-a-session"></a>

## Install and try

Tileception is in alpha. Expect changes between releases. Currently, only one
monitor is supported; additional monitors stay inactive in a Tileception session.

Packages are available for **Debian 13 and later, and sid**, and **Ubuntu 24.04
and later**, interim releases included, on **amd64** and **arm64**, including
derivatives based on those releases, such as **Linux Mint**.

```sh
curl -fsSL https://tileception.space/install | sh
```

The [installer](website/public/install) adds the signed Tileception APT repository
and installs the package, using sudo when needed. Updates arrive through your
normal system updates.

<a id="install-options"></a>
<details>
<summary>Unattended or custom install</summary>

The installer asks how to set Tileception up before it changes anything. To
answer up front, pass options after `sh -s --`:

```sh
# No questions, recommended setup
curl -fsSL https://tileception.space/install | sh -s -- --non-interactive --preset recommended

# Minimal: no bar, notifications or Wizard
curl -fsSL https://tileception.space/install | sh -s -- --non-interactive --preset minimal

# Recommended, but your own programs in place of Tileception's launcher and bar
curl -fsSL https://tileception.space/install | sh -s -- --non-interactive --preset recommended --launcher fuzzel --bar waybar

# Also make Tileception's greeter the login screen
curl -fsSL https://tileception.space/install | sh -s -- --greeter tileception
```

Presets are `recommended`, `minimal`, `customize` and `keep`. `--bar`,
`--launcher`, `--notifications`, `--power-menu` and `--lock` take `builtin`,
`none` or a command; `--media` and `--wizard` take `builtin` or `none`. Run `tileception-setup --help`
after installing for every option, or run `tileception-setup` again at any time
to change your choices.

</details>

See the [installation guide](docs/installation.md) for details, updates and
removal instructions.

To try Tileception in a window inside your current Wayland or X11 desktop, run:

```sh
tileception --nested
```

To use it as your desktop session, log out and select **Tileception** on your
login screen. Press **Super** (usually the Windows key) to open the launcher, or
press **Super+T** to open a terminal. See [default shortcuts](#default-shortcuts)
for more controls.

## How it works

Opening a window splits the focused tile along its longer side. Splits can nest
inside other splits, so a browser and its notes can sit together beside a group
of development tools. Drag the gaps to adjust how much space each part gets.

Zoom into a group to fill the screen with its windows, or into a single window
to focus on it. Zoom back out to see the surrounding layout. Saved views let
you return to particular parts of the tree without rearranging your windows.

Drag a window to a tile's edge to place it beside that tile, or to its centre to
combine them into tabs. Windows can also float above the tiled layout.

The desktop includes a launcher, top bar with a system tray, notifications, lock
screen, power menu, and volume and brightness controls. You can disable built-in
components or use external tools such as Waybar, fuzzel and swaylock through the
[configuration](#configuration).

Wizard, an optional panel opened with **Super+/**, lets a coding agent of your
choice answer questions about your setup and change it for you.

Use a phone, tablet or another computer as an extra screen, or mirror your
screen. In **Settings > Sharing**, turn on **Share mouse, keyboard and clipboard**,
enter a **Shared passphrase**, and click **Apply changes**. On the same network,
use a Chromium-based browser to open [web.tileception.space](https://web.tileception.space)
and pair with a six-digit code.
See [browser handoff setup](docs/usage.md#a-phone-or-tablet-as-an-extra-screen).

Touchpad gestures, touchscreen input and fractional display scaling are supported
too.

<a id="default-shortcuts"></a>

## Getting around

**Super** is usually the Windows key. In a nested session, use **Alt** in its
place so your current desktop can keep its Super shortcuts.

| Shortcut          | Action                                               |
| ----------------- | ---------------------------------------------------- |
| Super             | Open the launcher                                    |
| Super+T           | Open a terminal                                      |
| Super+Arrow keys  | Focus a neighbouring window or group                 |
| Super+= / Super+- | Zoom one level in / out                              |
| Super+O           | Show the overview                                    |
| Super+F           | Make the app fullscreen, or restore it               |
| Super+M           | Fill the screen with the focused window, or restore  |
| Super+J           | Switch the current split between rows and columns    |
| Super+V           | Switch the focused window between floating and tiled |
| Super+Z           | Undo the last change to the layout                   |
| Super+P           | Pin the focused window to the screen's edge          |
| Super+C           | Close the focused window                             |
| Super+L           | Lock the screen                                      |
| Super+X           | Open the power menu                                  |
| Super+/           | Open Wizard                                          |

Hold **Super** and scroll to zoom in towards the pointer or back out. Hold
**Alt** and drag with the left mouse button to move a window, or with the right
button to resize it. Drag a gap between tiles to resize their split.

Save the current view with **Super+Shift+1** through **9**, then return to it with
**Super+1** through **9**.

See the [usage guide](docs/usage.md) for selections, tabs, floating windows and
gestures.
The [default configuration](crates/tileception/src/default-config.toml) lists
the complete bindings, including tabs, window moves, screenshots and gestures.

## Configuration

Tileception creates `~/.config/tileception/config.toml` on first run. If you set
`XDG_CONFIG_HOME`, it uses `$XDG_CONFIG_HOME/tileception/config.toml` instead.
Changes reload automatically when you save the file.

For example, edit these values in their existing sections to reduce the gaps,
change the accent colour and add another terminal shortcut:

```toml
[general]
gap = 8

[theme]
accent = "#e5b567"

[binds]
"Super+Return" = "terminal"
```

Custom bindings add to or override the defaults. Set a binding to `"none"` to
disable it.

The [configuration guide](docs/configuration.md) has examples for shortcuts,
appearance and scaling. The
[commented default configuration](crates/tileception/src/default-config.toml)
covers themes, wallpaper, display scaling, input, window rules, autostart and
replacing built-in desktop components with external tools.

You can also control a running session from scripts with `tileception msg`.
Run `tileception msg --help` for the available commands; bindings use the same
command names.

## Help and development

Found a problem? [Open an issue](https://github.com/robinvandernoord/tileception/issues);
[Report a problem](docs/troubleshooting.md#report-a-problem) lists what to include.

Session logs are in `~/.local/state/tileception/tileception.log`, or under
`$XDG_STATE_HOME/tileception/` if set. Nested sessions print logs to the terminal
you started them from. Check logs for personal information before sharing them.

- [Documentation](docs/index.md): all user guides, including Wizard and the
  login screen.
- [Troubleshooting](docs/troubleshooting.md): startup problems, config errors
  and logs.
- [Development](docs/development.md): local and remote builds with cargo-plane,
  dependencies, tests and linting.
- [Roadmap on GitHub](https://github.com/robinvandernoord/tileception/issues?q=is%3Aissue+is%3Aopen+label%3Ahorizon%3Anext%2Chorizon%3Alater%2Chorizon%3Asomeday)
- [Architecture and design decisions](docs/architecture.md)
- [What's new](https://tileception.space/changelog/): what changed in each
  release, with screenshots. [CHANGELOG.md](CHANGELOG.md) is the plain list.

Tileception is MIT licensed. Its nested tiling model is inspired by TrellisWM
for macOS.
