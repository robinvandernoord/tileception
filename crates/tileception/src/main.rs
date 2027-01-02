//! Tileception compositor entry point.
//!
//! Usage:
//!   `tileception [--nested | --session] [-- command args...]`
//!   `tileception --greeter` is the login screen, started by greetd.
//!   `tileception msg <command>` controls a running instance.
//!   `tileception config <command>` reads or changes one setting.
//!
//! Without a flag, Tileception runs nested when started inside another desktop
//! (`WAYLAND_DISPLAY` or `DISPLAY` is set) and as the session otherwise.

mod answers;
mod app_scope;
mod appearance;
mod bar;
mod battery;
mod blur;
mod builtin_lock;
mod bundled;
mod calc;
mod calendar;
mod capture;
mod clipboard;
mod colour_pick;
mod commands;
mod computer;
mod computer_atspi;
mod computer_mcp;
mod computer_seat;
mod config;
mod config_edit;
mod confine;
mod controls;
mod cursor;
mod dashboard;
mod dashboard_shm;
mod dashboard_surface;
mod desk;
mod doctor;
mod doctor_mcp;
mod doctor_policy;
mod drag;
mod duck;
mod edid;
mod feedback;
mod feral_gamemode;
mod file_chooser;
mod focus;
mod frame_timing;
mod frost;
mod game;
mod game_engines;
mod generations;
mod gestures;
mod global_shortcuts;
mod graphics;
mod greeter;
mod gtk_theme;
mod handlers;
mod handoff;
mod headless;
mod ics;
mod idle;
mod image_copy;
mod inject;
mod input;
mod ipc;
mod jumps;
mod key_repeat;
mod launcher;
mod layers;
mod lock;
mod markdown;
mod mask;
mod media;
mod memory;
mod minimap;
mod minimized;
mod mirror;
mod mirroring;
mod network;
mod notification_mode;
mod notification_switch;
mod notifications;
mod num_lock;
mod osd;
mod outputs;
mod panel;
mod password;
mod persistence;
mod plugin_install;
mod plugins;
mod pointer_lock;
mod polkit;
mod power;
mod read_slots;
mod redraw;
mod remote_desktop;
mod render;
mod rounded;
mod rules;
mod scale;
mod screen_cast;
mod screensaver;
mod selection;
mod send;
mod settings;
mod shake;
mod shapes;
mod share_pick;
mod shell;
mod shortcuts_inhibit;
mod shot;
mod shrink;
mod sleep;
mod smart_home;
mod sound;
mod state;
mod text;
mod text_input;
mod theme;
mod toplevels;
mod touch;
mod tray;
mod tray_bus;
mod udev;
#[allow(clippy::min_ident_chars, reason = "ui is the established name for the interface drawing module")]
mod ui;
mod updates;
mod wake;
mod wallpaper;
#[cfg(feature = "nested")]
mod winit;
mod x11_keyboard_grab;
mod x11_paste;
mod xwayland;
mod zones;
mod zoom;

use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

pub use state::Tileception;

const USAGE: &str = "\
Usage:
  tileception [--nested | --session | --headless] [-- command args...]
  tileception --greeter [--nested | --headless]
  tileception msg <command> [args...]
  tileception msg --help
  tileception config get|set|add <section.key> [value]
  tileception greeter show|get|set|path [key] [value]
  tileception setup [options]
  tileception pair [<passphrase words...> | --new | --off | --show]
  tileception plugin <id>
  tileception doctor-mcp <plugin id>
  tileception computer-mcp

Starts the Tileception compositor, or with `msg` controls a running one.
`config` reads or changes one setting in config.toml, keeping its comments
(`tileception config --help`); `greeter` does the same for the login
screen's settings, asking for an administrator's password to change them
(`tileception greeter --help`). `setup` re-runs desktop and login screen
setup (`tileception setup --help`). `pair` shows or sets the passphrase
that lets other computers share this mouse and keyboard
(`tileception pair --help`). `plugin` serves a bundled plugin over MCP;
Tileception starts these itself. `doctor-mcp` exposes a plugin's tools to
Doctor's agent over MCP, confirming each call with the compositor
(started automatically). `computer-mcp` offers computer use to any agent
over MCP: screenshots, windows and batched actions.
A command after `--` is started once the compositor is up.

Modes:
  (none)        nested when WAYLAND_DISPLAY or DISPLAY is set, else the session
  --nested      run in a window inside another desktop (needs a build with
                the `nested` feature, on by default)
  --session     run on the hardware (from a TTY or login manager)
  --headless    no screen, for scripted tests; screenshots still work
  --greeter     the login screen, for greetd: on the hardware unless
                nested or headless, where every password is `tide`

Options:
  -h, --help    print this help
  -V, --version print the version

Commands (`tileception msg --help` lists them all):
  tree, screenshot <file.png>, spawn <command line>, focus <dir>, ...

Files:
  $XDG_CONFIG_HOME/tileception/config.toml   settings and key bindings; written
                                             with defaults when missing, reloaded
                                             on save
  ~/.local/state/tileception/tileception.log the session's log (from
                                             tileception-session)
  /etc/tileception/greeter.toml              the greeter's settings
  /var/lib/tileception-greeter/state.toml    last logged-in user and session
                                             (greeter)

Environment:
  TILECEPTION_SOCKET         command socket for `msg`; set for programs inside
  TILECEPTION_TERMINAL       terminal emulator launched by the `terminal` command
  TILECEPTION_SCALE          output scale, overriding [outputs]
  TILECEPTION_HEADLESS_SIZE  headless screen size, such as 1280x800
  TILECEPTION_RENDER_NODE    headless render node, such as /dev/dri/renderD128
  TILECEPTION_UPDATES        start the update manager nested or headless too
  TILECEPTION_POLKIT         be the polkit agent nested or headless too
  TILECEPTION_MOVE_SMART_HOME move an old [home] section nested or headless too
  TILECEPTION_PORTAL         serve the portal backend nested or headless too
  RUST_LOG                   log filter (default: info,smithay=warn)
  GREETD_SOCK                greetd's socket, set by greetd (greeter)
  TILECEPTION_GREETER_CONFIG the greeter's settings file, for tests
  TILECEPTION_GREETER_STATE  greeter state file, for tests
  TILECEPTION_GREETER_PASSWD a passwd file to list people from, for tests
  TILECEPTION_GREETER_SESSIONS Wayland session directories, for tests
";

/// `tileception setup` runs tileception-setup, a shell script so that the
/// installer can ask its questions before Tileception is installed. Only
/// returns when it could not be started.
fn run_setup(args: &[String]) -> String {
    use std::os::unix::process::CommandExt;
    let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("tileception-setup")));
    let home = std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".local/bin/tileception-setup"));
    let script = beside
        .into_iter()
        .chain(home)
        .chain(["/usr/bin/tileception-setup".into(), "/usr/local/bin/tileception-setup".into()])
        .find(|path| path.is_file())
        .unwrap_or_else(|| "tileception-setup".into());
    let error = std::process::Command::new(&script).args(args).exec();
    format!("cannot run {}: {error}", script.display())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.first().map(String::as_str) == Some("msg") {
        // Help needs no running compositor.
        match argv.get(1).map(String::as_str) {
            None | Some("-h" | "--help" | "help") => print!("{}", commands::HELP),
            _ => ipc::client(&argv[1..])?,
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("pick-source") {
        if let Err(err) = share_pick::run() {
            eprintln!("tileception pick-source: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("pair") {
        if let Err(err) = handoff::pair::run(&argv[1..]) {
            eprintln!("tileception pair: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("setup") {
        let error = run_setup(&argv[1..]);
        eprintln!("tileception setup: {error}");
        std::process::exit(1);
    }
    if argv.first().map(String::as_str) == Some("plugin") {
        if let Err(err) = bundled::run(&argv[1..]) {
            eprintln!("tileception plugin: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("computer-mcp") {
        if let Err(err) = computer_mcp::run(&argv[1..]) {
            eprintln!("tileception computer-mcp: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("doctor-mcp") {
        if let Err(err) = doctor_mcp::run(&argv[1..]) {
            eprintln!("tileception doctor-mcp: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("home") {
        eprintln!("tileception home: {}", smart_home::moved_program(&argv[1..]));
        std::process::exit(1);
    }
    if argv.first().map(String::as_str) == Some("greeter") {
        if let Err(err) = greeter::edit::run(&argv[1..]) {
            eprintln!("tileception greeter: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if argv.first().map(String::as_str) == Some("config") {
        if let Err(err) = config_edit::run(&argv[1..]) {
            eprintln!("tileception config: {err}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // Only flags before `--`: what follows is the command to start.
    for arg in argv.iter().take_while(|argument| *argument != "--") {
        match arg.as_str() {
            "-h" | "--help" | "help" => {
                print!("{USAGE}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("tileception {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--nested" | "--session" | "--headless" | "--greeter" | RESTARTED => {}
            // A typo must not start a compositor.
            other => {
                eprintln!("tileception: unknown argument {other:?}\n\n{USAGE}");
                std::process::exit(2);
            }
        }
    }

    let headless = argv.iter().any(|argument| argument == "--headless");
    let greeter = argv.iter().take_while(|argument| *argument != "--").any(|argument| argument == "--greeter");
    // greetd drops the greeter's output, so the greeter also keeps a log of
    // its last run, with every answer from greetd, beside its memory file.
    let greeter_log = greeter.then(greeter::log_file).flatten();
    let default_filter =
        if greeter_log.is_some() { "info,smithay=warn,tileception::greeter=debug" } else { "info,smithay=warn" };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));
    {
        use tracing_subscriber::prelude::*;
        // greetd's greeter must not log to stdout: when nothing drains it (a
        // console with output stopped, a full pipe), a log line blocks, and
        // with it the thread waiting for greetd, so logging in never ends.
        let on_hardware = greeter && !headless && !argv.iter().any(|argument| argument == "--nested");
        let stdout_layer = (!on_hardware).then(tracing_subscriber::fmt::layer);
        let file_layer = greeter_log
            .map(|file| tracing_subscriber::fmt::layer().with_ansi(false).with_writer(std::sync::Mutex::new(file)));
        tracing_subscriber::registry().with(filter).with(stdout_layer).with(file_layer).with(bar::ErrorWatch).init();
    }

    let nested = if argv.iter().any(|argument| argument == "--session") || headless {
        false
    } else if greeter {
        // greetd may leave WAYLAND_DISPLAY or DISPLAY set; only the flag nests.
        argv.iter().any(|argument| argument == "--nested")
    } else {
        argv.iter().any(|argument| argument == "--nested")
            || std::env::var_os("WAYLAND_DISPLAY").is_some()
            || std::env::var_os("DISPLAY").is_some()
    };
    if nested && !cfg!(feature = "nested") {
        eprintln!(
            "tileception: Nested mode requires the `nested` feature. \
             Run with --headless or rebuild with default features."
        );
        std::process::exit(1);
    }
    if greeter {
        return run_greeter(nested, headless);
    }
    let config_path = config::path();
    let config = config::load(&config_path);

    let mut event_loop: EventLoop<Tileception> = EventLoop::try_new()?;
    let display: Display<Tileception> = Display::new()?;
    let mut state =
        Tileception::new(&mut event_loop, display, config, nested, tileception_apps::AppIndex::scan_default());
    state.start_num_lock(num_lock::load);
    state.init_idle();
    state.computer_startup();
    crate::frame_timing::init(&mut state);

    if headless {
        headless::init(&mut event_loop, &mut state)?;
    } else if nested {
        // Without the feature, main has already refused to nest.
        #[cfg(feature = "nested")]
        winit::init(&mut event_loop, &mut state)?;
    } else {
        udev::init(&mut event_loop, &mut state)?;
    }
    config::watch(&event_loop.handle(), config_path);
    memory::watch(&event_loop.handle());
    wallpaper::watch(&event_loop.handle());
    bar::watch_errors(&event_loop.handle());
    let socket = ipc::socket_path(&state.socket_name.to_string_lossy());
    ipc::listen(&mut event_loop, &socket)?;
    state.ipc_socket = Some(socket.clone());
    tracing::info!(
        "listening on WAYLAND_DISPLAY={} TILECEPTION_SOCKET={}",
        state.socket_name.to_string_lossy(),
        socket.display()
    );

    state.init_clipboard();
    state.start_handoff();
    state.session_services = !nested && !headless;
    // Isolate launched apps into app.slice scopes (see app_scope).
    if state.session_services {
        state.app_launcher = Some(app_scope::Launcher::start());
    }
    // Only listens, so a nested or headless instance follows it too.
    state.start_gamemode_watch();
    if !nested && !headless {
        state.fade_in = render::FadeIn::Waiting;
        state.publish_greeter_card();
        state.start_portal();
        gtk_theme::follow(state.theme.colour_scheme);
        state.start_sleep_watch();
        state.start_screensaver();
        export_session_environment(&state);
        start_portals(argv.iter().any(|argument| argument == RESTARTED));
    }
    // TILECEPTION_PORTAL serves the portal backend from a nested or headless
    // instance, on its session bus, for tests with a portal of their own.
    if (nested || headless) && std::env::var_os("TILECEPTION_PORTAL").is_some() {
        state.start_portal();
    }
    // TILECEPTION_POLKIT makes a nested or headless instance the polkit
    // agent of what it starts, for tests.
    if state.session_services || std::env::var_os("TILECEPTION_POLKIT").is_some() {
        state.polkit_wanted = true;
        state.start_polkit();
    }
    // TILECEPTION_POWER_SUPPLY points at a stand-in for /sys/class/power_supply,
    // for tests; such a battery never notifies, hibernates or changes profiles.
    match std::env::var_os("TILECEPTION_POWER_SUPPLY") {
        Some(root) => state.start_battery(Some(root.into()), false),
        None if !nested && !headless => state.start_battery(None, true),
        None => {}
    }
    // A nested or headless instance shares its system with the desktop it
    // runs in, which already shows the updates: there, only on request.
    if (!nested && !headless) || std::env::var_os("TILECEPTION_UPDATES").is_some() {
        state.start_updates();
    }
    // TILECEPTION_NETWORK_BUS points at a stand-in for NetworkManager, for tests.
    match std::env::var(crate::network::manager::BUS_VARIABLE) {
        Ok(address) => state.start_network(Some(address)),
        Err(_) if !headless => state.start_network(None),
        Err(_) => {}
    }
    let notification_bus = std::env::var("TILECEPTION_NOTIFICATION_BUS").ok();
    state.notification_bus = notification_bus.clone();
    let builtin_notifications = state.shell().notifications().is_builtin();
    if ((!nested && !headless) || notification_bus.is_some()) && builtin_notifications {
        state.start_notifications(notification_bus);
    }
    // TILECEPTION_MEDIA=session starts media controls nested or headless too;
    // any other value is a bus address for media players, for tests.
    let media_bus = std::env::var("TILECEPTION_MEDIA").ok();
    state.media_bus = media_bus.clone();
    if ((!nested && !headless) || media_bus.is_some()) && state.shell().media() {
        state.start_media(media_bus.filter(|bus| bus != "session"));
    }
    state.apply_tray();
    for line in state.config.file.general.autostart.clone() {
        // Old configs start swaync, which would fight the built-in service.
        if builtin_notifications && matches!(line.trim(), "swaync" | "sway-notification-center") {
            continue;
        }
        state.spawn("sh", &["-c".to_string(), line]);
    }
    state.apply_bar_command();
    // XDG entries belong to the login session. Nested and headless instances
    // must not start another set of desktop services or personal applications.
    if state.session_services {
        state.pending_autostart = tileception_apps::autostart_entries();
    }
    state.start_xwayland();
    state.init_launcher();
    state.init_icons();
    state.init_plugins();
    state.init_installer();
    // A nested or headless instance shares the config with the host desktop,
    // which handles the migration; only migrate there on request.
    if state.session_services || std::env::var_os(smart_home::VARIABLE).is_some() {
        state.start_smart_home_move();
    }
    state.apply_calendar();
    let args: Vec<String> = std::env::args().skip_while(|argument| argument != "--").skip(1).collect();
    if let Some((cmd, rest)) = args.split_first() {
        state.spawn(cmd, rest);
    }

    // Events for clients (keys above all) go out as soon as they are made,
    // not with the next frame.
    event_loop.run(None, &mut state, |state| {
        state.game_mode_refresh();
        let _ = state.display_handle.flush_clients();
        state.flush_dashboard_clients();
    })?;
    // Restart replaces this process without running its destructors.
    drop(state.recording.take());
    drop(state.display_export.take());
    let _ = std::fs::remove_file(&socket);
    state.clipboard.stop();
    // Logging out, quitting and restarting close no windows.
    state.remember_doctor_window();
    state.flush_layout();
    state.stop_plugins();
    if state.restart {
        return Err(restart_in_place().into());
    }
    if state.session_services {
        gtk_theme::end_session();
    }
    Ok(())
}

/// Marks a compositor started by `restart`, which may have to wait for its
/// predecessor's hold on the seat to be let go.
pub const RESTARTED: &str = "--restarted";

/// Replaces this process with the binary as installed now, with the same
/// arguments. The process id stays, so the display manager and logind see
/// the same session going on; the kernel closes the screens, input devices
/// and every client's connection on the way. Returns only when that failed.
fn restart_in_place() -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let mut args = std::env::args_os();
    let program = args.next().unwrap_or_else(|| "tileception".into());
    let args = args.filter(|argument| argument != RESTARTED);
    tracing::info!("restarting as {}", program.to_string_lossy());
    std::process::Command::new(program).arg(RESTARTED).args(args).exec()
}

/// The login screen: the compositor with no clients, the user's config or
/// desktop services, drawing the greeter on its own.
fn run_greeter(nested: bool, headless: bool) -> Result<(), Box<dyn std::error::Error>> {
    // logind gives a greeter its runtime directory, and the seat, with its
    // session; greetd started from inside another session gets neither.
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
    if !runtime.is_some_and(|dir| dir.is_dir()) {
        let error = "XDG_RUNTIME_DIR is not set: the greeter has no logind session. Start greetd from \
                     systemd (as a service), not from a terminal inside another session.";
        tracing::error!("{error}");
        return Err(error.into());
    }
    let file = greeter::GreeterFile::load();
    // Never the greeter user's config.toml: config::load would write one.
    let mut config = config::Config::default_config();
    config.file.theme = file.theme.clone();
    config.theme = theme::Theme::from_file(&config.file.theme).map_err(|error| format!("[theme] {error}"))?;
    config.file.keyboard = file.keymap();
    let mut event_loop: EventLoop<Tileception> = EventLoop::try_new()?;
    let display: Display<Tileception> = Display::new()?;
    // The login screen starts sessions, not applications.
    let no_apps = tileception_apps::AppIndex::scan(&[], "");
    let mut state = Tileception::new(&mut event_loop, display, config, nested, no_apps);
    state.start_num_lock(|| greeter::remembered_num_lock(&file));
    state.init_idle();
    if headless {
        headless::init(&mut event_loop, &mut state)?;
    } else if nested {
        // Without the feature, main has already refused to nest.
        #[cfg(feature = "nested")]
        winit::init(&mut event_loop, &mut state)?;
    } else {
        udev::init(&mut event_loop, &mut state)?;
    }
    // Scripted tests drive a nested or headless greeter through `msg`. On the
    // hardware nothing may: the socket would let the greeter user run commands.
    let socket = (nested || headless).then(|| ipc::socket_path(&state.socket_name.to_string_lossy()));
    if let Some(socket) = &socket {
        ipc::listen(&mut event_loop, socket)?;
        state.ipc_socket = Some(socket.clone());
        tracing::info!("greeter listening on TILECEPTION_SOCKET={}", socket.display());
    }
    if !nested && !headless {
        state.start_battery(None, false);
    }
    state.start_greeter(file)?;
    event_loop.run(None, &mut state, |state| {
        // A screen that came up, or changed mode, scale or rotation since.
        state.greeter_refit_wallpapers();
        let _ = state.display_handle.flush_clients();
        state.flush_dashboard_clients();
    })?;
    if let Some(socket) = socket {
        let _ = std::fs::remove_file(socket);
    }
    Ok(())
}

/// The portal backends that are Wayland clients, started for every session
/// once it has told systemd and D-Bus its display.
///
/// One started without a display exits at once, and after a few tries
/// systemd gives up on it (`start-limit-hit`). With the user's systemd
/// lingering, that can happen at boot, before anyone logs in, and a logout
/// does not end it. An app that then asks for a file chooser or a
/// permission prompt gets no dialog. A login therefore forgets such failures
/// and starts the backends, leaving one that already runs alone: an app
/// started at login may be using it, and another session's screen share
/// may be too.
///
/// After a restart in place they exit with the old compositor, and the
/// portal frontend at once asks D-Bus to start them again, before this one
/// listens; that start fails, and dbus-daemon waits its whole start timeout
/// (two minutes) before trying again, so GTK 4 apps that ask the portal for
/// settings as they start open no window meanwhile. Then they are restarted.
const PORTAL_BACKENDS: [&str; 2] = ["xdg-desktop-portal-gtk.service", "xdg-desktop-portal-wlr.service"];

/// Forgets earlier failures of the portal backends and starts them, or
/// restarts them after a restart in place, each on a thread of its own so
/// the compositor keeps starting meanwhile and one that hangs does not hold
/// up the other. Waits for each to come up and says in the log which did
/// not, and why.
fn start_portals(restart: bool) {
    let verb = if restart { "restart" } else { "start" };
    for unit in PORTAL_BACKENDS {
        let spawned = std::thread::Builder::new().name("portal-start".into()).spawn(move || {
            // Not loaded or not failed is fine: there is nothing to forget.
            let _ = std::process::Command::new("systemctl")
                .args(["--user", "reset-failed", unit])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
            // Waits for the start job, so a backend that fails later on,
            // after its start limit or a timeout, is reported too.
            match std::process::Command::new("systemctl").args(["--user", verb, unit]).output() {
                Ok(output) if output.status.success() => {}
                Ok(output) => {
                    let reason = String::from_utf8_lossy(&output.stderr);
                    let reason = reason.trim();
                    if unit == PORTAL_BACKENDS[0] {
                        tracing::warn!(
                            "{unit} did not start ({}): {reason} File choosers and permission prompts that apps \
                             ask the desktop portal for will not open. `journalctl --user -u {unit}` says why.",
                            output.status
                        );
                    } else {
                        tracing::warn!("{unit} did not start ({}): {reason}", output.status);
                    }
                }
                Err(error) => tracing::warn!("could not run systemctl to {verb} {unit}: {error}"),
            }
        });
        if let Err(error) = spawned {
            tracing::warn!("could not start {unit}: {error}");
        }
    }
}

/// Lets D-Bus and systemd started programs (portals, notification daemons,
/// gnome-terminal-server) find this session.
fn export_session_environment(state: &Tileception) {
    let mut vars = vec!["WAYLAND_DISPLAY", "XDG_SESSION_TYPE", "XDG_CURRENT_DESKTOP"];
    for var in ["SSH_AUTH_SOCK", "GNOME_DESKTOP_SESSION_ID", "XDG_CONFIG_DIRS"] {
        if std::env::var_os(var).is_some() {
            vars.push(var);
        }
    }
    let status = std::process::Command::new("dbus-update-activation-environment")
        .env("WAYLAND_DISPLAY", &state.socket_name)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", std::env::var_os("XDG_CURRENT_DESKTOP").unwrap_or_else(|| "Tileception".into()))
        .arg("--systemd")
        .args(vars)
        // No X display until Xwayland is ready and names its own: one left
        // from another desktop would send programs started meanwhile there.
        .arg("DISPLAY=")
        .status();
    if !matches!(status, Ok(exit_status) if exit_status.success()) {
        tracing::warn!("could not export the session environment to D-Bus");
    }
}
