//! The games registered with Feral GameMode, one of the ways
//! [`crate::game`] tells a game.
//!
//! A game, or the launcher that starts it (Lutris, Heroic, `gamemoderun`),
//! registers the game's process with `gamemoded` on the session bus.
//! Tileception listens to that daemon: it asks `ListGames` and follows
//! `GameRegistered` and `GameUnregistered` (GameMode 1.4 and later). It
//! neither takes the daemon's name nor starts it, so without GameMode
//! installed or running there is simply nothing registered. Sandboxed
//! games register through the GameMode portal, which hands the daemon their
//! process ids as seen from outside, the same ones Tileception sees.

use std::{
    collections::HashSet,
    num::NonZeroU32,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};

use crate::game::Pid;

use zbus::{
    blocking::{Connection, MessageIterator, connection::Builder, fdo::DBusProxy},
    message::{Flags, Message, Type},
    zvariant::OwnedObjectPath,
};

const NAME: &str = "com.feralinteractive.GameMode";
const PATH: &str = "/com/feralinteractive/GameMode";
const INTERFACE: &str = "com.feralinteractive.GameMode";
const BUS: &str = "org.freedesktop.DBus";

/// The processes GameMode holds as games, shared with the compositor. Each
/// is kept with the moment it started, read when it was registered: a
/// process id given later to another process is not the game.
#[derive(Clone)]
pub struct Registered {
    games: Arc<Mutex<HashSet<Pid>>>,
    proc: Arc<PathBuf>,
}

impl Default for Registered {
    fn default() -> Self {
        Self::with_proc("/proc")
    }
}

impl Registered {
    /// Reads processes from `proc`, a pretend `/proc` in tests.
    pub fn with_proc(proc: impl Into<PathBuf>) -> Self {
        Self { games: Arc::default(), proc: Arc::new(proc.into()) }
    }

    fn lock(&self) -> MutexGuard<'_, HashSet<Pid>> {
        // Plain data, so a panic elsewhere cannot leave it half written.
        self.games.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The process as it is now; `None` when it is gone or no process id,
    /// which cannot be told from a successor and so is not kept.
    fn alive(&self, pid: i32) -> Option<Pid> {
        let pid = Pid::read(&self.proc, u32::try_from(pid).ok()?);
        pid.started.map(|_| pid)
    }

    /// Whether any of these processes, the same ones and not just the same
    /// process ids, is registered as a game.
    pub fn any_of(&self, processes: &[Pid]) -> bool {
        let registered = self.lock();
        !registered.is_empty()
            && processes.iter().any(|process| process.started.is_some() && registered.contains(process))
    }

    pub(crate) fn add(&self, pid: i32) {
        if let Some(process) = self.alive(pid) {
            self.lock().insert(process);
        }
    }

    pub(crate) fn remove(&self, pid: i32) {
        if let Ok(pid) = u32::try_from(pid) {
            self.lock().retain(|process| process.pid != pid);
        }
    }

    /// What `ListGames` answered replaces what was known.
    fn replace(&self, pids: impl IntoIterator<Item = i32>) {
        *self.lock() = pids.into_iter().filter_map(|pid| self.alive(pid)).collect();
    }

    fn clear(&self) {
        self.lock().clear();
    }
}

/// Follows the daemon on its own thread until the bus goes away.
struct Watch {
    connection: Connection,
    registered: Registered,
    /// The daemon's unique name, once it has answered: only its signals count.
    daemon: Option<String>,
    /// The `ListGames` call whose answer is awaited.
    asked: Option<NonZeroU32>,
}

impl Watch {
    /// Asks the daemon which games it holds, without starting it: a bus
    /// with no GameMode answers with an error, which is ignored.
    fn ask(&mut self) -> zbus::Result<()> {
        let call = Message::method_call(PATH, "ListGames")?
            .destination(NAME)?
            .interface(INTERFACE)?
            .with_flags(Flags::NoAutoStart)?
            .build(&())?;
        self.asked = Some(call.primary_header().serial_num());
        self.connection.send(&call)
    }

    fn handle(&mut self, message: &Message) -> zbus::Result<()> {
        let header = message.header();
        let sender = header.sender().map(ToString::to_string);
        let interface = header.interface().map(|interface| interface.as_str());
        let member = header.member().map(|member| member.as_str());
        match (header.message_type(), interface, member) {
            (Type::MethodReturn, _, _) if self.asked.is_some() && header.reply_serial() == self.asked => {
                self.asked = None;
                let games: Vec<(i32, OwnedObjectPath)> = message.body().deserialize()?;
                tracing::debug!(games = games.len(), "GameMode is running");
                self.daemon = sender;
                self.registered.replace(games.into_iter().map(|(pid, _)| pid));
            }
            (Type::Error, _, _) if self.asked.is_some() && header.reply_serial() == self.asked => self.asked = None,
            (Type::Signal, Some(BUS), Some("NameOwnerChanged")) if sender.as_deref() == Some(BUS) => {
                let (name, _, new_owner): (String, String, String) = message.body().deserialize()?;
                if name == NAME {
                    // A daemon that stopped holds no games, and one that
                    // started may have been given some already.
                    self.registered.clear();
                    self.daemon = None;
                    self.asked = None;
                    if !new_owner.is_empty() {
                        self.ask()?;
                    }
                }
            }
            (Type::Signal, Some(INTERFACE), Some(member)) if self.daemon.is_some() && sender == self.daemon => {
                let registers = match member {
                    "GameRegistered" => true,
                    "GameUnregistered" => false,
                    _ => return Ok(()),
                };
                let (pid, _): (i32, OwnedObjectPath) = message.body().deserialize()?;
                tracing::info!(pid, registers, "GameMode registration");
                if registers {
                    self.registered.add(pid);
                } else {
                    self.registered.remove(pid);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Starts following GameMode's registrations on `bus`, filling `registered`.
pub fn watch(bus: Builder<'_>, registered: &Registered) -> zbus::Result<()> {
    let connection = bus.build()?;
    let dbus = DBusProxy::new(&connection)?;
    let messages = MessageIterator::from(&connection);
    let signals = zbus::MatchRule::builder().msg_type(Type::Signal).sender(NAME)?.interface(INTERFACE)?.build();
    let owner = zbus::MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BUS)?
        .interface(BUS)?
        .member("NameOwnerChanged")?
        .arg(0, NAME)?
        .build();
    dbus.add_match_rule(signals)?;
    dbus.add_match_rule(owner)?;
    let mut watch = Watch { connection, registered: registered.clone(), daemon: None, asked: None };
    watch.ask()?;
    std::thread::Builder::new().name("tileception-gamemode".into()).spawn(move || {
        for message in messages {
            let Ok(message) = message else { break };
            if let Err(error) = watch.handle(&message) {
                tracing::debug!("unexpected message from GameMode: {error}");
            }
        }
        watch.registered.clear();
    })?;
    Ok(())
}

impl crate::Tileception {
    /// Follows GameMode's registrations on the session bus, if there is one.
    pub fn start_gamemode_watch(&mut self) {
        if let Err(error) = Builder::session().and_then(|bus| watch(bus, &self.game.registered)) {
            tracing::debug!("not following Feral GameMode: {error}");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    use zbus::zvariant::ObjectPath;

    use super::*;

    #[test]
    fn keeps_the_registered_pids() {
        let procs = Procs::new();
        let registered = procs.registered();
        assert!(!procs.held(&registered, &[10, 20]));
        registered.add(20);
        registered.add(-1);
        assert!(procs.held(&registered, &[10, 20]));
        assert!(!procs.held(&registered, &[10]));
        registered.remove(20);
        assert!(!procs.held(&registered, &[20]));
        registered.replace([5, 6, -3]);
        assert!(procs.held(&registered, &[6]));
        registered.clear();
        assert!(!procs.held(&registered, &[5, 6]));
    }

    #[test]
    fn a_process_id_given_to_another_process_is_not_the_game() {
        let procs = Procs::new();
        let registered = procs.registered();
        registered.add(4021);
        let game = [Pid::read(&procs.0, 4021)];
        assert!(registered.any_of(&game));
        // The game ends and its id goes to a new game, which registers.
        registered.remove(4021);
        procs.start(4021, 99_999);
        registered.add(4021);
        assert!(procs.held(&registered, &[4021]));
        assert!(!registered.any_of(&game), "a window of the old process took the new game for its ancestor");
        // A process that is already gone cannot be registered.
        registered.add(31_337);
        assert!(!procs.held(&registered, &[31_337]));
        assert!(!registered.any_of(&[Pid { pid: 31_337, started: None }]));
        // Unregistering takes the id whichever process held it.
        registered.add(5);
        registered.remove(5);
        assert!(!procs.held(&registered, &[5]));
    }

    /// A pretend `/proc` with the processes the tests register.
    struct Procs(std::path::PathBuf);

    impl Procs {
        fn new() -> Procs {
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let root = std::env::temp_dir().join(format!(
                "tileception-gamemode-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let procs = Procs(root);
            for pid in [1, 5, 6, 10, 20, 4021, 5000, 5001, 7777] {
                procs.start(pid, 100 + u64::from(pid));
            }
            procs
        }

        /// Makes process `pid` one that started at `started`, replacing
        /// whichever had the id.
        fn start(&self, pid: u32, started: u64) {
            let dir = self.0.join(pid.to_string());
            std::fs::create_dir_all(&dir).unwrap();
            let stat = format!("{pid} (game) S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 {started} 1 2");
            std::fs::write(dir.join("stat"), stat).unwrap();
        }

        fn registered(&self) -> Registered {
            Registered::with_proc(&self.0)
        }

        /// Whether any of the processes now holding these ids is registered.
        fn held(&self, registered: &Registered, pids: &[u32]) -> bool {
            let processes: Vec<Pid> = pids.iter().map(|pid| Pid::read(&self.0, *pid)).collect();
            registered.any_of(&processes)
        }
    }

    impl Drop for Procs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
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

    /// Stands in for `gamemoded`: answers `ListGames` with what it holds.
    struct Daemon(Vec<i32>);

    fn game_path(pid: i32) -> OwnedObjectPath {
        ObjectPath::try_from(format!("/com/feralinteractive/GameMode/Games/{pid}")).unwrap().into()
    }

    #[zbus::interface(name = "com.feralinteractive.GameMode")]
    impl Daemon {
        fn list_games(&self) -> Vec<(i32, OwnedObjectPath)> {
            self.0.iter().map(|pid| (*pid, game_path(*pid))).collect()
        }
    }

    fn daemon(bus: &Bus, games: &[i32]) -> Connection {
        bus.builder().serve_at(PATH, Daemon(games.to_vec())).unwrap().name(NAME).unwrap().build().unwrap()
    }

    fn emit(daemon: &Connection, signal: &str, pid: i32) {
        daemon.emit_signal(None::<&str>, PATH, INTERFACE, signal, &(pid, game_path(pid))).unwrap();
    }

    fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !holds() {
            assert!(Instant::now() < deadline, "never happened: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn follows_a_running_daemon() {
        let bus = Bus::new();
        let gamemoded = daemon(&bus, &[4021]);
        let procs = Procs::new();
        let registered = procs.registered();
        watch(bus.builder(), &registered).unwrap();
        eventually("the games held at the start are known", || procs.held(&registered, &[4021]));

        emit(&gamemoded, "GameRegistered", 5000);
        eventually("a registration is seen", || procs.held(&registered, &[5000]));
        emit(&gamemoded, "GameUnregistered", 4021);
        eventually("an unregistration is seen", || !procs.held(&registered, &[4021]));
        assert!(procs.held(&registered, &[5000]));

        // Another program's signal of the same name is not the daemon's.
        let other = bus.builder().build().unwrap();
        emit(&other, "GameRegistered", 7777);
        emit(&gamemoded, "GameRegistered", 5001);
        eventually("the daemon's next registration is seen", || procs.held(&registered, &[5001]));
        assert!(!procs.held(&registered, &[7777]));

        // A daemon that stops takes its games with it.
        drop(gamemoded);
        eventually("the games go with the daemon", || !procs.held(&registered, &[5000, 5001]));
    }

    #[test]
    fn waits_for_a_daemon_without_starting_or_becoming_one() {
        let bus = Bus::new();
        let procs = Procs::new();
        let registered = procs.registered();
        watch(bus.builder(), &registered).unwrap();
        let client = bus.builder().build().unwrap();
        let dbus = DBusProxy::new(&client).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!dbus.name_has_owner(NAME.try_into().unwrap()).unwrap());
        assert!(!procs.held(&registered, &[1, 4021]));

        // One that starts later is asked what it holds.
        let gamemoded = daemon(&bus, &[4021]);
        eventually("a daemon started later is asked", || procs.held(&registered, &[4021]));
        emit(&gamemoded, "GameRegistered", 5000);
        eventually("and followed", || procs.held(&registered, &[5000]));
    }
}
