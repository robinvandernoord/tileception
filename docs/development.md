# Development

## Set up

Follow [From source](installation.md#from-source) to install dependencies and
select a local or remote builder. Run development commands from the repository
root unless noted otherwise.

Use cargo-plane for Cargo development commands, including manual invocations
such as `cargo plane check`, `cargo plane test` and `cargo plane fmt`.
Machine settings live in the ignored `.cargo/plane.toml`.

## Common commands

| Task                          | Command                         |
| ----------------------------- | ------------------------------- |
| Development build in a window | `make nested`                   |
| Release build                 | `make build`                    |
| Workspace compilation check   | `cargo plane check --workspace` |
| All crate tests               | `make test`                     |
| Apply Rust formatting         | `make fmt`                      |
| Formatting and Clippy checks  | `make lint`                     |

Formatting runs locally, including when the build uses a remote machine.
`make deps` installs rustfmt and Clippy through rustup, along with the local
system dependencies. For a Rust installation without rustup, it checks that
both tools are already available. `make deps` prompts before installing
system packages. Run `make deps YES=1` to skip the prompt.

For a focused layout-engine test run:

```sh
cargo plane test -p tileception-core
```

### Cargo features

The Make targets and packages build `tileception` with both default features.

| Feature       | Enables                                                |
| ------------- | ------------------------------------------------------ |
| `nested`      | `--nested`, running in a window inside another desktop |
| `handoff-web` | Browsers connecting to handoff over WebTransport       |

These features add about 75 dependencies. To skip them for headless work or
a clean build on a small machine, run:

```sh
cargo plane build -p tileception --no-default-features
```

Add `--features nested` or `--features handoff-web` to enable one feature.
Without `nested`, the compositor exits with an error if you pass `--nested` or
start it inside another desktop without specifying a mode. Pass `--headless`
for headless work. `make lint` also checks the crate with both features disabled.

### Notification tests

The notification tests start a private D-Bus session. Clear the builder's
session-bus variable for them, as `make test` does:

```sh
cargo plane exec env -u DBUS_SESSION_BUS_ADDRESS cargo test -p tileception-notify
```

The plain Cargo command here runs inside the selected builder.
For hardware-dependent tests, `cargo plane test --local-run` runs locally and
skips doctests.

### The browser client

`tileception-handoff-web` targets WebAssembly and has its own workspace, so
root `--workspace` commands skip it. Run `make fmt`, `make test` and
`make lint` from the root to include it, or run Cargo commands from
`crates/tileception-handoff-web`.

## Lint policy

`make lint` checks formatting and all Clippy targets, including the browser
client. Warnings fail the check.

All crates deny unsafe code by default. Allow it at the smallest practical
scope with `#[allow(unsafe_code, reason = "why this native operation is needed")]`.
Give each unsafe block a `// SAFETY:` comment explaining its invariants. Unsafe
functions still need explicit unsafe blocks; unnecessary unsafe blocks are
errors. Clippy requires a `reason` on lint exceptions.

Production code denies `unwrap()` and `unwrap_err()`. Handle recoverable
failures, and use `expect("why this must succeed")` for invariants. Test modules
explicitly allow unwraps for setup and assertions.

The root workspace defines these lints in [Cargo.toml](../Cargo.toml).
`tileception-handoff-web` carries the same policy in its own manifest.

## Repository structure

### Clipboard persistence helper

`scripts/build-clipboard-helper.sh` builds wl-clip-persist from an exact upstream
Git revision with its lockfile. No upstream source is copied into this repo.
Development builds use the selected cargo-plane builder and copy the helper
back; Debian builds compile it inside their distribution build environment.
`make build`, `make nested` and session installation put it beside the compositor
as `tileception-clip-persist`. Debian packages install both in `/usr/bin`.
The build reuses the development copy while the revision recorded in
`tileception-clip-persist.revision` matches the pinned revision. Delete either
file to force a rebuild.

When updating the revision, update the version and revision in
`packaging/clipboard-helper-notices.hbs` too. Generate the committed notices
with cargo-about (0.9.3 was used for the current notices), pointing at the
upstream checkout for that exact revision:

```sh
cargo plane exec cargo about generate --locked --fail \
  --manifest-path <upstream-checkout>/Cargo.toml \
  --config packaging/clipboard-helper-about.toml \
  packaging/clipboard-helper-notices.hbs \
  --output-file packaging/clipboard-helper-NOTICES.txt
```

Run this on a builder with cargo-about installed; retrieve the resulting file
when using a remote builder. The committed notices include the helper and its
locked dependencies for all platforms, and ship with both installation paths.

### Crates and resources

| Crate                          | Responsibility                                                                                          |
| ------------------------------ | ------------------------------------------------------------------------------------------------------- |
| `tileception-core`             | Layout tree, camera, focus, history and saved views                                                     |
| `tileception`                  | Smithay compositor, backends and built-in desktop                                                       |
| `tileception-apps`             | Desktop entries, icons, application actions and autostart                                               |
| `tileception-auth`             | PAM authentication                                                                                      |
| `tileception-notify`           | D-Bus notification service                                                                              |
| `tileception-media`            | Audio, media playback and backlight controls                                                            |
| `tileception-acp`              | Agent registry, installation and ACP client                                                             |
| `tileception-updates`          | Pending APT updates, kernels, release checks, apt history, and the helper that changes packages as root |
| `tileception-launcher-example` | Example launcher plugin, an MCP server over stdio                                                       |
| `tileception-home`             | Smart home plugin, a separate program and package that uses only the plugin protocol                    |

The layout engine has no Smithay dependency or I/O. The compositor drives it
with window and input events, then renders the resulting layout. DRM/KMS runs
the desktop session, winit runs nested windows, and the headless backend renders
without taking over a display.

Settings uses an in-process Wayland client with a real `xdg_toplevel` and
shared-memory buffers. Its UI model stays in the compositor, while pointer,
keyboard, moving, resizing and closing use the normal Wayland window paths.
Backends service its drawing through `update_settings_client`, including the
headless backend, so UI updates do not depend on taking a screenshot. Screen
captures and window previews use the client's surface like any other window.

Built-in controls share `ui::PointerTarget` for cursor feedback and button
activation. Text uses the I-beam, buttons use the pointer hand, and sliders
and draggable displays advertise their drag behaviour. Buttons activate only
after a press and release over the same control; moving away cancels the
activation. Text selection, sliders and window/display dragging start on
press. Keep hit regions aligned with the drawn controls, including disabled
states and modal dialogs. Each component owns its typed actions and defines its
controls once, using the same bindings for hit testing, cursor feedback and
activation. The shared layer stores the armed target and matches release to
press; it does not dispatch string scopes or maintain lists of control IDs.

`resources/` contains session helpers and desktop integration files.
`scripts/` contains dependency, installation and packaging tools.
`packaging/` contains package metadata and the archive signing key.
See [website/README.md](../website/README.md) for the website workflow.

## Debugging without a desktop session

The headless backend uses a GPU render node, or Mesa's software renderer when
there is none, as in containers and CI. Start it with:

```sh
TILECEPTION_HEADLESS_SIZE=1280x800 cargo plane run -p tileception -- --headless
```

Use the `TILECEPTION_SOCKET` path printed at startup to target that instance
with `tileception msg`, especially if your desktop is also running Tileception.

`TILECEPTION_HEADLESS_OUTPUTS=1280x800,1920x1080` starts multiple headless
outputs (`headless`, `headless-2` and so on). Headless outputs have no EDID. To
test per-monitor `[outputs]` rules, set `TILECEPTION_HEADLESS_MONITORS` to
`;`-separated `MAKE/MODEL/SERIAL` entries in the same order. The serial or an
entire entry may be empty:

```sh
TILECEPTION_HEADLESS_OUTPUTS=1280x800,1920x1080 \
TILECEPTION_HEADLESS_MONITORS='DEL/DELL U2720Q/8XYZ123;GSM/LG HDR 4K/' \
cargo plane run -p tileception -- --headless
```

The command interface supports screenshots and input injection in headless and
nested instances. `tileception msg --help` lists the commands.

On DRM, a screen redraws only when a frame is requested or drawn content is
due to update ([Architecture](architecture.md), Redrawing). Set
`TILECEPTION_REDRAW_CHECK=1` on a headless instance to catch changes that do
neither: it builds every screen's scene on each tick and logs a warning with
the screen and changed area whenever a still screen changes without a
requested redraw or a `next_due` deadline. Test new animations, timeouts and
clocks with it.

A nested or headless instance leaves updates to the desktop it runs in. Set
`TILECEPTION_UPDATES=1` to start the update manager there too. It runs
`apt-get`, `dpkg`, `dpkg-query`, `apt-cache`, `apt-mark`, `apt-config`,
`uname`, `do-release-upgrade`, `systemd-inhibit`, `sudo`, `flatpak`, `snap`,
`fwupdmgr` and `curl` (for the mirror tests) from `PATH`, so stand-in scripts placed first in `PATH` give it kernels, a
release offer or a `sudo` that asks for a password, without changing the
system.

Changes to packages run in `tileception-updates-helper`, built with
`cargo plane build -p tileception-updates`. An instance that runs as root
runs the task in place, with the programs from its `PATH`, so stand-ins
still work there. Otherwise polkit starts the helper through `pkexec`, which
needs the helper at `/usr/libexec/tileception-updates-helper` and
`resources/org.tileception.updates.policy` in `/usr/share/polkit-1/actions`
(`./install-session.sh` puts both there); `pkexec` clears `PATH`, so this way
runs the real programs. Without those files, or without a polkit agent, the
helper beside the `tileception` binary runs through `sudo`. Set
`TILECEPTION_POLKIT=1` to make a nested or headless instance the polkit agent
of the programs it starts.

A nested or headless instance does not serve the desktop portal backend
either, since the desktop it runs in has its own. To try screen sharing,
typing or global shortcuts against an instance, give it a session bus of its
own (`dbus-daemon --session --address=unix:path=...`) with
`DBUS_SESSION_BUS_ADDRESS`, start it with `TILECEPTION_PORTAL=1`, and run
`xdg-desktop-portal` and `xdg-desktop-portal-wlr` on that bus with the
instance's `WAYLAND_DISPLAY`. `XDG_DESKTOP_PORTAL_DIR` points the portal at a
directory holding this checkout's `resources/tileception.portal` with the
system's other `.portal` files, and `XDG_CONFIG_HOME` at a directory whose
`xdg-desktop-portal/` holds `resources/tileception-portals.conf`. Programs
started in the instance then share its screens and windows through
Tileception's launcher.

Headless instances run Xwayland too, so X11 programs can be tried the same way.
Start programs inside an instance with `tileception msg spawn <command line>`,
drive them with `pointer`, `click`, `press`, `release`, `key` and `type`, and
check the result with `screenshot <file.png>`. A screenshot is taken from the
next frame drawn after the command, and `screenshot` answers once the file is
written, so it shows the effect of the commands before it and none after. A
program that reacts to input still needs time to draw its answer before the
screenshot. So does an app icon drawn for the first time: another thread
decodes it, and its space stays empty until then.

Use `gesture` and `touch` to simulate touchscreen input. `gesture TouchSwipe2Up`
swipes with two fingers at once around the pointer. Use numbered fingers to
send separate events at your own pace, as handoff pages do. For example, run
`touch down 0 300 400`, `touch down 1 380 400`, `touch move 0 300 380` and
`touch up 0`.

### Computer use

`tileception computer-mcp` exposes computer use over MCP on stdio. Its four
tools are `observe` (screenshot, window bounds and on-screen controls by ID),
`act` (runs actions and returns a screenshot), `zoom` (full-resolution crop)
and `stop` (ends computer use, like `tileception msg computer stop`). Set
`TILECEPTION_SOCKET` to target a specific instance, for example in an agent's
MCP configuration:

```json
{
  "command": "tileception",
  "args": ["computer-mcp"],
  "env": { "TILECEPTION_SOCKET": "/run/user/1000/tileception-wayland-1.sock" }
}
```

Actions go to the agent's own seat, or to the user's seat for Tileception
panels, key bindings and single-seat programs
([Configuration](configuration.md#computer-use)). The `shared` field in the
reply counts user-seat actions. Headless and nested instances skip the
permission prompt; set `TILECEPTION_COMPUTER_ASK=1` to test the desktop prompt
flow. The MCP server calls the compositor through
`tileception msg computer observe [JSON]` and `computer act JSON`, which you
can run directly:

```sh
tileception msg computer observe '{"image": false}'
tileception msg computer act '{"actions": [{"click": {"x": 300, "y": 400}},
  {"type": "hello"}, {"key": "ctrl+a"}], "look": {"image": false}}'
tileception msg computer stop
```

`computer check` returns whether an agent currently has permission to act,
prompting the user first if needed. `computer-mcp` calls it before each
`press` and `fill` (which go through accessibility rather than the compositor)
so **Stop agent** and the lock screen block those too.

The elements come from the accessibility bus (AT-SPI). The server enables it
(`org.a11y.Status` `IsEnabled`), as a screen reader does, so GTK, Qt and
Chromium-based programs expose their controls. Their places are
relative to their own window, so the server matches each window's frame by
process id and title and places it where the compositor draws the window.
With `computer-mcp`, you can pass an `element` instead of `x` and `y` to
`click`, `double_click`, `triple_click`, `move`, `scroll`, `mouse_down` and
`mouse_up`. Use `press` to invoke an element's first action or `fill` to replace
a field's text without using the pointer. Both actions run a `settle` step
afterward to wait for the window. Chromium-based programs don't accept input
from the agent's seat. You can still use `press` through accessibility.
`fill` is unavailable because those programs expose no editable text.
GTK 4.14 reports control positions 17 pixels to the right and 5 pixels down
in a tiled window, so clicking a small control by ID can miss.

You can use the following actions.

- `click`, `double_click` and `triple_click` take `x`, `y` and `button`.
- `move` moves the pointer. `drag` takes `from`, `to` and `button`.
- `mouse_down` takes `x`, `y` and `button`. `mouse_up` releases that `button`.
  Pass `x` and `y` to move before releasing.
- `scroll` takes `x`, `y` and `notches`. Set `horizontal` to scroll sideways.
- `type` enters text. `key` presses a key or shortcut such as `Return` or
  `ctrl+shift+t`. `hold_key` holds `key` for `ms` milliseconds.
- `wait` pauses for the given number of milliseconds. `wait_for` takes a
  `window` (part of a title or app ID) and a `timeout` (10 seconds by default).

All pointer actions except `move` and `mouse_up` accept `modifiers`, such as
`["shift"]` for Shift+click. Tileception moves the pointer before pressing
the modifiers so they reach the program receiving the pointer action. When
a modifier is Super, the action uses the user's seat so Tileception can
handle its Super+pointer bindings. A button and its modifiers stay held
from `mouse_down` to the matching `mouse_up`. Tileception releases anything
still held when the sequence finishes, stops early or times out.

`msg computer` uses screen coordinates, which `computer-mcp` converts from the
last full screenshot's pixels. After each action, the compositor waits until
no window draws more than 32x32 pixels for 150 ms (up to 3 seconds). The reply
reports each wait in `waited_ms` and counts timeouts in `unsettled`. Programs
that keep redrawing delay this settle step; GTK 4 windows redraw for about
600 ms after focus changes. Opening or closing a window stops the action list
early unless the next action is `wait_for` (letting you launch a program, wait
for its window and type into it in one call). A rejected or failed action also
stops the list early; `stopped` gives the reason and `ran` counts completed
actions.

#### Agent screen prototype

`scripts/agent-screen/prototype.sh` runs a headless Tileception instance for
an agent. It uses handoff over localhost to mirror the agent's screen as a tile
on a second instance. That instance serves as the desktop for the experiment in
[#277](https://github.com/robinvandernoord/tileception/issues/277). Build the
compositor, install the dependencies, and start the prototype.

```sh
make build
scripts/deps.sh install agent-screen
scripts/agent-screen/prototype.sh
```

The script prints the agent's MCP configuration and screenshot commands for
both instances. Press Ctrl+C to stop the instances and their processes. With
`--nested`, the stand-in desktop opens in a window in your session. You can
zoom into the tile, click, and type. The tile takes input immediately.

`scripts/agent-screen/prototype.sh measure` runs the prototype three times
and controls an X11 program and a browser through `computer-mcp`. The report
lists startup times, memory, CPU and GPU use, and handoff traffic with the
agent's screen visible and hidden. The runs take two to three minutes. Leave
the machine idle during that time. `prototype.sh --help` lists the settings.

Programs on the agent's screen can still access your files and the network.
Handoff mirroring shares the clipboard between the two instances, so the script
uses a stand-in desktop.

### Screen sharing

Tileception is the ScreenCast portal backend (`screen_cast.rs`). It passes
every call through to xdg-desktop-portal-wlr, which makes the PipeWire
stream, and adds restore data of its own. The portal asks `tileception
pick-source` (`share_pick.rs`), its dmenu-style chooser, what to share. That
command asks the running compositor, which shows the choices in the
launcher. Frames come from `ext-image-copy-capture-v1` (`image_copy.rs`) or
`wlr-screencopy` (`capture.rs`).

The portal's version decides most of the behaviour. Check it with
`dpkg-query -W xdg-desktop-portal-wlr pipewire`. Ubuntu 24.04 ships 0.7.1,
26.04 ships 0.8.1 and 26.10 ships 0.8.4.

- **0.7** captures only whole screens, through `wlr-screencopy`. It passes
  bare output names to the chooser and never sends the Closed signal.
- **0.8** lists windows only when the compositor offers
  `ext-image-copy-capture-v1` with a foreign-toplevel capture source.
  Otherwise its log says `No supported targets specified`.
- **0.8 through the wlr-screencopy path** sends one frame and stops
  (upstream issues #369 and #411, fixed in 0.9.0). Its
  `ext-image-copy-capture-v1` path does not have this problem.
- **0.8 and a resized window:** when the size changes, 0.8 restarts its
  stream. It then creates a new frame without destroying the one Tileception
  holds for an idle window. The protocol calls that `duplicate_frame`, and
  posting the error kills the portal (`a frame already exists` in its
  journal). Tileception drops the old frame without sending it events
  instead (`FrameData::replaced`). Sending it `failed` would break the
  stream too, because the portal's handlers act on its current frame.
- **Failing a frame with `buffer_constraints` stalls 0.8.4.** For a window
  whose size changed, keep drawing into the buffer it has and announce the
  new size instead.
- **Idle windows:** an unchanged window sends a single frame, which a call
  may drop. Idle windows are sent again once a second (`REFRESH`).

Chromium-based browsers choose in a preview session. They then start the
real capture in a new session with the portal's restore token. Some sites,
such as Jitsi, start that capture twice within milliseconds. The portal
frontend deletes a token once it is used, and xdg-desktop-portal-wlr gives
restore data only for screens. So Tileception adds its own restore data
(`("tileception", 1, {window|screen: id})`) and answers a second start that
quickly follows a restored one, once (`unstarted`, `RETRY`). That restore
data is transient: a program asking for persistence until revoked gets
persist mode 1, so the choice is not given again after it restarts. The
chooser cannot tell which request it serves, so `SelectSources` calls are
passed on one at a time (`choosing`), and restore data left unused when one
ends is dropped (`Message::Forget`).

While the screen is locked, shared windows and screens being streamed send
nothing new; their frames wait until unlock. Single copies such as
screenshots still go ahead.

Restore tokens are the only way to tell a browser's "Share" from "Choose a
different window": both send identical portal requests. Heuristics based on
timing, new windows or the browser's "is sharing" bar were tried, and each
one broke one of the two buttons.

To try sharing against a headless instance, set it up as above. Then put a
link to your build named `tileception` first on the `PATH` of
xdg-desktop-portal-wlr, so that it runs your `pick-source` and not the
installed one. Also give the portal `XDG_CONFIG_HOME/xdg-desktop-portal-wlr/Tileception`
from `resources/xdg-desktop-portal-wlr.conf`. Start a browser in the
instance on a getDisplayMedia test page, or on a Jitsi room, which starts
the capture twice. Drive it with `click` and `key`, and check the stream in
the page with `screenshot`. Use `click` without coordinates when testing
what happens after a key closes the launcher: with coordinates the pointer
moves first, and that can hide focus bugs. Run all of these as one
transient user unit (`systemd-run --user --unit=...`) so that a single
`systemctl --user stop` ends them. `pkill -f` patterns must not match your
own shell's command line.

To see what happened:

- **The chooser's decisions:** set `RUST_LOG=info,smithay=warn,tileception::share_pick=debug,tileception::launcher=debug`.
  The `share:` lines then show asked, chosen, answered from restore data,
  and which code closed the launcher.
- **The portal:** `journalctl --user -u xdg-desktop-portal-wlr -b` shows its
  errors. To trace it, stop `xdg-desktop-portal-wlr.service` and run
  `/usr/libexec/xdg-desktop-portal-wlr -r -l TRACE` with the session's
  `WAYLAND_DISPLAY`. A frozen stream shows one `ready` and then no
  `on process` lines.
- **The browser:** run a second Vivaldi or Chromium with
  `--user-data-dir=<tmp> --ozone-platform=wayland --enable-logging=stderr
--vmodule='*pipewire*=4,*screencast*=4,*portal*=4,*desktop_media*=4'`.
  `desktop_capture_device ... Create(source=...)` marks the real capture.
- **Another release's portal without a test machine:** run a container from
  that release with `xdg-desktop-portal-wlr pipewire wireplumber dbus
gstreamer1.0-pipewire gstreamer1.0-tools`, as your uid, with
  `--device /dev/dri` and the headless instance's Wayland socket
  bind-mounted. Call `org.freedesktop.impl.portal.desktop.wlr` directly
  (CreateSession, SelectSources, Start), then count frames with
  `gst-launch-1.0 pipewiresrc target-object=<serial>
stream-properties="props,media.type=Video,media.category=Capture,media.role=Screen"
! video/x-raw,format=BGRx ! fakesink silent=false -v`. WirePlumber
  links the stream only with those properties, and negotiation fails
  without the caps.

### Game mode

Run `tileception msg game-mode status` to see how Tileception classifies the
focused window, even while game mode is off. Each inspection of a window's
process logs `game check`. For automatic game mode, make the window
fullscreen with `tileception msg fullscreen` or let it grab the pointer. To
test the pointer grab, first move the pointer over the window with
`tileception msg pointer <x> <y>`.

- To test library detection, preload a library with a recognised name. For
  example, build an empty shared library with `gcc -shared` and run
  `LD_PRELOAD=/tmp/libfmod.so.13 xterm`. For a weak signal, preload
  `UnityPlayer.so` or use an SDL program. With only weak signals, `status`
  reports `perhaps` and game mode requires fullscreen and a pointer lock.
- To test an unresponsive `Xwayland`, open an X11 window fullscreen and pause
  the process with `kill -STOP`. Check that `tileception msg game-mode status`
  still returns immediately. Resume the process with `kill -CONT`.
- To test Feral GameMode, give the instance its own session bus as shown above
  and run `gamemoded` (package `gamemode`) on it. Start a program with
  `gamemoderun <program>` or call `RegisterGameByPID` with `gdbus` to register
  a running program. Tileception never starts the daemon.
- To test the X11 hint, run `xprop -name <title> -f _NET_WM_BYPASS_COMPOSITOR 32c -set
  _NET_WM_BYPASS_COMPOSITOR 1` on any X11 window. SDL sets the hint automatically.

### Handoff between two instances

Two headless instances on one machine can stand in for two computers sharing
through handoff. Give each its own `XDG_CONFIG_HOME` and `XDG_STATE_HOME`, and a
config that links it to the other over localhost only:

```toml
[handoff]
enabled = true
passphrase = "any phrase both share"
name = "left"
port = 24870
discovery = false
peers = ["127.0.0.1:24871"]
```

The other instance uses `name = "right"`, `port = 24871` and
`peers = ["127.0.0.1:24870"]`. Once `tileception msg handoff` lists the other
machine, place them side by side from both ends:

```sh
TILECEPTION_SOCKET=<left socket> tileception msg handoff edge right headless right
TILECEPTION_SOCKET=<right socket> tileception msg handoff edge left headless left
```

The pointer then crosses at those edges, and windows, drags, the clipboard and
menus can be tried between the two with injected input, taking screenshots of
both. The handoff scene of the promo video (`scripts/promo/scenes/5-handoff.sh`,
with helpers in `scripts/promo/lib.sh`) does all of this, including private
session buses that keep the instances away from your own desktop.

A part of a window that plays video is sent as H.264 when both instances
loaded `libopenh264` (see [Architecture](architecture.md#handoff)).
Set `TILECEPTION_OPENH264=<path>` to load a specific library instead of the
system one. A nonexistent path disables video so you can test tile fallback
and mixed setups. Unpacking a library from another release's package
(`dpkg -x libopenh264-8_*.deb dir`) lets you test that version. The codec's tests load the same
way, so they can be run against each version too. If the codec tests cannot
load OpenH264, they fail with `TILECEPTION_REQUIRE_OPENH264=1`. Otherwise,
they print `skipped` and give the reason.
`make test` checks for OpenH264 on the builder and sets that variable.
`make deps` and `make codespace` install the library. Run
`make test REQUIRE_OPENH264=0` to let the codec tests skip when OpenH264
is unavailable. `tileception msg handoff` shows whether
video is on and, per window shown elsewhere, how many bytes went as tiles and
as video.

To compare the speed of the picture and video code before and after a change,
run its timing test on each version. It prints timings and makes no
assertions:

```sh
cargo plane test --release -p tileception-handoff --lib -- --ignored --nocapture timing
```

For browser handoff, see the [browser client's headless test setup](../crates/tileception-handoff-web/README.md#try-it-headless).

See [Troubleshooting](troubleshooting.md) for logs and runtime diagnostics.

## Promo video

`make video` builds the compositor, installs the `video` packages from
`deps/debian.txt` and records the promo video into
`target/promo/tileception-promo.mp4`. Each scene in `scripts/promo/scenes`
runs headless Tileceptions with their own config, state and D-Bus session,
drives them with `tileception msg` and records them with wf-recorder.
`scripts/promo/edit.sh` then adds title cards and captions from
`scripts/promo/art/art.html`.

The duck scene asks a real agent. By default this is `codex-acp`, which uses
the Codex sign-in already on the machine; `PROMO_AGENT` chooses another ACP
Registry agent. `SCENES='2 4'` records only those scenes again before editing,
and `MUSIC=track.mp3` adds a soundtrack that fades out at the end. The handoff
scene runs two instances paired over localhost, with mDNS discovery off.

## Packaging

`make deb` builds packages for the current system into `target/deb`.
`make deb-docker` builds them in distribution-specific containers; its default
matrix is listed in the [Makefile](../Makefile).

After building for your current system, install the package with:

```sh
sudo apt install ./target/deb/tileception_*.deb
```

The same build produces `tileception-home`, the
[smart home plugin](configuration.md#smart-home). `tileception-home` depends
on `tileception`, which only suggests it. Install its `.deb` in the same
command to try both.

Packages use the `dist` profile with fat LTO and one codegen unit. The shipped
binary is stripped; a separate `tileception-dbgsym` package provides debug
symbols for file and line information in backtraces and debuggers. Install the
matching symbols when investigating a crash:

```sh
sudo apt install ./target/deb/tileception-dbgsym_*.deb
```

Container builds need Docker and produce packages under
`target/deb/<codename>/`, with a distribution suffix in the version. To build
only sid for amd64:

```sh
make deb-docker DEB_IMAGES=debian:sid DEB_ARCHS=amd64
```

`DEB_IMAGES` and `DEB_ARCHS` accept space-separated lists. Architectures other
than the host's are cross-compiled. For a direct cross-build, `make deb
DEB_ARCH=arm64` also works, provided you have the cross compiler and arm64 build
dependencies installed; the container workflow sets those up for you.

Each container starts with an empty Cargo cache by default. To reuse downloaded
crates across builds, set a cache directory:

```sh
DEB_CARGO_CACHE=~/.cache/tileception-deb-cargo make deb-docker
```

Run one build at a time per cache directory. Containers cannot see each other's
Cargo locks.

Packaging deliberately uses plain Cargo inside its build environment, so linked
libraries and detected package dependencies match the target distribution.
Use packages built for your distribution. Remove a source installation before
installing a package, since both use the same session files.

## CI workflows

- [CI](../.github/workflows/ci.yml) runs on pull requests and manual dispatch.
  Separate jobs run `make lint` and `make test` on Ubuntu with a local
  cargo-plane builder, including the browser client.
- [Release](../.github/workflows/release.yml) runs when a `v*` tag is pushed.
  It validates the version, builds packages and publishes them as described
  [below](#releases).
- [Deb Cargo cache](../.github/workflows/deb-cache.yml) downloads the crates for
  the release's package builds and caches them. It runs on pushes to `master`
  that change `Cargo.lock` or the clipboard helper's build script, and manually.
  Releases only restore this cache, since one saved under a tag is not visible
  to later tags.
- [Website](../.github/workflows/website.yml) checks the site and builds its
  Docker image. Changes to website files, deployment files or the workflow
  trigger it on pull requests and pushes to `master`. It can also run manually.
  To deploy, update the VPS checkout and run `docker compose up -d`. The Caddy
  image build refreshes the download page from the published ISO manifest.
  See the [website guide](../website/README.md#deployment) for deployment settings.

The release workflow does not rerun the CI lint and test jobs; run the checks
before releasing.

## Releases

Releases use vommit, configured in [pyproject.toml](../pyproject.toml). It
derives the version bump from [Conventional Commits](https://www.conventionalcommits.org/)
messages such as `feat(shell): ...` and `fix(greeter): ...`, so use that format
for every commit. From a clean `master` checkout, run the checks and preview the
release:

```sh
make lint
make test
vommit release --noop
```

Then release with:

```sh
vommit release
```

Vommit determines the version bump from the commits, updates the Cargo version,
`Cargo.lock` and `CHANGELOG.md`, creates a release commit and `v<version>` tag,
and pushes them to `origin`. It asks for confirmation before proceeding. Local
build and publish hooks are empty; package building and publishing happen in CI.

Pushing the tag starts the [release workflow](../.github/workflows/release.yml):

1. Check that the tag matches the version in `Cargo.toml`.
2. Build `.deb` packages for every release `scripts/suites.sh` lists (the
   supported Debian and Ubuntu releases, from distro-info), on both amd64 and
   arm64.
3. Publish the packages and a per-distribution archive-keyring package to
   `https://apt.tileception.space`, then check the repository metadata and
   package downloads.
4. Attach the compositor, smart home and debug-symbol packages to a GitHub
   release.

APT publishing and GitHub release creation run as separate jobs after the
builds. Check that both succeed.

The APT repository keeps the five newest versions of each package per
distribution and architecture, so users can go back with
`sudo apt install tileception=<version>`. GitHub release assets hold the full
history.

### Prereleases

```sh
vommit release --prerelease
```

This makes a release candidate: `Cargo.toml` gets `1.2.0-rc.1` and the tag is
`v1.2.0rc1`. The release workflow accepts either tag spelling, versions the
packages `1.2.0~rc.1-1~<distribution>` (`~` sorts before the `1.2.0-1`
release), publishes them to the repository's `pre` component instead of
`main` and marks the GitHub release as a prerelease. Users who only have
`main` never see it. Testers opt in by adding `pre` to the components in
`/etc/apt/sources.list.d/tileception.sources`:

```
Components: main pre
```

apt then installs whichever version is newest, so a tester on `1.2.0~rc.2`
moves to `1.2.0` on the next upgrade, with no switch back needed.

### Internal crate versions

The root `[workspace.package].version` is inherited by `tileception`,
`tileception-core`, `tileception-apps`, `tileception-auth`, `tileception-notify`,
`tileception-media`, `tileception-acp`, `tileception-handoff`,
`tileception-home`, `tileception-updates` and `tileception-launcher-example`.
Vommit updates that shared version and refreshes the workspace lockfile automatically.

Internal dependencies currently use `path` without a `version` requirement,
so major and minor releases do not need separate dependency-range updates.
If version requirements are added later, they must also accept the new crate
versions.

`tileception-handoff-web` has its own workspace and sets its own version.

## Documentation

When adding a Markdown guide, link it from [the documentation index](index.md)
and add it to `export_doctor_docs` in `crates/tileception/src/doctor.rs`.
Wizard bundles these guides into the binary for installations without source.
Links to other repository files do not resolve in that copy, except the default
config: write it exactly as `../crates/tileception/src/default-config.toml`,
which the export rewrites.
