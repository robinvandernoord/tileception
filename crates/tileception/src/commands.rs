//! The command language shared by key bindings and `tileception msg`.
//!
//! A command is one line: a verb and its arguments, such as `go 3`,
//! `move left` or `spawn firefox --new-window`.

use tileception_core::Dir;

use crate::{Tileception, input::Action};

/// `tileception msg network ...`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NetworkCommand {
    /// Opens or closes the card.
    Card,
    Status,
    /// Switches Wi-Fi on or off; `None` flips it.
    Wifi(Option<bool>),
    Disconnect,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Action(Action),
    /// Runs a shell command line.
    Spawn(String),
    /// Prints the layout tree.
    Tree,
    /// Lists outputs, or targets one for focus/window movement.
    Outputs,
    FocusOutput(String),
    MoveOutput(String),
    /// Drops the focused window at a screen point, as a mouse drag would.
    Drop(f64, f64),
    /// Saves what is on screen to a PNG file.
    Screenshot(std::path::PathBuf),
    /// Saves what one screen shows to a PNG file, a mirror too.
    ScreenshotOutput(String, std::path::PathBuf),
    /// Puts a PNG file on the clipboard.
    CopyImage(std::path::PathBuf),
    /// Puts text on the clipboard.
    CopyText(String),
    /// Asks which screen or window to share, from the portal's choices
    /// (see [`crate::share_pick`]); answered once one is picked.
    PickSource(String),
    /// Picks a colour from the screen with a magnifier and copies it.
    PickColour,
    /// Gives the newest popup with buttons the keyboard, or gives it back.
    AnswerNotification,
    /// A key pressed while a popup has the keyboard (not available as text).
    NotificationKey(u32, crate::config::Mods),
    /// A key pressed while picking a colour (not available as text).
    ColourPickKey(u32, crate::config::Mods),
    /// Picks an area of the screen to copy, save, draw on or record; stops
    /// a recording.
    Capture,
    /// A key pressed while picking an area (not available as text).
    ShotKey(u32, crate::config::Mods),
    /// Saves or copies a finished recording (from its notification).
    KeepRecording(crate::shot::record::Keep),
    ReloadConfig,
    /// Shows another picture from the wallpaper folder.
    NextWallpaper,
    /// Rescans plugin manifests and restarts their workers without editing config.
    ReloadPlugins,
    /// Installs a plugin from a GitHub repository (`owner/repo[@rev]`).
    AddPlugin(String),
    /// Updates one installed plugin, or all of them.
    UpdatePlugins(Option<String>),
    RemovePlugin(String),
    /// Sets a plugin up again: its setup prompt in the launcher, else its
    /// `configure` in a terminal.
    ConfigurePlugin(String),
    /// Lists the plugins installed from repositories.
    InstalledPlugins,
    /// Ends a screen lock whatever the locker does: the way out when a locker
    /// is stuck, from a console (Ctrl+Alt+F3) as the same user.
    Unlock,
    /// A key pressed while the power menu is open (not available as text).
    PowerMenuKey(u32),
    /// A key pressed in the feedback confirmation.
    FeedbackKey(u32, crate::config::Mods),
    /// Process launcher input after Smithay releases its keyboard lock.
    LauncherKey(u32, crate::config::Mods),
    Settings,
    SettingsKey(u32, crate::config::Mods),
    /// Replaces the window selection with these ids (empty clears it).
    Select(Vec<tileception_core::WindowId>),
    /// Volume, brightness and media players; these also work while locked.
    Media(crate::media::Control),
    /// The smart home devices, with the command's text for the plugin.
    Home(crate::home::HomeCommand, String),
    /// Calls a plugin's tool with JSON arguments.
    Plugin {
        plugin: String,
        tool: String,
        arguments: serde_json::Value,
    },
    /// Folds or unfolds a plugin's panel block, switches views or selects a row.
    PluginPanel {
        plugin: String,
        command: crate::panel::PanelCommand,
    },
    /// Writes `[plugins.<id>]` for a command to config.toml.
    PluginAdd(crate::plugins::Add),
    /// Prints the battery's charge and the border colour it gives.
    Battery,
    /// Lists tray entries; debug entries can be added or replaced by count.
    Tray,
    /// Prints how much the image caches hold.
    Caches,
    /// Lists the dashboard's items, removes one or brings removed ones back.
    Dashboard(Vec<String>),
    TrayDebug(Option<usize>),
    /// Slides out the strip of minimized windows for a moment.
    ShowMinimized,
    /// Opens or closes the doctor panel, or asks it a question.
    Doctor(Option<String>),
    /// Pretend input, for scripted tests (headless or nested only).
    Inject(crate::inject::Inject),
    /// Computer use: observe the screen, or run a list of actions.
    Computer(crate::computer::ComputerCommand),
    /// Makes this ACP Registry agent the doctor's.
    DoctorUse(String),
    /// How much the doctor's agent may do without asking.
    DoctorMode(crate::doctor_policy::Mode),
    /// For `tileception doctor-mcp`: the tools a plugin offers Doctor's
    /// agent, for the agent session holding this token.
    DoctorTools {
        token: String,
        plugin: String,
    },
    /// For `tileception doctor-mcp`: calls a plugin's tool for Doctor's
    /// agent once Doctor's permission mode allows it.
    DoctorCall {
        token: String,
        plugin: String,
        tool: String,
        arguments: serde_json::Value,
    },
    /// A key pressed while the doctor panel has the keyboard (not available as text).
    DoctorKey(u32, crate::config::Mods),
    /// Lets the rubber duck out, or puts it away.
    Duck,
    /// Switches game mode for the focused window, or says whether it is on.
    GameMode(crate::game::GameModeCommand),
    /// Switches or pauses the night light, or says what it is doing.
    NightLight(crate::night_light::NightLightCommand),
    /// Opens a pre-filled GitHub issue in the browser, with this title.
    Feedback(String),
    /// A key pressed while the duck's question has the keyboard (not available as text).
    DuckKey(u32, crate::config::Mods),
    /// The network card, Wi-Fi and the network's status.
    Network(NetworkCommand),
    /// A key for the open popover's field (not available as text).
    PopoverKey(u32, crate::config::Mods),
    /// A key pressed while the notification panel has the keyboard (not available as text).
    NotificationPanelKey(u32, crate::config::Mods),
    /// Tells applications to use their dark or light style, until the
    /// config is next loaded.
    ColourScheme(crate::theme::ColourScheme),
    /// Sharing with other machines.
    Handoff(crate::handoff::HandoffCommand),
    /// Pending updates, kernels and release upgrades.
    Updates(crate::updates::UpdatesCommand),
    /// Presses and lets go of a key for the window with the keyboard.
    SendKey(String),
    /// Scrolls the window under the pointer by wheel notches.
    SendScroll(f64),
    /// A key pressed in the password prompt or the Updates window (not available as text).
    UpdatesKey(u32, crate::config::Mods),
}

/// What `tileception msg --help` prints. Every verb here must parse (a test
/// checks), so add new commands here too.
pub const HELP: &str = "\
Usage: tileception msg <command> [args...]

Sends one command to the running Tileception and prints its reply. Key
bindings in config.toml use the same commands. The socket is
$TILECEPTION_SOCKET, else the one for $WAYLAND_DISPLAY, else the only one
running. A reply starting with \"error\" exits with status 1.

Inspecting:
  tree                      print the layout tree, with window ids, selection,
                            lock and display-sleep status
  outputs                   list screens, positions, scales and the active screen
  focus-output <name>       direct input and desktop bindings to this screen
  move-output <name>        move the focused/selected windows to this screen
  battery                   print battery charge and its border colour
  plugin bluetooth status   list Bluetooth adapters and paired devices
  plugin bluetooth command {\"text\": \"on\"}
                            turn Bluetooth on. Other text values are off,
                            connect <name>, disconnect <name> or reconnect
  network status            print the wired connection and the Wi-Fi networks
  tray                      list visible tray entries and the configured limit
  caches                    print the image caches' sizes and texture memory
  dashboard                 list the welcome screen's dashboard items
  dashboard hide <item>     remove an item from the dashboard
  dashboard show <item>|all bring removed items back
  tray debug [n]            add one debug entry, or set n debug entries (0 clears)
  volume                    print outputs, inputs, levels and the media player
  media                     print the last-played player's status
  screenshot <file.png>     save a screenshot
  screenshot --output <name> <file.png>
                            save what one screen shows, a mirror too

Windows:
  terminal                  open the terminal beside the focused window
  spawn <command line>      run a shell command (also: exec)
  close                     close the focused window
  focus <dir>               frame the neighbouring space (dir: left, right,
                            up, down; also plain left, right, up, down)
  move <dir>                move the focused window past its neighbour
  resize <dir> <px>         move the divider next to the focused window
  toggle-split              stack the focused row, or lay the column side by side
  cycle [next|prev]         focus the next or previous window
  float                     float the focused window above the layout, or dock it
  pin                       pin the focused or selected windows to the
                            screen's edge, or unpin them
  desktop-size              show the focused or selected windows 1280 pixels
                            wide, scaled down into narrower tiles (again: off)
  fullscreen                cover the screen with the focused window
  game-mode [on|off|status] let Super keys reach the focused window (no
                            argument toggles)
  minimize                  take the focused or selected windows out of the layout
  restore [window-id]       put the last minimized window (or this one) back
  show-minimized            slide out the strip of minimized windows for a moment
  select [window-id...]     replace the selection (no ids clears it)
  group                     group the selection
  next-tab                  next tab in the focused tile
  prev-tab                  previous tab in the focused tile
  drop <x> <y>              drop the focused window at a screen point, like a drag
  send-key <key>            press a key for the focused window without the
                            held modifiers, such as send-key Page_Down
  send-scroll <notches>     scroll the window under the pointer by wheel
                            notches (down when positive), without modifiers

Views:
  overview                  show overview of all windows (Esc or click to exit)
  step-in [pointer]         zoom one level in, toward the focus or the pointer
  step-out                  zoom one level out
  maximize                  maximize the focused window (run again to restore)
  back                      go to the previous view
  forward                   go to the next view
  save <1-9>                save the current view in a slot
  go <1-9>                  go to a saved view
  desktop                   hide all windows, or restore them
  minimap                   open or close the map of the whole tree in the bar
  network                   open or close the network card in the bar
  network wifi [on|off]     switch Wi-Fi on or off (toggles without on or off)
  network disconnect        leave the Wi-Fi network

Shell:
  launcher                  open the launcher
  settings                  open or close Settings (asks about unapplied changes)
  notifications             open the notification list
  notifications clear       clear the history and dismiss every popup
  answer-notification       focus the newest actionable notification with the
                            keyboard (arrows/numbers + Enter to pick, Esc to cancel)
  do-not-disturb [on|off]    toggle do not disturb, or switch it on or off
  notification-mode [sound|silent|dnd] [for|until <time>]
                            set notification mode (or cycle to the next if
                            omitted), e.g. dnd for 1h, silent until 18:00
  lock                      lock the screen (see lock_command)
  unlock                    force-unlock the session (for use from a console)
  power-menu                lock, log out, suspend, restart or power off
  copy-image <file.png>     put a PNG on the clipboard
  copy-text <text>          put text on the clipboard
  pick-colour               pick a colour from the screen and copy it as hex
                            (also: pick-color)
  snip                      pick an area to copy, save, draw on or record;
                            while recording, stop
  colour-scheme <s>         dark, light or default, until the config is reloaded
                            (also: color-scheme)
  night-light [on|off|pause|resume|status]
                            warm the screens, or stop until the schedule's next
                            change (no argument toggles)
  next-wallpaper            switch to the next wallpaper in the folder
  wizard                    open or close the Wizard (also: doctor)
  wizard ask <question>     ask the Wizard about your setup
  wizard use <agent>        pick its agent by ACP Registry id (e.g. claude-acp)
  wizard mode <mode>        set permission mode: ask, config, or yolo
  duck                      let the rubber duck out, or put it away
  feedback [title]          preview and confirm a new GitHub feedback issue
                            then edit in the browser (needs a GitHub account)
  handoff                   machines sharing this mouse and keyboard
  handoff edge [machine] <output> <side>
                            place a machine at an edge (left, right, top,
                            bottom), as dragging its card there does
  handoff dismiss [machine] stop sharing with a machine, or decline it
  handoff retry [machine]   share again with those declined or stopped before
  handoff resume            share again after a lock paused it
  handoff home              bring input back (also Ctrl+Super+Escape)
  handoff reclaim [machine] bring this machine's windows back from others
  handoff mirror [machine]  show a Tileception computer's screen in a window
                            omit the name if only one computer is connected
  handoff unmirror [machine]
                            close a mirror window, optionally by computer name
  handoff unwatch [name]    stop all mirror viewers or a named computer or browser
                            name an extending browser to stop it too
  handoff browsers          list paired browsers, and which mirror this screen
  handoff mode <browser> mirror|extend
                            mirror this screen in a browser, or extend onto it
  handoff pairing mirror|extend
                            set the mode for the browser waiting for a pairing code
  handoff forget <browser>  unpair a browser
  computer observe [JSON]   list windows and capture a screenshot by default
                            skip the screenshot with {\"image\": false}
  computer act JSON         run actions and report the resulting screen
  computer check            check whether computer use is allowed and ask if needed
  computer stop             stop computer use and revoke access
  updates                   list pending updates and other maintenance tasks
  updates check             refresh the package lists (asks for your password)
  updates install [security|package...]
                            install every update, the security updates or
                            the named ones
  updates open [page]       open the Updates window: available, kernels,
                            release or history
  updates show              open or close the card under the bar's chip
  updates kernels           list kernels: running, fallback, old, available
  updates clean             remove old kernels and leftover kernel packages
  updates autoremove        remove packages that are no longer needed
  updates repair            finish interrupted dpkg operations and fix broken
                            dependencies
  updates log               print the output log from the last update task
  updates upgrade           start the release upgrade in a terminal
  reload                    reload config.toml
  vt <n>                    switch to virtual terminal n
  quit                      end the session
  restart                   restart Tileception in the current session
                            (closes open windows)

Sound, light and media:
  volume up|down [n]        change the output volume by n percent (or the step)
  volume set <n>            set it; a bare percentage works too (volume 40)
  volume mute [on|off|toggle]
  volume output|input <n>   use device n from the plain `volume` list
  mic up|down|set|mute ...  the same for the microphone
  brightness up|down|set .. the screen's backlight
  media <what>              play-pause, play, pause, next, previous or stop

Smart home ([home] in config.toml):
  home                      list the devices with their state
  home why <name>           why a device is unreachable, and what to check
  home on|off|toggle <name> switch a light, plug or air conditioner
  home brightness <name> <n>  dim a light to n percent
  home colour <name> <n>    colour temperature, 0 (warm) to 100 (cool)
  home target <name> <deg>  an air conditioner's target temperature
  home mode <name> <mode>   auto, cool, heat, dry or fan
  home fan <name> <speed>   auto, quiet, low, mid, high or strong
  home all-off              switch off every light and plug
  home enable|disable       switch the [home] block on or off in config.toml

Plugins:
  plugins reload            rediscover manifests and restart plugins without changing config
  plugins add <owner/repo>  install a plugin from GitHub with uv, then set it up
  plugins list              plugins installed from repositories
  plugins configure <id>    run a plugin's setup, in the launcher or a terminal
  plugins update [id]       update one installed plugin, or all of them
  plugins remove <id>       run a plugin's uninstall and remove it
  plugin add [--id <id>] [--bar] <command> [args...]
                            set a plugin up: write [plugins.<id>] to
                            config.toml, which starts it; the id comes from
                            the command's name unless given, and --bar shows
                            its chips in the bar
  plugin <id> <tool> [json] call a plugin's tool with a JSON object of
                            arguments and print its answer, such as
                            plugin home toggle {\"device\": \"Lamp\"}
  plugin <id> panel fold|unfold
  plugin <id> panel view <title>
  plugin <id> panel select <row>
                            fold or unfold the plugin block in the notification
                            panel, switch views, or select a row by ID or
                            title to show its level bars

Simulated input (headless or nested only):
  pointer <x> <y>           move the pointer
  motion <dx> <dy>          move pointer relatively by dx, dy (crosses to
                            handoff-linked machines)
  click [x y] [left|right|middle]
  press [left|right|middle] press and hold a mouse button (for dragging); pair
                            with release
  release [left|right|middle]
  scroll <notches> [horizontal]
                            scroll the mouse wheel (negative scrolls up, or
                            left with horizontal)
  key <combo> [hold <ms>]   press a key (e.g. Return or Super+slash),
                            optionally holding for <ms>
  keydown <key>             hold a key down (keydown Alt, then press and
                            motion: an Alt+drag)
  keyup <key>               release a held key
  type <text>               type text
  gesture <name>            such as Swipe3Left, Super+Pinch2In or TouchEdgeTop
  touch <x> <y> [x2 y2]     tap, or drag to the second point
  touch down|move <finger> <x> <y>
                            press or move a numbered finger
  touch up <finger>         lift a numbered finger

While the screen is locked only tree, screenshot, reload, unlock, vt,
battery and the sound, light and media commands work.
";

/// `<plugin id> <tool> [json object]`, as `plugin` takes it.
pub(crate) fn tool_call(rest: &str) -> Result<(String, String, serde_json::Value), String> {
    let mut parts = rest.trim().splitn(3, char::is_whitespace);
    let plugin = parts.next().filter(|plugin| !plugin.is_empty()).ok_or("plugin needs a plugin id and a tool")?;
    let tool = parts.next().ok_or("plugin needs a tool after the plugin id")?;
    let arguments = match parts.next().map(str::trim).filter(|json| !json.is_empty()) {
        Some(json) => serde_json::from_str::<serde_json::Value>(json)
            .ok()
            .filter(serde_json::Value::is_object)
            .ok_or("plugin arguments must be a JSON object, such as {\"device\": \"Lamp\"}")?,
        None => serde_json::json!({}),
    };
    Ok((plugin.into(), tool.into(), arguments))
}

/// Parses `plugin` and `plugins` subcommands.
///
/// Known [`Verb`] subcommands manage plugins; for `plugin`, any other first
/// argument is parsed as `<plugin-id> <tool> [args]`.
///
/// [`Verb`]: crate::plugins::Verb
fn plugins_command(noun: &str, rest: &str, args: &[&str]) -> Result<Command, String> {
    use crate::plugins::Verb;
    let Some((word, tail)) = args.split_first() else {
        return Err(if noun == "plugin" { "plugin needs a plugin id and a tool".into() } else { PLUGINS_USAGE.into() });
    };
    match (Verb::parse(word), tail) {
        (Some(Verb::Reload), []) => Ok(Command::ReloadPlugins),
        (Some(Verb::List), []) => Ok(Command::InstalledPlugins),
        (Some(Verb::Update), []) => Ok(Command::UpdatePlugins(None)),
        (Some(Verb::Update), [plugin_id]) => Ok(Command::UpdatePlugins(Some((*plugin_id).into()))),
        (Some(Verb::Remove), [plugin_id]) => Ok(Command::RemovePlugin((*plugin_id).into())),
        (Some(Verb::Configure), [plugin_id]) => Ok(Command::ConfigurePlugin((*plugin_id).into())),
        (Some(Verb::Add), []) => Err(format!("{noun} {word} requires owner/repo or a command to register")),
        // Treat non-absolute `owner/repo` arguments as GitHub repositories; local
        // commands must use an absolute path or explicit flags.
        (Some(Verb::Add), [source])
            if !source.starts_with('/') && crate::plugin_install::Source::parse(source).is_ok() =>
        {
            Ok(Command::AddPlugin((*source).into()))
        }
        (Some(Verb::Add), command) => crate::plugins::Add::parse(command).map(Command::PluginAdd),
        (Some(_), _) => Err(PLUGINS_USAGE.into()),
        (None, [panel, ..]) if noun == "plugin" && *panel == "panel" => {
            let after = rest.trim_start().strip_prefix(*word).unwrap_or_default().trim_start();
            let after = after.strip_prefix("panel").unwrap_or_default();
            let command = crate::panel::PanelCommand::parse(after)?;
            Ok(Command::PluginPanel { plugin: (*word).into(), command })
        }
        (None, _) if noun == "plugin" => {
            let (plugin, tool, arguments) = tool_call(rest)?;
            Ok(Command::Plugin { plugin, tool, arguments })
        }
        (None, _) => Err(PLUGINS_USAGE.into()),
    }
}

const PLUGINS_USAGE: &str =
    "plugins expects reload, list, add <owner/repo>, update [id], remove <id>, or configure <id>";

pub fn parse(line: &str) -> Result<Command, String> {
    let line = line.trim();
    let (verb, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = rest.trim();
    let args: Vec<&str> = rest.split_whitespace().collect();
    let slot = || -> Result<usize, String> {
        args.first()
            .and_then(|arg| arg.parse::<usize>().ok())
            .filter(|number| (1..=9).contains(number))
            .ok_or_else(|| format!("{verb} needs a slot from 1 to 9"))
    };
    let dir = || -> Result<Dir, String> {
        match args.first().copied() {
            Some("left") => Ok(Dir::Left),
            Some("right") => Ok(Dir::Right),
            Some("up") => Ok(Dir::Up),
            Some("down") => Ok(Dir::Down),
            _ => Err(format!("{verb} needs left, right, up or down")),
        }
    };
    let action = match verb {
        "" => return Err("empty command".into()),
        "tree" => return Ok(Command::Tree),
        "outputs" if args.is_empty() => return Ok(Command::Outputs),
        "focus-output" | "move-output" => {
            let [name] = args.as_slice() else { return Err(format!("{verb} needs one output name")) };
            return Ok(if verb == "focus-output" {
                Command::FocusOutput((*name).into())
            } else {
                Command::MoveOutput((*name).into())
            });
        }
        "show-minimized" => return Ok(Command::ShowMinimized),
        "send-key" => return crate::send::parse_key(rest).map(Command::SendKey),
        "send-scroll" => return crate::send::parse_scroll(rest).map(Command::SendScroll),
        "handoff" => return crate::handoff::parse(&args).map(Command::Handoff),
        "reload" => return Ok(Command::ReloadConfig),
        "next-wallpaper" => return Ok(Command::NextWallpaper),
        "plugin" | "plugins" => return plugins_command(verb, rest, &args),
        "unlock" => return Ok(Command::Unlock),
        "battery" => return Ok(Command::Battery),
        "updates" => return crate::updates::parse(&args).map(Command::Updates),
        "bluetooth" => {
            return Err("`bluetooth` has moved. Use `tileception msg plugin bluetooth status` or \
                        `tileception msg plugin bluetooth command '{\"text\": \"on\"}'`."
                .into());
        }
        "network" => {
            return match args.as_slice() {
                [] => Ok(Command::Network(NetworkCommand::Card)),
                ["status"] => Ok(Command::Network(NetworkCommand::Status)),
                ["wifi"] | ["wifi", "toggle"] => Ok(Command::Network(NetworkCommand::Wifi(None))),
                ["wifi", "on"] => Ok(Command::Network(NetworkCommand::Wifi(Some(true)))),
                ["wifi", "off"] => Ok(Command::Network(NetworkCommand::Wifi(Some(false)))),
                ["disconnect"] => Ok(Command::Network(NetworkCommand::Disconnect)),
                _ => Err("network takes no arguments, status, wifi [on|off] or disconnect".into()),
            };
        }
        "caches" => return Ok(Command::Caches),
        "dashboard" => return Ok(Command::Dashboard(args.iter().map(|arg| arg.to_string()).collect())),
        "tray" => {
            return match args.as_slice() {
                [] => Ok(Command::Tray),
                ["debug"] => Ok(Command::TrayDebug(None)),
                ["debug", count] => count
                    .parse::<usize>()
                    .ok()
                    .filter(|parsed| *parsed <= 1000)
                    .map(|parsed| Command::TrayDebug(Some(parsed)))
                    .ok_or_else(|| "tray debug needs a count from 0 to 1000".into()),
                _ => Err("tray takes no arguments or debug [n]".into()),
            };
        }
        "select" => {
            let ids = args
                .iter()
                .map(|id_text| {
                    id_text
                        .parse::<u64>()
                        .map(tileception_core::WindowId)
                        .map_err(|_| "select needs numeric window ids".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Command::Select(ids));
        }
        "volume" | "mic" | "brightness" | "media" => return crate::media::parse(verb, &args).map(Command::Media),
        "home" => return crate::home::parse(rest).map(|command| Command::Home(command, rest.trim().to_string())),
        "settings" if rest.is_empty() => return Ok(Command::Settings),
        // The Wizard was called the Doctor; its old name still works.
        "wizard" | "doctor" => {
            // Whole words only: "wizard user" is not "wizard use r".
            let (sub, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let tail = tail.trim();
            return match sub {
                "tools" | "call" => {
                    let (token, rest) = tail.split_once(char::is_whitespace).unwrap_or((tail, ""));
                    if token.is_empty() {
                        return Err(format!("doctor {sub} is for Doctor's agent"));
                    }
                    let token = token.to_string();
                    if sub == "tools" {
                        let plugin = rest.trim();
                        if plugin.is_empty() || plugin.contains(char::is_whitespace) {
                            return Err("doctor tools needs a plugin id".into());
                        }
                        return Ok(Command::DoctorTools { token, plugin: plugin.into() });
                    }
                    let (plugin, tool, arguments) = tool_call(rest)?;
                    Ok(Command::DoctorCall { token, plugin, tool, arguments })
                }
                "mode" => crate::doctor_policy::Mode::parse(tail)
                    .map(Command::DoctorMode)
                    .ok_or_else(|| format!("wizard mode takes ask, config or yolo, not {tail:?}")),
                "use" if tail.is_empty() => Err("wizard use needs an agent id from the ACP Registry".into()),
                "use" => Ok(Command::DoctorUse(tail.to_string())),
                "ask" if tail.is_empty() => Err("wizard ask needs a question".into()),
                "ask" => Ok(Command::Doctor(Some(tail.to_string()))),
                "" => Ok(Command::Doctor(None)),
                _ => Err(format!(
                    "wizard takes no arguments, \"ask <question>\", \"use <agent>\" or \"mode <mode>\", not {rest:?}"
                )),
            };
        }
        "pointer" | "motion" | "click" | "press" | "release" | "scroll" | "key" | "keydown" | "keyup" | "type"
        | "gesture" | "touch" => {
            return crate::inject::parse(verb, rest).map(Command::Inject);
        }
        "computer" => return crate::computer::parse(rest).map(Command::Computer),
        "colour-scheme" | "color-scheme" => {
            return crate::theme::ColourScheme::parse(rest).map(Command::ColourScheme);
        }
        "spawn" | "exec" => {
            if rest.is_empty() {
                return Err("spawn needs a command".into());
            }
            return Ok(Command::Spawn(rest.to_string()));
        }
        "screenshot" => {
            if rest.is_empty() {
                return Err("screenshot needs a file name".into());
            }
            if let Some(named) = rest.strip_prefix("--output") {
                let (name, path) = named.trim_start().split_once(char::is_whitespace).unwrap_or((named.trim(), ""));
                let path = path.trim();
                if name.is_empty() || path.is_empty() {
                    return Err("screenshot --output needs a screen and a file name".into());
                }
                return Ok(Command::ScreenshotOutput(name.into(), path.into()));
            }
            return Ok(Command::Screenshot(rest.into()));
        }
        "pick-source" => {
            if rest.is_empty() {
                return Err("pick-source needs the choices".into());
            }
            return Ok(Command::PickSource(rest.to_string()));
        }
        "copy-text" => {
            if rest.is_empty() {
                return Err("copy-text needs some text".into());
            }
            return Ok(Command::CopyText(rest.to_string()));
        }
        "copy-image" => {
            if rest.is_empty() {
                return Err("copy-image needs a PNG file".into());
            }
            return Ok(Command::CopyImage(rest.into()));
        }
        "drop" => {
            let coords: Vec<f64> = args.iter().filter_map(|arg| arg.parse().ok()).collect();
            let [x_pos, y_pos] = coords[..] else { return Err("drop needs x and y".into()) };
            return Ok(Command::Drop(x_pos, y_pos));
        }
        "answer-notification" if rest.is_empty() => return Ok(Command::AnswerNotification),
        "answer-notification" => return Err(format!("answer-notification takes no arguments, not {rest:?}")),
        "pick-colour" | "pick-color" if rest.is_empty() => return Ok(Command::PickColour),
        "pick-colour" | "pick-color" => return Err(format!("pick-colour takes no arguments, not {rest:?}")),
        "snip" if rest.is_empty() => return Ok(Command::Capture),
        "snip" => return Err(format!("snip takes no arguments, not {rest:?}")),
        "duck" if rest.is_empty() => return Ok(Command::Duck),
        "game-mode" => return crate::game::parse(&args).map(Command::GameMode),
        "night-light" => return crate::night_light::parse(&args).map(Command::NightLight),
        "duck" => return Err(format!("duck takes no arguments, not {rest:?}")),
        "feedback" => return Ok(Command::Feedback(rest.to_string())),
        "quit" => Action::Quit,
        "restart" => Action::Restart,
        "terminal" => Action::Spawn,
        "close" => Action::Close,
        "overview" => Action::Overview,
        "step-in" => match args.first().copied() {
            None => Action::StepIn,
            Some("pointer") => Action::StepInPointer,
            Some(other) => return Err(format!("step-in takes no arguments or \"pointer\", not {other:?}")),
        },
        "cycle" => match args.first().copied() {
            None | Some("next") => Action::Cycle(true),
            Some("prev") => Action::Cycle(false),
            Some(other) => return Err(format!("cycle takes next or prev, not {other:?}")),
        },
        "toggle-split" => Action::ToggleSplit,
        "resize" => {
            let direction = dir()?;
            let pixels: f64 =
                args.get(1).and_then(|arg| arg.parse().ok()).ok_or("resize needs a direction and pixels")?;
            match direction {
                Dir::Right => Action::Resize(pixels, 0.0),
                Dir::Left => Action::Resize(-pixels, 0.0),
                Dir::Down => Action::Resize(0.0, pixels),
                Dir::Up => Action::Resize(0.0, -pixels),
            }
        }
        "step-out" => Action::StepOut,
        "focus" => Action::Neighbour(dir()?),
        "left" => Action::Neighbour(Dir::Left),
        "right" => Action::Neighbour(Dir::Right),
        "up" => Action::Neighbour(Dir::Up),
        "down" => Action::Neighbour(Dir::Down),
        "move" => Action::Move(dir()?),
        "back" => Action::Back,
        "forward" => Action::Forward,
        "maximize" => Action::Maximize,
        "desktop" => Action::ToggleDesk,
        "float" => Action::ToggleFloat,
        "pin" => Action::TogglePin,
        "desktop-size" => Action::DesktopSize,
        "fullscreen" => Action::Fullscreen,
        "lock" => Action::Lock,
        "power-menu" => Action::PowerMenu,
        "launcher" => Action::Launcher,
        "notifications" => match args.first().copied() {
            None => Action::Notifications,
            Some("clear") => Action::ClearNotifications,
            Some(other) => return Err(format!("notifications takes no arguments or \"clear\", not {other:?}")),
        },
        "do-not-disturb" => match args.first().copied() {
            None | Some("toggle") => Action::DoNotDisturb(None),
            Some("on") => Action::DoNotDisturb(Some(true)),
            Some("off") => Action::DoNotDisturb(Some(false)),
            Some(other) => return Err(format!("do-not-disturb takes on, off or toggle, not {other:?}")),
        },
        "notification-mode" => {
            use crate::notification_mode::{Mode, Until};
            let mode = match args.first().copied() {
                None | Some("next") => None,
                Some(name) => Some(
                    Mode::parse(name)
                        .ok_or_else(|| format!("notification-mode takes sound, silent, dnd or next, not {name:?}"))?,
                ),
            };
            let until = match args.get(1..).unwrap_or_default() {
                [] => Until::Off,
                ["for" | "until", time @ ..] if mode.is_some() && !time.is_empty() => {
                    let time = time.join(" ");
                    Until::parse(&time)
                        .ok_or_else(|| format!("cannot read {time:?} as a time, such as 45m or 18:00"))?
                }
                _ => return Err("notification-mode takes a mode, then \"for\" or \"until\" and a time".into()),
            };
            Action::NotificationMode(mode, until)
        }
        "minimap" => Action::Minimap,
        "group" => Action::Group,
        "minimize" => Action::Minimize,
        "restore" => match args.first() {
            None => Action::Restore(None),
            Some(id_text) => Action::Restore(Some(tileception_core::WindowId(
                id_text.parse().map_err(|_| "restore takes no arguments or a window id".to_string())?,
            ))),
        },
        "next-tab" => Action::NextTab,
        "prev-tab" => Action::PrevTab,
        "save" => Action::SaveView(slot()?),
        "go" => Action::RecallView(slot()?),
        "vt" => {
            let number = args.first().and_then(|arg| arg.parse::<i32>().ok()).ok_or("vt needs a number")?;
            Action::Vt(number)
        }
        other => return Err(format!("unknown command {other:?}")),
    };
    Ok(Command::Action(action))
}

impl Tileception {
    /// Runs a command; the reply is for `tileception msg`.
    pub fn execute(&mut self, command: Command) -> Result<String, String> {
        // Scripts may type on Tileception's own lock screen and greeter:
        // pretend input only works nested or headless, never on a real session.
        let typing = self.draws_lock_screen() && matches!(command, Command::Inject(_));
        if self.is_locked()
            && !typing
            && !matches!(
                command,
                Command::Unlock
                    | Command::Tree
                    | Command::Outputs
                    | Command::Screenshot(_)
                    | Command::ScreenshotOutput(..)
                    | Command::ReloadConfig
                    | Command::Action(Action::Vt(_))
                    | Command::Media(_)
                    | Command::Battery
                    | Command::Handoff(crate::handoff::HandoffCommand::Status)
            )
        {
            return Err("session is locked".into());
        }
        match command {
            Command::Action(action) => self.run(action),
            Command::Spawn(line) => self.spawn("sh", &["-c".to_string(), line]),
            Command::Tree => return Ok(crate::ipc::describe(self)),
            Command::Outputs => return Ok(self.outputs_status()),
            Command::FocusOutput(name) => {
                let area = self.area_named(&name).ok_or_else(|| format!("unknown output {name:?}"))?;
                self.activate_area(&area);
                self.on_motion(self.pointer, (self.now() * 1000.0) as u32);
            }
            Command::MoveOutput(name) => {
                let area = self.area_named(&name).ok_or_else(|| format!("unknown output {name:?}"))?;
                let windows = if self.selection.windows.is_empty() {
                    vec![self.world.focus().ok_or("nothing is focused")?]
                } else {
                    self.selection.windows.iter().copied().collect()
                };
                for window in windows {
                    self.move_window_to_area(window, &area, false)?;
                }
                self.activate_area(&area);
                self.force_keyboard_focus_sync();
            }
            Command::ShowMinimized => self.peek_minimized(),
            Command::SendKey(key) => self.send_key(&key)?,
            Command::SendScroll(notches) => self.send_scroll(notches),
            Command::Screenshot(path) => self.screenshot(path),
            Command::ScreenshotOutput(name, path) => self.screenshot_output(&name, path)?,
            Command::CopyImage(path) => self.copy_image(path)?,
            Command::CopyText(text) => self.copy_text(text),
            Command::PickSource(choices) => return self.pick_source(&choices),
            Command::PickColour => self.pick_colour(),
            Command::AnswerNotification => self.answer_notification(),
            Command::NotificationKey(sym, mods) => self.notification_key(sym, mods),
            Command::ColourPickKey(sym, mods) => self.colour_pick_key(sym, mods),
            Command::Capture => self.capture(),
            Command::ShotKey(sym, mods) => self.shot_key(sym, mods),
            Command::KeepRecording(keep) => self.keep_recording(keep),
            Command::ReloadConfig => self.reload_config()?,
            Command::NextWallpaper => {
                if self.wallpaper_rotation_folder().is_none() {
                    return Err("the wallpaper is not a folder".into());
                }
                self.rotate_wallpaper(true);
            }
            Command::ReloadPlugins => {
                self.reload_plugins()?;
                return Ok("Plugin rediscovery started\n".into());
            }
            Command::AddPlugin(source) => return self.plugin_add(&source),
            Command::UpdatePlugins(plugin_id) => return self.plugin_update(plugin_id.as_deref()),
            Command::RemovePlugin(plugin_id) => return self.plugin_remove(&plugin_id),
            Command::ConfigurePlugin(plugin_id) => return self.plugin_configure(&plugin_id),
            Command::InstalledPlugins => return Ok(crate::plugin_install::listing()),
            Command::Unlock => self.force_unlock(),
            Command::Media(control) => return self.media_command(control),
            Command::Home(command, text) => return self.home_command(command, &text),
            Command::Plugin { plugin, tool, arguments } => return self.plugin_command(&plugin, &tool, arguments),
            Command::PluginPanel { plugin, command } => return self.panel_command(&plugin, command),
            Command::PluginAdd(add) => return self.add_plugin(add),
            Command::Battery => return Ok(self.battery_status()),
            Command::Tray => return Ok(self.tray_status()),
            Command::Caches => return Ok(self.cache_status()),
            Command::Dashboard(args) => return self.dashboard_command(&args),
            Command::TrayDebug(count) => return Ok(self.tray_debug(count)),
            Command::Doctor(None) => self.toggle_doctor(),
            Command::Doctor(Some(question)) => self.ask_doctor(&question),
            Command::DoctorKey(sym, mods) => self.doctor_key(sym, mods),
            Command::DoctorUse(agent_id) => self.use_doctor_agent(agent_id),
            Command::Inject(input) => self.inject(input)?,
            Command::Computer(command) => return self.computer(command),
            Command::DoctorMode(mode) => self.set_doctor_mode(mode),
            Command::DoctorTools { token, plugin } => return self.doctor_tools_command(&token, &plugin),
            Command::DoctorCall { token, plugin, tool, arguments } => {
                return self.doctor_call_command(&token, plugin, tool, arguments);
            }
            Command::Duck => self.toggle_duck(),
            Command::GameMode(command) => return self.game_mode_command(command),
            Command::NightLight(command) => return self.night_light_command(command),
            Command::Feedback(title) => self.send_feedback(&title),
            Command::FeedbackKey(sym, mods) => self.feedback_key(sym, mods),
            Command::DuckKey(sym, mods) => self.duck_key(sym, mods),
            Command::Network(command) => return self.network_command(command),
            Command::PopoverKey(sym, mods) => {
                self.chip_popover_key(sym, mods);
            }
            Command::NotificationPanelKey(sym, mods) => self.notification_panel_key(sym, mods),
            Command::PowerMenuKey(sym) => self.power_menu_key(sym),
            Command::LauncherKey(sym, mods) => self.launcher_key(sym, mods),
            Command::Settings => self.toggle_settings(),
            Command::SettingsKey(sym, mods) => self.settings_key(sym, mods),
            Command::Handoff(command) => return self.handoff_command(command),
            Command::Updates(command) => return self.updates_command(command),
            Command::UpdatesKey(sym, mods) => {
                if self.password_prompt.is_some() {
                    self.password_prompt_key(sym, mods);
                } else if self.updates_window_focused() {
                    self.updates_window_key(sym, mods);
                }
            }
            Command::ColourScheme(scheme) => {
                self.theme.colour_scheme = scheme;
                self.update_appearance();
            }
            Command::Select(ids) => {
                if ids.iter().any(|window_id| !self.world.contains_window(*window_id)) {
                    return Err("select contains an unknown window id".into());
                }
                self.selection.windows = ids.into_iter().collect();
            }
            Command::Drop(x_pos, y_pos) => {
                let win = self.world.focus().ok_or("nothing is focused")?;
                let now = self.now();
                let view = self.world.view(now);
                let target = self
                    .world
                    .drop_target(tileception_core::Point::new(x_pos, y_pos), win, view)
                    .ok_or("no target there")?;
                self.world.apply_drop(win, target, now);
                self.apply_layout();
                self.persist_layout();
                return Ok(format!("{target:?}\n"));
            }
        }
        Ok("ok\n".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_lists_only_real_commands() {
        let verbs: Vec<&str> = HELP
            .lines()
            .filter(|line| line.starts_with("  ") && !line.starts_with("   "))
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        assert!(verbs.len() > 50, "help lists {} commands", verbs.len());
        for verb in verbs {
            if let Err(err) = parse(verb) {
                assert!(!err.starts_with("unknown"), "help lists {verb:?}: {err}");
            }
        }
    }

    #[test]
    fn plugins_commands_and_their_errors() {
        assert_eq!(parse("plugins add a/b"), Ok(Command::AddPlugin("a/b".into())));
        assert_eq!(parse("plugins update"), Ok(Command::UpdatePlugins(None)));
        assert_eq!(parse("plugins update odoo"), Ok(Command::UpdatePlugins(Some("odoo".into()))));
        assert_eq!(parse("plugins remove odoo"), Ok(Command::RemovePlugin("odoo".into())));
        assert_eq!(parse("plugins configure odoo"), Ok(Command::ConfigurePlugin("odoo".into())));
        assert_eq!(parse("plugins list"), Ok(Command::InstalledPlugins));
        assert!(parse("plugins add").is_err());
        assert_eq!(parse("plugins frobnicate").map(drop), Err(PLUGINS_USAGE.into()));
        // Errors speak of ids in words, not of variable names.
        assert_eq!(parse("plugin"), Err("plugin needs a plugin id and a tool".into()));
        assert_eq!(parse("plugin home"), Err("plugin needs a tool after the plugin id".into()));
        assert_eq!(parse("wizard use"), Err("wizard use needs an agent id from the ACP Registry".into()));
        assert_eq!(parse("restore x"), Err("restore takes no arguments or a window id".into()));
    }

    #[test]
    fn plugin_and_plugins_take_every_word_for_a_verb() {
        let odoo = || "odoo".to_string();
        for noun in ["plugin", "plugins"] {
            for word in ["add", "install"] {
                assert_eq!(parse(&format!("{noun} {word} a/b")), Ok(Command::AddPlugin("a/b".into())));
                assert_eq!(
                    parse(&format!("{noun} {word} https://github.com/a/b")),
                    Ok(Command::AddPlugin("https://github.com/a/b".into()))
                );
                // A command with its arguments, or an absolute path, is set
                // up from config.toml rather than installed from GitHub.
                assert!(matches!(parse(&format!("{noun} {word} /usr/bin/weather")), Ok(Command::PluginAdd(_))));
                assert!(matches!(parse(&format!("{noun} {word} --bar a/b")), Ok(Command::PluginAdd(_))));
                assert!(matches!(parse(&format!("{noun} {word} python3 /tmp/w.py")), Ok(Command::PluginAdd(_))));
                assert!(parse(&format!("{noun} {word}")).is_err());
            }
            for word in ["remove", "uninstall", "delete"] {
                assert_eq!(parse(&format!("{noun} {word} odoo")), Ok(Command::RemovePlugin(odoo())));
                assert!(parse(&format!("{noun} {word}")).is_err());
            }
            for word in ["update", "upgrade"] {
                assert_eq!(parse(&format!("{noun} {word}")), Ok(Command::UpdatePlugins(None)));
                assert_eq!(parse(&format!("{noun} {word} odoo")), Ok(Command::UpdatePlugins(Some(odoo()))));
            }
            assert_eq!(parse(&format!("{noun} list")), Ok(Command::InstalledPlugins));
            assert_eq!(parse(&format!("{noun} configure odoo")), Ok(Command::ConfigurePlugin(odoo())));
            assert_eq!(parse(&format!("{noun} reload")), Ok(Command::ReloadPlugins));
            // A verb with the wrong arguments is not a plugin's tool.
            assert_eq!(parse(&format!("{noun} list odoo")).map(drop), Err(PLUGINS_USAGE.into()));
        }
        // Any other word after `plugin` is a plugin, with its tool.
        assert_eq!(
            parse("plugin home toggle"),
            Ok(Command::Plugin { plugin: "home".into(), tool: "toggle".into(), arguments: serde_json::json!({}) })
        );
        assert_eq!(parse("plugins home toggle").map(drop), Err(PLUGINS_USAGE.into()));
    }

    #[test]
    fn parses_commands() {
        assert_eq!(parse("go 3"), Ok(Command::Action(Action::RecallView(3))));
        assert_eq!(parse("copy-image /tmp/a b.png"), Ok(Command::CopyImage("/tmp/a b.png".into())));
        assert!(parse("copy-image").is_err());
        assert_eq!(parse("screenshot /tmp/a.png"), Ok(Command::Screenshot("/tmp/a.png".into())));
        assert_eq!(
            parse("screenshot --output HDMI-A-1 /tmp/a b.png"),
            Ok(Command::ScreenshotOutput("HDMI-A-1".into(), "/tmp/a b.png".into()))
        );
        assert!(parse("screenshot --output HDMI-A-1").is_err());
        assert_eq!(parse("move left"), Ok(Command::Action(Action::Move(Dir::Left))));
        assert_eq!(parse("spawn firefox --new-window"), Ok(Command::Spawn("firefox --new-window".into())));
        assert_eq!(parse("drop 10 20.5"), Ok(Command::Drop(10.0, 20.5)));
        assert_eq!(parse("resize left 20"), Ok(Command::Action(Action::Resize(-20.0, 0.0))));
        assert_eq!(parse("step-in pointer"), Ok(Command::Action(Action::StepInPointer)));
        assert_eq!(parse("cycle prev"), Ok(Command::Action(Action::Cycle(false))));
        assert!(parse("go 0").is_err());
        assert!(parse("bogus").is_err());
        assert_eq!(parse("wizard"), Ok(Command::Doctor(None)));
        assert_eq!(parse("doctor"), Ok(Command::Doctor(None)));
        assert_eq!(parse("wizard ask why?"), Ok(Command::Doctor(Some("why?".into()))));
        assert_eq!(parse("doctor ask why so slow?"), Ok(Command::Doctor(Some("why so slow?".into()))));
        assert!(parse("doctor ask").is_err());
        assert!(parse("doctor now").is_err());
        assert_eq!(parse("doctor mode yolo"), Ok(Command::DoctorMode(crate::doctor_policy::Mode::Yolo)));
        assert!(parse("doctor mode loud").is_err());
        assert!(parse("doctor user").is_err());
        assert!(parse("doctor asking").is_err());
        assert_eq!(parse("doctor use claude-acp"), Ok(Command::DoctorUse("claude-acp".into())));
        assert_eq!(
            parse("doctor tools 0f3a home"),
            Ok(Command::DoctorTools { token: "0f3a".into(), plugin: "home".into() })
        );
        assert_eq!(
            parse(r#"doctor call 0f3a home toggle {"device": "Floor lamp"}"#),
            Ok(Command::DoctorCall {
                token: "0f3a".into(),
                plugin: "home".into(),
                tool: "toggle".into(),
                arguments: serde_json::json!({ "device": "Floor lamp" }),
            })
        );
        assert!(parse("doctor tools").is_err() && parse("doctor call 0f3a home").is_err());
        assert!(parse("doctor call 0f3a home toggle [1]").is_err());
        assert_eq!(parse("notifications"), Ok(Command::Action(Action::Notifications)));
        assert_eq!(parse("notifications clear"), Ok(Command::Action(Action::ClearNotifications)));
        assert!(parse("notifications wipe").is_err());
        assert_eq!(parse("do-not-disturb"), Ok(Command::Action(Action::DoNotDisturb(None))));
        assert_eq!(parse("do-not-disturb on"), Ok(Command::Action(Action::DoNotDisturb(Some(true)))));
        assert_eq!(parse("do-not-disturb off"), Ok(Command::Action(Action::DoNotDisturb(Some(false)))));
        {
            use crate::notification_mode::{Mode, Until};
            assert_eq!(parse("notification-mode"), Ok(Command::Action(Action::NotificationMode(None, Until::Off))));
            assert_eq!(
                parse("notification-mode dnd for 1h"),
                Ok(Command::Action(Action::NotificationMode(Some(Mode::DoNotDisturb), Until::After(60))))
            );
            assert_eq!(
                parse("notification-mode silent until restart"),
                Ok(Command::Action(Action::NotificationMode(Some(Mode::Silent), Until::Restart)))
            );
            assert!(parse("notification-mode loud").is_err());
            assert!(parse("notification-mode next for 1h").is_err());
        }
        assert!(parse("do-not-disturb maybe").is_err());
        assert_eq!(parse("duck"), Ok(Command::Duck));
        assert_eq!(parse("game-mode"), Ok(Command::GameMode(crate::game::GameModeCommand::Toggle)));
        assert!(parse("game-mode maybe").is_err());
        {
            use crate::night_light::NightLightCommand;
            for (line, command) in [
                ("night-light", NightLightCommand::Toggle),
                ("night-light on", NightLightCommand::On),
                ("night-light off", NightLightCommand::Off),
                ("night-light pause", NightLightCommand::Pause),
                ("night-light resume", NightLightCommand::Resume),
                ("night-light status", NightLightCommand::Status),
            ] {
                assert_eq!(parse(line), Ok(Command::NightLight(command)));
            }
            assert!(parse("night-light dim").is_err());
        }
        assert_eq!(parse("feedback"), Ok(Command::Feedback(String::new())));
        assert_eq!(parse("feedback zoom is slow"), Ok(Command::Feedback("zoom is slow".into())));
        assert!(parse("duck duck goose").is_err());
        assert_eq!(parse("colour-scheme light"), Ok(Command::ColourScheme(crate::theme::ColourScheme::Light)));
        assert!(parse("colour-scheme blue").is_err());
        assert!(parse("").is_err());
        assert_eq!(
            parse("plugin add --bar /usr/bin/weather --units metric"),
            Ok(Command::PluginAdd(crate::plugins::Add {
                plugin_id: None,
                bar: true,
                command: "/usr/bin/weather".into(),
                args: vec!["--units".into(), "metric".into()],
            }))
        );
        assert!(parse("plugin add").is_err());
        assert!(matches!(parse("plugin home toggle"), Ok(Command::Plugin { .. })));
    }

    #[test]
    fn parses_panel_commands() {
        use crate::panel::PanelCommand;
        let panel = |plugin: &str, command| Ok(Command::PluginPanel { plugin: plugin.into(), command });
        assert_eq!(parse("plugin home panel fold"), panel("home", PanelCommand::Fold(true)));
        assert_eq!(parse("plugin  bluetooth   panel unfold "), panel("bluetooth", PanelCommand::Fold(false)));
        assert_eq!(parse("plugin home panel view All"), panel("home", PanelCommand::View("All".into())));
        assert_eq!(
            parse("plugin home panel select Living room lamp"),
            panel("home", PanelCommand::Select("Living room lamp".into()))
        );
        for wrong in
            ["plugin home panel", "plugin home panel view", "plugin home panel fold now", "plugin home panel open"]
        {
            assert_eq!(parse(wrong).map(drop), Err(crate::panel::PANEL_USAGE.into()), "{wrong}");
        }
        // Only the exact name panel is reserved for panel commands.
        assert!(matches!(parse("plugin home panels"), Ok(Command::Plugin { .. })));
        // Bluetooth now uses the standard plugin tool commands.
        for moved in ["bluetooth", "bluetooth on", "bluetooth connect Headphones"] {
            assert!(parse(moved).is_err_and(|error| error.contains("plugin bluetooth")), "{moved}");
        }
    }
}
