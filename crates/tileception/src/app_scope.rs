//! Spawns user apps in `app.slice` via `systemd-run --user --scope` so they do
//! not consume the login session's 256 MB `MemoryLow` budget (see
//! `resources/systemd`). The compositor, Xwayland, plugins, helpers, and
//! power/lock commands stay in the login session.
//!
//! A single worker thread handles spawns in order so the compositor never blocks
//! on systemd. Each wrapped command completes a readiness handshake over a Unix
//! socketpair before `exec`ing the app; if systemd fails or times out, the shell
//! exits without running the app and the worker falls back to a direct spawn.

use std::{
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{Sender, channel},
    },
    time::{Duration, Instant, SystemTime},
};

/// The longest unit name systemd accepts, in bytes.
const UNIT_NAME_MAX: usize = 255;
/// Timeout for the startup `systemd-run` probe.
const PROBE_LIMIT: Duration = Duration::from_millis(500);
/// Timeout waiting for systemd to enter the new scope.
const SETUP_LIMIT: Duration = Duration::from_secs(5);
/// Delay before re-probing after a scope failure.
const COOLDOWN: Duration = Duration::from_secs(60);
/// Env var enabling the readiness handshake in [`READY_SCRIPT`].
const GATE_VARIABLE: &str = "TILECEPTION_SCOPE_GATE";
/// Signals readiness on stdin (socket), waits for `"go"`, then `exec`s with `/dev/null` stdin.
const READY_SCRIPT: &str = "if [ -n \"$TILECEPTION_SCOPE_GATE\" ]; then \
unset TILECEPTION_SCOPE_GATE; printf x >&0 || exit 111; read -r answer || exit 111; \
[ \"$answer\" = go ] || exit 111; exec </dev/null; fi; exec \"$@\"";

enum Scopes {
    Working,
    /// `systemd-run` not installed; always spawn directly.
    Missing,
    /// Temporarily disabled until this instant.
    Broken(Instant),
}

impl Scopes {
    fn probe() -> Self {
        let started = Command::new("systemd-run")
            .args(["--user", "--scope", "--quiet", "--collect", "--slice=app.slice", "--", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let mut child = match started {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!("systemd-run not found ({error}); launched apps will stay in the login session");
                return Self::Missing;
            }
            Err(error) => {
                tracing::warn!("app scopes disabled temporarily: failed to spawn systemd-run ({error})");
                return Self::broken();
            }
        };
        let deadline = Instant::now() + PROBE_LIMIT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Self::Working,
                Ok(Some(status)) => {
                    tracing::warn!("app scopes disabled temporarily: systemd-run probe failed ({status})");
                    return Self::broken();
                }
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    tracing::warn!("app scopes disabled temporarily: systemd-run probe timed out");
                    return Self::broken();
                }
            }
        }
    }

    fn broken() -> Self {
        Self::Broken(Instant::now() + COOLDOWN)
    }

    /// Returns whether scopes are usable, re-probing after cooldown.
    fn usable(&mut self) -> bool {
        if let Self::Broken(retry) = *self
            && Instant::now() >= retry
        {
            *self = Self::probe();
        }
        matches!(self, Self::Working)
    }
}

struct Job {
    scoped: Command,
    direct: Command,
    done: Box<dyn FnOnce(std::io::Result<Child>) + Send>,
}

/// Background worker that spawns apps in systemd scopes.
#[derive(Clone)]
pub struct Launcher {
    jobs: Sender<Job>,
}

impl Launcher {
    pub fn start() -> Self {
        let (jobs, incoming) = channel::<Job>();
        std::thread::spawn(move || {
            let mut scopes = Scopes::probe();
            for Job { scoped, mut direct, done } in incoming {
                let child = if scopes.usable() {
                    in_scope(scoped).or_else(|reason| {
                        scopes = Scopes::broken();
                        tracing::warn!("app scopes disabled temporarily: {reason}");
                        direct.spawn()
                    })
                } else {
                    direct.spawn()
                };
                done(child);
            }
        });
        Self { jobs }
    }
}

/// Prepared command that spawns in a systemd scope, falling back to a direct spawn.
pub struct Launch {
    scoped: Option<(Command, Launcher)>,
    direct: Command,
}

impl Launch {
    /// Spawns directly in the login session.
    pub const fn direct(command: Command) -> Self {
        Self { scoped: None, direct: command }
    }

    /// Spawns in a systemd scope via `launcher`, falling back to `direct`.
    /// `app_id` is the desktop entry's ID (without `.desktop`) when the
    /// command comes from one; see [`wrap`].
    pub fn scoped(
        cmd: &str,
        args: &[String],
        app_id: Option<&str>,
        direct: Command,
        launcher: &Launcher,
        make: impl FnOnce(&str, &[String]) -> Command,
    ) -> Self {
        let (wrapper, wrapped) = wrap(cmd, args, app_id);
        Self { scoped: Some((make(&wrapper, &wrapped), launcher.clone())), direct }
    }

    /// Applies `setup` to both the scoped and direct commands.
    pub fn configure(&mut self, mut setup: impl FnMut(&mut Command)) {
        if let Some((scoped, ..)) = &mut self.scoped {
            setup(scoped);
        }
        setup(&mut self.direct);
    }

    /// Spawns the command and passes the result to `done` (synchronously if direct, on the worker thread if scoped).
    pub fn spawn_then(self, done: impl FnOnce(std::io::Result<Child>) + Send + 'static) {
        let Self { scoped, mut direct } = self;
        let Some((scoped, launcher)) = scoped else { return done(direct.spawn()) };
        let job = Job { scoped, direct, done: Box::new(done) };
        if let Err(returned) = launcher.jobs.send(job) {
            let Job { mut direct, done, .. } = returned.0;
            done(direct.spawn());
        }
    }

    /// Spawns and waits for the child. Do not call on the compositor thread (may block up to [`SETUP_LIMIT`]).
    pub fn spawn(self) -> std::io::Result<Child> {
        let (sender, receiver) = channel();
        self.spawn_then(move |child| {
            let _ = sender.send(child);
        });
        receiver.recv().unwrap_or_else(|_| Err(std::io::Error::other("app scope launcher thread stopped")))
    }
}

/// Spawns a wrapped command and completes the readiness handshake. On `Err`, the target app was not started.
fn in_scope(mut scoped: Command) -> Result<Child, String> {
    let (mut ours, theirs) = UnixStream::pair().map_err(|error| format!("socketpair failed: {error}"))?;
    scoped.env(GATE_VARIABLE, "1").stdin(Stdio::from(OwnedFd::from(theirs)));
    let spawned = scoped.spawn();
    // Drop the child's socket fd so reads hit EOF if systemd-run exits early.
    drop(scoped);
    let mut child = spawned.map_err(|error| format!("failed to spawn systemd-run: {error}"))?;
    let _ = ours.set_read_timeout(Some(SETUP_LIMIT));
    let mut byte = [0];
    let reported = ours.read(&mut byte).is_ok_and(|read| read == 1);
    if reported && ours.write_all(b"go\n").is_ok() {
        return Ok(child);
    }
    // Closing the socket makes the shell exit before execing the app.
    drop(ours);
    let _ = child.kill();
    let _ = child.wait();
    let mut said = String::new();
    if let Some(stderr) = child.stderr.take() {
        // Child is reaped, so reading stderr to EOF won't block.
        let _ = stderr.take(4096).read_to_string(&mut said);
    }
    let said = said.trim();
    Err(if reported {
        "scope closed before handshake completed".into()
    } else if said.is_empty() {
        format!("systemd-run timed out after {}s", SETUP_LIMIT.as_secs())
    } else {
        format!("systemd-run failed: {said}")
    })
}

/// Wraps `cmd` and `args` in `systemd-run --user --scope` with the readiness gate.
///
/// xdg-desktop-portal takes an unsandboxed program's app ID from this scope's
/// name, so the scope is named after `app_id` (a desktop entry's ID) when the
/// command comes from one, and after the program it runs otherwise.
pub fn wrap(cmd: &str, args: &[String], app_id: Option<&str>) -> (String, Vec<String>) {
    static STARTED: AtomicU64 = AtomicU64::new(0);
    // In-place restarts reuse the PID, so mix in a timestamp to avoid colliding with pre-restart scopes.
    static INVOCATION: OnceLock<String> = OnceLock::new();
    let invocation = INVOCATION.get_or_init(|| {
        let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_nanos());
        format!("{:x}{:x}", std::process::id(), nanos & 0xffff_ffff_ffff)
    });
    let serial = STARTED.fetch_add(1, Ordering::Relaxed);
    let unit = unit_name(cmd, args, app_id, invocation, serial);
    // --expand-environment=no prevents systemd >= 258 from expanding ${...} in args.
    let mut wrapped: Vec<String> =
        ["--user", "--scope", "--quiet", "--collect", "--slice=app.slice", "--expand-environment=no"]
            .into_iter()
            .map(String::from)
            .collect();
    wrapped.push(format!("--unit={unit}"));
    wrapped.extend(["--", "sh", "-c", READY_SCRIPT, "sh", cmd].map(String::from));
    wrapped.extend(args.iter().cloned());
    ("systemd-run".into(), wrapped)
}

/// Builds an XDG-style scope name (`app-tileception-<app ID>-<unique>.scope`).
/// The app ID is `app_id` when given, or else the program a command runs:
/// for a shell line, the one after `exec`, or its first word that is not a
/// variable assignment. A shell line such as `sleep 2 && exec keepassxc`
/// (a delayed autostart entry) is named after `keepassxc`, not `sleep`.
///
/// An app ID whose escaped form would make the name longer than systemd
/// allows is not cut short, which could name another desktop entry: the
/// scope is named after the program instead, as for a command without an
/// entry, so it still starts.
fn unit_name(cmd: &str, args: &[String], app_id: Option<&str>, invocation: &str, serial: u64) -> String {
    let unit = |name: &str| format!("app-tileception-{name}-{invocation}x{serial}.scope");
    if let Some(app_id) = app_id.filter(|app_id| !app_id.is_empty()) {
        let named = unit(&escape(app_id));
        if named.len() <= UNIT_NAME_MAX {
            return named;
        }
        tracing::debug!("app ID {app_id} is too long for a scope name; naming the scope after its program");
    }
    unit(&program_name(cmd, args))
}

/// The program `cmd` with `args` runs, in the characters a unit name allows.
fn program_name(cmd: &str, args: &[String]) -> String {
    let program = if cmd == "sh" && args.first().map(String::as_str) == Some("-c") {
        let line = args.get(1).map(String::as_str).unwrap_or_default();
        let mut words = line.split_whitespace().skip_while(|word| *word != "exec");
        let after_exec = words.next().and_then(|_| words.find(|word| !word.contains('=')));
        after_exec
            .or_else(|| line.split_whitespace().find(|word| *word != "exec" && !word.contains('=')))
            .unwrap_or("sh")
    } else {
        cmd
    };
    let program = program.rsplit('/').next().unwrap_or(program);
    // Hyphens delimit unit name segments.
    let mut name: String = program
        .chars()
        .map(|letter| if letter.is_ascii_alphanumeric() || matches!(letter, '_' | '.' | ':') { letter } else { '_' })
        .take(64)
        .collect();
    if name.is_empty() {
        name.push_str("program");
    }
    name
}

/// An app ID in a unit name, escaped the way systemd does (`\x2d` for a
/// hyphen), which xdg-desktop-portal undoes when it reads the ID back.
fn escape(app_id: &str) -> String {
    let mut escaped = String::new();
    for byte in app_id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':') {
            escaped.push(char::from(byte));
        } else {
            escaped.push_str(&format!("\\x{byte:02x}"));
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn a_scope_is_named_after_the_program() {
        assert_eq!(unit_name("firefox", &[], None, "7", 0), "app-tileception-firefox-7x0.scope");
        assert_eq!(
            unit_name("/usr/bin/foot", &strings(&["-e", "htop"]), None, "7", 3),
            "app-tileception-foot-7x3.scope"
        );
    }

    #[test]
    fn a_shell_line_is_named_after_its_first_program() {
        let line = |text: &str| strings(&["-c", text]);
        assert_eq!(
            unit_name("sh", &line("exec vivaldi --new-window"), None, "1", 2),
            "app-tileception-vivaldi-1x2.scope"
        );
        assert_eq!(unit_name("sh", &line("GDK_SCALE=2 /opt/app/run"), None, "1", 2), "app-tileception-run-1x2.scope");
        assert_eq!(unit_name("sh", &line(""), None, "1", 2), "app-tileception-sh-1x2.scope");
    }

    #[test]
    fn a_delayed_shell_line_is_named_after_what_it_execs() {
        let line = |text: &str| strings(&["-c", text]);
        let delayed = line("sleep 2 && exec keepassxc");
        assert_eq!(unit_name("sh", &delayed, None, "1", 2), "app-tileception-keepassxc-1x2.scope");
        let moved = line("sleep 5 && cd '/srv/x' && exec /usr/bin/app --flag");
        assert_eq!(unit_name("sh", &moved, None, "1", 2), "app-tileception-app-1x2.scope");
        let assigned = line("exec GDK_SCALE=2 vivaldi");
        assert_eq!(unit_name("sh", &assigned, None, "1", 2), "app-tileception-vivaldi-1x2.scope");
    }

    #[test]
    fn a_desktop_entry_names_its_scope() {
        let delayed = strings(&["-c", "sleep 2 && exec keepassxc"]);
        assert_eq!(
            unit_name("sh", &delayed, Some("org.keepassxc.KeePassXC"), "1", 2),
            "app-tileception-org.keepassxc.KeePassXC-1x2.scope"
        );
        assert_eq!(unit_name("sh", &[], Some("google-chrome"), "1", 0), "app-tileception-google\\x2dchrome-1x0.scope");
        assert_eq!(unit_name("firefox", &[], Some(""), "1", 0), "app-tileception-firefox-1x0.scope");
    }

    #[test]
    fn a_long_app_id_is_not_cut_short() {
        let shell = strings(&["-c", "exec keepassxc"]);
        // Longer than the 128 bytes it used to be cut to, but fits whole.
        let long = format!("org.example.{}", "a".repeat(150));
        let name = unit_name("sh", &shell, Some(&long), "1", 2);
        assert_eq!(name, format!("app-tileception-{long}-1x2.scope"));
        // Too long for systemd once escaped (a hyphen is \x2d): the program
        // names it, so the scope still starts, and never another entry's ID.
        let hyphens = format!("org.example.{}", "a-".repeat(60));
        let name = unit_name("sh", &shell, Some(&hyphens), "1", 2);
        assert_eq!(name, "app-tileception-keepassxc-1x2.scope");
        // The longest invocation and serial still fit.
        let longest = unit_name("sh", &shell, Some(&"b".repeat(255)), &"f".repeat(20), u64::MAX);
        assert!(longest.len() <= UNIT_NAME_MAX, "{longest}");
        let fits = "c".repeat(UNIT_NAME_MAX - "app-tileception--1x2.scope".len());
        assert_eq!(unit_name("sh", &shell, Some(&fits), "1", 2).len(), UNIT_NAME_MAX);
    }

    #[test]
    fn a_scope_name_keeps_to_the_characters_systemd_allows() {
        assert_eq!(unit_name("org.gnome-Nautilus", &[], None, "1", 0), "app-tileception-org.gnome_Nautilus-1x0.scope");
        assert_eq!(unit_name("blåbær", &[], None, "1", 0), "app-tileception-bl_b_r-1x0.scope");
        assert_eq!(unit_name("/", &[], None, "1", 0), "app-tileception-program-1x0.scope");
    }

    #[test]
    fn a_wrapped_program_keeps_its_arguments_after_the_separator() {
        let (cmd, args) = wrap("sh", &strings(&["-c", "exec foot --server"]), None);
        assert_eq!(cmd, "systemd-run");
        let separator = args.iter().position(|arg| arg == "--").expect("a separator");
        assert_eq!(args[separator + 1..separator + 3], strings(&["sh", "-c"]));
        assert_eq!(args[separator + 4..], strings(&["sh", "sh", "-c", "exec foot --server"]));
        assert!(args[..separator].contains(&"--scope".to_string()));
        assert!(args[..separator].iter().any(|arg| arg.starts_with("--unit=app-tileception-foot-")));
    }
}
