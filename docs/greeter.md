# Login screen

> **Temporary status:** The greeter does not yet have a production installation
> path. The instructions below are for development and testing. An improved
> installer is planned for this branch's merge and will ask whether you want to
> enable the greeter.

Tileception includes an optional login screen for greetd. It lists local users
and installed desktop sessions, including other Wayland and X11 desktops.
Enabling it changes the login screen for the whole machine, not just Tileception.

Installing the Tileception session does not enable this greeter automatically.

## Preview in a window

With Tileception installed, run this inside your current desktop:

```sh
tileception --greeter --nested
```

This is a visual preview: the password is `tide`, and it does not log you into a
real desktop session. Close the window when finished.

## Test a real login

From a [prepared source checkout](installation.md#from-source), run:

```sh
make try-greeter
```

This builds Tileception and starts a temporary greetd service on console 8,
installing greetd if needed. It uses sudo and leaves your configured login screen
in place.

Switch to the test with **Ctrl+Alt+F8**. Use your normal account password; logging
in starts a second desktop session alongside your current one. The command
prints the console number to return to. Return there and press **Ctrl+C** to stop
the test and display its logs.

To use a different spare console:

```sh
VT=9 make try-greeter
```

## Use it as the login screen

The commands in this section are for source installations on Debian, Ubuntu and
Linux Mint. The APT package includes the greeter binary, but
`make install-greeter` currently refuses to run while that package is installed.

After [installing the session from source](installation.md#install-as-a-session)
and testing a real login, run from the repository root:

```sh
make install-greeter
```

`make install-greeter` builds a separate copy in `/usr/local/bin/tileception`,
configures greetd to run it, and enables greetd in place of your previous
display manager.
It saves the previous display manager and greetd configuration for restoration.
An existing `/etc/tileception/greeter.toml` is kept.

The switch takes effect at the **next boot**. It does not restart your current
login screen or end your graphical session.

## Settings

The login screen's settings are in `/etc/tileception/greeter.toml`. The
[commented defaults](../resources/greeter.toml) cover the default session, hidden
users and sessions, panel layout, clock, theme and keyboard layout. Settings are
read when the greeter starts.

The file belongs to root. Change a setting with `tileception greeter set`, which
keeps the file's comments, refuses a value the greeter could not read and asks
for an administrator's password:

```sh
tileception greeter set users_as tiles
tileception greeter set per_user.wallpaper_fallback rain
tileception greeter get users_as
```

Keys at the top of the file are given by name, the others as `section.name`.
`tileception greeter show` prints the file, and `tileception greeter --help`
lists the commands. The [Wizard](wizard.md) changes these settings the same
way. Editing the file with sudo works too.

- **People as tiles:** with `users_as = "tiles"`, everyone gets a tile of
  their own instead of a tab, laid out the way Tileception lays out windows.
  The selected person's is the main tile and holds the password field; the
  others are stacked beside it (below it on a portrait screen). Click another
  tile or press **Super+Tab** to switch. Each tile is titled with the
  person's login name and shows the wallpaper their Tileception session
  shares, or else their accent colour (`wallpaper_fallback`). When the stack
  is full, it shows the people nearest the selected one.
- **Rain:** `wallpaper_fallback = "rain"` in `[per_user]` puts falling tile
  glyphs behind the tiles, coloured from the selected person's accent: the
  accent at the head of each stream, its end colour in the tail. They turn the
  danger colour for a moment after a wrong password. A shared wallpaper still
  covers the rain, so set `wallpaper = false` to show it for everyone. With
  reduced motion it holds still, and high contrast leaves it out. A locked
  session can have rain too, with `backdrop = "rain"` in its
  [`[lock]`](configuration.md#lock-screen-backdrop).
- **Message panel:** add `motd` to `[panels] columns` to show a message to
  everyone who logs in. Set its `title` and `text` in `[motd]`, or point `file` at
  a file such as `/etc/motd`.
- **Accessibility:** **Larger text** and **High contrast** are in the launcher
  (tap **Super** and type "larger" or "contrast"). Add `accessibility` to
  `[panels] columns` to show them as switches on screen too. The greeter
  remembers them for the next boot; they do not change anyone's session.
- **Lock screen:** `[lock]` decides what a locked Tileception session shows before
  it is unlocked: `show_media` for the player controls and
  `show_notification_count` for the number of new notifications. With both off,
  plugins' readings such as the indoor temperature stay hidden too. Locked
  sessions read this table too. Each person's `[lock]` in their own config can show more
  of their notifications ([lock screen notifications](configuration.md#lock-screen-notifications)),
  but not once `show_notification_count = false`.
- **Reduced motion:** `reduce_motion = true` replaces movement with fades: a
  wrong password no longer shakes the field, the launcher fades in without
  sliding, and the dots hold still while the password is checked. A locked
  Tileception session follows this setting, and also reduces motion when its
  own `animation_ms` is `0`.
- **Keyboard layouts:** with several layouts, such as `layout = "us,nl"` in
  `[keyboard]`, **Ctrl+Space** switches between them. Anyone can pick another
  layout from the bar on the login screen; the greeter remembers it for that
  person.
- **Num Lock:** the login screen starts with Num Lock the way it was last left
  there. Set `num_lock` in `[keyboard]` to `"on"` or `"off"` to always start it
  that way. Sessions have [their own setting](configuration.md#keyboard).

By default, Tileception sessions share their accent colour and wallpaper with
the greeter. To turn sharing off, set `share = false` in the existing `[greeter]`
section of your personal `~/.config/tileception/config.toml`. Shared
wallpapers are copied to `/var/cache/tileception-greeter`, so everyone using
this login screen can see them.

## Restore the previous login screen

From the repository root, run:

```sh
make uninstall-greeter
```

This restores the saved display manager and greetd configuration. Reboot to
complete the switch. While greetd is still running, `/usr/local/bin/tileception`
is kept; run `make uninstall-greeter` again after the reboot to remove it.

The greetd package and `/etc/tileception/greeter.toml` are kept. To remove that
configuration too, run `scripts/uninstall-greeter.sh --purge`, the script
behind `make uninstall-greeter`.

If there was no previous display manager, you are asked to enable another one
before the greeter is removed. If the graphical login is unavailable, switch
to a text console with **Ctrl+Alt+F3**, log in, and run the restore command there.
