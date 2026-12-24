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
| Configuration    | TOML, reloaded on save: `~/.config/tileception/config.toml`, overridden setting by setting by this computer's `hosts/<host name>.toml` and by a private `secrets.toml` (see [Where configuration lives](#where-configuration-lives)); bindings are key combinations mapped to commands. |
| Licensing        | Dropped. No trial or license code; updates use APT rather than an in-app updater.                                                                                                                                                            |
| Distribution     | Native `.deb` packages through `apt.tileception.space`, with CI publishing to a separate APT host backed by object storage and a CDN. The website and `/install` script deploy separately to the small OVH host.                             |
| File manager     | Thunar, recommended by `tileception-desktop`. On Ubuntu 26.04, Nautilus pulls in GNOME Shell and GDM, and GDM competes with greetd. The ISO removes Ubuntu's Nautilus along with GNOME Shell. Folders open in Thunar first, and in Nautilus where only Nautilus is installed. |
| App appearance   | Tileception signals light or dark mode through its portal backend (`color-scheme`). GTK3 ignores that, so the session also switches the GSettings `gtk-theme` key to its installed `-dark` variant and restores the previous value (`gtk_theme.rs`). `GTK_USE_PORTAL=1` is not used because it also moves GTK3 file dialogs to the portal and GTK3 waits on the portal at startup. |
| Memory           | Systemd drop-ins set `MemoryLow=256M` on `user.slice`, `user-.slice`, and `session-.scope` (shared across login sessions) to keep the compositor out of swap. Launched apps run in `app-tileception-*.scope` under `app.slice` (`systemd-run --user --scope`) so they don't consume that budget; the compositor, Xwayland, plugins, helpers, and power/lock commands stay in logind's session scope for polkit, session tracking, and backlight access. |

## Where configuration lives

Workstation sync ([#147](https://github.com/robinvandernoord/tileception/issues/147))
copies a store of files between computers. Its file layer should be able to
take one directory whole, without a list of exceptions that is wrong the day
a file is added. So each of Tileception's own files has one of four kinds,
and the kind decides the directory:

| Kind     | Meaning                                                               | Directory                                                   | Synced             |
| -------- | --------------------------------------------------------------------- | ----------------------------------------------------------- | ------------------ |
| Shared   | The same on every computer of one person.                             | `$XDG_CONFIG_HOME/tileception/`                             | Yes, whole         |
| Per host | Describes one computer: its hardware, its name.                       | `$XDG_CONFIG_HOME/tileception/hosts/<host name>.toml`       | Yes; read by one   |
| Secret   | Keys, tokens and passphrases, and addresses on one network.           | `$XDG_DATA_HOME/tileception/private/` (0700, files 0600)    | Never as it is     |
| State    | What Tileception remembers and can lose; caches it can fetch again.   | `$XDG_STATE_HOME/tileception/`, `$XDG_CACHE_HOME/tileception/` | Never           |

Rules that follow, for new code:

- Nothing secret and nothing that describes one computer is written beside
  `config.toml`. The config directory holds `config.toml` and `hosts/`, and
  nothing else.
- Per-host settings are files named after the host, not one `host.toml`. A
  single local file would have to be left out of every sync by a rule; files
  per host can all be synced, and each computer reads only its own. A
  computer set up from the store finds its settings when it was given the
  same host name, and none otherwise.
- Secrets go in the data directory, not the state directory: the Wizard's
  agent may read the state directory (the log, the exported guides) without
  asking, and may change the config directory.
- What Tileception itself remembers (orders, usage counts, grants) stays in
  the state directory even where it looks like a preference. A later step
  may promote some of it to settings; until then it is not synced.

### The three config files

`config_layers.rs` reads `config.toml`, then the host file, then
`private/secrets.toml`, each overriding the one before **setting by
setting**. A setting is `section.key`: `theme.accent`, `outputs."eDP-1"`,
`plugins.weather`, `lock.notification_apps`, or a whole top-level list such
as `rules`. A table under a section is one setting and is replaced whole, as
a monitor's `[outputs]` entry already replaces its connector's. Any setting
may be put in any of the files by hand, except a secret setting.

Secret settings are listed once, in `config_layers::SECRETS` (now only
`handoff.passphrase`). Everything that keeps a secret out of a synced or
readable place follows that list, so a new secret is one entry there:
`Files::write` puts a changed one into the secrets file and takes it out of
the other two, whichever file had it; `tileception config --host set` and
a Wizard edit of `config.toml` or the host file refuse one; the move at
startup takes it out of `config.toml` and the host file; the last-good copy
of `config.toml` in the state directory is written without it (and an older
copy is scrubbed at startup, as the Wizard may read that directory); and
Settings' text editors do not show it and put it back on applying. Messages
never quote it: a syntax error in the secrets file, or in a line of
`config.toml` that names a secret, gives the position only, and a message
about the combined settings has every value of the secrets file hidden.

Where a section is a table in one file and something else in another
(`theme = false` in `config.toml` under `[theme] font_size = 15` in the
host file), the table's settings are kept and the other is left out and
named, whichever file is lower: one mistake costs only itself.

The rest of Tileception sees one document. Settings, `tileception config`,
`tileception pair` and every other writer change that document, and
`Files::write` puts each setting back:

1. into the file that already has it (the highest, if several do);
2. else, by what it is (`home_layer`): `[outputs]`, `[touchscreens]`,
   `handoff.name` and `handoff.peers` into the host file, and
   `handoff.passphrase` into the secrets file;
3. else into `config.toml`.

A screen or touchscreen entry that `config.toml` has moves to the host file
when Tileception changes its value, and stays where it is until then: an
entry by monitor identity or `"*"` is portable and a legitimate shared
setting, and nothing but the passphrase move below rewrites a hand-edited
file at startup. A setting
taken out is taken out of every file, or a lower file would show through. A
`config.toml` without the other two files is read and written byte for byte
as before. Before anything is written, the files are combined again and
compared with the document, and nothing is written if a setting would come
out differently.

`[outputs]` stays per host although entries can be keyed by monitor identity
since 0.30: `position` describes the desk the monitor stands on, Settings
writes entries by connector unless asked otherwise, and `eDP-1` is a
different panel on each laptop.

A secret setting in `config.toml` or the host file is the one exception: it
is moved to the secrets file at startup (`Files::move_secrets`), before the
configuration is read, the host file's first as it is the one in effect. A secret in a file meant to be shared is worth one
rewrite of that file, and the owner chose the move over a warning. The
order makes it safe to stop anywhere and to run at every start: the secrets
file is written first (0600), and only then is the line taken out of
`config.toml`, with `toml_edit`, so the rest of the file keeps its bytes.
A move that stopped between the two is finished at the next start.

- A passphrase in the secrets file is never replaced. If the two differ,
  the secrets file wins, as in any merge, `config.toml` is left alone and
  a warning is logged at each start.
- A `config.toml` that is a symlink, or lies in a symlinked directory, is
  not rewritten: the atomic write would put a file where the link was and
  silently detach it from a dotfiles repository. One without write
  permission is left too: a rename in a writable directory could replace
  it, but the permission says it is not to be changed, and root would not
  be stopped by it otherwise. So is one whose replacement cannot be
  written. All get the copy in the secrets file and a warning at each
  start.
- A `config.toml` or secrets file that is not valid TOML stops the move
  with nothing changed.

The cost is for people who share `config.toml`. Each computer moves the
passphrase to its own secrets file at its next start, but one that first
starts after the line has left the shared file, or one on an older
version that reads only `config.toml`, has no passphrase until
`tileception pair <the words>` is run there. [Configuration](configuration.md#files-and-what-to-sync)
says so. A passphrase set through `tileception pair`, Settings or
`tileception config set` goes to the secrets file.

### Inventory

Who writes: **you** (by hand), **Settings** (the Settings window, `tileception
config`, `tileception pair`, `tileception-setup` and other commands that
change settings), **runtime** (the compositor, by itself).

| File                                                            | Holds                                                                                     | Written by            | Kind                    |
| --------------------------------------------------------------- | ----------------------------------------------------------------------------------------- | --------------------- | ----------------------- |
| `~/.config/tileception/config.toml`                             | Every setting and key binding                                                             | you, Settings, Wizard | shared                  |
| `~/.config/tileception/hosts/<host name>.toml`                  | Settings of one computer: `[outputs]`, `[touchscreens]`, `handoff.name`, `handoff.peers`, and any override made by hand | you, Settings | per host |
| `~/.local/share/tileception/private/secrets.toml`               | Settings that are secrets: `handoff.passphrase`, and what you move there, such as `[calendar] sources` with a token in the address | you, Settings | secret |
| `~/.local/share/tileception/private/home-devices.json`          | Smart home devices with their local keys and LAN addresses, and the Tuya Access Secret when a cloud use is on | Settings, `tileception home import`, runtime (addresses heard, startup refresh) | secret |
| `~/.local/share/tileception/plugins/*.toml`                     | Plugin manifests                                                                          | you, `plugins add`    | software (step 2)       |
| `~/.local/share/tileception/installed-plugins.toml`             | Which plugins `plugins add` installed, and from where                                     | runtime               | software (step 2)       |
| `~/.local/share/tileception/agents/`                            | Wizard agents downloaded from the ACP Registry                                            | runtime               | state (fetched again)   |
| `~/.local/share/tileception/xdg/`, `xdg-desktop-portal-wlr.sha256` | Files of a source installation                                                         | `install-session.sh`  | state (installed again) |
| `~/.local/state/tileception/tileception.log`, `.log.old`        | The session's log                                                                         | session               | state                   |
| `~/.local/state/tileception/config.last-good.toml`              | The last `config.toml` that loaded, without its secret settings (0600)                    | runtime               | state                   |
| `~/.local/state/tileception/layout.toml`                        | The layout for `general.restore_layout`                                                   | runtime               | state, per host         |
| `~/.local/state/tileception/handoff-machine-<port>`             | This computer's handoff id                                                                | runtime               | state, per host         |
| `~/.local/state/tileception/home-history.json`                  | Temperature and humidity samples                                                          | runtime               | state                   |
| `~/.local/state/tileception/doctor.toml`, `doctor-backups/`     | The Wizard's agent, model and mode; files from before its changes                         | runtime               | state                   |
| `~/.local/state/tileception/docs/`, `README.md`, `CHANGELOG.md`, `default-config.toml` | Guides exported for the Wizard                                     | runtime               | state (written again)   |
| `~/.local/state/tileception/typing.toml`, `shortcuts.toml`      | Programs allowed to type, and global shortcuts kept per program                           | runtime               | state, per host         |
| `~/.local/state/tileception/dashboard-layout.toml`, `plugin-order.toml`, `launcher-usage.toml`, `notification-mode.toml`, `duck`, `timers.json`, `recording.toml`, `gtk-theme.toml`, `updates-waiting`, `updates-last.log` | Arrangements, counts and choices remembered between sessions | runtime | state |
| `~/.local/state/tileception/plugins/<id>/`                      | A confined plugin's own folder                                                            | plugins               | state                   |
| `~/.cache/tileception/`                                         | Album art, the ACP Registry, recordings in progress, files dropped through handoff        | runtime               | cache                   |
| `$XDG_RUNTIME_DIR/tileception-*.sock`                           | Command sockets                                                                           | runtime               | gone at logout          |
| `/etc/tileception/greeter.toml`, `/var/lib/tileception-greeter/`, `/var/cache/tileception-greeter/` | The login screen's settings (root), its memory, and the cards sessions share with it | administrator, greeter, runtime | per host, system |

Files of other programs that Tileception writes (`~/.config/mimeapps.list`
from Settings > Default apps, `~/.local/share/applications` for edited
launcher entries, the GSettings `gtk-theme` key) belong to the desktop
settings layer of #147, not to this list.

`home-devices.json` moved whole. Apart from the readings chosen for a
device's history, everything in it comes from the Tuya cloud and is fetched
again by an import, so there is no intent of the user's to share. If a later
step wants a new computer to import unattended, the Access ID and Secret are
what to hand it, through the secret store rather than this file.

A device file from before, beside `config.toml`, is moved at startup
(`tileception_home::store::migrate`): hard-linked into place where that is
possible, else copied to a temporary file and linked into place, and only
then removed from the old place. A link fails where a file already is, so a
file in the private folder, even one an import writes while the move runs,
is never replaced; a rename would replace it. A `[home] devices` setting
naming the old default place, which the old default config showed, means
the default (`store::resolve`), for Settings, the bundled plugin and
`tileception home` alike. A link, or a file in a
linked config directory, is copied and left: its target may be a folder
other computers still read. The log says what happened, and warns on every
start while a file with device keys is still in the old place.

## Workstation software

Workstation sync (#147) keeps the software, config files and desktop settings
a workstation should have in a store. It lives in
`crates/tileception-workstation`, which knows nothing of the compositor:
programs run through the `Runner` of `tileception-updates` and system files are
looked up below a root folder, so every parser is tested on captured output.
Only the command and the Settings page will be in the `tileception` crate.

| In the store          | Holds                                                          |
| --------------------- | -------------------------------------------------------------- |
| `software/`           | declared software                                              |
| `home/`               | config files, as chezmoi's source folder                       |
| `desktop/dconf.toml`  | which dconf paths to sync, and the keys to leave out           |
| `desktop/<name>.ini`  | their values                                                   |
| `age-recipient.txt`   | the public key that encrypted files are encrypted to           |

What belongs to one machine is never in the store: the age key in
`$XDG_DATA_HOME/tileception/private/`, a git clone of the store in
`$XDG_DATA_HOME/tileception/store`, and what was last applied, with backups, in
`$XDG_STATE_HOME/tileception/workstation/`.

### Software

The store's `software/` folder has one file per install method, because
each method has its own way of asking what is installed and of installing:

| File                  | Declares                                                    | Installed means                                   |
| --------------------- | ----------------------------------------------------------- | ------------------------------------------------- |
| `apt.toml`            | `packages`, and `[[repositories]]` with URL, suite and key  | `apt-mark showmanual`; a `sources.list.d` file, written after its index was fetched |
| `snap.toml`           | `packages`, by name or `{ name, classic, channel }`         | `snap list`, without bases and content snaps      |
| `flatpak.toml`        | `apps`, by ID or `{ app, remote, branch }`, `remotes` (Flathub is added when needed), `user` | `flatpak list --app` from the declared remote and in the declared branch, `flatpak remotes`, both only for the installation `user` picks |
| `appimage.toml`       | `[[apps]]` with URL, SHA-256 and path                       | the file exists at that path                      |
| `tools.toml`          | `uv`, `cargo` (binstall), `npm`, `bun`, `go`                | each tool's own list; `go`'s bin folder           |
| `recipes/<name>.toml` | ordered steps: deb, archive, copy, link, run                | every step is done and its `check` paths exist    |
| `hosts/<host>.toml`   | `[ignore]` lists per kind, for this host only               |                                                   |

Items are named `<kind>:<name>` (`apt:git`, `flatpak:org.gimp.GIMP`,
`recipe:t3`). Drift compares the wanted items with the installed ones per
kind: *missing* items are installed by the plan, in the store's order, so a
repository comes before its packages; *extra* items, installed but not
declared, are answered with **adopt**, which adds the item to the store
file so every machine gets it, with what installing it again needs (a snap's
confinement and channel, a Flatpak app's remote and branch), or **ignore**, which adds it to this host's
ignore list. Both edit the files with `toml_edit`, keep their comments, and
lock the folder from reading to replacing, so edits at once on one machine
all survive. Items that need more than can be asked (an AppImage's URL, a
recipe, an app from a Flatpak remote the store does not declare) are adopted
by hand. Extras are not reported for apt repositories and Flatpak remotes,
which every machine has plenty of, nor for recipes.

A method that cannot be asked (its program is missing) has nothing
installed: its wanted items stay missing and drift names the error, so a
fresh machine tries to install them and reports what failed. Applying runs
every action and does not stop at the first failure. What failed is still
missing in the next drift: something only counts as installed once its last
step succeeded, which is why a recipe's `run` step must name what it
`creates`. A recipe runs the steps that are not done, or all of them when a
`check` path is missing that none of those makes; a deb is then reinstalled,
because apt does not unpack a version it already has. dpkg keeps the package's
configuration files as the administrator left them, edited or deleted; only a
deleted one that `check` names is put back, from the deb. If a `check` path is
still missing after the steps, the recipe is reported as failed. A Flatpak app that
came from another remote than the declared one is reinstalled from that one, and
keeps its data. The first package in a plan
refreshes every apt index before it installs, since a fresh image has none;
a refresh that fails does not stop the install. Root commands run
through `sudo -n` unless the caller is root.

Recipes cover software that spans methods. T3 is the first, kept as a test
fixture in `tests/store/`: an archive unpacked in `/opt`, a command-line link,
a wrapper script, and its state folders (kept on this machine and never
synced) apart from its leftover folders (reported by drift). State folders can
hold live databases, checkouts and login tokens. Copying those while the app
runs can corrupt them, and a git remote would keep a token in its history.

### Config files

`FileLayer` (`apply`, `status`, `capture`) is all the rest of the crate knows
of config files; chezmoi is behind it, in `files/chezmoi.rs`. It runs with its
own configuration, state, source and destination, so it never meets a chezmoi
setup the user has. It has to be installed; a missing one is an error.

Every file has three versions: the store's, this machine's, and the one last
applied here. The last one says which side changed:

| Changed             | Apply                                              | Capture                       |
| ------------------- | -------------------------------------------------- | ----------------------------- |
| only in the store   | writes it                                          | leaves it                     |
| only here           | skips and reports it                               | takes it                      |
| on both sides       | skips and reports it                               | refuses it                    |
| never applied here  | saves a copy of what is there, then replaces it    | refuses it when named         |

One file that fails does not stop the others. Applying never deletes a file
because the store no longer has it, or because the store's version became
empty, which chezmoi takes as a deletion: that is reported as failed. A change
of permissions in the store counts as a change there. Files are compared with
the umask of the first run on a machine, so that a shell with another umask
than the desktop session does not make them look changed. Writing also takes
away what the current umask does: a file written under a stricter one gets
fewer permissions, and `umasks.toml` in Tileception's state notes its umask to
compare it with from then on. Later runs do not widen such a file. Capturing
one that is `0600` marks it as private in the store. The names of files in the
store cannot say more than that: one that only its group may read (`0640`) is
an ordinary file there. Capturing it notes a umask that matches its
permissions, so it keeps them on this machine. Another machine does not know
them and gives the file those of an ordinary one, normally `0644`. Only single
files that are named are added to the store, never a folder as a whole; a
settings file inside a state folder can still be named. The private folder,
Tileception's state and the store itself are refused, also through a link.
chezmoi's check for plaintext secrets stops a file from being added
unencrypted. Later changes to a file that is
already in the store are not checked, because chezmoi's `re-add` cannot.

Recipes stay the only way for a store to run commands. Scripts, externals and
modify scripts are not used, and templates that call `output`, `outputList` or
`exec` are refused before chezmoi reads them. So is `includeTemplate`, which
fills in any file, also one that was not checked; the `template` action, which
only takes files from `.chezmoitemplates`, does the same job. Other templates work, but a
change to the file they make has to be put in the template by hand.

### Encrypted files

`Secrets` says how to decrypt and encrypt, so that KeePassXC can become a
second source. `AgeKey` is the only one now: a key file with mode 0600, handed
to a machine once, after which nothing has to ask for a password. Files are
encrypted to the public key in the store. A machine whose key does not belong
to that one cannot encrypt, since the others could not read the result, and
without a key the ordinary files still apply. An existing key is never
replaced, and a new one is only made for a store that has none. Errors never
quote a key.

### Desktop settings

The dconf paths in `desktop/dconf.toml` are compared per key, by the same rules
as config files. A value can be spelled in several ways, so the store's values
go through a temporary database (`dconf compile`) and are compared as dconf
prints them. Keys that the store does not have are never reset, except that
a reset on one machine is captured by removing the key from the store.
`gtk-theme` is best left out: Tileception switches it with the light or dark
style.

### Transport

The store is a folder that the user's own tool syncs, or a clone of a
self-hosted git remote. Sending commits, puts the commits on top of the
remote's and pushes. A git conflict is undone and reported with its files, and
nothing is ever pushed by force. git cannot ask for anything while it runs, and
credentials in a URL are left out of errors.

Syncthing, Nextcloud and Dropbox keep a conflict copy when a file changed on two
machines at once. `receive` updates the store and refuses it while there are
any, listing them all. It returns the `Received` that applying software, files
and desktop settings each require, and each refuses another store than the
received one. A synced folder can change after that, so each of them looks for
conflict copies again before it starts. Applying software reads the store and plans by itself, so a plan
made elsewhere cannot be run and the check cannot be skipped. Capturing and
sending refuse conflict copies too; sending through git looks again after the
rebase, before it pushes.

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
  tileception-workstation/ # workstation sync: declared software, recipes, drift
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
