# Troubleshooting

## Check the installation

Run the built-in check to diagnose problems with the installation, config,
graphics, session, services, login screen and recent logs.

```sh
tileception check
```

The check is read-only and runs locally without a password. If your session
fails to start, run it from a [text console](#switch-to-a-text-console).
Each result starts with a status.

- `ok`: the check passed.
- `warning`: something optional is missing, or something may need attention.
  Errors in a log can be old or harmless.
- `failed`: something Tileception needs is broken or missing.
- `skipped`: the check does not apply. It may require a running session
  or cover a disabled or replaced component.

A `Next:` line suggests what to do about a warning or failure. The exit code
is 1 if a check fails, 2 for invalid arguments and 0 otherwise. Use
`tileception check --json` to get the same report as JSON for scripts.

If several instances are running, set `TILECEPTION_SOCKET` to select the one
to check. See [A command cannot find the session](#a-command-cannot-find-the-session).

## Find the logs

Desktop sessions write to `~/.local/state/tileception/tileception.log`, or
`$XDG_STATE_HOME/tileception/tileception.log` if set. The previous session's log
is kept as `tileception.log.old`; check it if you have already logged in again
since the problem occurred.

To read the last 100 lines of the current log:

```sh
tail -n 100 "${XDG_STATE_HOME:-$HOME/.local/state}/tileception/tileception.log"
```

Nested instances print logs to the terminal where you started them. To capture
more detail while reproducing a problem:

```sh
RUST_LOG=debug,smithay=warn tileception --nested > tileception-nested.log 2>&1
```

Close the nested window when finished. Check logs for personal information
before sharing them, including window titles, paths and commands.

## Tileception does not start

### Missing from the login screen

Check that the session entry exists:

```sh
ls /usr/share/wayland-sessions/tileception.desktop
```

If it is missing, repeat the appropriate [installation](installation.md).
For source installations, `make build` only builds the binary; `make install`
also installs the login session entry. Log out to check the session list again.

### Login returns to the login screen or shows a blank screen

Log into another working desktop and check the session log. If no log was
created, include that in your report; the session launcher may not have reached
the compositor.

Try running in a window from a terminal:

```sh
tileception --nested
```

Report whether nested mode works even if the desktop session fails. Include
messages about graphics initialization, device access or missing libraries.
For a source build, run `make check-deps` from the checkout. If you build on a
remote machine, check that it matches your CPU architecture and does not use a
newer glibc than your system.

If the issue is the Tileception login screen itself, see the
[greeter guide](greeter.md).

## Config changes do not apply

Check that you edited `~/.config/tileception/config.toml`, or the file under
`XDG_CONFIG_HOME` if you set it. Changes normally reload within a second. To
reload explicitly and see any error:

```sh
tileception msg reload
```

A failed reload keeps the last working settings. If the config is invalid when
Tileception starts, it uses the built-in defaults and logs the error instead.

Check for duplicate section headings, misspelled keys and invalid values. Merge
examples into existing sections; only `[[rules]]` entries are meant to repeat.
See the [configuration guide](configuration.md) for examples.

Autostart changes take effect on the next startup. External tools such as
Waybar have their own config files.

## A dialog never opens

When an app asks for a file chooser (Save as, Open file) or a permission
prompt and no dialog appears, the app may be waiting for it, its window
blocked. Many apps, browsers among them, ask the desktop portal for these
dialogs, and the portal hands them to its GTK backend,
`xdg-desktop-portal-gtk`. When that backend does not run, nothing tells the
app, and later dialogs do not open either. It is one possible cause, so check
it first:

```sh
systemctl --user status xdg-desktop-portal-gtk
journalctl --user -b -u xdg-desktop-portal-gtk
```

Tileception starts the backend at every login and writes a warning to its
[log](#find-the-logs) when it does not start. If it failed, start it again:

```sh
systemctl --user reset-failed xdg-desktop-portal-gtk
systemctl --user start xdg-desktop-portal-gtk
```

Once it runs, try the dialog again. If the app still does not respond, close
or end it and open it again.

`cannot open display` in the journal means the backend could not reach the
session's display. It happens when it was started before the session told
systemd its display, for example while your systemd user manager keeps running
without a login (`loginctl show-user "$USER" -p Linger`). If it still says so
after a start in a running session, compare `systemctl --user
show-environment` with the `WAYLAND_DISPLAY` in a terminal of the session.

## Video in a window on another machine stutters

Handoff can use H.264 for video when both Tileception computers have OpenH264.
For browser handoff, the Tileception computer needs OpenH264 and the browser
needs a compatible H.264 decoder in WebCodecs. If H.264 is unavailable,
handoff uses lossless tiles, which can use more bandwidth. Check the [startup log](#find-the-logs)
on each Tileception computer for the library version or a load error.
Install the library where it is missing:

```sh
sudo apt install libopenh264-8 || sudo apt install libopenh264-7
```

The package name depends on the release: `libopenh264-8` on Debian 13, and
`libopenh264-7` on Ubuntu 24.04 (in `universe`) and Debian 12. Then log out
and back in to restart sharing on that machine. Tileception rejects
unsupported versions (older than 2.3 or newer than 2.7) and logs the version
name; please [report](#report-a-problem) it.

Tileception uses lossless tiles for areas smaller than 256 by 144 pixels
and usually for infrequent changes. On a slow link, a large change may go
as H.264 first. Once the picture is still, lossless tiles may arrive in pieces.

## A browser cannot connect

A browser reaches your machine over UDP, on the handoff port (24850 unless
you changed `port`). On the Tileception computer, check **Allow browsers**
in **Settings > Sharing**. If you turn it on, click **Apply changes**.
The firewall must allow that UDP port. For the default
port with ufw, run:

```sh
sudo ufw allow 24850/udp
```

The page shows the error:

- **No answer**. Check the address, the UDP port in your firewall and whether
  both devices are on the same network. Allow local network access in the
  browser's site settings and try again.
- **No longer recognises this browser**.
  Check **Allow browsers** in **Settings > Sharing** on the Tileception computer,
  then reconnect. If the message returns, open **Settings > Machines** in the
  browser, choose **Forget** next to the computer, and reconnect for a new code.

Use a Chromium-based browser (Chrome, Edge or Vivaldi, for example).
Unfortunately, Firefox and Safari aren't supported.

No code shows up on the machine when another pairing is still waiting:
only one browser pairs at a time, and a code expires after two minutes.

### The page hangs or drops its connection

Choose **Settings > Connection > Copy connection report** in the page, soon after
it happened. The report lists when the connection changed and why, when the last
message came and the last picture was drawn, and whether the video decoder failed
or hung. It has no addresses, names or typed text, and it survives reloading the
page.

On the machine, `tileception msg handoff` shows the same from its side: how many
pictures it sent, when the page last showed one, whether one is unanswered and how
fast the link is. It logs these numbers when a page goes away (see
[Find the logs](#find-the-logs)), along with why it closed the connection. When
you report a problem, send the log lines from around that time too:

```sh
grep handoff ~/.local/state/tileception/tileception.log
```

After a new login the previous session's log is `tileception.log.old`. Log lines
can contain the names of your machines and programs, so read them before sharing.

## Recover from a stuck session

### Switch to a text console

Press **Ctrl+Alt+F3** and log in as the same user who owns the Tileception
session. From there, check whether the compositor responds:

```sh
tileception msg tree
```

Run these commands as your normal user. If they respond, you can reload a fixed
config with `tileception msg reload` without restarting the desktop.

To return to the graphical session, use its console's Ctrl+Alt+Fn shortcut.
The console number depends on your login manager; common choices are F1, F2
and F7.

### A lock screen is stuck

After logging into the text console with your account password, run:

```sh
tileception msg unlock
```

This forcibly ends the desktop's lock so you can return to your session. If an
external locker caused the problem, check its configuration before locking
again.

### End a responsive session

If the compositor responds but you need to end the session:

```sh
tileception msg quit
```

This ends the desktop session and closes its applications, so save work first
where possible. It is rejected while the session is locked; resolve the lock
first.

In an unlocked Tileception session, **Ctrl+Alt+Backspace** also ends the session.
If the compositor no longer responds, collect the available logs from the text
console before rebooting.

### A command cannot find the session

From a text console, `tileception msg` normally finds the only running instance.
If there are several, list the sockets:

```sh
ls "$XDG_RUNTIME_DIR"/tileception-*.sock
```

Set `TILECEPTION_SOCKET` to the socket for the instance you want to control.
For example, if its display is `wayland-1`:

```sh
export TILECEPTION_SOCKET="$XDG_RUNTIME_DIR/tileception-wayland-1.sock"
tileception msg tree
```

If Wizard does not connect, see [its own checklist](wizard.md#if-it-does-not-connect).

If the graphical login screen itself is broken, follow the
[greeter restoration instructions](greeter.md#restore-the-previous-login-screen)
from the text console.

## Report a problem

[Open an issue](https://github.com/robinvandernoord/tileception/issues) with:

- The output of `tileception check` and your distribution and release. The
  check masks names, addresses and tokens. Review the output for any private
  text before sharing it.
- Graphics hardware and driver, and whether this is nested mode or a desktop
  session. Select **Include system details** in [Send feedback](usage.md#launcher-and-notifications)
  to add these details.
- Steps to reproduce the problem and what you expected to happen.
- Relevant log lines and the smallest config snippet needed to reproduce it.

If an application triggers the problem, include its version and whether it runs
through Wayland or Xwayland, if known.
