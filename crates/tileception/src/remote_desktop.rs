//! Typing for applications. Tileception is a RemoteDesktop backend for
//! xdg-desktop-portal, keyboard only, which is how KeePassXC's auto-type
//! sends key presses on Wayland. Starting a session asks in a notification
//! first; a program that asked to be remembered comes back with restore data
//! and types without asking again. Nothing is typed while the screen is locked.
//!
//! The D-Bus side runs off the compositor thread and only keeps track of
//! sessions; questions and key presses go to the compositor as [`Message`]s.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

use smithay::{
    backend::input::KeyState,
    input::keyboard::{Keycode, xkb},
    reexports::calloop::channel,
};
use zbus::{
    ObjectServer,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

use crate::{Tileception, inject::Keys};

/// The only device type offered.
const KEYBOARD: u32 = 1;
/// Portal responses.
const SUCCESS: u32 = 0;
const CANCELLED: u32 = 1;
const ENDED: u32 = 2;
/// Portal restore_data vendor tag; payload is [`Program::key`].
const VENDOR: &str = "tileception";
const RESTORE_VERSION: u32 = 1;
/// Evdev key codes are this much lower than xkb's.
const EVDEV_OFFSET: u32 = 8;

type Options = HashMap<String, OwnedValue>;
type Results = HashMap<String, OwnedValue>;
/// The model, layout, variant and options a keymap is compiled from.
type KeymapNames = (String, String, String, Option<String>);

/// The program behind a session.
#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    /// Empty for programs that are not sandboxed and did not register one.
    pub app_id: String,
    /// The executable, while the caller's process can be found.
    pub path: Option<PathBuf>,
    /// Whether the executable is the app itself or an interpreter running a script.
    pub runs: Runs,
    /// Runs in a Flatpak or Snap sandbox, which gave it its app ID.
    pub sandboxed: bool,
}

/// Distinguishes standalone binaries from interpreted scripts.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Runs {
    /// Standalone executable.
    #[default]
    Itself,
    /// Interpreter/runtime executing a resolved script path.
    Script(PathBuf),
    /// Interpreter/runtime with no identifiable script (e.g. `python3 -m`, `sh -c`).
    Unknown,
}

impl Program {
    /// Stable identifier for persisting "Always" approvals and global shortcuts.
    ///
    /// - Sandboxed apps (Flatpak/Snap): sandbox-provided `app_id`.
    /// - Unsandboxed apps: executable path, plus script path for interpreters
    ///   (portal `app_id` for unsandboxed apps comes from the systemd scope and
    ///   varies by launch method or terminal).
    ///
    /// Returns `None` when the program cannot be uniquely identified, forcing a
    /// prompt each time rather than risking over-broad approval.
    pub fn key(&self) -> Option<String> {
        if self.sandboxed {
            return (!self.app_id.is_empty()).then(|| self.app_id.clone());
        }
        let path = self.path.as_ref()?.to_str()?;
        match &self.runs {
            Runs::Itself => Some(path.to_owned()),
            Runs::Script(script) => Some(format!("{path} {}", script.to_str()?)),
            Runs::Unknown => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Answer {
    Deny,
    Allow,
    /// Allow, and let the portal keep the permission as long as the program asked.
    Remember,
}

/// One key the program presses: a keysym, or an evdev key code.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Key {
    Sym(u32),
    Code(u32),
}

/// What the D-Bus side asks of the compositor.
pub enum Message {
    /// Ask whether `program` may type. `persist` is how long it asked to be
    /// remembered, 0 when it cannot be. Closing `reply` without an answer
    /// withdraws the request.
    Ask {
        request: String,
        program: Program,
        persist: u32,
        reply: async_channel::Sender<Answer>,
    },
    /// The program no longer waits for an answer.
    Withdraw(String),
    Key {
        session: String,
        key: Key,
        pressed: bool,
    },
    /// The session ended; whatever it holds down comes up.
    Closed(String),
}

struct Session {
    program: Program,
    /// Device types asked for.
    types: u32,
    /// 0 forgets the permission with the session, 1 keeps it while the
    /// program runs, 2 until revoked.
    persist: u32,
    /// Came back with restore data for the same program.
    restored: bool,
    /// Started and allowed.
    typing: bool,
}

#[derive(Clone)]
struct Shared {
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    compositor: channel::Sender<Message>,
}

impl Shared {
    fn sessions(&self) -> MutexGuard<'_, HashMap<String, Session>> {
        // Sessions are plain data, so a panic elsewhere cannot leave them half written.
        self.sessions.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn forget(&self, session: &str) {
        if self.sessions().remove(session).is_some() {
            let _ = self.compositor.send(Message::Closed(session.to_string()));
        }
    }
}

/// The unique bus name of whoever made a portal session, from its path:
/// `/org/freedesktop/portal/desktop/session/1_42/token` belongs to `:1.42`.
pub(crate) fn caller(session: &str) -> Option<String> {
    let mut parts = session.strip_prefix("/org/freedesktop/portal/desktop/session/")?.split('/');
    let sender = parts.next().filter(|sender| !sender.is_empty())?;
    parts.next()?;
    Some(format!(":{}", sender.replace('_', ".")))
}

/// The executable of whoever made the session.
///
/// KeePassXC marks itself non-dumpable, which hides `/proc/<pid>/exe` even
/// from the same user. Its command line stays readable, so the executable is
/// then found from the command it was started as. A program can start itself
/// under another name, so this identifies, it does not authenticate.
///
/// Offloaded to its own thread so slow filesystems cannot stall the D-Bus executor.
pub(crate) async fn program(connection: &zbus::Connection, session: &str, app_id: String) -> Program {
    let unknown = |app_id| Program { app_id, path: None, runs: Runs::Unknown, sandboxed: false };
    let Some(pid) = caller_pid(connection, session).await else {
        return unknown(app_id);
    };
    let search = std::env::var_os("PATH");
    let (sender, receiver) = async_channel::bounded(1);
    let spawned = std::thread::Builder::new().name("portal-caller".into()).spawn(move || {
        let _ = sender.send_blocking(inspect(pid, search.as_deref()));
    });
    if let Err(error) = spawned {
        tracing::warn!("could not look at the portal caller: {error}");
        return unknown(app_id);
    }
    let Ok((path, runs, sandboxed)) = receiver.recv().await else {
        return unknown(app_id);
    };
    Program { app_id, path, runs, sandboxed }
}

fn inspect(pid: u32, search: Option<&std::ffi::OsStr>) -> (Option<PathBuf>, Runs, bool) {
    // Readable even for non-dumpable processes.
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok().or_else(|| command_path(&cmdline, search));
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok();
    let runs = path.as_deref().map(|path| runs(path, &cmdline, cwd.as_deref())).unwrap_or_default();
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok();
    (path, runs, cgroup.as_deref().is_some_and(sandboxed))
}

/// Allowlist for finding an interpreter's script argument; unrecognized options
/// yield `None` so an option value or inline code cannot impersonate a script.
struct Grammar {
    names: &'static [&'static str],
    flags: &'static [&'static str],
    /// Combinable short flags (e.g. `-sB`).
    letters: &'static str,
    /// Options taking a separate value, `-Wval`, or `--opt=val`.
    valued: &'static [&'static str],
    /// Prefixes whose value is always attached in the same argument.
    attached: &'static [&'static str],
    script: &'static [&'static str],
    commands: &'static [&'static str],
    plus: bool,
    operand: fn(&str) -> bool,
}

impl Grammar {
    const fn new(names: &'static [&'static str]) -> Grammar {
        Grammar {
            names,
            flags: &[],
            letters: "",
            valued: &[],
            attached: &[],
            script: &[],
            commands: &[],
            plus: false,
            operand: |_| true,
        }
    }

    fn operand<'a>(&self, mut args: impl Iterator<Item = &'a std::ffi::OsStr>) -> Option<&'a std::ffi::OsStr> {
        let mut commanded = false;
        while let Some(arg) = args.next() {
            let text = arg.to_str();
            match text {
                Some("--") => return args.next().filter(|arg| self.is_operand(arg)),
                Some("-") => return None,
                Some(text) if self.script.contains(&text) => return args.next().filter(|arg| is_script_path(arg)),
                Some(text) if text.starts_with('-') || (self.plus && text.starts_with('+')) => {
                    if self.valued.contains(&text) {
                        args.next()?;
                    } else if !self.takes_alone(text) {
                        return None;
                    }
                }
                None if arg.as_encoded_bytes().first().is_some_and(|byte| matches!(byte, b'-' | b'+')) => return None,
                Some(text) if !commanded && self.commands.contains(&text) => commanded = true,
                _ => return Some(arg).filter(|arg| self.is_operand(arg)),
            }
        }
        None
    }

    fn takes_alone(&self, text: &str) -> bool {
        let letters = text.get(1..).unwrap_or_default();
        self.flags.contains(&text)
            || (!self.letters.is_empty()
                && !letters.is_empty()
                && !text.starts_with("--")
                && letters.chars().all(|letter| self.letters.contains(letter)))
            || self.attached.iter().any(|&prefix| text.len() > prefix.len() && text.starts_with(prefix))
            || self.valued.iter().any(|&option| {
                if option.starts_with("--") {
                    text.strip_prefix(option).is_some_and(|rest| rest.starts_with('='))
                } else {
                    option.len() == 2 && text.len() > 2 && text.starts_with(option)
                }
            })
    }

    fn is_operand(&self, arg: &std::ffi::OsStr) -> bool {
        is_script_path(arg) && arg.to_str().is_none_or(|text| (self.operand)(text))
    }
}

fn is_script_path(arg: &std::ffi::OsStr) -> bool {
    !arg.is_empty() && arg != "-"
}

/// Distinguishes a script path from a subcommand.
fn path_like(word: &str) -> bool {
    word.contains(['/', '.'])
}

/// Omits `-c`, `-s`, and `-i` (inline commands and stdin).
const SHELL: Grammar = Grammar {
    flags: &["--norc", "--noprofile", "--posix", "--login", "--noediting", "--restricted"],
    letters: "aefhklmnprtuvxBCEHPT",
    valued: &["-o", "+o", "-O", "+O", "--rcfile", "--init-file"],
    plus: true,
    ..Grammar::new(&["sh", "bash", "dash", "zsh", "ksh", "mksh"])
};

/// Interpreters/runtimes that cannot identify an app by binary path alone.
const INTERPRETERS: &[Grammar] = &[
    Grammar {
        letters: "bBdEiIOPqRsSuvx",
        valued: &["-W", "-X", "--check-hash-based-pycs"],
        ..Grammar::new(&["python", "pypy"])
    },
    Grammar { letters: "sTtUwWX", ..Grammar::new(&["perl"]) },
    Grammar { flags: &["--verbose"], letters: "dvwW", attached: &["-W"], ..Grammar::new(&["ruby"]) },
    Grammar {
        flags: &[
            "--no-warnings",
            "--no-deprecation",
            "--trace-warnings",
            "--trace-deprecation",
            "--throw-deprecation",
            "--enable-source-maps",
        ],
        attached: &["--max-old-space-size=", "--max-semi-space-size=", "--stack-size=", "--title="],
        ..Grammar::new(&["node", "nodejs"])
    },
    Grammar {
        flags: &["--bun", "--smol", "--watch", "--hot"],
        commands: &["run"],
        operand: path_like,
        ..Grammar::new(&["bun"])
    },
    Grammar {
        flags: &["-A", "--allow-all", "-q", "--quiet"],
        attached: &["--allow-", "--deny-"],
        commands: &["run"],
        operand: path_like,
        ..Grammar::new(&["deno"])
    },
    Grammar {
        flags: &["-ea", "-da", "-esa", "-dsa", "-server", "-client"],
        attached: &["-D", "-X", "-ea:", "-da:"],
        script: &["-jar"],
        // Non-.java operands are class names, not script files.
        operand: |word| word.ends_with(".java"),
        ..Grammar::new(&["java"])
    },
    Grammar { script: &["-m", "--module"], ..Grammar::new(&["gjs", "cjs"]) },
    Grammar { flags: &["-E", "-W", "-i"], ..Grammar::new(&["lua", "luajit"]) },
    Grammar { flags: &["-n", "-q", "-H"], script: &["-f"], ..Grammar::new(&["php"]) },
    Grammar { valued: &["-encoding"], ..Grammar::new(&["tclsh"]) },
    Grammar {
        flags: &["-sync"],
        valued: &["-encoding", "-display", "-geometry", "-name", "-use", "-visual", "-colormap"],
        ..Grammar::new(&["wish"])
    },
    Grammar {
        flags: &["--auto-compile", "--no-auto-compile", "--debug", "--no-debug", "-q"],
        // `\` is the meta switch a `#!` line gives guile before the script.
        script: &["-s", "\\"],
        ..Grammar::new(&["guile"])
    },
    Grammar {
        flags: &["-q", "--quiet", "--project"],
        valued: &["-t", "--threads"],
        attached: &["--project=", "--startup-file=", "--color=", "--history-file=", "--banner=", "-O", "--optimize="],
        ..Grammar::new(&["julia"])
    },
    Grammar {
        flags: &[
            "--vanilla",
            "--verbose",
            "--slave",
            "--no-echo",
            "--quiet",
            "--silent",
            "--no-environ",
            "--no-site-file",
            "--no-init-file",
            "--no-restore",
            "--no-save",
        ],
        attached: &["--default-packages="],
        ..Grammar::new(&["Rscript"])
    },
    Grammar { commands: &["run"], operand: path_like, ..Grammar::new(&["dart"]) },
    Grammar {
        flags: &["--debug", "--server", "--desktop"],
        attached: &["--debug=", "--gc=", "--runtime=", "--optimize="],
        ..Grammar::new(&["mono"])
    },
    Grammar { commands: &["exec"], operand: path_like, ..Grammar::new(&["dotnet"]) },
    // Options omitted conservatively: Chromium flags can take separate values.
    Grammar::new(&["electron"]),
    SHELL,
    Grammar {
        flags: &["-l", "--login", "-P", "--private", "-N", "--no-config", "-n", "--no-execute"],
        ..Grammar::new(&["fish"])
    },
    Grammar::new(&["wine", "wine-preloader", "wine64-preloader", "ld-linux-x86-64.so", "ld-linux-aarch64.so"]),
];

/// Strips trailing version characters from an executable name (e.g. `python3.12` -> `python`).
fn unversioned(name: &std::ffi::OsStr) -> &str {
    name.to_str()
        .unwrap_or_default()
        .trim_end_matches(|letter: char| letter.is_ascii_digit() || letter == '.' || letter == '-')
}

/// Classifies `exe` from its `/proc/<pid>/cmdline` and `cwd`.
fn runs(exe: &std::path::Path, cmdline: &[u8], cwd: Option<&std::path::Path>) -> Runs {
    use std::os::unix::ffi::OsStrExt;
    let name = exe.file_name().map(unversioned).unwrap_or_default();
    let args: Vec<_> = cmdline.split(|&byte| byte == 0).skip(1).map(std::ffi::OsStr::from_bytes).collect();
    let args = args.strip_suffix(&[std::ffi::OsStr::new("")]).unwrap_or(&args);
    let resolve = |operand: &std::ffi::OsStr| {
        let operand = std::path::Path::new(operand);
        let full = if operand.is_absolute() { operand.to_path_buf() } else { cwd?.join(operand) };
        std::fs::canonicalize(full).ok()
    };
    if let Some(grammar) = INTERPRETERS.iter().find(|grammar| grammar.names.contains(&name)) {
        let script = grammar
            .operand(args.iter().copied())
            .and_then(resolve)
            .filter(|script| std::fs::metadata(script).is_ok_and(|metadata| metadata.is_file() || metadata.is_dir()));
        return script.map_or(Runs::Unknown, Runs::Script);
    }
    if !name.is_empty() {
        // Kernel passes at most 1 `#!` arg; allow up to 2 for `env -S`.
        for (index, operand) in args.iter().enumerate().take(3) {
            let Some(script) = resolve(operand) else { continue };
            let started = |(program, options): (String, Vec<String>)| {
                program == name
                    && options.len() == index
                    && options.iter().zip(args).all(|(option, arg)| std::ffi::OsStr::new(option) == *arg)
            };
            if shebang(&script).is_some_and(started) {
                return Runs::Script(script);
            }
        }
    }
    Runs::Itself
}

/// Parses a regular file's `#!` interpreter (unversioned) and preceding options.
fn shebang(script: &std::path::Path) -> Option<(String, Vec<String>)> {
    use std::{
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let before = std::fs::metadata(script).ok().filter(std::fs::Metadata::is_file)?;
    // Guard against a FIFO or device swap between stat and read.
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_NOFOLLOW)
        .open(script)
        .ok()?;
    let opened = file.metadata().ok()?;
    if !opened.is_file() || (opened.dev(), opened.ino()) != (before.dev(), before.ino()) {
        return None;
    }
    let mut head = [0; 256];
    let read = file.read(&mut head).ok()?;
    let line = head[..read].strip_prefix(b"#!")?;
    // Reject `#!` lines exceeding the 256-byte kernel limit.
    let line = &line[..line.iter().position(|&byte| byte == b'\n')?];
    let line = std::str::from_utf8(line).ok()?.trim_matches([' ', '\t']);
    let (interpreter, argument) = line.split_once([' ', '\t']).unwrap_or((line, ""));
    let argument = argument.trim_matches([' ', '\t']);
    let base = |word: &str| unversioned(std::path::Path::new(word).file_name().unwrap_or_default()).to_owned();
    if base(interpreter) != "env" {
        let options = if argument.is_empty() { Vec::new() } else { vec![argument.to_owned()] };
        return Some((base(interpreter), options));
    }
    // Conservative: reject other `env` flags and `-S` quoting/expansion.
    let mut words = argument.split_whitespace();
    let first = words.next()?;
    let program = if first == "-S" {
        words.next()?
    } else if let Some(program) = first.strip_prefix("-S") {
        program
    } else {
        if first.starts_with('-') || words.next().is_some() {
            return None;
        }
        first
    };
    let options: Vec<String> = words.map(str::to_owned).collect();
    if program.starts_with('-')
        || std::iter::once(program)
            .chain(options.iter().map(String::as_str))
            .any(|word| word.contains(['"', '\'', '\\', '$']))
    {
        return None;
    }
    Some((base(program), options))
}

async fn caller_pid(connection: &zbus::Connection, session: &str) -> Option<u32> {
    let name = zbus::names::BusName::try_from(caller(session)?).ok()?;
    zbus::fdo::DBusProxy::new(connection).await.ok()?.get_connection_unix_process_id(name).await.ok()
}

/// Whether a process with this `/proc/<pid>/cgroup` runs in a Flatpak or Snap
/// sandbox: their scopes are `app-flatpak-<app ID>-<n>.scope` and
/// `snap.<name>.<app>-<id>.scope`.
fn sandboxed(cgroup: &str) -> bool {
    cgroup
        .lines()
        .flat_map(|line| line.rsplit('/'))
        .any(|unit| unit.starts_with("app-flatpak-") || (unit.starts_with("snap.") && unit.ends_with(".scope")))
}

/// The executable a command line was started as: its first word when that is
/// an absolute path, or else the first file of that name on `search`.
fn command_path(cmdline: &[u8], search: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let first = cmdline.split(|&byte| byte == 0).next().filter(|first| !first.is_empty())?;
    let command = std::path::Path::new(std::ffi::OsStr::from_bytes(first));
    let found = if command.is_absolute() {
        Some(command.to_path_buf())
    } else if command.components().count() == 1 {
        std::env::split_paths(search?).map(|dir| dir.join(command)).find(|path| path.is_file())
    } else {
        // Relative to a working directory that is hidden too.
        None
    };
    found.filter(|path| path.is_file()).map(|path| std::fs::canonicalize(&path).unwrap_or(path))
}

fn restore_data(key: &str) -> Option<OwnedValue> {
    OwnedValue::try_from(Value::from((VENDOR, RESTORE_VERSION, Value::new(key)))).ok()
}

/// Returns `true` if portal restore_data `(suv)` matches our vendor, version, and `key`.
fn restores(data: &Value<'_>, key: &str) -> bool {
    let Value::Structure(structure) = data else {
        return false;
    };
    match structure.fields() {
        [Value::Str(vendor), Value::U32(version), Value::Value(stored)] => {
            vendor.as_str() == VENDOR
                && *version == RESTORE_VERSION
                && matches!(&**stored, Value::Str(stored) if stored.as_str() == key)
        }
        _ => false,
    }
}

fn number(options: &Options, key: &str) -> Option<u32> {
    options.get(key).and_then(|value| u32::try_from(value).ok())
}

/// Lets the portal call off a question it is waiting on.
struct Request {
    path: String,
    compositor: channel::Sender<Message>,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    fn close(&self) {
        let _ = self.compositor.send(Message::Withdraw(self.path.clone()));
    }
}

struct PortalSession {
    path: String,
    shared: Shared,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Session")]
impl PortalSession {
    async fn close(&self, #[zbus(object_server)] server: &ObjectServer) {
        self.shared.forget(&self.path);
        let _ = server.remove::<PortalSession, _>(self.path.as_str()).await;
    }

    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

pub struct RemoteDesktop {
    shared: Shared,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.RemoteDesktop")]
impl RemoteDesktop {
    async fn create_session(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: Options,
        #[zbus(connection)] connection: &zbus::Connection,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> (u32, Results) {
        let path = session_handle.to_string();
        let program = program(connection, &path, app_id).await;
        let session = Session { program, types: KEYBOARD, persist: 0, restored: false, typing: false };
        self.shared.sessions().insert(path.clone(), session);
        let served = PortalSession { path: path.clone(), shared: self.shared.clone() };
        if !server.at(path.as_str(), served).await.unwrap_or(false) {
            self.shared.forget(&path);
            return (ENDED, Results::new());
        }
        (SUCCESS, Results::new())
    }

    fn select_devices(
        &self,
        _handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        options: Options,
    ) -> (u32, Results) {
        let mut sessions = self.shared.sessions();
        let Some(session) = sessions.get_mut(session_handle.as_str()) else {
            return (ENDED, Results::new());
        };
        session.types = number(&options, "types").unwrap_or(KEYBOARD);
        session.persist = number(&options, "persist_mode").unwrap_or(0).min(2);
        let key = session.program.key();
        session.restored =
            key.as_deref().zip(options.get("restore_data")).is_some_and(|(key, data)| restores(data, key));
        (SUCCESS, Results::new())
    }

    async fn start(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _parent_window: String,
        _options: Options,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> (u32, Results) {
        let found = self.shared.sessions().get(session_handle.as_str()).map(|session| {
            (
                session.program.clone(),
                session.program.key(),
                session.types & KEYBOARD != 0,
                session.persist,
                session.restored,
            )
        });
        let Some((program, key, keyboard, persist, restored)) = found else {
            return (ENDED, Results::new());
        };
        if !keyboard {
            return (ENDED, Results::new());
        }
        // Cannot persist approval without a stable key.
        let persist = if key.is_some() { persist } else { 0 };
        let answer = if restored { Some(Answer::Remember) } else { self.ask(&handle, program, persist, server).await };
        match answer {
            Some(Answer::Allow | Answer::Remember) => {}
            Some(Answer::Deny) => return (CANCELLED, Results::new()),
            None => return (ENDED, Results::new()),
        }
        match self.shared.sessions().get_mut(session_handle.as_str()) {
            Some(session) => session.typing = true,
            None => return (ENDED, Results::new()),
        }
        let mut results =
            Results::from([("devices".into(), OwnedValue::from(KEYBOARD)), ("clipboard_enabled".into(), false.into())]);
        if answer == Some(Answer::Remember)
            && persist > 0
            && let Some(data) = key.as_deref().and_then(restore_data)
        {
            results.insert("restore_data".into(), data);
            results.insert("persist_mode".into(), OwnedValue::from(persist));
        }
        (SUCCESS, results)
    }

    fn notify_keyboard_keysym(&self, session_handle: OwnedObjectPath, _options: Options, keysym: i32, state: u32) {
        if let Ok(sym) = u32::try_from(keysym) {
            self.send_key(session_handle.as_str(), Key::Sym(sym), state);
        }
    }

    fn notify_keyboard_keycode(&self, session_handle: OwnedObjectPath, _options: Options, keycode: i32, state: u32) {
        if let Ok(code) = u32::try_from(keycode) {
            self.send_key(session_handle.as_str(), Key::Code(code), state);
        }
    }

    /// Key presses arrive one call each; there is no EIS server.
    fn connect_to_eis(
        &self,
        _session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Options,
    ) -> zbus::fdo::Result<zbus::zvariant::OwnedFd> {
        Err(zbus::fdo::Error::NotSupported("Tileception takes key presses through NotifyKeyboard calls".into()))
    }

    #[zbus(property)]
    fn available_device_types(&self) -> u32 {
        KEYBOARD
    }

    /// Version 2 brings restore data and persistence.
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
}

impl RemoteDesktop {
    /// Asks the compositor, and waits for the answer. None when the request
    /// was called off or the compositor is gone.
    async fn ask(
        &self,
        handle: &OwnedObjectPath,
        program: Program,
        persist: u32,
        server: &ObjectServer,
    ) -> Option<Answer> {
        let request = handle.to_string();
        let (reply, answer) = async_channel::bounded(1);
        let closer = Request { path: request.clone(), compositor: self.shared.compositor.clone() };
        let _ = server.at(request.as_str(), closer).await;
        let asked = self.shared.compositor.send(Message::Ask { request: request.clone(), program, persist, reply });
        let answer = if asked.is_ok() { answer.recv().await.ok() } else { None };
        let _ = server.remove::<Request, _>(request.as_str()).await;
        answer
    }

    fn send_key(&self, session: &str, key: Key, state: u32) {
        let typing = self.shared.sessions().get(session).is_some_and(|session| session.typing);
        if typing {
            let _ =
                self.shared.compositor.send(Message::Key { session: session.to_string(), key, pressed: state != 0 });
        }
    }
}

/// The compositor's side: questions waiting for an answer and the keys each
/// session holds down.
#[derive(Default)]
pub struct Typing {
    /// By notification id.
    questions: HashMap<u32, Question>,
    /// What each session pressed, with the keys pressed for it, in order.
    held: HashMap<String, Vec<(Key, Vec<Keycode>)>>,
    /// The keymap keysyms are looked up in, and the names it was compiled from.
    keys: Option<(KeymapNames, Keys)>,
    /// Programs always allowed to type, by [`Program::key`]; read on first use.
    always: Option<Vec<String>>,
}

struct Question {
    request: String,
    /// What "Always" remembers, when the program can be recognised.
    program: Option<String>,
    reply: async_channel::Sender<Answer>,
}

/// Programs always allowed to type, kept across sessions.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct AlwaysFile {
    /// Format version (`0` before [`ALWAYS_VERSION`]).
    #[serde(default)]
    version: u32,
    #[serde(default)]
    always: Vec<String>,
}

/// Version where unsandboxed entries switched to [`Program::key`] (including script paths).
/// Older files may contain bare interpreter paths or migrated app-ID approvals.
const ALWAYS_VERSION: u32 = 2;

/// Parses `typing.toml`. For versions older than [`ALWAYS_VERSION`], drops
/// path-based entries (forcing a one-time re-prompt) while keeping sandboxed app IDs.
fn read_always(text: &str) -> Vec<String> {
    let file = toml::from_str::<AlwaysFile>(text).unwrap_or_default();
    if file.version >= ALWAYS_VERSION {
        return file.always;
    }
    file.always.into_iter().filter(|key| !key.starts_with('/')).collect()
}

fn always_path() -> PathBuf {
    let root = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    root.join("tileception/typing.toml")
}

impl Typing {
    fn always(&mut self) -> &mut Vec<String> {
        self.always.get_or_insert_with(|| read_always(&std::fs::read_to_string(always_path()).unwrap_or_default()))
    }

    fn allow_always(&mut self, program: String) {
        let always = self.always();
        if always.contains(&program) {
            return;
        }
        always.push(program);
        let file = AlwaysFile { version: ALWAYS_VERSION, always: always.clone() };
        let path = always_path();
        let written = toml::to_string(&file).map_err(|err| err.to_string()).and_then(|text| {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|err| err.to_string())?;
            }
            std::fs::write(&path, text).map_err(|err| err.to_string())
        });
        if let Err(err) = written {
            tracing::warn!("could not keep typing permission in {}: {err}", path.display());
        }
    }
}

/// The keys to hold for a keysym found on `level`: Shift for 1, AltGr for 2,
/// both for 3, then the key itself.
fn chord(keys: &Keys, code: Keycode, level: u32, layout: u32) -> Option<Vec<Keycode>> {
    let mut chord = Vec::new();
    for (bit, modifier) in [(1, xkb::Keysym::Shift_L), (2, xkb::Keysym::ISO_Level3_Shift)] {
        if level & bit != 0 {
            chord.push(keys.locate(modifier, layout, 1)?.0);
        }
    }
    chord.push(code);
    Some(chord)
}

impl Tileception {
    /// Hands the D-Bus side of the portal its connection to the compositor and
    /// serves it on `bus`.
    pub fn serve_remote_desktop<'a>(
        &mut self,
        bus: zbus::blocking::connection::Builder<'a>,
    ) -> zbus::Result<zbus::blocking::connection::Builder<'a>> {
        let (compositor, messages) = channel::channel();
        self.loop_handle
            .insert_source(messages, |event, _, state| {
                if let channel::Event::Msg(message) = event {
                    state.remote_desktop_message(message);
                }
            })
            .map_err(|err| zbus::Error::Failure(err.to_string()))?;
        let shared = Shared { sessions: Default::default(), compositor };
        bus.serve_at("/org/freedesktop/portal/desktop", RemoteDesktop { shared })
    }

    fn remote_desktop_message(&mut self, message: Message) {
        match message {
            Message::Ask { request, program, persist, reply } => self.ask_to_type(request, &program, persist, reply),
            Message::Withdraw(request) => {
                let found = self.typing.questions.iter().find(|(_, question)| question.request == request);
                if let Some(&notification_id) = found.map(|(notification_id, _)| notification_id) {
                    // Dropping the reply tells the waiting call.
                    self.typing.questions.remove(&notification_id);
                    self.withdraw_question(notification_id);
                }
            }
            Message::Key { session, key, pressed } => self.type_key(session, key, pressed),
            Message::Closed(session) => {
                for (_, codes) in self.typing.held.remove(&session).unwrap_or_default().into_iter().rev() {
                    self.release_keys(&codes);
                }
            }
        }
    }

    fn ask_to_type(&mut self, request: String, program: &Program, persist: u32, reply: async_channel::Sender<Answer>) {
        if self.is_locked() {
            let _ = reply.try_send(Answer::Deny);
            return;
        }
        let key = program.key();
        if let Some(key) = &key
            && self.typing.always().contains(key)
        {
            let _ = reply.try_send(if persist > 0 { Answer::Remember } else { Answer::Allow });
            return;
        }
        let (name, entry) = self.program_name(program);
        let mut actions = vec![("deny".to_string(), "Deny".to_string()), ("allow".into(), "Allow once".into())];
        if key.is_some() {
            actions.push(("always".into(), "Always".into()));
        } else if persist == 1 {
            actions.push(("remember".into(), "Until it quits".into()));
        }
        let notification_id = self.ask_locally(
            &format!("{name} wants to type for you"),
            "It can send key presses to the window you are using, such as a password it fills in.",
            entry,
            actions,
        );
        self.typing.questions.insert(notification_id, Question { request, program: key, reply });
    }

    /// What to call a program, and its desktop entry when it is installed.
    pub fn program_name(&self, program: &Program) -> (String, Option<String>) {
        let entry = (!program.app_id.is_empty())
            .then(|| self.launcher.app_for_id(&program.app_id))
            .flatten()
            .or_else(|| program.path.as_deref().and_then(|path| self.launcher.app_for_program(path)));
        match entry {
            Some((name, desktop_entry)) => (name, Some(desktop_entry)),
            None if !program.app_id.is_empty() => (program.app_id.clone(), None),
            None => {
                let file_name = program.path.as_deref().and_then(|path| path.file_name());
                (file_name.map_or_else(|| "An application".into(), |name| name.to_string_lossy().into_owned()), None)
            }
        }
    }

    /// The user answered a typing question with a button, or closed it (None).
    pub fn answer_typing(&mut self, notification_id: u32, action: Option<&str>) {
        if let Some(question) = self.typing.questions.remove(&notification_id) {
            let answer = match action {
                Some("allow") => Answer::Allow,
                Some("remember") => Answer::Remember,
                Some("always") => {
                    if let Some(program) = question.program {
                        self.typing.allow_always(program);
                    }
                    Answer::Remember
                }
                _ => Answer::Deny,
            };
            let _ = question.reply.try_send(answer);
        }
    }

    /// Presses or lets go of a session's key. Presses are dropped while the
    /// screen is locked; letting go always works, so nothing stays stuck.
    fn type_key(&mut self, session: String, key: Key, pressed: bool) {
        let time = (self.now() * 1000.0) as u32;
        if !pressed {
            let held = self.typing.held.get_mut(&session);
            if let Some(held) = held
                && let Some(index) = held.iter().rposition(|(down, _)| *down == key)
            {
                let (_, codes) = held.remove(index);
                self.release_keys(&codes);
            }
            return;
        }
        if self.is_locked() {
            return;
        }
        let chord = match key {
            Key::Code(code) => Some(vec![Keycode::new(code + EVDEV_OFFSET)]),
            Key::Sym(sym) => self.chord_for(xkb::Keysym::new(sym)),
        };
        let Some(chord) = chord else {
            tracing::warn!("no key types keysym {key:?} in the current layout");
            return;
        };
        let held = self.typing.held.entry(session).or_default();
        if held.iter().any(|(down, _)| *down == key) {
            return;
        }
        // Modifiers the program already holds stay as they are.
        let fresh: Vec<Keycode> =
            chord.into_iter().filter(|code| !held.iter().any(|(_, codes)| codes.contains(code))).collect();
        held.push((key, fresh.clone()));
        for code in fresh {
            self.handle_key(code, KeyState::Pressed, time);
        }
    }

    fn release_keys(&mut self, codes: &[Keycode]) {
        let time = (self.now() * 1000.0) as u32;
        for code in codes.iter().rev() {
            self.handle_key(*code, KeyState::Released, time);
        }
    }

    /// The keymap of `[keyboard]`, compiled once and again only when the
    /// keyboard settings change: compiling one takes milliseconds.
    pub(crate) fn config_keys(&mut self) -> Option<&Keys> {
        let names = self.config.file.keyboard.names();
        if self.typing.keys.as_ref().is_none_or(|(compiled, _)| *compiled != names) {
            self.typing.keys = Keys::new(&self.config.file.keyboard).map(|keys| (names, keys));
        }
        self.typing.keys.as_ref().map(|(_, keys)| keys)
    }

    /// The keys that type `sym` in the active layout.
    fn chord_for(&mut self, sym: xkb::Keysym) -> Option<Vec<Keycode>> {
        // Its keys are this machine's own, typed with its own layout.
        self.type_with(tileception_handoff::Source::Local);
        let keyboard = self.seat.get_keyboard()?;
        let layout =
            keyboard.with_xkb_state(self, |context| context.xkb().lock().map(|xkb| xkb.active_layout().0).unwrap_or(0));
        let keys = self.config_keys()?;
        let (code, level) = keys.locate(sym, layout, 4)?;
        chord(keys, code, level, layout)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        time::Duration,
    };

    use smithay::reexports::calloop;
    use zbus::blocking::{Connection, Proxy, connection::Builder};

    use super::*;

    const NAME: &str = "org.freedesktop.impl.portal.desktop.tileception";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const INTERFACE: &str = "org.freedesktop.impl.portal.RemoteDesktop";

    #[test]
    fn callers_from_session_paths() {
        assert_eq!(caller("/org/freedesktop/portal/desktop/session/1_42/token7").as_deref(), Some(":1.42"));
        assert_eq!(caller("/org/freedesktop/portal/desktop/session/1_42"), None);
        assert_eq!(caller("/org/freedesktop/portal/desktop/request/1_42/token7"), None);
    }

    #[test]
    fn programs_are_found_from_their_command_line() {
        let dir = std::env::temp_dir().join(format!("tileception-command-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("keepassxc");
        std::fs::write(&program, "").unwrap();
        let program = std::fs::canonicalize(&program).unwrap();
        let search = std::env::join_paths(["/nonexistent".into(), dir.clone()]).unwrap();
        assert_eq!(command_path(b"keepassxc\0--minimized\0", Some(&search)), Some(program.clone()));
        let absolute = format!("{}\0", program.display());
        assert_eq!(command_path(absolute.as_bytes(), None), Some(program));
        assert_eq!(command_path(b"keepassxc\0", None), None);
        assert_eq!(command_path(b"missing\0", Some(&search)), None);
        assert_eq!(command_path(b"bin/keepassxc\0", Some(&search)), None);
        assert_eq!(command_path(b"", Some(&search)), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn programs_are_known_by_app_id_or_path() {
        let native = |app_id: &str, path: Option<&str>| Program {
            app_id: app_id.into(),
            path: path.map(PathBuf::from),
            runs: Runs::Itself,
            sandboxed: false,
        };
        let keepassxc = native("", Some("/usr/bin/keepassxc"));
        assert_eq!(keepassxc.key().as_deref(), Some("/usr/bin/keepassxc"));
        let flatpak = Program {
            app_id: "org.keepassxc.KeePassXC".into(),
            path: Some("/app/bin/keepassxc".into()),
            runs: Runs::Itself,
            sandboxed: true,
        };
        assert_eq!(flatpak.key().as_deref(), Some("org.keepassxc.KeePassXC"));
        assert_eq!(native("", None).key(), None);
        // Unsandboxed app with a scope-derived app ID uses its executable path.
        let scoped = native("sleep", Some("/usr/bin/keepassxc"));
        assert_eq!(scoped.key(), keepassxc.key());
        // Unsandboxed app ID without a path yields no key.
        assert_eq!(native("org.chromium.Chromium", None).key(), None);
    }

    #[test]
    fn apps_sharing_an_interpreter_are_kept_apart() {
        let python = |app_id: &str, runs| Program {
            app_id: app_id.into(),
            path: Some("/usr/bin/python3.12".into()),
            runs,
            sandboxed: false,
        };
        let first = python("org.example.First", Runs::Script("/usr/bin/first".into()));
        let second = python("org.example.Second", Runs::Script("/usr/bin/second".into()));
        assert_eq!(first.key().as_deref(), Some("/usr/bin/python3.12 /usr/bin/first"));
        assert_ne!(first.key(), second.key());
        // Launch method (different app_id) does not change the key.
        assert_eq!(python("foot", Runs::Script("/usr/bin/first".into())).key(), first.key());
        assert_eq!(python("org.example.First", Runs::Unknown).key(), None);

        // Approving one script does not approve another or the bare interpreter.
        let mut typing = Typing { always: Some(vec![first.key().unwrap()]), ..Default::default() };
        assert!(typing.always().contains(&first.key().unwrap()));
        assert!(!typing.always().contains(&second.key().unwrap()));
        assert!(!typing.always().iter().any(|always| always == "/usr/bin/python3.12"));
    }

    #[test]
    fn interpreters_are_told_from_their_command_line() {
        let dir = std::env::temp_dir().join(format!("tileception-runs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let script = dir.join("first");
        std::fs::write(&script, "#!/usr/bin/env python3\nprint()\n").unwrap();
        let tool = dir.join("tool");
        std::fs::write(&tool, "#!/usr/bin/gawk -f\n").unwrap();
        let text = dir.join("notes.sh");
        std::fs::write(&text, "#!/bin/sh\n").unwrap();
        let python = std::path::Path::new("/usr/bin/python3.12");
        let line = |words: &[&str]| words.join("\0").into_bytes();
        let first = format!("{}", script.display());

        // Resolved script path (absolute, relative with flags, and after '--').
        assert_eq!(
            runs(python, &line(&["/usr/bin/python3", &first, "--minimized"]), None),
            Runs::Script(script.clone())
        );
        assert_eq!(runs(python, &line(&["python3", "-s", "first"]), Some(&dir)), Runs::Script(script.clone()));
        assert_eq!(runs(python, &line(&["python3", "--", "first"]), Some(&dir)), Runs::Script(script.clone()));
        // Module, inline code, missing cwd, or no script -> Unknown.
        assert_eq!(runs(python, &line(&["python3", "-m", "first"]), Some(&dir)), Runs::Unknown);
        assert_eq!(runs(python, &line(&["python3", "-c", "print()"]), None), Runs::Unknown);
        assert_eq!(runs(python, &line(&["python3", "first"]), None), Runs::Unknown);
        assert_eq!(runs(python, &line(&["python3"]), None), Runs::Unknown);
        assert_eq!(runs(std::path::Path::new("/usr/bin/bash"), &line(&["sh", "-c", "x"]), None), Runs::Unknown);
        // Unlisted interpreter detected via shebang.
        let gawk = std::path::Path::new("/usr/bin/gawk");
        let started = format!("{}", tool.display());
        assert_eq!(runs(gawk, &line(&["/usr/bin/gawk", "-f", &started]), None), Runs::Script(tool.clone()));
        // Non-interpreter opening a script file stays Runs::Itself.
        let editor = std::path::Path::new("/usr/bin/mousepad");
        let opened = format!("{}", text.display());
        assert_eq!(runs(editor, &line(&["mousepad", &opened]), None), Runs::Itself);
        assert_eq!(runs(std::path::Path::new("/usr/bin/keepassxc"), &line(&["keepassxc"]), None), Runs::Itself);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn older_typing_files_drop_paths() {
        let old = "always = [\"/usr/bin/python3.12\", \"/usr/bin/keepassxc\", \"org.keepassxc.KeePassXC\"]";
        assert_eq!(read_always(old), ["org.keepassxc.KeePassXC"]);
        let current = "version = 2\nalways = [\"/usr/bin/keepassxc\", \"org.keepassxc.KeePassXC\"]";
        assert_eq!(read_always(current), ["/usr/bin/keepassxc", "org.keepassxc.KeePassXC"]);
        let written =
            toml::to_string(&AlwaysFile { version: ALWAYS_VERSION, always: vec!["/usr/bin/keepassxc".into()] });
        assert_eq!(read_always(&written.unwrap()), ["/usr/bin/keepassxc"]);
        assert!(read_always("").is_empty());
    }

    #[test]
    fn sandboxes_are_found_from_the_cgroup() {
        let flatpak = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-org.keepassxc.KeePassXC-4242.scope\n";
        assert!(sandboxed(flatpak));
        assert!(sandboxed(
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/snap.keepassxc.keepassxc-1a2b.scope\n"
        ));
        let scoped = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-tileception-sleep-1x6.scope\n";
        assert!(!sandboxed(scoped));
        assert!(!sandboxed("0::/user.slice/user-1000.slice/session-3.scope\n"));
        assert!(!sandboxed(""));
    }

    #[test]
    fn restore_data_round_trips() {
        let data = restore_data("/usr/bin/keepassxc").unwrap();
        assert_eq!(data.value_signature().to_string(), "(suv)");
        assert!(restores(&data, "/usr/bin/keepassxc"));
        assert!(!restores(&data, "/usr/bin/other"));
        let foreign = OwnedValue::try_from(Value::from(("GNOME", RESTORE_VERSION, Value::new("/usr/bin/keepassxc"))));
        assert!(!restores(&foreign.unwrap(), "/usr/bin/keepassxc"));
        assert!(!restores(&Value::from("/usr/bin/keepassxc"), "/usr/bin/keepassxc"));
    }

    #[test]
    fn chords_hold_shift_and_altgr() {
        let keyboard = crate::config::Keyboard { layout: Some("de".into()), ..Default::default() };
        let keys = Keys::new(&keyboard).expect("de keymap");
        let typed = |character: char| {
            let (code, level) = keys.locate(xkb::utf32_to_keysym(character as u32), 0, 4).unwrap();
            chord(&keys, code, level, 0).unwrap().len()
        };
        assert_eq!(typed('a'), 1);
        assert_eq!(typed('A'), 2);
        // AltGr+Q on a German keyboard.
        assert_eq!(typed('@'), 2);
        assert!(keys.locate(xkb::Keysym::Tab, 0, 4).is_some_and(|(_, level)| level == 0));
    }

    /// A private session bus.
    struct Bus(Child, String);

    impl Bus {
        fn new() -> Bus {
            let mut child = Command::new("dbus-daemon")
                .args(["--session", "--print-address", "--nofork"])
                .stdout(Stdio::piped())
                .spawn()
                .expect("tests require dbus-daemon");
            let mut address = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut address).unwrap();
            Bus(child, address.trim().to_owned())
        }

        fn builder(&self) -> Builder<'_> {
            Builder::address(self.1.as_str()).unwrap().method_timeout(Duration::from_secs(3))
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Serves the portal, answering every question with `answer`, and hands
    /// back what reached the compositor.
    fn serve(bus: &Bus, answer: Answer) -> (Connection, std::sync::mpsc::Receiver<Message>) {
        let (compositor, messages) = channel::channel();
        let shared = Shared { sessions: Default::default(), compositor };
        let service = bus.builder().name(NAME).unwrap().serve_at(PATH, RemoteDesktop { shared }).unwrap().build();
        let (seen, heard) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut event_loop = calloop::EventLoop::<()>::try_new().unwrap();
            event_loop
                .handle()
                .insert_source(messages, move |event, _, _| {
                    if let channel::Event::Msg(message) = event {
                        if let Message::Ask { reply, .. } = &message {
                            let _ = reply.try_send(answer);
                        }
                        let _ = seen.send(message);
                    }
                })
                .unwrap();
            event_loop.run(None, &mut (), |_| {}).unwrap();
        });
        (service.unwrap(), heard)
    }

    fn session_path(client: &Connection) -> String {
        let unique = client.unique_name().unwrap().trim_start_matches(':').replace('.', "_");
        format!("/org/freedesktop/portal/desktop/session/{unique}/s1")
    }

    fn request(client: &Connection, number: u32) -> OwnedObjectPath {
        let unique = client.unique_name().unwrap().trim_start_matches(':').replace('.', "_");
        OwnedObjectPath::try_from(format!("/org/freedesktop/portal/desktop/request/{unique}/r{number}")).unwrap()
    }

    /// Creates a session, selects the keyboard and starts it, as the portal does.
    fn start(client: &Connection, options: Options) -> (String, u32, Results) {
        let proxy = Proxy::new(client, NAME, PATH, INTERFACE).unwrap();
        let session = OwnedObjectPath::try_from(session_path(client)).unwrap();
        let (created, _): (u32, Results) =
            proxy.call("CreateSession", &(request(client, 1), &session, "", Options::new())).unwrap();
        assert_eq!(created, SUCCESS);
        let (selected, _): (u32, Results) =
            proxy.call("SelectDevices", &(request(client, 2), &session, "", options)).unwrap();
        assert_eq!(selected, SUCCESS);
        let (response, results): (u32, Results) =
            proxy.call("Start", &(request(client, 3), &session, "", "", Options::new())).unwrap();
        (session.to_string(), response, results)
    }

    fn keyboard_options(persist: u32) -> Options {
        Options::from([
            ("types".into(), OwnedValue::from(KEYBOARD)),
            ("persist_mode".into(), OwnedValue::from(persist)),
        ])
    }

    #[test]
    fn asks_then_types() {
        let bus = Bus::new();
        let (_service, heard) = serve(&bus, Answer::Remember);
        let client = bus.builder().build().unwrap();
        let proxy = Proxy::new(&client, NAME, PATH, INTERFACE).unwrap();
        assert_eq!(proxy.get_property::<u32>("AvailableDeviceTypes").unwrap(), KEYBOARD);
        assert_eq!(proxy.get_property::<u32>("version").unwrap(), 2);

        let (session, response, results) = start(&client, keyboard_options(2));
        assert_eq!(response, SUCCESS);
        assert_eq!(results.get("devices"), Some(&OwnedValue::from(KEYBOARD)));
        let Message::Ask { program, persist, .. } = heard.recv_timeout(Duration::from_secs(3)).unwrap() else {
            panic!("the user is asked first");
        };
        // The test itself made the session.
        assert_eq!(program.path, std::fs::read_link("/proc/self/exe").ok());
        assert_eq!(persist, 2);
        assert_eq!(results.get("persist_mode"), Some(&OwnedValue::from(2u32)));
        assert!(results.contains_key("restore_data"));

        let path = OwnedObjectPath::try_from(session.as_str()).unwrap();
        let () = proxy.call("NotifyKeyboardKeysym", &(&path, Options::new(), 0x61i32, 1u32)).unwrap();
        let () = proxy.call("NotifyKeyboardKeycode", &(&path, Options::new(), 30i32, 0u32)).unwrap();
        let keys: Vec<(Key, bool)> = (0..2)
            .map(|_| match heard.recv_timeout(Duration::from_secs(3)).unwrap() {
                Message::Key { session: typed_in, key, pressed } if typed_in == session => (key, pressed),
                _ => panic!("expected a key press"),
            })
            .collect();
        assert_eq!(keys, [(Key::Sym(0x61), true), (Key::Code(30), false)]);

        let closer = Proxy::new(&client, NAME, session.as_str(), "org.freedesktop.impl.portal.Session").unwrap();
        let () = closer.call("Close", &()).unwrap();
        assert!(
            matches!(heard.recv_timeout(Duration::from_secs(3)).unwrap(), Message::Closed(closed) if closed == session)
        );
        // A closed session types nothing more.
        let () = proxy.call("NotifyKeyboardKeysym", &(&path, Options::new(), 0x61i32, 1u32)).unwrap();
        assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn restored_sessions_skip_the_question() {
        let bus = Bus::new();
        let (_service, heard) = serve(&bus, Answer::Deny);
        let client = bus.builder().build().unwrap();
        let exe = std::fs::read_link("/proc/self/exe").unwrap();
        let mut options = keyboard_options(1);
        options.insert("restore_data".into(), restore_data(exe.to_str().unwrap()).unwrap());
        let (_, response, results) = start(&client, options);
        assert_eq!(response, SUCCESS);
        assert_eq!(results.get("persist_mode"), Some(&OwnedValue::from(1u32)));
        assert!(heard.try_recv().is_err(), "nobody was asked");
    }

    #[test]
    fn denied_sessions_cannot_type() {
        let bus = Bus::new();
        let (_service, heard) = serve(&bus, Answer::Deny);
        let client = bus.builder().build().unwrap();
        let (session, response, results) = start(&client, keyboard_options(0));
        assert_eq!(response, CANCELLED);
        assert!(results.is_empty());
        assert!(matches!(heard.recv_timeout(Duration::from_secs(3)).unwrap(), Message::Ask { persist: 0, .. }));
        let proxy = Proxy::new(&client, NAME, PATH, INTERFACE).unwrap();
        let path = OwnedObjectPath::try_from(session.as_str()).unwrap();
        let () = proxy.call("NotifyKeyboardKeysym", &(&path, Options::new(), 0x61i32, 1u32)).unwrap();
        assert!(heard.recv_timeout(Duration::from_millis(200)).is_err());
    }
}
