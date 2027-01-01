//! `tileception check`: looks at the installation, the running session and the
//! last logs, and says what is wrong. It changes nothing, asks for no password
//! and sends nothing.
//!
//! It works from a text console without a session, where the checks that need
//! one are skipped. Every check runs on a thread of its own with a deadline,
//! so a service that hangs costs its own answer and not the others'.

use std::{
    collections::HashSet,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use serde::Serialize;

use crate::{
    config::{Config, Problem},
    greeter::GreeterFile,
    mask::Masker,
    shell::{Part, ShellConfig},
};

const HELP: &str = "\
Usage: tileception check [--json]

Checks the installation, config, graphics, session, services, login screen
and last logs, and says what to do about anything that is wrong. It changes
nothing, asks for no password and sends nothing. Without a running session,
for example from a text console, the checks that need one are skipped.

Private text such as names, addresses and tokens is masked, but masking can
miss things: read the output before sharing it.

Options:
  --json        print the same as JSON
  -h, --help    print this help

Each check is ok, warning, failed or skipped. The exit code is 1 when a
check failed, 2 for wrong arguments and 0 otherwise.
";

/// How long a check may take.
const DEADLINE: Duration = Duration::from_secs(3);
/// How long one question to a service may take: less than [`DEADLINE`], so
/// that the check can still say who did not answer.
const QUERY: Duration = Duration::from_secs(2);
/// The most characters of a message: enough for a log line.
const MESSAGE_MAX: usize = 600;
/// A log larger than both of these is read at its start and its end only.
const LOG_HEAD: u64 = 256 * 1024;
const LOG_TAIL: u64 = 1024 * 1024;

const SESSION_ENTRY: &str = "/usr/share/wayland-sessions/tileception.desktop";
const PORTALS: &str = "/usr/share/xdg-desktop-portal/portals";
const GREETD_CONFIG: &str = "/etc/greetd/config.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    #[serde(rename = "ok")]
    Healthy,
    Warning,
    Failed,
    /// Does not apply here: no session, or a part switched off or replaced.
    Skipped,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Healthy => "ok",
            Status::Warning => "warning",
            Status::Failed => "failed",
            Status::Skipped => "skipped",
        }
    }
}

/// What a check found, before masking.
#[derive(Debug, Clone, PartialEq)]
struct Outcome {
    status: Status,
    message: String,
    next_step: Option<String>,
}

fn okay(message: impl Into<String>) -> Outcome {
    Outcome { status: Status::Healthy, message: message.into(), next_step: None }
}

fn skipped(message: impl Into<String>) -> Outcome {
    Outcome { status: Status::Skipped, message: message.into(), next_step: None }
}

fn warning(message: impl Into<String>, next_step: impl Into<String>) -> Outcome {
    Outcome { status: Status::Warning, message: message.into(), next_step: Some(next_step.into()) }
}

fn failed(message: impl Into<String>, next_step: impl Into<String>) -> Outcome {
    Outcome { status: Status::Failed, message: message.into(), next_step: Some(next_step.into()) }
}

/// One line of the report, masked and safe to print.
#[derive(Debug, Clone, PartialEq, Serialize)]
struct Finding {
    /// Stable, for scripts: `install.session_entry`.
    #[serde(rename = "id")]
    key: &'static str,
    group: &'static str,
    name: &'static str,
    status: Status,
    message: String,
    next_step: Option<String>,
}

/// A check: its id, its name in the report, and the function that does it.
type Check = (&'static str, &'static str, fn(&Context) -> Outcome);

/// Every check, in the order of the report. What comes before the dot is the
/// group.
const CHECKS: [Check; 23] = [
    ("install.session_entry", "Session entry", session_entry),
    ("install.helpers", "Helper programs", helpers),
    ("install.version", "Running version", version),
    ("config.file", "Config file", |context| context.config.outcome.clone()),
    ("graphics.device", "GPU", graphics_device),
    ("graphics.access", "GPU access", graphics_access),
    ("graphics.rendering", "Rendering", graphics_rendering),
    ("session.command_socket", "Command socket", |context| context.session.outcome.clone()),
    ("session.bus", "Session bus", session_bus),
    ("session.portal_files", "Portal settings", portal_files),
    ("session.portal", "Portal backend", portal_service),
    ("session.portal_gtk", "File choosers", portal_gtk),
    ("session.portal_wlr", "Screen sharing", portal_wlr),
    ("session.xwayland", "Xwayland", xwayland),
    ("services.polkit", "Polkit", polkit),
    ("services.polkit_agent", "Polkit agent", polkit_agent),
    ("services.notifications", "Notifications", notifications),
    ("services.pipewire", "PipeWire", pipewire),
    ("services.accessibility", "Accessibility", accessibility),
    ("login.service", "Login service", login_service),
    ("login.settings", "Login settings", login_settings),
    ("log.current", "Last log", |context| log_outcome(&context.log, "the last session's log", true)),
    ("log.previous", "Previous log", |context| {
        log_outcome(&context.previous_log, "the log of the session before it", false)
    }),
];

/// The heading of each group in the text report.
fn heading(group: &str) -> &str {
    match group {
        "install" => "Install",
        "config" => "Config",
        "graphics" => "Graphics",
        "session" => "Session",
        "services" => "Services",
        "login" => "Login screen",
        "log" => "Last session",
        other => other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bus {
    Session,
    System,
}

/// The names on a bus.
#[derive(Debug, Clone, Default)]
struct Names {
    owned: HashSet<String>,
    /// Names whose service D-Bus starts when somebody asks for it.
    activatable: HashSet<String>,
}

impl Names {
    fn available(&self, name: &str) -> bool {
        self.owned.contains(name) || self.activatable.contains(name)
    }
}

type ListNames = Arc<dyn Fn(Bus) -> Result<Names, String> + Send + Sync>;
type RunCommand = Arc<dyn Fn(&str, &[&str]) -> Result<String, String> + Send + Sync>;

/// Where the checks look, so tests can point them at a folder and fakes.
#[derive(Clone)]
struct Environment {
    /// What system paths are below: `/`.
    root: PathBuf,
    /// Tileception's config file.
    config: PathBuf,
    /// `~/.config`.
    config_home: PathBuf,
    /// Tileception's folder in `~/.local/state`.
    state: PathBuf,
    greeter_settings: PathBuf,
    runtime: Option<PathBuf>,
    /// `TILECEPTION_SOCKET`.
    socket: Option<PathBuf>,
    wayland_display: Option<String>,
    path: Vec<PathBuf>,
    names: ListNames,
    /// Runs a program that only reads, and returns its output.
    run: RunCommand,
}

impl Environment {
    fn from_system() -> Environment {
        let variable = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        let config = crate::config::path();
        let config_home = config.ancestors().nth(2).map(Path::to_path_buf).unwrap_or_default();
        let state_home = variable("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(variable("HOME").unwrap_or_default()).join(".local/state"));
        let runtime = variable("XDG_RUNTIME_DIR").map(PathBuf::from);
        // A text console may have a session bus without naming it.
        let session_bus =
            variable("DBUS_SESSION_BUS_ADDRESS").map(|address| address.to_string_lossy().into_owned()).or_else(|| {
                let bus = runtime.as_ref()?.join("bus");
                bus.exists().then(|| format!("unix:path={}", bus.display()))
            });
        Environment {
            root: "/".into(),
            config,
            config_home,
            state: state_home.join("tileception"),
            greeter_settings: GreeterFile::path(),
            runtime,
            socket: variable("TILECEPTION_SOCKET").map(PathBuf::from),
            wayland_display: variable("WAYLAND_DISPLAY").map(|display| display.to_string_lossy().into_owned()),
            path: variable("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default(),
            names: Arc::new(move |bus| bus_names(bus, session_bus.as_deref())),
            run: Arc::new(run_command),
        }
    }

    fn system(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref();
        self.root.join(path.strip_prefix("/").unwrap_or(path))
    }

    fn on_path(&self, program: &str) -> bool {
        self.path.iter().any(|folder| executable(&self.system(folder.join(program))))
    }
}

/// Lists the names on a bus. It asks only the bus itself, which starts no
/// service.
fn bus_names(bus: Bus, session_bus: Option<&str>) -> Result<Names, String> {
    let builder = match bus {
        Bus::System => zbus::blocking::connection::Builder::system(),
        Bus::Session => zbus::blocking::connection::Builder::address(session_bus.ok_or("there is no session bus")?),
    };
    let connection =
        builder.and_then(|builder| builder.method_timeout(QUERY).build()).map_err(|error| error.to_string())?;
    let list = |method: &str| -> zbus::Result<HashSet<String>> {
        let name = Some("org.freedesktop.DBus");
        let reply = connection.call_method(name, "/org/freedesktop/DBus", name, method, &())?;
        Ok(reply.body().deserialize::<Vec<String>>()?.into_iter().collect())
    };
    list("ListNames")
        .and_then(|owned| Ok(Names { owned, activatable: list("ListActivatableNames")? }))
        .map_err(|error| error.to_string())
}

/// Runs a program and returns its output. One that takes longer than
/// [`QUERY`] is killed.
fn run_command(program: &str, args: &[&str]) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("could not run {program}: {error}"))?;
    let (sender, receiver) = mpsc::channel();
    if let Some(mut stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut output = Vec::new();
            let _ = stdout.read_to_end(&mut output);
            let _ = sender.send(output);
        });
    }
    let until = Instant::now() + QUERY;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} did not answer in time"));
            }
            Err(error) => return Err(format!("could not wait for {program}: {error}")),
        }
    };
    if !status.success() {
        return Err(format!("{program} ended with {status}"));
    }
    let output = receiver
        .recv_timeout(until.saturating_duration_since(Instant::now()).max(Duration::from_millis(100)))
        .map_err(|_| format!("{program} did not answer in time"))?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// What the checks share, found before them.
struct Context {
    environment: Environment,
    config: ConfigCheck,
    session: Session,
    log: Result<Log, NoLog>,
    previous_log: Result<Log, NoLog>,
}

impl Context {
    /// What to say instead of a check that needs a desktop session.
    fn without_desktop(&self) -> Option<Outcome> {
        if !self.session.running {
            return Some(skipped("needs a running session"));
        }
        // These leave the desktop's services to the desktop around them.
        (!self.session.desktop).then(|| skipped("the running Tileception is nested or headless, not a desktop session"))
    }
}

/// The running compositor.
struct Session {
    outcome: Outcome,
    /// Whether a compositor is there, also when it does not answer.
    running: bool,
    /// Whether it is a login session, not nested or headless.
    desktop: bool,
    pid: Option<u32>,
}

impl Session {
    fn none(outcome: Outcome) -> Session {
        Session { outcome, running: false, desktop: false, pid: None }
    }

    fn find(environment: &Environment) -> Session {
        let found = match Session::sockets(environment) {
            Ok(found) => found,
            Err(outcome) => return Session::none(outcome),
        };
        // A compositor that crashed leaves its socket behind.
        let mut open = Vec::new();
        let mut refused = None;
        for path in found {
            match UnixStream::connect(&path) {
                Ok(stream) => open.push((path, stream)),
                Err(error) => refused = Some((path, error)),
            }
        }
        if open.len() > 1 {
            let count = open.len();
            return Session::none(warning(
                format!("{count} Tileception instances are running, so the checks that need one were skipped"),
                "Set TILECEPTION_SOCKET to the socket of the one to check; they are \
                 $XDG_RUNTIME_DIR/tileception-*.sock",
            ));
        }
        let Some((path, stream)) = open.pop() else {
            return Session::none(match refused {
                Some((path, error)) => failed(
                    format!("nothing answers at the command socket {}: {error}", path.display()),
                    "Tileception probably stopped without cleaning up. Look at the last session's log, then log in \
                     again",
                ),
                None => skipped("no session is running"),
            });
        };
        let pid = smithay::reexports::rustix::net::sockopt::socket_peercred(&stream)
            .ok()
            .and_then(|credentials| u32::try_from(credentials.pid.as_raw_nonzero().get()).ok());
        let desktop = pid.is_none_or(|pid| is_desktop(environment, pid));
        let answer = stream
            .set_read_timeout(Some(QUERY))
            .and_then(|()| stream.set_write_timeout(Some(QUERY)))
            .and_then(|()| crate::ipc::exchange(stream, "tree"));
        let answer = match answer {
            // `exchange` takes a reply without a length, as an older
            // compositor sends it. One that exits sends nothing at all.
            Ok(reply) if reply.trim().is_empty() => Err("it closed the connection without an answer".into()),
            Ok(reply) if reply.starts_with("error") => Err(format!("it answered with an {}", reply.trim())),
            Ok(_) => Ok(()),
            Err(error) => Err(match error.kind() {
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => "no answer in time".to_string(),
                _ => error.to_string(),
            }),
        };
        let outcome = match answer {
            Ok(()) if desktop => okay("the session answers commands"),
            Ok(()) => okay("a nested or headless Tileception answers commands"),
            Err(error) => failed(
                format!("Tileception does not answer commands at {}: {error}", path.display()),
                "It may hang, or have just stopped. Run the check again. If it still fails, keep a copy of the log for \
                 a report, then end the session from a text console",
            ),
        };
        Session { outcome, running: true, desktop, pid }
    }

    /// The command sockets to try, or why there are none.
    fn sockets(environment: &Environment) -> Result<Vec<PathBuf>, Outcome> {
        if let Some(socket) = &environment.socket {
            if socket.exists() {
                return Ok(vec![socket.clone()]);
            }
            return Err(warning(
                format!("TILECEPTION_SOCKET names {}, which does not exist", socket.display()),
                "That session has probably ended. Unset TILECEPTION_SOCKET, or open a new terminal",
            ));
        }
        let Some(runtime) = &environment.runtime else {
            return Err(skipped("no session can be found, because XDG_RUNTIME_DIR is not set"));
        };
        // The session this runs in. In another desktop its display is not
        // Tileception's, and any instance counts.
        let own = environment
            .wayland_display
            .as_ref()
            .map(|display| runtime.join(format!("tileception-{display}.sock")))
            .filter(|socket| socket.exists());
        Ok(match own {
            Some(socket) => vec![socket],
            None => crate::ipc::sockets_in(runtime).unwrap_or_default(),
        })
    }
}

/// Whether the compositor `pid` is a login session, by the same rule `main`
/// starts it with.
fn is_desktop(environment: &Environment, pid: u32) -> bool {
    let read = |name: &str| std::fs::read(environment.system(format!("/proc/{pid}/{name}"))).unwrap_or_default();
    let arguments = read("cmdline");
    let has = |flag: &[u8]| {
        arguments.split(|byte| *byte == 0).take_while(|argument| *argument != b"--").any(|argument| argument == flag)
    };
    if has(b"--headless") || has(b"--nested") {
        return false;
    }
    has(b"--session")
        || !read("environ")
            .split(|byte| *byte == 0)
            .any(|variable| variable.starts_with(b"WAYLAND_DISPLAY=") || variable.starts_with(b"DISPLAY="))
}

/// The config file's outcome, and its `[shell]` section.
struct ConfigCheck {
    outcome: Outcome,
    shell: ShellConfig,
}

impl ConfigCheck {
    /// Does not use `config::load`, which writes files.
    fn read(environment: &Environment) -> ConfigCheck {
        let path = environment.config.display();
        let text = match std::fs::read_to_string(&environment.config) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let outcome = okay(format!("there is no {path}, so the defaults apply"));
                return ConfigCheck { outcome, shell: ShellConfig::default() };
            }
            Err(error) => {
                let next = "Make the file readable for your user";
                let outcome = failed(format!("could not read {path}: {error}"), next);
                return ConfigCheck { outcome, shell: ShellConfig::default() };
            }
        };
        // Tileception falls back to the last config that loaded.
        let last_good = || {
            let text = std::fs::read_to_string(environment.state.join("config.last-good.toml")).ok()?;
            Some(Config::parse_lenient(&text).ok()?.0.file.shell)
        };
        if let Err(error) = toml::from_str::<toml::Table>(&text) {
            let outcome = failed(
                format!("{path} is not valid TOML: {}", syntax_error(&error, &text)),
                "Correct that line and save. Until then Tileception uses the last config that loaded, or the defaults",
            );
            return ConfigCheck { outcome, shell: last_good().unwrap_or_default() };
        }
        let (shell, problems) = match Config::parse_lenient(&text) {
            Ok((config, problems)) => (config.file.shell, problems),
            Err(_) => {
                let outcome = failed(format!("{path} could not be read as settings"), "Check the file's settings");
                return ConfigCheck { outcome, shell: last_good().unwrap_or_default() };
            }
        };
        if problems.is_empty() {
            return ConfigCheck { outcome: okay(format!("{path} loads")), shell };
        }
        let outcome = warning(
            format!("{path} loads without {}: {}", counted(problems.len(), "setting"), without_values(&problems)),
            "Correct these settings; docs/configuration.md explains them",
        );
        ConfigCheck { outcome, shell }
    }
}

/// An error in a setting and its line, without the value.
fn toml_error(error: &toml::de::Error, text: &str) -> String {
    on_line(error, text, &explain(error.message()))
}

/// An error in the TOML itself and its line, without the line's text, which
/// can be a secret. The parser's messages are fixed: they quote nothing.
fn syntax_error(error: &toml::de::Error, text: &str) -> String {
    on_line(error, text, error.message())
}

fn on_line(error: &toml::de::Error, text: &str, message: &str) -> String {
    match error.span() {
        Some(span) => format!("line {}: {message}", crate::config::line_at(text, span.start)),
        None => message.into(),
    }
}

/// Where the settings are that were left out, and what kind of mistake each
/// is. Never what the file says there: a secret can end up in any setting.
fn without_values(problems: &[Problem]) -> String {
    let describe = |problem: &Problem| {
        let line = problem.line.map(|line| format!("line {line}: ")).unwrap_or_default();
        let path = if problem.path.is_empty() { "the file" } else { &problem.path };
        format!("{line}{path}: {}", explain(&problem.message))
    };
    problems.iter().map(describe).collect::<Vec<_>>().join("; ")
}

/// What is wrong with a setting, in words of our own. Errors quote the
/// rejected value in many ways, so only what is known to be safe is taken
/// from them: what the deserializer expected, and the name of a missing field.
fn explain(error: &str) -> String {
    if error.starts_with("missing field `") {
        return error.into();
    }
    if error.starts_with("unknown field `") {
        return "unknown setting".into();
    }
    let kinds = [
        ("invalid type: ", "wrong type"),
        ("invalid value: ", "value not accepted"),
        ("invalid length ", "wrong length"),
        ("unknown variant `", "value not accepted"),
    ];
    let Some((_, kind)) = kinds.iter().find(|(start, _)| error.starts_with(start)) else {
        return "value not accepted".into();
    };
    // It comes last, also when the value has the same words in it.
    match error.rsplit_once(", expected ") {
        Some((_, expected)) => format!("{kind}, expected {expected}"),
        None => (*kind).into(),
    }
}

fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

// ------------------------------------------------------------------ install

const REINSTALL: &str = "Install Tileception again: the package, or `make install` from a checkout";

/// The programs the session entry names: its `Exec`, and its `TryExec`.
fn entry_programs(environment: &Environment) -> Result<(PathBuf, Option<PathBuf>), Outcome> {
    let text = std::fs::read_to_string(environment.system(SESSION_ENTRY)).map_err(|error| {
        let problem = if error.kind() == std::io::ErrorKind::NotFound {
            "is missing, so the login screen does not offer Tileception".into()
        } else {
            format!("could not be read: {error}")
        };
        failed(format!("{SESSION_ENTRY} {problem}"), REINSTALL)
    })?;
    let program = |key: &str| {
        let value = text.lines().find_map(|line| line.trim().strip_prefix(key)?.trim_start().strip_prefix('='))?;
        value.split_whitespace().next().map(|program| PathBuf::from(program.trim_matches('"')))
    };
    let exec = program("Exec").ok_or_else(|| failed(format!("{SESSION_ENTRY} starts nothing"), REINSTALL))?;
    Ok((exec, program("TryExec")))
}

/// The installed compositor: `tileception-session` starts the one beside it.
fn installed_program(environment: &Environment) -> Option<PathBuf> {
    Some(entry_programs(environment).ok()?.0.with_file_name("tileception"))
}

fn session_entry(context: &Context) -> Outcome {
    let environment = &context.environment;
    let (exec, try_exec) = match entry_programs(environment) {
        Ok(programs) => programs,
        Err(outcome) => return outcome,
    };
    let compositor = exec.with_file_name("tileception");
    for program in [Some(exec), try_exec, Some(compositor)].into_iter().flatten() {
        // A bare name is looked up like the login screen does.
        let found = if program.is_absolute() {
            executable(&environment.system(&program))
        } else {
            program.to_str().is_some_and(|name| environment.on_path(name))
        };
        if !found {
            return failed(format!("it needs {}, which is missing or not executable", program.display()), REINSTALL);
        }
    }
    okay("it and its programs are installed")
}

fn helpers(context: &Context) -> Outcome {
    let environment = &context.environment;
    let Some(program) = installed_program(environment) else {
        return skipped("needs the session entry, which says where Tileception is installed");
    };
    let beside = ["tileception-power", "tileception-screenshot", "tileception-setup", "tileception-clip-persist"]
        .map(|helper| program.with_file_name(helper));
    let missing: Vec<String> = beside
        .into_iter()
        .chain([PathBuf::from(tileception_updates::task::HELPER)])
        .filter(|helper| !executable(&environment.system(helper)))
        .map(|helper| helper.display().to_string())
        .collect();
    if missing.is_empty() {
        return okay("they are installed");
    }
    warning(format!("missing or not executable: {}", missing.join(", ")), REINSTALL)
}

fn version(context: &Context) -> Outcome {
    use std::os::unix::fs::MetadataExt;
    if !context.session.running {
        return skipped("needs a running session");
    }
    let environment = &context.environment;
    let Some(installed) = installed_program(environment) else {
        return skipped("needs the session entry, which says where Tileception is installed");
    };
    let unknown = |why: String| warning(why, "Log out and back in if Tileception was updated since you logged in");
    let Some(pid) = context.session.pid else {
        return unknown("could not tell which program the running Tileception is".into());
    };
    let running = environment.system(format!("/proc/{pid}/exe"));
    let target = match std::fs::read_link(&running) {
        Ok(target) => target,
        Err(error) => return unknown(format!("could not tell which program the running Tileception is: {error}")),
    };
    let restart = "Restart Tileception with `tileception msg restart`, which closes open windows, or log in again";
    if target.to_string_lossy().ends_with(" (deleted)") {
        return warning("the running Tileception was replaced by another version since it started", restart);
    }
    let file = |path: &Path| std::fs::metadata(path).map(|metadata| (metadata.dev(), metadata.ino())).ok();
    if file(&running) == file(&environment.system(&installed)) {
        return okay("the running Tileception is the installed one");
    }
    warning(
        format!("the running Tileception is {}, not the installed {}", target.display(), installed.display()),
        "This is expected for a build you started yourself. Otherwise log in again",
    )
}

// ----------------------------------------------------------------- graphics

/// The GPUs' render nodes, such as `/dev/dri/renderD128`.
fn render_nodes(environment: &Environment) -> Vec<PathBuf> {
    let mut nodes: Vec<PathBuf> = std::fs::read_dir(environment.system("/dev/dri"))
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("renderD")))
        .collect();
    nodes.sort();
    nodes
}

fn node_names(nodes: &[PathBuf]) -> String {
    nodes.iter().filter_map(|node| Some(node.file_name()?.to_string_lossy())).collect::<Vec<_>>().join(", ")
}

fn graphics_device(context: &Context) -> Outcome {
    let environment = &context.environment;
    let nodes = render_nodes(environment);
    if nodes.is_empty() {
        return warning(
            "there is no GPU render node in /dev/dri, so drawing is done in software, which is slow",
            "Check that the graphics driver is installed and loaded, and that a virtual machine has 3D acceleration",
        );
    }
    let cards = crate::graphics::cards(&environment.root);
    if cards.is_empty() { okay(format!("{} found", node_names(&nodes))) } else { okay(cards.join("; ")) }
}

fn graphics_access(context: &Context) -> Outcome {
    let nodes = render_nodes(&context.environment);
    if nodes.is_empty() {
        return skipped("there is no GPU render node");
    }
    let mut refused = None;
    let mut open = Vec::new();
    for node in nodes {
        match std::fs::OpenOptions::new().read(true).write(true).open(&node) {
            Ok(_) => open.push(node),
            Err(error) => refused = Some(error),
        }
    }
    match refused {
        None => okay(format!("{} can be opened", node_names(&open))),
        Some(_) if !open.is_empty() => okay(format!("{} can be opened, other GPUs cannot", node_names(&open))),
        Some(error) => warning(
            format!("the GPU cannot be opened from here: {error}"),
            "A login session gets access to the GPU from its seat, which SSH and some text consoles do not have. If \
             this was run in the session, check the permissions of /dev/dri/renderD*",
        ),
    }
}

fn graphics_rendering(context: &Context) -> Outcome {
    let log = match &context.log {
        Ok(log) => log,
        Err(NoLog::Missing) => return skipped("there is no session log that names the renderer"),
        Err(_) => return skipped("needs the session log, which could not be read"),
    };
    let software = ["llvmpipe", "softpipe", "software renderer", "software rasterizer"];
    if log.lines().any(|line| !line.contains(" program: ") && software.iter().any(|name| line.contains(name))) {
        return warning(
            "the session log says drawing was done in software, which is slow",
            "Check that the graphics driver is installed and loaded, and that a virtual machine has 3D acceleration",
        );
    }
    match log.lines().rev().find_map(|line| Some(line.split_once("using primary renderer on ")?.1)) {
        Some(device) => okay(format!("the last session rendered on {device}")),
        None => skipped("the session log does not name the renderer"),
    }
}

// ------------------------------------------------------------------ session

fn session_bus(context: &Context) -> Outcome {
    let error = match (context.environment.names)(Bus::Session) {
        Ok(_) => return okay("it answers"),
        Err(error) => error,
    };
    if context.session.running && context.session.desktop {
        return failed(
            format!("it does not answer: {error}"),
            "Install dbus-user-session, or your distribution's package for a user session bus, and log in again",
        );
    }
    warning(
        format!("it cannot be reached from here: {error}"),
        "Run this as the user who logs in to Tileception, in a login session or on a text console",
    )
}

/// The names on the session bus, or what to say instead. [`session_bus`]
/// reports a bus that does not answer.
fn session_names(context: &Context) -> Result<Names, Outcome> {
    (context.environment.names)(Bus::Session).map_err(|_| skipped("needs the session bus"))
}

/// The portal configuration in use for Tileception.
fn portals_conf(environment: &Environment) -> Option<String> {
    [
        environment.config_home.join("xdg-desktop-portal"),
        environment.system("/etc/xdg/xdg-desktop-portal"),
        environment.system("/etc/xdg-desktop-portal"),
        environment.system("/usr/share/xdg-desktop-portal"),
    ]
    .iter()
    .flat_map(|folder| ["tileception-portals.conf", "portals.conf"].map(|name| folder.join(name)))
    .find_map(|path| std::fs::read_to_string(path).ok())
}

/// The backends `conf` lists for `key`, in order.
fn preferred(conf: &str, key: &str) -> Option<Vec<String>> {
    conf.lines()
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| name.trim() == key)
        .map(|(_, value)| value.split(';').map(str::trim).filter(|name| !name.is_empty()).map(Into::into).collect())
}

/// Who serves a portal interface.
enum Backend {
    /// The settings say `none`.
    Off,
    Named(String),
    /// None of the settings' backends does; xdg-desktop-portal then tries GTK.
    Fallback,
}

/// The backend xdg-desktop-portal picks for `interface`: the first one that
/// is installed and has the interface, from the interface's own list and then
/// from `default`. `none` in `default` only counts for an interface without a
/// list.
fn portal_for(environment: &Environment, interface: &str) -> Backend {
    let conf = portals_conf(environment).unwrap_or_default();
    let lists: Vec<_> = [interface, "default"].iter().filter_map(|key| preferred(&conf, key)).collect();
    if lists.first().is_some_and(|names| names.iter().any(|name| name == "none")) {
        return Backend::Off;
    }
    let serves = |name: &str| {
        std::fs::read_to_string(environment.system(format!("{PORTALS}/{name}.portal")))
            .ok()
            .and_then(|portal| preferred(&portal, "Interfaces"))
            .is_some_and(|interfaces| interfaces.iter().any(|served| served == interface))
    };
    for name in lists.into_iter().flatten() {
        if name != "*" {
            if serves(&name) {
                return Backend::Named(name);
            }
            continue;
        }
        // Any backend, by name.
        let mut installed: Vec<String> = std::fs::read_dir(environment.system(PORTALS))
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.file_name().to_str()?.strip_suffix(".portal")?.to_string()))
            .collect();
        installed.sort();
        if let Some(name) = installed.into_iter().find(|name| serves(name)) {
            return Backend::Named(name);
        }
    }
    Backend::Fallback
}

fn portal_files(context: &Context) -> Outcome {
    let environment = &context.environment;
    let portal = format!("{PORTALS}/tileception.portal");
    if !environment.system(&portal).is_file() {
        return failed(
            format!("{portal} is missing, so applications cannot use Tileception's portal backend"),
            REINSTALL,
        );
    }
    if portals_conf(environment).is_none() {
        return warning(
            "tileception-portals.conf is missing, so screen sharing and file choosers may use the wrong backend",
            REINSTALL,
        );
    }
    okay("they are installed")
}

fn portal_service(context: &Context) -> Outcome {
    if let Some(outcome) = context.without_desktop() {
        return outcome;
    }
    match session_names(context) {
        Ok(names) if names.owned.contains(crate::appearance::NAME) => okay("Tileception's runs"),
        Ok(_) => failed(
            "Tileception's portal backend is not on the session bus: dark mode, screen sharing and global shortcuts \
             do not work in applications",
            "Look for \"portal\" in the session's log, then log in again",
        ),
        Err(outcome) => outcome,
    }
}

/// The backend for file choosers and permission prompts.
fn portal_gtk(context: &Context) -> Outcome {
    let environment = &context.environment;
    // One the user chose instead is not a failure.
    match portal_for(environment, "org.freedesktop.impl.portal.FileChooser") {
        Backend::Off => return skipped("file choosers are switched off in the portal settings"),
        Backend::Named(name) if name != "gtk" => {
            return skipped(format!("the portal settings use {name} instead"));
        }
        Backend::Named(_) | Backend::Fallback => {}
    }
    let effect = "file choosers and permission prompts of many applications do not open";
    portal_backend(context, "gtk", crate::PORTAL_BACKENDS[0], effect, failed)
}

fn portal_wlr(context: &Context) -> Outcome {
    let conf = portals_conf(&context.environment).unwrap_or_default();
    let chosen = preferred(&conf, "org.freedesktop.impl.portal.ScreenCast").unwrap_or_default();
    if !chosen.is_empty() && !chosen.iter().any(|name| name == "wlr") {
        return skipped(format!("the portal settings use {} instead", chosen.join(", ")));
    }
    let effect = "applications cannot share the screen or take screenshots";
    portal_backend(context, "wlr", crate::PORTAL_BACKENDS[1], effect, warning)
}

/// Whether the portal backend `name` is installed and its `unit` did not
/// fail. `problem` makes the outcome when something is wrong.
fn portal_backend(
    context: &Context,
    name: &str,
    unit: &str,
    effect: &str,
    problem: fn(String, String) -> Outcome,
) -> Outcome {
    let package = format!("xdg-desktop-portal-{name}");
    if !context.environment.system(format!("{PORTALS}/{name}.portal")).is_file() {
        return problem(
            format!("{package} is not installed: {effect}"),
            format!("Install the {package} package, then log in again"),
        );
    }
    if let Some(outcome) = context.without_desktop() {
        return Outcome {
            message: format!("{package} is installed. Whether it runs was not checked: {}", outcome.message),
            ..outcome
        };
    }
    let state = match (context.environment.run)(
        "systemctl",
        &["--user", "show", unit, "--property=LoadState,ActiveState,SubState,Result"],
    ) {
        Ok(state) => state,
        Err(error) => {
            return warning(
                format!("{package} is installed, but its state is unknown: {error}"),
                format!("Check `systemctl --user status {unit}`"),
            );
        }
    };
    let property = |name: &str| {
        state.lines().filter_map(|line| line.split_once('=')).find(|(key, _)| *key == name).map_or("", |found| found.1)
    };
    let repair = format!(
        "`journalctl --user -b -u {unit}` says why. `systemctl --user reset-failed {unit}` and `systemctl --user \
         start {unit}` start it again"
    );
    match (property("LoadState"), property("ActiveState")) {
        (_, "failed") => problem(format!("{package} failed ({}): {effect}", property("Result")), repair),
        (_, "active") => okay(format!("{package} runs")),
        ("loaded", _) => okay(format!("{package} is installed and starts when it is needed")),
        _ => problem(
            format!("{package} has no usable systemd unit {unit}: {effect}"),
            format!("Install the {package} package again, then log in again"),
        ),
    }
}

fn xwayland(context: &Context) -> Outcome {
    let environment = &context.environment;
    if !environment.on_path("Xwayland") {
        return warning(
            "it is not installed, so X11 programs do not run",
            "Install the xwayland package if you use X11 programs",
        );
    }
    if let Some(outcome) = context.without_desktop() {
        return Outcome {
            message: format!("it is installed. Whether it runs was not checked: {}", outcome.message),
            ..outcome
        };
    }
    let next = "Look for \"Xwayland\" in the session's log, then log in again";
    let variables = match (environment.run)("systemctl", &["--user", "show-environment"]) {
        Ok(variables) => variables,
        Err(error) => return warning(format!("could not tell whether Xwayland runs: {error}"), next),
    };
    // `:1`, or `:1.0` with a screen.
    let display = variables
        .lines()
        .find_map(|line| line.strip_prefix("DISPLAY=:"))
        .and_then(|display| display.split('.').next()?.parse::<u32>().ok());
    match display {
        Some(display) if environment.system(format!("/tmp/.X11-unix/X{display}")).exists() => {
            okay(format!("it runs on display :{display}"))
        }
        Some(display) => warning(format!("X11 programs are sent to display :{display}, which is gone"), next),
        None => warning("the session names no X11 display, so X11 programs do not run", next),
    }
}

// ----------------------------------------------------------------- services

const NO_POLKIT: &str = "programs cannot ask for an administrator's password";

fn polkit(context: &Context) -> Outcome {
    let environment = &context.environment;
    if !context.config.shell.polkit() {
        return skipped("Tileception's polkit agent is switched off in [shell]");
    }
    match (environment.names)(Bus::System) {
        Ok(names) if names.available(crate::polkit::AUTHORITY) => {}
        Ok(_) => {
            return warning(format!("it is not installed: {NO_POLKIT}"), "Install the polkitd and pkexec packages");
        }
        Err(error) => {
            return warning(
                format!("the system bus cannot be reached, which polkit needs: {error}"),
                "Check that the dbus service runs",
            );
        }
    }
    let helper = crate::polkit::HELPERS.iter().any(|path| environment.system(path).exists());
    if !helper && !environment.system(crate::polkit::HELPER_SOCKET).exists() {
        return warning(format!("its agent helper is missing: {NO_POLKIT}"), "Install the polkitd package again");
    }
    okay("it is available")
}

/// Polkit does not say who the session's agent is, but the log does.
fn polkit_agent(context: &Context) -> Outcome {
    if !context.config.shell.polkit() {
        return skipped("Tileception's polkit agent is switched off in [shell]");
    }
    if let Some(outcome) = context.without_desktop() {
        return outcome;
    }
    if matches!(context.log, Err(NoLog::Unreadable(_) | NoLog::TimedOut)) {
        return skipped("needs the session log, which could not be read");
    }
    let last = context.log.as_ref().ok().and_then(|log| {
        log.lines().rev().find(|line| !line.contains(" program: ") && line.contains("the polkit authentication agent"))
    });
    match last {
        Some(line) if line.contains("registered as") => okay("Tileception asks for administrator passwords"),
        Some(line) if line.contains("already exists") => skipped("another polkit agent serves this session"),
        Some(line) => warning(
            format!("Tileception is not the polkit agent: {}", line.rsplit("agent: ").next().unwrap_or(line)),
            "Check that the polkit service runs, then log in again. With an agent of your own, set polkit = \"none\" \
             under [shell]",
        ),
        None => skipped("the session log does not say whether Tileception is the polkit agent"),
    }
}

fn notifications(context: &Context) -> Outcome {
    match context.config.shell.notifications() {
        Part::Off => return skipped("notifications are switched off in [shell]"),
        Part::Command(_) => return skipped("another program is set for notifications in [shell]"),
        Part::Builtin => {}
    }
    if let Some(outcome) = context.without_desktop() {
        return outcome;
    }
    match session_names(context) {
        Ok(names) if names.owned.contains("org.freedesktop.Notifications") => okay("notifications are received"),
        Ok(_) => failed(
            "nothing receives notifications on the session bus",
            "Look for \"notifications\" in the session's log, then log in again",
        ),
        Err(outcome) => outcome,
    }
}

fn pipewire(context: &Context) -> Outcome {
    let Some(runtime) = &context.environment.runtime else { return skipped("XDG_RUNTIME_DIR is not set") };
    // Only looked at: connecting would start the service.
    if runtime.join("pipewire-0").exists() {
        return okay("it is available");
    }
    warning(
        "its socket is missing: screen sharing does not work, nor does sound that goes through it",
        "Install the pipewire package and start it with `systemctl --user start pipewire.socket`",
    )
}

/// Does not use `Atspi::connect`, which switches accessibility on.
fn accessibility(context: &Context) -> Outcome {
    match session_names(context) {
        Ok(names) if names.available("org.a11y.Bus") => okay("the accessibility bus is available"),
        Ok(_) => warning(
            "the accessibility bus is missing: screen readers do not work, and computer use sees no controls",
            "Install the at-spi2-core package if you need it",
        ),
        Err(outcome) => outcome,
    }
}

// ------------------------------------------------------------- login screen

/// The program greetd runs as the login screen, when that is Tileception's:
/// the test `tileception-setup` uses too. Otherwise what to say.
fn greeter_program(environment: &Environment) -> Result<PathBuf, Outcome> {
    let manager = std::fs::read_link(environment.system("/etc/systemd/system/display-manager.service"));
    if !manager.is_ok_and(|unit| unit.file_name().is_some_and(|name| name == "greetd.service")) {
        return Err(skipped("Tileception's login screen is not in use"));
    }
    let text = std::fs::read_to_string(environment.system(GREETD_CONFIG)).map_err(|error| {
        warning(
            format!("greetd is the login screen, but {GREETD_CONFIG} could not be read: {error}"),
            "Ask an administrator to check that file",
        )
    })?;
    text.lines()
        .map(str::trim_start)
        .filter(|line| !line.starts_with('#'))
        .find_map(|line| {
            let (command, _) = line.split_once("tileception --greeter")?;
            let folder = command.rsplit(['"', '\'', ' ', '=']).next()?;
            Some(PathBuf::from(format!("{folder}tileception")))
        })
        .ok_or_else(|| skipped("greetd runs another login screen"))
}

fn login_service(context: &Context) -> Outcome {
    let environment = &context.environment;
    let program = match greeter_program(environment) {
        Ok(program) => program,
        Err(outcome) => return outcome,
    };
    if program.is_absolute() && !executable(&environment.system(&program)) {
        return failed(
            format!("the login screen needs {}, which is missing or not executable", program.display()),
            "Install Tileception again, or go back to the previous login screen with `tileception setup --greeter \
             previous`",
        );
    }
    let status = "Check `systemctl status greetd`";
    match (environment.run)("systemctl", &["show", "greetd.service", "--property=ActiveState,Result"]) {
        Ok(state) if state.contains("ActiveState=failed") => {
            failed("greetd, which runs the login screen, failed", "`journalctl -b -u greetd` says why")
        }
        Ok(state) if state.contains("ActiveState=active") => okay("greetd runs Tileception's login screen"),
        Ok(_) => warning(
            "greetd does not run now, so Tileception's login screen has not started",
            format!("It starts at the next boot if it was just set up. {status}"),
        ),
        Err(error) => warning(format!("could not tell whether greetd runs: {error}"), status),
    }
}

fn login_settings(context: &Context) -> Outcome {
    let environment = &context.environment;
    if let Err(outcome) = greeter_program(environment) {
        return Outcome { status: Status::Skipped, next_step: None, ..outcome };
    }
    let path = environment.greeter_settings.display();
    let text = match std::fs::read_to_string(&environment.greeter_settings) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return okay(format!("there is no {path}, so the login screen uses the defaults"));
        }
        Err(error) => {
            return warning(
                format!("could not read {path}: {error}"),
                "The login screen has to be able to read it too: make it readable for everyone",
            );
        }
    };
    let error = match toml::from_str::<GreeterFile>(&text) {
        Err(error) if toml::from_str::<toml::Table>(&text).is_err() => syntax_error(&error, &text),
        Err(error) => toml_error(&error, &text),
        Ok(_) => match GreeterFile::parse(&text) {
            Ok(_) => return okay(format!("{path} loads")),
            // It has the same [theme] as config.toml, whose reader says where
            // a mistake is.
            Err(_) => {
                let mut problems = Config::parse_lenient(&text).map(|(_, problems)| problems).unwrap_or_default();
                problems.retain(|problem| problem.path.starts_with("theme."));
                if problems.is_empty() {
                    "[panels] columns must include \"login\"".into()
                } else {
                    without_values(&problems)
                }
            }
        },
    };
    failed(
        format!("the login screen ignores {path} and uses the defaults: {error}"),
        "Correct the file; docs/greeter.md explains the settings",
    )
}

// ------------------------------------------------------------- last session

/// A session's log, without its colours.
struct Log {
    text: String,
    /// Whether the middle of a long log was left out.
    cut: bool,
}

/// Why there is no [`Log`].
#[derive(Debug)]
enum NoLog {
    Missing,
    Unreadable(String),
    /// Reading it takes too long.
    TimedOut,
}

impl Log {
    fn read(path: &Path) -> Result<Log, NoLog> {
        Log::read_ends(path).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => NoLog::Missing,
            _ => NoLog::Unreadable(error.to_string()),
        })
    }

    fn read_ends(path: &Path) -> std::io::Result<Log> {
        let mut file = std::fs::File::open(path)?;
        let length = file.metadata()?.len();
        let mut bytes = Vec::new();
        let cut = length > LOG_HEAD + LOG_TAIL;
        if cut {
            // The start of a session says how its services came up.
            (&mut file).take(LOG_HEAD).read_to_end(&mut bytes)?;
            bytes.push(b'\n');
            file.seek(SeekFrom::Start(length - LOG_TAIL))?;
        }
        // The session may still be writing.
        file.take(LOG_HEAD + LOG_TAIL).read_to_end(&mut bytes)?;
        Ok(Log { text: without_ansi(&String::from_utf8_lossy(&bytes)), cut })
    }

    fn lines(&self) -> std::str::Lines<'_> {
        self.text.lines()
    }
}

/// Removes the colour codes of the log (`ESC [ ... letter`).
fn without_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character != '\u{1b}' {
            out.push(character);
        } else if characters.next() == Some('[') {
            for code in characters.by_ref() {
                if ('@'..='~').contains(&code) {
                    break;
                }
            }
        }
    }
    out
}

/// The time and the rest of an error line: `<time> ERROR <where>: <message>`.
fn error_line(line: &str) -> Option<(&str, &str)> {
    let (time, rest) = line.split_once(' ')?;
    let rest = rest.trim_start().strip_prefix("ERROR ")?;
    // What the bar's health light leaves out too. The spans come first.
    let driver = rest
        .find("smithay::backend::renderer::gles")
        .and_then(|start| rest[start..].split_once(": "))
        .is_some_and(|(target, message)| crate::bar::from_gl_driver(target, message));
    (!driver).then_some((time, rest))
}

/// A panic's place. Programs' output has a prefix in the log, so a line that
/// starts like this is Tileception's own.
fn panic_line(line: &str) -> Option<&str> {
    line.strip_prefix("thread '")?.split_once("panicked at ").map(|(_, place)| place.trim_end_matches(':'))
}

/// An error without what it says about a settings file, which can quote a
/// rejected value. The checks of those files say what is wrong in them.
fn quotable(error: &str) -> &str {
    if error.starts_with("tileception::config: ") {
        "tileception::config: a problem with config.toml"
    } else if error.starts_with("tileception::greeter::settings: ") {
        "tileception::greeter::settings: a problem with the login screen's settings"
    } else {
        error
    }
}

fn log_outcome(log: &Result<Log, NoLog>, name: &str, current: bool) -> Outcome {
    let log = match log {
        Ok(log) => log,
        Err(NoLog::Missing) => {
            return skipped(if current {
                "there is no session log. After a login that failed, say so in a report: the session did not get as \
                 far as starting Tileception"
            } else {
                "there is no log of a previous session"
            });
        }
        Err(NoLog::Unreadable(error)) => {
            return warning(format!("{name} could not be read: {error}"), "Make the file readable for your user");
        }
        Err(NoLog::TimedOut) => return no_answer(),
    };
    let part = if log.cut { " (only its start and end were read)" } else { "" };
    let file = if current { "tileception.log" } else { "tileception.log.old" };
    let next = format!("Read {file} in ~/.local/state/tileception, and report the problem if it keeps happening");
    if let Some((index, place)) =
        log.lines().enumerate().filter_map(|(index, line)| Some((index, panic_line(line)?))).last()
    {
        let message = log.lines().nth(index + 1).unwrap_or_default();
        let message = format!("{name} has a panic at {place}: {message}{part}");
        return if current { failed(message, next) } else { warning(message, next) };
    }
    let errors: Vec<(&str, &str)> = log.lines().filter_map(error_line).collect();
    match errors.last() {
        Some((time, last)) => warning(
            format!("{name} has {}{part}, the last at {time}: {}", counted(errors.len(), "error"), quotable(last)),
            format!("They may be old or harmless. {next}"),
        ),
        None => okay(format!("{name} has no errors{part}")),
    }
}

// ------------------------------------------------------------------ running

/// Runs `work` on a thread of its own. The caller waits only so long for the
/// answer, and leaves a thread that is stuck behind.
fn on_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver
}

fn no_answer() -> Outcome {
    warning("this check got no answer in time", "Something it asks hangs. Run the check again, or log in again first")
}

impl Context {
    fn gather(environment: Environment, deadline: Duration) -> Context {
        let until = Instant::now() + deadline;
        let shared = || environment.clone();
        let (for_session, for_config) = (shared(), shared());
        let session = on_thread(move || Session::find(&for_session));
        let config = on_thread(move || ConfigCheck::read(&for_config));
        let log = |name: &str| {
            let path = environment.state.join(name);
            on_thread(move || Log::read(&path))
        };
        let (log, previous_log) = (log("tileception.log"), log("tileception.log.old"));
        let left = || until.saturating_duration_since(Instant::now());
        Context {
            session: session.recv_timeout(left()).unwrap_or_else(|_| Session::none(no_answer())),
            config: config
                .recv_timeout(left())
                .unwrap_or_else(|_| ConfigCheck { outcome: no_answer(), shell: ShellConfig::default() }),
            log: log.recv_timeout(left()).unwrap_or(Err(NoLog::TimedOut)),
            previous_log: previous_log.recv_timeout(left()).unwrap_or(Err(NoLog::TimedOut)),
            environment,
        }
    }
}

/// Runs every check at once and returns the findings in the order of
/// `checks`.
fn examine(environment: Environment, checks: &[Check], deadline: Duration, masker: &Masker) -> Vec<Finding> {
    let context = Arc::new(Context::gather(environment, deadline));
    let answers: Vec<_> = checks
        .iter()
        .map(|(key, name, check)| {
            let (check, context) = (*check, context.clone());
            (*key, *name, on_thread(move || check(&context)))
        })
        .collect();
    let until = Instant::now() + deadline;
    answers
        .into_iter()
        .map(|(key, name, answer)| {
            let left = until.saturating_duration_since(Instant::now());
            Finding::new(key, name, answer.recv_timeout(left).unwrap_or_else(|_| no_answer()), masker)
        })
        .collect()
}

/// Makes text from elsewhere safe to print and share: one line, without
/// control characters, masked before it is shortened, because half a token is
/// no longer recognised.
fn presentable(text: &str, masker: &Masker) -> String {
    let line: String =
        text.trim().chars().map(|character| if character.is_control() { ' ' } else { character }).collect();
    let masked = masker.mask(&line);
    match masked.char_indices().nth(MESSAGE_MAX) {
        Some((end, _)) => format!("{}…", &masked[..end]),
        None => masked,
    }
}

impl Finding {
    fn new(key: &'static str, name: &'static str, outcome: Outcome, masker: &Masker) -> Finding {
        Finding {
            key,
            group: key.split('.').next().unwrap_or(key),
            name,
            status: outcome.status,
            message: presentable(&outcome.message, masker),
            next_step: outcome.next_step.map(|next| presentable(&next, masker)),
        }
    }
}

#[derive(Serialize)]
struct Report {
    version: &'static str,
    /// The worst of the checks.
    status: Status,
    checks: Vec<Finding>,
}

impl Report {
    fn new(checks: Vec<Finding>) -> Report {
        let has = |status| checks.iter().any(|finding| finding.status == status);
        let status =
            [Status::Failed, Status::Warning].into_iter().find(|status| has(*status)).unwrap_or(Status::Healthy);
        Report { version: env!("CARGO_PKG_VERSION"), status, checks }
    }

    fn exit_code(&self) -> i32 {
        i32::from(self.status == Status::Failed)
    }

    fn json(&self) -> String {
        serde_json::to_string_pretty(self).expect("a report holds only text") + "\n"
    }

    fn text(&self) -> String {
        let mut out = format!("Tileception {}\n", self.version);
        let mut group = "";
        for finding in &self.checks {
            if finding.group != group {
                group = finding.group;
                out.push_str(&format!("\n{}\n", heading(group)));
            }
            out.push_str(&format!("  {:<8} {}: {}\n", finding.status.name(), finding.name, finding.message));
            if let Some(next) = &finding.next_step {
                out.push_str(&format!("           Next: {next}\n"));
            }
        }
        let count = |status| self.checks.iter().filter(|finding| finding.status == status).count();
        out.push_str(&format!(
            "\n{} failed, {}, {} ok, {} skipped\n",
            count(Status::Failed),
            counted(count(Status::Warning), "warning"),
            count(Status::Healthy),
            count(Status::Skipped)
        ));
        out
    }
}

#[derive(Debug, PartialEq)]
enum Request {
    Help,
    Check { json: bool },
}

fn parse(args: &[String]) -> Result<Request, String> {
    let mut json = false;
    for argument in args {
        match argument.as_str() {
            "-h" | "--help" => return Ok(Request::Help),
            "--json" => json = true,
            other => return Err(format!("unknown argument {other:?}")),
        }
    }
    Ok(Request::Check { json })
}

/// `tileception check ...`. Returns the exit code. The caller has to exit
/// with it: a thread that hangs may still be there.
pub fn run(args: &[String]) -> i32 {
    let (text, code) = match parse(args) {
        Ok(Request::Help) => (HELP.to_string(), 0),
        Ok(Request::Check { json }) => {
            let masker = Masker::for_this_computer();
            let report = Report::new(examine(Environment::from_system(), &CHECKS, DEADLINE, &masker));
            (if json { report.json() } else { report.text() }, report.exit_code())
        }
        Err(error) => {
            eprintln!("tileception check: {error}\n\n{HELP}");
            return 2;
        }
    };
    // A reader that stops early, such as `head`, is no failure.
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush());
    code
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use std::{
        collections::BTreeMap,
        os::unix::{fs::symlink, net::UnixListener},
    };

    use super::*;

    const LOG: &str = "\u{1b}[2m2027-01-01T10:00:00Z\u{1b}[0m \u{1b}[32m INFO\u{1b}[0m \u{1b}[2mtileception::udev\u{1b}[0m\u{1b}[2m:\u{1b}[0m using primary renderer on /dev/dri/card0
2027-01-01T10:00:01Z  INFO tileception::polkit: registered as the polkit authentication agent
2027-01-01T10:00:02Z  INFO program: [alacritty] thread 'main' panicked at src/main.rs:1:1:
2027-01-01T10:00:03Z ERROR renderer_gles2{id=1}: smithay::backend::renderer::gles: [GL] harmless
";

    fn names(names: &[&str]) -> HashSet<String> {
        names.iter().map(ToString::to_string).collect()
    }

    /// A computer in a folder, with a desktop session that works.
    struct Computer {
        folder: PathBuf,
        environment: Environment,
    }

    impl Computer {
        fn new(name: &str) -> Computer {
            // Short, as a socket's path may be at most 108 bytes.
            let folder = std::env::temp_dir().join(format!("tc-check-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            let home = folder.join("home/robin");
            let runtime = folder.join("run/user/1000");
            std::fs::create_dir_all(&runtime).unwrap();
            let computer = Computer {
                environment: Environment {
                    root: folder.clone(),
                    config: home.join(".config/tileception/config.toml"),
                    config_home: home.join(".config"),
                    state: home.join(".local/state/tileception"),
                    greeter_settings: folder.join("etc/tileception/greeter.toml"),
                    runtime: Some(runtime.clone()),
                    socket: None,
                    wayland_display: None,
                    path: vec!["/usr/bin".into()],
                    names: Arc::new(|bus| {
                        let owned = match bus {
                            Bus::Session => names(&[crate::appearance::NAME, "org.freedesktop.Notifications"]),
                            Bus::System => names(&[]),
                        };
                        Ok(Names { owned, activatable: names(&["org.a11y.Bus", crate::polkit::AUTHORITY]) })
                    }),
                    run: Arc::new(|_, args| {
                        Ok(if args.contains(&"show-environment") {
                            "HOME=/home/robin\nDISPLAY=:1\n".into()
                        } else {
                            "LoadState=loaded\nActiveState=active\nSubState=running\nResult=success\n".into()
                        })
                    }),
                },
                folder,
            };
            for program in [
                "tileception",
                "tileception-session",
                "tileception-power",
                "tileception-screenshot",
                "tileception-setup",
            ] {
                computer.program(&format!("usr/bin/{program}"));
            }
            computer.program("usr/bin/tileception-clip-persist");
            computer.program("usr/bin/Xwayland");
            computer.program(tileception_updates::task::HELPER);
            computer.write(
                SESSION_ENTRY,
                "[Desktop Entry]\nName=Tileception\nExec=/usr/bin/tileception-session\nTryExec=/usr/bin/tileception\n",
            );
            computer
                .write(&format!("{PORTALS}/tileception.portal"), include_str!("../../../resources/tileception.portal"));
            computer.portal("gtk", "FileChooser;org.freedesktop.impl.portal.Access");
            computer.portal("wlr", "Screenshot;org.freedesktop.impl.portal.ScreenCast");
            computer.write(
                "usr/share/xdg-desktop-portal/tileception-portals.conf",
                include_str!("../../../resources/tileception-portals.conf"),
            );
            computer.write(crate::polkit::HELPERS[0], "");
            computer.write("dev/dri/renderD128", "");
            computer.write("tmp/.X11-unix/X1", "");
            computer.write("run/user/1000/pipewire-0", "");
            computer.write("home/robin/.config/tileception/config.toml", crate::config::DEFAULT);
            computer.write("home/robin/.local/state/tileception/tileception.log", LOG);
            computer
        }

        fn path(&self, path: &str) -> PathBuf {
            self.folder.join(path.trim_start_matches('/'))
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.path(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn program(&self, path: &str) {
            self.write(path, "");
            std::fs::set_permissions(self.path(path), std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn portal(&self, name: &str, interfaces: &str) {
            let text = format!("[portal]\nInterfaces=org.freedesktop.impl.portal.{interfaces};\n");
            self.write(&format!("{PORTALS}/{name}.portal"), &text);
        }

        fn remove(&self, path: &str) {
            std::fs::remove_file(self.path(path)).unwrap();
        }

        fn config(&self, text: &str) {
            self.write("home/robin/.config/tileception/config.toml", text);
        }

        /// Starts a session, this test itself, started with `mode`.
        fn session(self, mode: &str) -> Computer {
            let socket = self.path("run/user/1000/tileception-wayland-1.sock");
            self.write("run/user/1000/wayland-1", "");
            let listener = UnixListener::bind(socket).unwrap();
            std::thread::spawn(move || {
                while let Ok((mut stream, _)) = listener.accept() {
                    let _ = stream.read(&mut [0; 64]);
                    let _ = stream.write_all(b"root\n");
                }
            });
            let process = format!("proc/{}", std::process::id());
            self.write(&format!("{process}/cmdline"), &format!("tileception\0{mode}\0"));
            symlink(self.path("usr/bin/tileception"), self.path(&format!("{process}/exe"))).unwrap();
            self
        }

        fn check(&self) -> Report {
            let home = self.path("home/robin");
            let masker = Masker::new(&home.to_string_lossy(), "robin", "deskhost");
            Report::new(examine(self.environment.clone(), &CHECKS, Duration::from_secs(20), &masker))
        }

        /// Every file, with its contents and when it last changed.
        fn files(&self) -> BTreeMap<PathBuf, (Option<Vec<u8>>, std::time::SystemTime)> {
            let mut files = BTreeMap::new();
            let mut folders = vec![self.folder.clone()];
            while let Some(folder) = folders.pop() {
                for entry in std::fs::read_dir(folder).unwrap() {
                    let path = entry.unwrap().path();
                    let metadata = path.symlink_metadata().unwrap();
                    if metadata.is_dir() {
                        folders.push(path.clone());
                    }
                    let text = metadata.is_file().then(|| std::fs::read(&path).unwrap());
                    files.insert(path, (text, metadata.modified().unwrap()));
                }
            }
            files
        }
    }

    impl Drop for Computer {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    impl Report {
        fn finding(&self, key: &str) -> &Finding {
            self.checks.iter().find(|finding| finding.key == key).unwrap()
        }

        fn ids(&self, status: Status) -> Vec<&str> {
            self.checks.iter().filter(|finding| finding.status == status).map(|finding| finding.key).collect()
        }
    }

    #[test]
    fn a_healthy_session_has_no_problems() {
        let report = Computer::new("healthy").session("--session").check();
        assert_eq!(report.ids(Status::Failed), [""; 0], "{}", report.text());
        assert_eq!(report.ids(Status::Warning), [""; 0], "{}", report.text());
        // No greeter and no earlier session.
        assert_eq!(report.ids(Status::Skipped), ["login.service", "login.settings", "log.previous"]);
        assert_eq!((report.status, report.exit_code()), (Status::Healthy, 0));
    }

    #[test]
    fn a_minimal_setup_only_warns() {
        let mut computer = Computer::new("minimal").session("--session");
        for path in [
            "usr/bin/Xwayland",
            "usr/share/xdg-desktop-portal/portals/wlr.portal",
            "run/user/1000/pipewire-0",
            "dev/dri/renderD128",
            tileception_updates::task::HELPER,
            crate::polkit::HELPERS[0],
            "home/robin/.config/tileception/config.toml",
        ] {
            computer.remove(path);
        }
        computer.environment.names = Arc::new(|_| {
            let owned = names(&[crate::appearance::NAME, "org.freedesktop.Notifications"]);
            Ok(Names { owned, activatable: HashSet::new() })
        });
        let report = computer.check();
        assert_eq!(report.ids(Status::Failed), [""; 0], "{}", report.text());
        for key in [
            "install.helpers",
            "graphics.device",
            "session.portal_wlr",
            "session.xwayland",
            "services.polkit",
            "services.pipewire",
            "services.accessibility",
        ] {
            assert_eq!(report.finding(key).status, Status::Warning, "{key}");
        }
        assert_eq!(report.finding("config.file").status, Status::Healthy);
        assert_eq!((report.status, report.exit_code()), (Status::Warning, 0));
    }

    #[test]
    fn without_a_session_what_needs_one_is_skipped() {
        let report = Computer::new("console").check();
        assert_eq!(report.ids(Status::Failed), [""; 0], "{}", report.text());
        for key in [
            "install.version",
            "session.command_socket",
            "session.portal",
            "session.portal_gtk",
            "session.portal_wlr",
            "session.xwayland",
            "services.polkit_agent",
            "services.notifications",
        ] {
            assert_eq!(report.finding(key).status, Status::Skipped, "{key}");
        }
        assert_eq!(report.finding("install.session_entry").status, Status::Healthy);
    }

    #[test]
    fn a_nested_instance_leaves_services_to_its_desktop() {
        let mut computer = Computer::new("nested").session("--headless");
        computer.environment.names = Arc::new(|_| Ok(Names::default()));
        let report = computer.check();
        assert_eq!(report.ids(Status::Failed), [""; 0], "{}", report.text());
        assert_eq!(report.finding("session.command_socket").status, Status::Healthy);
        assert_eq!(report.finding("services.notifications").status, Status::Skipped);
    }

    #[test]
    fn a_broken_config_names_its_line_and_keeps_its_text() {
        let computer = Computer::new("config");
        computer.config("[general]\ngap = 4\npassphrase = hunter2 oops\n");
        let report = computer.check();
        let finding = report.finding("config.file");
        assert_eq!(finding.status, Status::Failed);
        assert!(finding.message.contains("line 3"), "{}", finding.message);
        assert!(finding.next_step.is_some());
        assert!(!report.json().contains("hunter2"));
        assert_eq!(report.exit_code(), 1);

        computer.config("[general]\ngap = \"hunter2 \\\" more\"\nnonsense = 1\n");
        let report = computer.check();
        let finding = report.finding("config.file");
        assert_eq!(finding.status, Status::Warning);
        assert!(
            finding.message.contains("2 settings: line 2: general.gap: wrong type, expected"),
            "{}",
            finding.message
        );
        assert!(finding.message.contains("line 3: general.nonsense: unknown setting"));
        assert!(!report.json().contains("hunter2") && !report.json().contains("more"), "{}", finding.message);
    }

    #[test]
    fn a_rejected_value_is_never_printed() {
        let computer = Computer::new("values").session("--session");
        let private = "SamplePrivateValue123";
        for (text, place) in [
            ("[general]\ndrag_modifier = \"PRIVATE\"\n", "line 2: general.drag_modifier"),
            ("[general]\ndrag_modifier = \", expected PRIVATE\"\n", "line 2: general.drag_modifier"),
            ("[general]\ngap = \", expected PRIVATE\"\n", "line 2: general.gap"),
            ("[theme]\naccent = \"PRIVATE\"\n", "line 2: theme.accent"),
            ("[theme]\nwallpaper_fit = \"PRIVATE\"\n", "line 2: theme.wallpaper_fit"),
            ("[binds]\n\"Super+T\" = \"PRIVATE\"\n", "line 2: binds.\"Super+T\""),
            ("[[rules]]\napp_id = \"one\"\n[[rules]]\napp_id = \"two\"\nsize = \"PRIVATE\"\n", "line 3: rules #2"),
            ("[outputs.DP-1]\nscale = \"PRIVATE\"\n", "line 2: outputs.DP-1.scale"),
        ] {
            computer.config(&text.replace("PRIVATE", private));
            let report = computer.check();
            let finding = report.finding("config.file");
            assert_eq!(finding.status, Status::Warning, "{text}");
            assert!(finding.message.contains(place), "{text}: {}", finding.message);
            assert!(!report.json().contains(private) && !report.text().contains(private), "{}", finding.message);
        }
        // Reloading the config logs the same error.
        computer.write(
            "home/robin/.local/state/tileception/tileception.log",
            &format!(
                "2027-01-01T10:00:04Z ERROR tileception::config: config: reloaded, leaving out \
                 general.drag_modifier: unknown drag_modifier \"{private}\"\n"
            ),
        );
        let report = computer.check();
        assert!(report.finding("log.current").message.contains("a problem with config.toml"));
        assert!(!report.json().contains(private), "{}", report.json());
    }

    #[test]
    fn a_missing_session_entry_or_program_fails() {
        let computer = Computer::new("entry");
        computer.remove("usr/bin/tileception");
        assert_eq!(computer.check().ids(Status::Failed), ["install.session_entry"]);
        computer.remove(SESSION_ENTRY);
        let report = computer.check();
        assert_eq!(report.ids(Status::Failed), ["install.session_entry"]);
        assert!(report.finding("install.session_entry").message.contains("is missing"));
    }

    #[test]
    fn a_missing_or_failed_portal_backend_fails() {
        let mut computer = Computer::new("portal").session("--session");
        computer.environment.run = Arc::new(|_, _| Ok("LoadState=loaded\nActiveState=failed\nDISPLAY=:1\n".into()));
        let report = computer.check();
        assert_eq!(report.ids(Status::Failed), ["session.portal_gtk"]);
        assert_eq!(report.finding("session.portal_wlr").status, Status::Warning);

        computer.remove("usr/share/xdg-desktop-portal/portals/gtk.portal");
        computer.environment.names = Arc::new(|_| Ok(Names::default()));
        let report = computer.check();
        assert!(report.finding("session.portal_gtk").message.contains("not installed"));
        assert_eq!(report.ids(Status::Failed), ["session.portal", "session.portal_gtk", "services.notifications"]);

        computer.remove("usr/share/xdg-desktop-portal/portals/tileception.portal");
        assert_eq!(computer.check().finding("session.portal_files").status, Status::Failed);
    }

    #[test]
    fn what_is_switched_off_or_replaced_is_skipped() {
        let mut computer = Computer::new("replaced").session("--session");
        computer.environment.names =
            Arc::new(|_| Ok(Names { owned: names(&[crate::appearance::NAME]), ..Names::default() }));
        computer.config("[shell]\nnotifications = \"swaync-client -t\"\npolkit = \"none\"\n");
        computer.remove("usr/share/xdg-desktop-portal/portals/gtk.portal");
        computer.portal("kde", "FileChooser");
        computer.write("home/robin/.config/xdg-desktop-portal/portals.conf", "[preferred]\ndefault=kde;gtk\n");
        let report = computer.check();
        assert_eq!(report.ids(Status::Failed), [""; 0], "{}", report.text());
        for key in ["services.notifications", "services.polkit", "services.polkit_agent", "session.portal_gtk"] {
            assert_eq!(report.finding(key).status, Status::Skipped, "{key}");
        }
    }

    #[test]
    fn finds_the_backend_for_file_choosers() {
        let mut computer = Computer::new("choosers").session("--session");
        computer.environment.run = Arc::new(|_, _| Ok("LoadState=loaded\nActiveState=failed\nDISPLAY=:1\n".into()));
        computer.portal("kde", "FileChooser");
        for (conf, status) in [
            ("default=wlr\norg.freedesktop.impl.portal.FileChooser=gtk\n", Status::Failed),
            // wlr has no file choosers, so GTK is still tried.
            ("default=wlr\n", Status::Failed),
            ("default=wlr;gtk\n", Status::Failed),
            ("default=kde\norg.freedesktop.impl.portal.FileChooser=gtk\n", Status::Failed),
            ("default=missing;gtk\n", Status::Failed),
            ("default=*\n", Status::Failed),
            ("default=gtk\norg.freedesktop.impl.portal.FileChooser=kde\n", Status::Skipped),
            ("default=wlr;kde;gtk\n", Status::Skipped),
            ("default=gtk\norg.freedesktop.impl.portal.FileChooser=none\n", Status::Skipped),
            // wlr cannot serve the interface's own list, so the default is next.
            ("default=kde\norg.freedesktop.impl.portal.FileChooser=wlr\n", Status::Skipped),
            ("default=gtk;kde\norg.freedesktop.impl.portal.FileChooser=wlr\n", Status::Failed),
            // `none` as the default does not switch off an interface with a list.
            ("default=none\norg.freedesktop.impl.portal.FileChooser=wlr\n", Status::Failed),
        ] {
            computer.write("home/robin/.config/xdg-desktop-portal/portals.conf", &format!("[preferred]\n{conf}"));
            let report = computer.check();
            let finding = report.finding("session.portal_gtk");
            assert_eq!(finding.status, status, "{conf}: {}", finding.message);
        }
    }

    #[test]
    fn a_socket_has_to_answer_the_command() {
        for (reply, status) in [
            ("", Status::Failed),
            ("\n", Status::Failed),
            ("error: unknown command \"tree\"\n", Status::Failed),
            ("\u{c}0\n", Status::Failed),
            ("\u{c}99\nframed 1\n", Status::Failed),
            ("framed 1\n", Status::Healthy),
            ("\u{c}9\nframed 1\n", Status::Healthy),
        ] {
            let computer = Computer::new("answer");
            computer.write("run/user/1000/wayland-1", "");
            let listener = UnixListener::bind(computer.path("run/user/1000/tileception-wayland-1.sock")).unwrap();
            std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut [0; 64]);
                let _ = stream.write_all(reply.as_bytes());
            });
            let report = computer.check();
            let finding = report.finding("session.command_socket");
            assert_eq!(finding.status, status, "{reply:?}: {}", finding.message);
        }
    }

    #[test]
    fn a_log_that_cannot_be_read_is_not_a_missing_one() {
        let computer = Computer::new("log-read");
        let path = "home/robin/.local/state/tileception/tileception.log";
        computer.remove(path);
        let masker = Masker::new("", "", "");
        let check = || Report::new(examine(computer.environment.clone(), &CHECKS, Duration::from_secs(1), &masker));
        assert_eq!(check().finding("log.current").status, Status::Skipped);
        // Opening a pipe waits for somebody to write to it.
        assert!(Command::new("mkfifo").arg(computer.path(path)).status().unwrap().success());
        let report = check();
        let finding = report.finding("log.current");
        assert_eq!(finding.status, Status::Warning);
        assert!(finding.message.contains("in time"), "{}", finding.message);
        assert!(report.finding("graphics.rendering").message.contains("could not be read"));
        assert_eq!(report.finding("log.previous").status, Status::Skipped);
        computer.remove(path);
        std::fs::create_dir(computer.path(path)).unwrap();
        let report = check();
        assert_eq!(report.finding("log.current").status, Status::Warning);
        assert!(report.finding("log.current").message.contains("could not be read"));
    }

    #[test]
    fn finds_an_updated_or_different_program() {
        let computer = Computer::new("version").session("--session");
        let link = computer.path(&format!("proc/{}/exe", std::process::id()));
        std::fs::remove_file(&link).unwrap();
        symlink("/usr/bin/tileception (deleted)", &link).unwrap();
        let report = computer.check();
        assert_eq!(report.ids(Status::Warning), ["install.version"]);
        assert!(report.finding("install.version").message.contains("replaced"));
        std::fs::remove_file(&link).unwrap();
        symlink(computer.path("usr/bin/Xwayland"), &link).unwrap();
        assert!(computer.check().finding("install.version").message.contains("not the installed"));
    }

    #[test]
    fn finds_the_right_command_socket() {
        let mut computer = Computer::new("sockets");
        // Left behind by a compositor that crashed.
        computer.write("run/user/1000/wayland-0", "");
        drop(UnixListener::bind(computer.path("run/user/1000/tileception-wayland-0.sock")).unwrap());
        assert_eq!(computer.check().ids(Status::Failed), ["session.command_socket"]);
        // One that runs counts for more.
        computer = computer.session("--session");
        assert_eq!(computer.check().ids(Status::Failed), [""; 0]);
        computer.write("run/user/1000/wayland-2", "");
        let other = UnixListener::bind(computer.path("run/user/1000/tileception-wayland-2.sock")).unwrap();
        let report = computer.check();
        assert_eq!(report.finding("session.command_socket").status, Status::Warning);
        assert_eq!(report.finding("session.portal").status, Status::Skipped);
        // The session this runs in needs no choosing.
        computer.environment.wayland_display = Some("wayland-1".into());
        assert_eq!(computer.check().finding("session.command_socket").status, Status::Healthy);
        // One that hangs.
        computer.environment.socket = Some(computer.path("run/user/1000/tileception-wayland-2.sock"));
        assert_eq!(computer.check().finding("session.command_socket").status, Status::Failed);
        drop(other);
        computer.environment.socket = Some(computer.path("run/user/1000/gone.sock"));
        assert_eq!(computer.check().finding("session.command_socket").status, Status::Warning);
    }

    #[test]
    fn checks_the_login_screen_when_it_is_tileceptions() {
        let computer = Computer::new("login");
        computer.write(GREETD_CONFIG, "[default_session]\ncommand = \"/usr/bin/tileception --greeter\"\n");
        assert_eq!(computer.check().finding("login.service").status, Status::Skipped);
        let manager = computer.path("etc/systemd/system/display-manager.service");
        std::fs::create_dir_all(manager.parent().unwrap()).unwrap();
        symlink("/usr/lib/systemd/system/greetd.service", manager).unwrap();
        let report = computer.check();
        assert_eq!(
            (report.finding("login.service").status, report.finding("login.settings").status),
            (Status::Healthy, Status::Healthy)
        );
        computer.write("etc/tileception/greeter.toml", "users_as = \"tiles\"\nhidden_users = oops\n");
        let report = computer.check();
        assert_eq!(report.ids(Status::Failed), ["login.settings"]);
        assert!(report.finding("login.settings").message.contains("line 2"));
        computer.write("etc/tileception/greeter.toml", "users_as = \"tiles\"\n[theme]\naccent = \"private\"\n");
        let report = computer.check();
        let message = &report.finding("login.settings").message;
        assert!(message.contains("line 3: theme.accent") && !message.contains("private"), "{message}");
        computer.write("etc/tileception/greeter.toml", "[panels]\ncolumns = [[\"clock\"]]\n");
        let report = computer.check();
        let message = &report.finding("login.settings").message;
        assert!(message.contains("must include \"login\""), "{message}");
        computer.write(GREETD_CONFIG, "[default_session]\ncommand = \"/usr/local/bin/tileception --greeter\"\n");
        assert!(computer.check().finding("login.service").message.contains("/usr/local/bin/tileception"));
        computer.write(GREETD_CONFIG, "# tileception --greeter\ncommand = \"agreety\"\n");
        assert_eq!(computer.check().finding("login.service").status, Status::Skipped);
    }

    #[test]
    fn logs_tell_of_errors_and_panics() {
        let computer = Computer::new("logs");
        let error = "2027-01-01T10:00:04Z ERROR tileception::sleep: first\n\
                     2027-01-01T10:00:05Z ERROR tileception::sleep: second in /home/robin\n";
        let panic = "thread 'main' (42) panicked at crates/tileception/src/main.rs:5:9:\nit broke\nnote: run\n";
        computer.write("home/robin/.local/state/tileception/tileception.log", &format!("{LOG}{error}"));
        computer.write("home/robin/.local/state/tileception/tileception.log.old", &format!("{panic}{LOG}"));
        let report = computer.check();
        let current = report.finding("log.current");
        assert_eq!(current.status, Status::Warning);
        assert!(current.message.contains("2 errors") && current.message.contains("second"), "{}", current.message);
        let previous = report.finding("log.previous");
        assert_eq!(previous.status, Status::Warning);
        assert!(previous.message.contains("main.rs:5:9: it broke"), "{}", previous.message);
        computer.write("home/robin/.local/state/tileception/tileception.log", panic);
        assert_eq!(computer.check().ids(Status::Failed), ["log.current"]);
    }

    #[test]
    fn reads_only_the_ends_of_a_long_log() {
        let computer = Computer::new("long");
        let middle = "2027-01-01T10:00:04Z ERROR tileception: in the middle\n".repeat(60_000);
        let quiet = "2027-01-01T10:00:04Z  INFO tileception: fine\n".repeat(40_000);
        let path = "home/robin/.local/state/tileception/tileception.log";
        computer.write(path, &format!("{LOG}{quiet}{middle}{quiet}"));
        let log = Log::read(&computer.path(path)).unwrap();
        assert!(log.cut && log.text.len() as u64 <= LOG_HEAD + LOG_TAIL + 1);
        assert!(log.text.contains("registered as the polkit") && !log.text.contains("in the middle"));
    }

    #[test]
    fn a_check_that_hangs_does_not_delay_the_others() {
        let computer = Computer::new("hangs");
        let checks: [Check; 3] = [
            ("one.hangs", "Hangs", |_| {
                std::thread::sleep(Duration::from_secs(30));
                okay("late")
            }),
            ("one.works", "Works", |_| okay("fine")),
            ("one.panics", "Panics", |_| panic!("a check that panics, on purpose")),
        ];
        let started = Instant::now();
        let masker = Masker::new("", "", "");
        let findings = examine(computer.environment.clone(), &checks, Duration::from_secs(1), &masker);
        assert!(started.elapsed() < Duration::from_secs(10));
        let status: Vec<Status> = findings.iter().map(|finding| finding.status).collect();
        assert_eq!(status, [Status::Warning, Status::Healthy, Status::Warning]);
    }

    #[test]
    fn a_program_that_hangs_is_killed() {
        assert_eq!(run_command("echo", &["hello"]), Ok("hello\n".into()));
        assert!(run_command("false", &[]).is_err());
        let started = Instant::now();
        assert!(run_command("sleep", &["30"]).unwrap_err().contains("in time"));
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn both_formats_are_masked_and_on_one_line() {
        let computer = Computer::new("masked");
        let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
        computer.write(
            "home/robin/.local/state/tileception/tileception.log",
            &format!("2027-01-01T10:00:04Z ERROR tileception: robin@example.com on deskhost sent\u{7} {token}\n"),
        );
        let report = computer.check();
        for text in [report.text(), report.json()] {
            for private in [token.as_str(), "robin", "example.com", "deskhost", "\u{7}"] {
                assert!(!text.contains(private), "{private} in {text}");
            }
            assert!(text.contains("~/.config/tileception/config.toml"), "{text}");
        }
    }

    #[test]
    fn nothing_is_written() {
        let computer = Computer::new("writes").session("--session");
        for broken in [false, true] {
            if broken {
                computer.config("oops");
            } else {
                computer.remove("home/robin/.config/tileception/config.toml");
            }
            let before = computer.files();
            computer.check();
            assert!(before == computer.files());
        }
    }

    #[test]
    fn json_has_a_stable_shape() {
        let report = Computer::new("json").check();
        let json: serde_json::Value = serde_json::from_str(&report.json()).unwrap();
        assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(json["status"], "ok");
        let checks = json["checks"].as_array().unwrap();
        assert_eq!(checks.len(), CHECKS.len());
        let first = &checks[0];
        assert_eq!(first["id"], "install.session_entry");
        assert_eq!(first["group"], "install");
        assert_eq!(first["name"], "Session entry");
        assert_eq!(first["status"], "ok");
        assert!(first["message"].is_string() && first["next_step"].is_null());
    }

    #[test]
    fn arguments_are_checked() {
        let parse = |args: &[&str]| parse(&args.iter().map(ToString::to_string).collect::<Vec<_>>());
        assert_eq!(parse(&[]), Ok(Request::Check { json: false }));
        assert_eq!(parse(&["--json"]), Ok(Request::Check { json: true }));
        assert_eq!(parse(&["--help"]), Ok(Request::Help));
        assert!(parse(&["--fix"]).is_err());
        assert_eq!(run(&["--fix".into()]), 2);
    }
}
