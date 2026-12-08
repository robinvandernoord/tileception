//! Programs the session starts run in systemd scopes of their own, outside
//! the login session's group.
//!
//! The system keeps up to 256 MB of that group out of swap (the drop-ins in
//! `resources/systemd`), so the compositor stays quick when memory runs
//! short. Everything in the group shares that protection: a browser left in
//! it would use the protection up. So programs go to `app.slice` under the
//! user's systemd, as on GNOME and KDE. The compositor, Xwayland, plugins,
//! Doctor's agents, an external bar and Tileception's own helpers stay
//! behind, and so do the power and lock commands, which polkit and logind
//! judge by their session.
//!
//! `systemd-run --scope` registers its own process and then runs a small
//! shell in its place, which becomes the program: the program keeps the
//! process id, environment and folder it was started with, and whatever it
//! starts follows it into the scope. systemd from 258 on would expand
//! `${...}` in the arguments itself, which `--expand-environment=no` prevents.
//!
//! One worker thread starts these programs, in the order they were asked
//! for, so the compositor never waits on systemd and an autostart program
//! listed after another starts after it. The worker first checks that the
//! user's systemd gives scopes at all.
//!
//! systemd may also stop giving them later, for example while the system's
//! D-Bus restarts. So the shell first reports on its standard input, a
//! socket, that it runs in its scope, and runs the program only once the
//! worker answers. Without the report in time, the shell gets no answer and
//! exits, and the program is started without a scope instead: it never runs
//! twice. Programs then start without scopes for a while, until a new check
//! succeeds.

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

/// How long the check that systemd gives scopes may take.
const PROBE_LIMIT: Duration = Duration::from_millis(500);
/// How long systemd may take to set up a program's scope before the program
/// is started without one.
const SETUP_LIMIT: Duration = Duration::from_secs(5);
/// How long programs start without scopes after systemd failed to give one,
/// before it is checked again.
const COOLDOWN: Duration = Duration::from_secs(60);
/// Set for the shell when the worker waits for its report; it is left out
/// when the shell should simply run the program.
const GATE_VARIABLE: &str = "TILECEPTION_SCOPE_GATE";
/// Reports on its standard input, waits for the answer, then gives the
/// program an empty standard input and becomes it.
const READY_SCRIPT: &str = "if [ -n \"$TILECEPTION_SCOPE_GATE\" ]; then \
unset TILECEPTION_SCOPE_GATE; printf x >&0 || exit 111; read -r answer || exit 111; \
[ \"$answer\" = go ] || exit 111; exec </dev/null; fi; exec \"$@\"";

/// Whether systemd gives scopes now.
enum Scopes {
    Working,
    /// No systemd-run: programs always start directly.
    Missing,
    /// Failed; checked again from this moment on.
    Broken(Instant),
}

impl Scopes {
    /// Checks by starting an empty scope.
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
                tracing::info!("started programs share the session's memory protection: no systemd-run ({error})");
                return Self::Missing;
            }
            Err(error) => {
                tracing::warn!("started programs get no scopes for now: could not start systemd-run ({error})");
                return Self::broken();
            }
        };
        let deadline = Instant::now() + PROBE_LIMIT;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return Self::Working,
                Ok(Some(status)) => {
                    tracing::warn!("started programs get no scopes for now: the user's systemd refused one ({status})");
                    return Self::broken();
                }
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    tracing::warn!("started programs get no scopes for now: the user's systemd did not answer");
                    return Self::broken();
                }
            }
        }
    }

    fn broken() -> Self {
        Self::Broken(Instant::now() + COOLDOWN)
    }

    /// Whether to try a scope now, checking again once a cooldown is over.
    fn usable(&mut self) -> bool {
        if let Self::Broken(retry) = *self
            && Instant::now() >= retry
        {
            *self = Self::probe();
        }
        matches!(self, Self::Working)
    }
}

/// A program waiting for the worker, and what to do once it started.
struct Job {
    scoped: Command,
    direct: Command,
    done: Box<dyn FnOnce(std::io::Result<Child>) + Send>,
}

/// The worker that starts programs in scopes of their own, for a session
/// that gives programs one.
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
                        tracing::warn!("started programs get no scopes for now: {reason}");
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

/// A program to start in a scope of its own, or directly when the session
/// gives none or systemd sets none up for it.
pub struct Launch {
    scoped: Option<(Command, Launcher)>,
    direct: Command,
}

impl Launch {
    /// Started as it is, in the login session.
    pub const fn direct(command: Command) -> Self {
        Self { scoped: None, direct: command }
    }

    /// `direct` through `launcher`, in a scope of its own, made with `make`
    /// from [`wrap`]'s command line.
    pub fn scoped(
        cmd: &str,
        args: &[String],
        direct: Command,
        launcher: &Launcher,
        make: impl FnOnce(&str, &[String]) -> Command,
    ) -> Self {
        let (wrapper, wrapped) = wrap(cmd, args);
        Self { scoped: Some((make(&wrapper, &wrapped), launcher.clone())), direct }
    }

    /// Sets up both ways of starting the program alike.
    pub fn configure(&mut self, mut setup: impl FnMut(&mut Command)) {
        if let Some((scoped, ..)) = &mut self.scoped {
            setup(scoped);
        }
        setup(&mut self.direct);
    }

    /// Starts the program and hands it to `done`: right away when it starts
    /// directly, else from the worker once it is in its scope.
    pub fn spawn_then(self, done: impl FnOnce(std::io::Result<Child>) + Send + 'static) {
        let Self { scoped, mut direct } = self;
        let Some((scoped, launcher)) = scoped else { return done(direct.spawn()) };
        let job = Job { scoped, direct, done: Box::new(done) };
        if let Err(returned) = launcher.jobs.send(job) {
            let Job { mut direct, done, .. } = returned.0;
            done(direct.spawn());
        }
    }

    /// Starts the program and waits until it runs. Not on the compositor's
    /// thread: systemd may take up to [`SETUP_LIMIT`].
    pub fn spawn(self) -> std::io::Result<Child> {
        let (sender, receiver) = channel();
        self.spawn_then(move |child| {
            let _ = sender.send(child);
        });
        receiver.recv().unwrap_or_else(|_| Err(std::io::Error::other("the program launcher stopped")))
    }
}

/// Starts a command made by [`wrap`] and lets its program run once the shell
/// reports from its scope. An error means the program did not run.
fn in_scope(mut scoped: Command) -> Result<Child, String> {
    let (mut ours, theirs) = UnixStream::pair().map_err(|error| format!("no socket: {error}"))?;
    scoped.env(GATE_VARIABLE, "1").stdin(Stdio::from(OwnedFd::from(theirs)));
    let spawned = scoped.spawn();
    // The command holds the shell's end; without it the report can end.
    drop(scoped);
    let mut child = spawned.map_err(|error| format!("could not start systemd-run: {error}"))?;
    let _ = ours.set_read_timeout(Some(SETUP_LIMIT));
    let mut byte = [0];
    let reported = ours.read(&mut byte).is_ok_and(|read| read == 1);
    if reported && ours.write_all(b"go\n").is_ok() {
        return Ok(child);
    }
    // Without an answer the shell exits before the program runs.
    drop(ours);
    let _ = child.kill();
    let _ = child.wait();
    let mut said = String::new();
    if let Some(stderr) = child.stderr.take() {
        // Only systemd-run and the shell held it, and both are gone.
        let _ = stderr.take(4096).read_to_string(&mut said);
    }
    let said = said.trim();
    Err(if reported {
        "the program's scope closed before it could run".into()
    } else if said.is_empty() {
        format!("systemd set up no scope within {} seconds", SETUP_LIMIT.as_secs())
    } else {
        format!("systemd set up no scope ({said})")
    })
}

/// `cmd` with `args`, as a command that starts it in a scope of its own.
pub fn wrap(cmd: &str, args: &[String]) -> (String, Vec<String>) {
    static STARTED: AtomicU64 = AtomicU64::new(0);
    // A restart in place keeps the process id and starts counting again,
    // while programs from before it keep their scopes.
    static INVOCATION: OnceLock<String> = OnceLock::new();
    let invocation = INVOCATION.get_or_init(|| {
        let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |since| since.as_nanos());
        format!("{:x}{:x}", std::process::id(), nanos & 0xffff_ffff_ffff)
    });
    let serial = STARTED.fetch_add(1, Ordering::Relaxed);
    let unit = unit_name(cmd, args, invocation, serial);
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

/// A scope name in the form the XDG desktop's systemd integration describes
/// (`app-<launcher>-<application>-<unique>.scope`), named after the program:
/// the first word of a shell line, without its folder.
fn unit_name(cmd: &str, args: &[String], invocation: &str, serial: u64) -> String {
    let program = if cmd == "sh" && args.first().map(String::as_str) == Some("-c") {
        let line = args.get(1).map(String::as_str).unwrap_or_default();
        line.split_whitespace().find(|word| *word != "exec" && !word.contains('=')).unwrap_or("sh")
    } else {
        cmd
    };
    let program = program.rsplit('/').next().unwrap_or(program);
    // A dash separates the name's parts, so it may not appear in one.
    let mut name: String = program
        .chars()
        .map(|letter| if letter.is_ascii_alphanumeric() || matches!(letter, '_' | '.' | ':') { letter } else { '_' })
        .take(64)
        .collect();
    if name.is_empty() {
        name.push_str("program");
    }
    format!("app-tileception-{name}-{invocation}x{serial}.scope")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn a_scope_is_named_after_the_program() {
        assert_eq!(unit_name("firefox", &[], "7", 0), "app-tileception-firefox-7x0.scope");
        assert_eq!(unit_name("/usr/bin/foot", &strings(&["-e", "htop"]), "7", 3), "app-tileception-foot-7x3.scope");
    }

    #[test]
    fn a_shell_line_is_named_after_its_first_program() {
        let line = |text: &str| strings(&["-c", text]);
        assert_eq!(unit_name("sh", &line("exec vivaldi --new-window"), "1", 2), "app-tileception-vivaldi-1x2.scope");
        assert_eq!(unit_name("sh", &line("GDK_SCALE=2 /opt/app/run"), "1", 2), "app-tileception-run-1x2.scope");
        assert_eq!(unit_name("sh", &line(""), "1", 2), "app-tileception-sh-1x2.scope");
    }

    #[test]
    fn a_scope_name_keeps_to_the_characters_systemd_allows() {
        assert_eq!(unit_name("org.gnome-Nautilus", &[], "1", 0), "app-tileception-org.gnome_Nautilus-1x0.scope");
        assert_eq!(unit_name("blåbær", &[], "1", 0), "app-tileception-bl_b_r-1x0.scope");
        assert_eq!(unit_name("/", &[], "1", 0), "app-tileception-program-1x0.scope");
    }

    #[test]
    fn a_wrapped_program_keeps_its_arguments_after_the_separator() {
        let (cmd, args) = wrap("sh", &strings(&["-c", "exec foot --server"]));
        assert_eq!(cmd, "systemd-run");
        let separator = args.iter().position(|arg| arg == "--").expect("a separator");
        assert_eq!(args[separator + 1..separator + 3], strings(&["sh", "-c"]));
        assert_eq!(args[separator + 4..], strings(&["sh", "sh", "-c", "exec foot --server"]));
        assert!(args[..separator].contains(&"--scope".to_string()));
        assert!(args[..separator].iter().any(|arg| arg.starts_with("--unit=app-tileception-foot-")));
    }
}
