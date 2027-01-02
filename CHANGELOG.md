# Changelog

The release notes with screenshots are on [tileception.space/changelog](https://tileception.space/changelog/).

<!-- next-version-placeholder -->

## v0.35.0 (2027-01-02)

### Features
* **home:** make the smart home an installable plugin (#268)
* **input:** remember Num Lock across restarts (#270)

### Fixes
* **copy:** clarify runtime and plugin messages
* **config:** keep the permissions of config.toml when a setting changes (#268)
* **render:** redraw a screen after the display driver rejects a frame (#265)

### Performance
* **render:** stop drawing a still screen ten times a second (#216)
* **outputs:** reuse memory when copying frames between GPUs (#235)
* **capture:** reuse the texture and damage of screen sharing streams (#234)
* **handoff:** read back only what changed of a shared window (#233)
* **handoff:** update a remote window's buffer in place (#232)
* **handoff:** speed up video conversion and reuse tile buffers (#239)

### Documentation
* **copy:** clarify project and plugin documentation

## v0.34.0 (2026-12-24)

### Features
- **settings:** allow navigating directly to search result headings
- **game-mode:** detect games across more engines and launchers
- **input:** add two-finger touchscreen scrolling in terminals
- **gaming:** respect Xwayland keyboard grabs for games

### Fixes
- **game-mode:** stop blocking on Xwayland; distinguish games from remote desktops
- **wizard:** clear entered API keys when exiting the login prompt
- **media:** cap concurrent cover art downloads
- **media:** deduplicate queued cover art downloads
- **handoff-web:** re-send page dimensions when promoted to a screen
- **frost:** release scratch textures on mode changes and window close
- **doctor:** release images attached to answers on `/clear`
- **handoff-web:** release memory from large video frames
- **apps:** cap the icon lookup cache
- **media:** cap requested cover art URL tracking
- **duck:** cap the speech bubble tail cache
- **handoff:** drop tracked page sizes when a browser closes
- **gaming:** press `Super+Caps Lock` once to release shortcut grabs

### Performance
- **text:** store only standard lines at exact dimensions for hit testing
- **text:** reuse shaped lines while dragging selections

### Documentation
- tighten wording across comments and docs
- **game-mode:** document weak-signal requirements and non-blocking conditions
- **game-mode:** document game detection rules
- switch crate READMEs to `cargo-plane` commands
- document the single root workspace
- **gaming:** clarify that only game keyboard grabs apply
- **gaming:** document X11 keyboard grab handling

## v0.33.0 (2026-12-23)

### Features
* **settings:** Plugins can now add their own pages to the Settings sidebar so you can configure them directly in the UI.
* **plugins:** Plugins can now show on-screen display (OSD) cards, ring looping alarms until dismissed, and expose panel commands; the bundled Bluetooth plugin now supports `bt` in the launcher and `tileception msg plugin bluetooth` commands.
* **dashboard:** Dashboard, panel, and launcher cards can now display images, and dashboard items follow your bar chip order once reordered.
* **launcher:** Unified plugin and built-in launcher row layouts for a consistent look across sources.

### Fixes
* **performance:** Reduced idle CPU wakeups and moved slow work off the compositor's main thread—including icon decoding, launcher folder path completion, Xwayland `DISPLAY` export, `copy-image` reads, and Wizard file reads—to prevent input and frame stutters.
* **wizard & media:** Kept the desktop responsive when a Wizard agent, media player, sound server, or D-Bus connection hangs by detaching stopped workers and timing out stalled connections.
* **handoff:** Faster recovery when a browser screen stops reaching your machine (such as a phone freezing on a lossy network), while keeping the link alive during large pastes, slow downloads, and cached web client updates.
* **notifications:** Downscaled large notification images to preview size on arrival and decoded them without locking notification state, cutting memory use and avoiding bar frame drops.
* **clipboard:** Preserved copied images when clipboard persistence is enabled and prevented slow image reads from overwriting newer clipboard entries.
* **ipc:** Made `tileception msg` connections non-blocking so slow or stalled clients cannot freeze the compositor, and reported truncated replies instead of silently succeeding.
* **settings:** Refreshed Settings when app icons finish decoding or sound previews finish playing, and fixed applying pending drafts on plugin pages.
* **pointer:** Ignored circular mouse motion during shake-to-find by default, and added `shake_max_size` and `circle_max_size` options under `[pointer]` to cap cursor growth.
* **apps:** Fixed a race where app `.desktop` file changes made during a scan could be missed.
* **cli:** Added a migration hint pointing to `tileception msg plugin bluetooth` when running the removed `bluetooth` command.

### Documentation
* **configuration:** Clarified how plugin settings pages save changes separately from `config.toml`, and documented plugin capabilities and `[pointer]` shake limits.
* **architecture:** Documented how browser Handoff detects stalled connections without dropping slow downloads or large pastes.
* **handoff-web:** Documented headless Chromium touch testing for web handoff.

## v0.32.0 (2026-12-20)

### Features
* **ui:** add shared popover interactions
* **computer:** enable Wizard and agents to use the computer
* **handoff:** add web-based handoff

### Fix
* **copy:** improve interface wording and singular counts

### Documentation
* **tileception:** update user and developer documentation

## v0.31.0 (2026-12-10)

### Features

- **portal:** preserve desktop app IDs in launch scopes
- **outputs:** match output settings by monitor identity (#159)
- **bar:** add auto-hide option for the built-in bar
- **desktop:** follow appearance and use Thunar on the ISO
- **memory:** protect the compositor from app memory pressure

### Fixes

- **notifications:** hide buttons of closed notifications in the history
- **cursor:** share cursor cache across outputs and evict unused scales
- **outputs:** disambiguate twin monitors, align display order, and clamp cross-screen drags
- **portal:** key interpreted portal callers by script path
- **gtk_theme:** coalesce theme updates and keep restore records on failure
- **portal:** avoid truncating long app IDs in launch scopes
- **cursor:** keep cursor themes loaded per output scale
- **bar:** cap card zoom duration

### Documentation

- **displays:** explain monitor identity settings

## v0.30.0 (2026-12-07)

### Features

- **wizard:** uninstall Wizard-managed agent downloads directly from the agent picker with inline confirmation
- **greeter:** support full text editing (caret movement, selection, and clipboard paste) and consistent button styling in the login and lock screens
- **plugins:** accept `plugin` alongside `plugins` and command aliases (`install`, `uninstall`, `delete`, `upgrade`), with clearer launcher hints
- **updates:** show packages updated alongside uvenv tools

### Fixes

- **render:** downscale minimized window and saved-view previews with box filtering so small thumbnails and text stay legible
- **minimap:** open and close the bar minimap faster on hover (matching tooltip speed)
- **dialogs:** return focus to the previous split-screen area when a dialog closes
- **updates:** keep unchecked uvenv app updates in the list instead of dropping them

### Performance

- **text:** bound text and icon caches with two-generation eviction to cap memory growth without full-cache redraw spikes
- **windows:** refresh the foreign toplevel list only when windows open, close, move outputs, or change metadata

## v0.29.0 (2026-12-03)

### Features

- **pinning:** support edge moves, adjacent pins, and resizing
- allow pinning windows in place during zoom (#151)

### Fix

- **notifications:** style mode switch as a card

## v0.28.1 (2026-11-30)

### Fix

- **dashboard:** place media and launcher cards below the panel by default again

### Documentation

- **usage:** explain dashboard placement and hiding

## v0.28.0 (2026-11-30)

### Features

- **doctor:** export architecture documentation
- **dashboard:** add media cards and align items to the home grid
- **dashboard:** add resizable items and improve layout

### Fixes

- **portals:** start each backend independently
- **greeter:** install and remove the settings polkit policy
- **portals:** recover portal backends at session startup

### Documentation

- **architecture:** move design decisions out of the roadmap
- **troubleshooting:** explain dialogs that fail to open

## v0.27.0 (2026-11-29)

### Features

- **outputs:** mirror one screen on another, for a projector or presentation
- **lock:** add a digital rain backdrop to the lock and login screens
- **greeter:** change login screen settings with `tileception greeter`
- **input:** let wheel bindings send a key or a longer scroll
- **split:** let floating windows reach over neighbouring areas
- **tray:** scroll over a tray icon to control its app
- **pointer:** grow the cursor when you shake it
- **dashboard:** show up to 64 cards per plugin

### Fixes

- **outputs:** recover screens after sleep and hotplug, and keep their layout
- **apps:** handle apps whose desktop entry starts them through a shell, such as Steam

### Performance

- **wallpaper:** load wallpapers in the background, per screen
- **lock:** stop redrawing a still lock screen at every refresh

## v0.26.0 (2026-11-22)

### Features

- **notifications:** add notification modes and sounds
- **game-mode:** add game mode and frame presentation timing
- **wizard:** improve agent discovery and copy selection

### Fixes

- **screenshot:** wait for captured frame to be written
- **greeter:** center shared wallpapers on smaller screens
- **game-mode:** handle window switching while gaming
- **doctor:** restore message drafts after path entry
- **settings:** reconcile stale editor drafts after undo
- **screenshot:** drop captures after command timeouts
- **scanout:** report presentation feedback across queued frames
- **greeter:** refit shared wallpapers to screen size
- **settings:** keep invalid config files editable
- **copy:** clarify interface labels and guidance
- **packaging:** set default apps for Tileception sessions

### Performance

- **settings:** lay out overview cards with a responsive grid
- **windows:** redraw built-in windows by damaged regions

## v0.25.0 (2026-11-21)

### Features

- **screencast:** let apps share screens and supported windows (26.04+)
- **greeter:** arrange people as window-style tiles
- **input:** manage windows with touchpad gestures
- **session:** expand the greeter and lock screen
- **plugins:** add dashboard isolation and agent tools

### Fixes

- **installer:** preserve user-owned portal and greetd config
- **doctor:** restrict tweak mode to bundled plugin tools
- **screencast:** isolate portal choices and pause streams while locked
- **setup:** repair PAM integration for kept greeter
- **session:** reuse the desktop SSH agent
- **portal:** prefer Tileception settings backend

### Documentation

- **screencast:** document portal and protocol requirements

## v0.24.0 (2026-11-20)

### Feature

- **updates:** manage release tracks and restore switched-off sources

### Fix

- **release:** guard ISO publishing and clarify apt errors

## v0.23.2 (2026-11-19)

### Fix

- **iso:** detect installable Ghostty packages

## v0.23.1 (2026-11-19)

### ISO

- Set Ghostty as default terminal on 26.04+

## v0.23.0 (2026-11-19)

### Features

- **zoom:** present selected areas full-screen
- **render:** add per-window blur support
- **updates:** support uvenv tools and plugin setup
- **touchpad:** support disabling touchpad with external mouse

### Fixes

- **notifications:** keep sliding bar controls clickable
- **updates:** make review the primary popover action
- **input:** sync keyboard lock lights with seat state
- **session:** restart portal backends after compositor restart
- **plugins:** install private repositories over ssh

## v0.22.0 (2026-11-18)

### Features

- **snip:** annotate feedback screenshots and record audio
- **panels:** add keyboard focus to card actions
- **updates:** make firmware discovery opt-in
- **wizard:** rename Doctor and add a pop-out window

### Fix

- **auth:** clarify how password prompts handle secrets

### Documentation

- **guides:** update Wizard, Snip and plugin instructions

## v0.21.1 (2026-11-18)

### Packaging

- **deb:** build packages for supported Debian and Ubuntu releases (including non-LTS)
- **iso:** let desktop setup proceed while snaps seed

## v0.21.0 (2026-11-17)

### Features

- **plugins:** install and manage plugins from GitHub
- **config:** support resilient config loading and rotating wallpapers
- **capture:** add area screenshots, annotations, and recording

### Fixes

- **config:** preserve external spawn commands in legacy binds
- **doctor:** prioritize send button pointer target

### Documentation

- **screenshots:** document area capture controls

## v0.20.0 (2026-11-16)

### Features

- **inject:** add scroll input command
- **settings:** support smooth scrolling in menus
- **compositor:** support shortcut inhibition and Ptyxis

### Fixes

- **udev:** refresh modes when display resolution changes
- **media:** provide a valid PipeWire PulseAudio cookie
- **xwayland:** handle client maximize requests

### Documentation

- **doctor:** bundle ISO documentation
- **iso:** add Ubuntu installer guide

## v0.19.1 (2026-11-15)

### Documentation

- **release:** generate changelog after release
- **website:** keep zoom snap points at their intended levels

## v0.19.0 (2026-11-13)

### Features

- **settings:** confirm close and follow config changes
- **calendar:** show and browse ical events
- **plugins:** add plugins with tileception msg
- **handoff:** route input across mismatched screens
- **smart-home:** add configurable reading history
- **greeter:** support reduced motion
- **bluetooth:** show device kinds in icons
- **desk:** add Super+D peek and plugin dashboard

### Fixes

- **plugins:** reject unsendable plugin arguments
- **desk:** remove tiled drag-to-float target

## v0.18.0 (2026-11-13)

### Features

- **notifications:** add keyboard navigation to notification panel
- **smart-home:** manage device imports and cloud options in settings
- **battery:** accept more theme colours for thresholds
- **doctor:** give the agent release history
- **feedback:** add optional screenshot attachments
- **updates:** show live mirror test progress
- **updates:** support Linux Mint update management
- **website:** refresh Tileception site icons
- **session:** show Tileception logo in fastfetch
- **updates:** add multi-source update management

### Fixes

- **handoff:** avoid overwriting files with duplicate names
- **greeter:** keep sessions with an empty TryExec
- **notify:** preserve caller-supplied replacement IDs
- **power:** suspend when the lock is switched off
- **apps:** ignore empty TryExec values
- **apps:** honor default associations regardless of group order
- **calc:** evaluate percentages of powers correctly
- **windows:** keep requested size within layout slot
- **xwayland:** offset window placement by output origin
- **fastfetch:** show text logo and system modules
- **settings:** read shared Wayland keymaps from offset zero
- **updates:** fit update window controls to narrow areas
- **floats:** keep floating windows inside their area
- **ui:** center badge labels by their visible ink
- **clipboard:** paste arbitrary X11 selection types

### Documentation

- **smart-home:** document settings-based device setup
- **usage:** explain feedback screenshots

## v0.17.0 (2026-11-12)

### Features

- **wallpaper:** reload images when files change
- **outputs:** restore windows when displays return

## v0.16.1 (2026-11-11)

### Fix

- **session:** keep the SSH agent socket stable

## v0.16.0 (2026-11-11)

### Features

- **updates:** run package tasks through a polkit helper
- **updates:** preview and manage package transactions
- **theme:** add configurable primary button styles
- **ui:** unify button styling and accent treatment
- **text-input:** unify field editing and pointer selection

### Fixes

- **ui:** refine accent highlights and focus styling
- **updates:** preserve apt package state and refresh scans
- **launcher:** place submit button beside lone prompt field

### Documentation

- **updates:** explain transaction previews and maintenance

## v0.15.0 (2026-11-10)

### Features

- **calc:** expand offline unit conversions
- **plugins:** add interactive launcher prompts
- **timers:** add bundled timers and alarms
- **plugins:** add launcher cards
- **panel:** allow rearranging plugin blocks
- **updates:** add APT update manager
- **network:** add NetworkManager controls and Settings page

### Fixes

- **floating:** keep floating windows visible and on top
- **settings:** keep a section in place when Settings edits it
- **input:** end a drag when the button is released over a panel
- **state:** exit fullscreen before focusing a new window
- **handoff:** preserve pause state across session locks
- **layout:** do not panic resizing between two squeezed tiles

### Documentation

- **plugins:** document launcher cards and timers

## v0.14.1 (2026-11-10)

### Fixes

- **paste:** keep handoff pipes in blocking mode
- **render:** fit size-capped windows to the output (#63)

## v0.14.0 (2026-11-10)

### Features

- **tools:** add direct cargo-plane binary fallback
- **doctor:** use agents that are already installed
- **doctor:** add /report to send feedback from Doctor
- **clipboard:** ship the persistence helper
- **plugins:** support reloads/rediscover via `msg`
- **plugins:** stream launcher search results

### Fixes

- **launcher:** complete a bare "~" to the home folder
- **install:** report cargo-plane download failures clearly
- **duck:** schedule redraws around animation changes
- **doctor:** restart an agent that does not stop when asked
- **settings:** stop scaling the Settings window twice

### Documentation

- **config:** clarify defaults and add configuration examples

## v0.13.0 (2026-11-08)

### Features

- **settings:** manage default applications
- **greeter:** show session logos
- **plugins:** add bar chips and bundled Bluetooth controls
- **bluetooth:** add device controls and reconnect support
- **plugins:** add bundled plugins and panel resources
- **plugins:** add shared plugin host
- **smart-home:** add guided device setup in settings
- **gestures:** make navigation follow touchpad input

### Fixes

- **terminal:** honor terminal and MIME application preferences
- **session:** enable Secret Service integration for desktop apps

### Performance

- **build:** speed up development installs

### Documentation

- **plugins:** document bundled and panel plugins

## v0.12.0 (2026-11-07)

### Features

- **feedback:** add issue preview and confirmation
- **launcher:** add executable plugin support
- **displays:** add output previews and responsive Settings
- **doctor:** add permission modes and document export
- **website:** improve metadata and favicon assets
- **compositor:** add feedback and notification commands
- **settings:** host Settings in an in-process Wayland client
- **outputs:** add proportional screen-edge crossing
- **settings:** add native settings screens
- **settings:** add interactive settings panel

### Fixes

- **outputs:** improve display configuration and transformed input
- **feedback:** improve form editing and review flow
- **launcher:** improve plugin lifecycle and action results
- **doctor:** resync agent permission mode before prompts
- **displays:** handle output preview state

### Documentation

- **plan:** record settings panel progress

## v0.11.0 (2026-11-07)

### Features

- new `frost` theme
- **handoff:** carry colour picks across screens and machines
- **duck:** support copy, cut, and paste in the question field
- **compositor:** add launcher tools and keyboard notification actions
- **clipboard:** add configurable clipboard persistence
- **home:** add Tuya smart home controls and diagnostics (#16)
- **bar:** improve notification badge and calendar popup
- **input:** add key repeat and greeter text selection

### Fix

- **setup:** detect config-capable tileception binary

### Documentation

- **usage:** describe colour pick handoff
- **doctor:** document smart home approvals
- **workflow:** document text fields and future plans

## v0.10.0 (2026-11-02)

### Features

- **outputs:** split screens into independent areas
- **outputs:** resize and persist split screen areas
- **split-screen:** extend saved views and minimap across areas
- **minimap:** add interactive layout map

### Documentation

- **split-screen:** document saved views across areas
- **plan:** update release status and outline screen splitting

## v0.9.0 (2026-11-02)

### Features

- **handoff:** improve cross-machine window handling with multi-output support, Xwayland screen stand-ins, X11 overlays, remote dialogs, and clipboard file transfers
- **handoff:** improve input forwarding, keyboard state synchronization, and selection sharing across machines
- **release:** publish Debian prereleases to the `pre` component
- **screensaver:** honor D-Bus idle inhibitors
- **power:** add scheduled wake support
- **portal:** support KeePassXC auto-type

### Fixes

- **bar:** suppress GL driver errors in error notifications
- **remote-desktop:** resolve non-dumpable session executables
- **render:** display X11 overlays over fullscreen windows

### Documentation

- **handoff:** document headless handoff testing
- **README:** add promotional video

## v0.8.1 (2026-10-29)

### Fixes

- **setup:** unlock keyrings through greetd PAM
- **greeter:** write greeter logs to a file

### Documentation

- **plan:** outline machine handoff

## v0.8.0 (2026-10-29)

### Features

- **commands:** report image cache usage
- **setup:** add guided desktop and greeter setup
- **greeter:** add layout picker and richer login panels
- **doctor:** bundle user guides for the assistant
- **shell:** support positioning the built-in bar at the bottom
- **greeter:** add login screen setup and testing commands
- **greeter:** add login screen and setup tools
- **session:** share the SSH agent with graphical apps

### Fixes

- **greeter:** restore the previous greetd configuration
- **screenshot:** ask before saving or copying captures
- **render:** synchronize frames and cursor callbacks
- **ui:** improve launcher and compact-screen controls

### Documentation

- **usage:** update setup and feature guides
- info about new greeter config options
- **project:** add user guides and refresh project information
- tweaked planned greeter design

## v0.7.0 (2026-10-18)

### Feature

- **tray:** add StatusNotifier icons to the built-in bar

### Fix

- **autostart:** launch XDG desktop entries at session start

### Documentation

- **greeter:** add interactive design prototype
- **install:** plan guided setup flow
- **build:** document cargo-plane setup and builder workflows

## v0.6.0 (2026-10-18)

### Feature

- **duck:** add interactive screenshot assistant

### Fixes

- **focus:** defer keyboard focus until initial configure
- **event-loop:** flush client events promptly
- **shapes:** reuse stable elements across frames

### Documentation

- **scale:** explain fractional screen scaling

## v0.5.0 (2026-10-17)

### Features

- **cli:** add help and version output
- **doctor:** add copy and run controls to code blocks
- **compositor:** add input gestures and power management

### Fixes

- **windows:** handle maximize requests after initial configure
- **acp:** support Bun as an npx runner

### Documentation

- **project:** refresh architecture and roadmap

## v0.4.0 (2026-10-17)

### Features

- **packaging:** manage the apt keyring as a package
- **launcher:** support per-app launch arguments

### Documentation

- **plan:** update packaging and launcher progress

## v0.3.0 (2026-10-17)

### Features

- **shell:** add smart launcher and built-in top bar
- **tileception:** add HiDPI and fractional output scaling

### Documentation

- **plan:** record launcher and top bar implementation
- **plan:** record HiDPI scaling implementation

## v0.2.0 (2026-10-16)

### Features

- **overlays:** respect overlay surfaces across panels and input
- **packaging:** add Debian sid package support
- **launcher:** support clipboard paste and media change notices
- **doctor:** add agent login, image, and session controls
- **session:** add login screen badge
- **doctor:** add ACP-powered setup assistant
- **desktop:** add configurable shell and compositor integrations
- **media:** add built-in volume, brightness, and playback controls
- **windows:** add minimize and restore support
- **windows:** keep slightly oversized tiled windows live
- **portal:** serve desktop appearance settings

### Fixes

- **website:** use relative paths for local previews
- **dbus:** pass session variables to activation environment
- **compositor:** harden media controls and window handling
- **launcher:** show home when no windows remain in the layout
- **floats:** expand floating windows when their content grows
- **wayland:** support dmabuf screencopy and wait for active seat

### Documentation

- **plan:** record launcher and app launch proposals
- **plan:** propose top bar and smarter launcher
- **plan:** mark media controls implemented
- **website:** label releases as alpha

## v0.1.0 (2026-10-16)

### Features

- **release:** publish Debian packages and add apt installer
- **website:** add site and deployment workflow
- **packaging:** add Debian package builds
- **ui:** refresh compositor surfaces and interactions
- **power:** enable suspend by default
- **layout:** support exact selection framing and local splits
- **power:** make suspend opt-in for resume testing
- **session:** integrate built-in desktop features
- **notify:** add private D-Bus notification service
- **auth:** add Linux PAM authentication crate
- **apps:** add desktop application and icon index
- **compositor:** add Tide theme, text, wallpaper, and power menu
- **tileception:** add Wayland compositor and layout engine

### Fixes

- **release:** verify published Debian package downloads
- **launcher:** use compositor clipboard transfers

### Documentation

- **project:** document layout, clipboard, and suspend updates
- **session:** document built-in desktop features
