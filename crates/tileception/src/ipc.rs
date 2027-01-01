//! A line-based command socket, the counterpart of TrellisWM's `trelliswm://`
//! links. `tileception msg <command>` sends one command and prints the reply.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    time::Duration,
};

use smithay::reexports::{
    calloop::{
        EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
        generic::Generic,
        timer::{TimeoutAction, Timer},
    },
    rustix::{
        event::{PollFd, PollFlags, poll},
        time::Timespec,
    },
};
use tileception_core::{Node, NodeId, World};

use crate::Tileception;

pub fn socket_path(wayland_display: &str) -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join(format!("tileception-{wayland_display}.sock"))
}

pub fn listen(event_loop: &mut EventLoop<'static, Tileception>, path: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    accept_from(&event_loop.handle(), UnixListener::bind(path)?)
}

/// How long a connection may take to send its command, and then to read the
/// reply.
const CONNECT_WAIT: Duration = Duration::from_secs(5);

/// The most a command may take, its newline included but not [`COUNTED`]. Long
/// enough for the screens and windows `pick-source` lists.
const COMMAND_MAX: usize = 64 * 1024;

/// The most connections open at once, those waiting for a deferred reply
/// included.
const CONNECTIONS_MAX: usize = 64;

/// The most connections accepted before the rest of the loop gets its turn.
const ACCEPTS_MAX: usize = 16;

/// Trailing command marker requesting a length-prefixed reply, and prefix for
/// that length header line. Without it, a truncated reply looks complete
/// because both end when the connection closes.
///
/// It counts as whitespace, so a compositor that does not know it, still
/// running after an update, ignores it and sends the reply alone.
const COUNTED: char = '\u{c}';

/// How long a command waits for a plugin, beyond the plugin's own deadline.
const PLUGIN_WAIT: Duration = Duration::from_secs(5);

/// What the connections need from the compositor, so the tests can drive them
/// without one.
trait Host: Sized + 'static {
    fn ipc(&mut self) -> &mut Waiting;
    fn event_loop(&self) -> LoopHandle<'static, Self>;
    /// Runs one command.
    fn run(&mut self, line: &str) -> Result<String, String>;
    /// A deferred command was not answered in time.
    fn gave_up(&mut self, request: u64);
    /// The sender of a deferred command hung up before its answer.
    fn hung_up(&mut self, request: u64);
}

impl Host for Tileception {
    fn ipc(&mut self) -> &mut Waiting {
        &mut self.ipc
    }

    fn event_loop(&self) -> LoopHandle<'static, Self> {
        self.loop_handle.clone()
    }

    fn run(&mut self, line: &str) -> Result<String, String> {
        self.execute(crate::commands::parse(line)?)
    }

    fn gave_up(&mut self, request: u64) {
        self.drop_screenshot(request);
    }

    fn hung_up(&mut self, request: u64) {
        self.computer_hung_up(request);
    }
}

/// What a connection is doing.
enum Phase {
    /// Sending its command: what came in so far.
    Reading(Vec<u8>),
    /// Waiting for the deferred reply with this request number.
    Waiting(u64),
    /// Being sent its reply.
    Writing { output: Vec<u8>, written: usize },
    /// Refused for a command that is too long, and told so. The rest of the
    /// command is thrown away until the client hangs up: closing with input
    /// unread would reset the connection before the client sees the reply.
    Discarding,
}

/// An open connection. Its stream never blocks: the main loop only reads and
/// writes what is ready.
struct Connection {
    stream: UnixStream,
    phase: Phase,
    /// Whether the command asked for the length of its reply: see [`COUNTED`].
    counted: bool,
    /// The event source that watches the stream for the current phase.
    source: Option<RegistrationToken>,
    /// Closes the connection when the phase takes too long.
    deadline: Option<RegistrationToken>,
}

/// The connections to the command socket, and the commands among them that
/// are answered later.
pub struct Waiting {
    /// Set while handling a command that will be answered later: its
    /// number, and how long it may wait and what it is told after that.
    /// Without those, the reply is sent at once and the connection stays
    /// open until the sender hangs up.
    deferred: Option<(u64, Option<(Duration, &'static str)>)>,
    /// Open connections, by connection number.
    connections: HashMap<u64, Connection>,
    /// The connections waiting for a deferred reply, by request number.
    by_request: HashMap<u64, u64>,
    /// The number of the last connection.
    accepted: u64,
    /// Set while handling a command from the socket, which can be answered
    /// later, rather than one from a key binding.
    serving: bool,
    /// The last number given by [`Waiting::next_request`].
    requests: u64,
    /// Receives completion messages from background screenshot writers.
    pub(crate) screenshot_done: Option<smithay::reexports::calloop::channel::Sender<crate::capture::ScreenshotDone>>,
    /// [`CONNECT_WAIT`], or less in tests.
    connect_wait: Duration,
}

impl Default for Waiting {
    fn default() -> Self {
        Self {
            deferred: None,
            connections: HashMap::new(),
            by_request: HashMap::new(),
            accepted: 0,
            serving: false,
            requests: 0,
            screenshot_done: None,
            connect_wait: CONNECT_WAIT,
        }
    }
}

impl Waiting {
    /// A number for a command the compositor answers itself later, apart
    /// from the numbers plugins use.
    pub(crate) fn next_request(&mut self) -> u64 {
        self.requests += 1;
        (1 << 62) | self.requests
    }

    /// Whether the command being handled came from the socket, so that
    /// somebody waits for its answer.
    pub(crate) fn is_serving(&self) -> bool {
        self.serving
    }

    /// Whether the sender of a deferred command is still there for its answer.
    pub(crate) fn awaited(&self, request: u64) -> bool {
        self.by_request
            .get(&request)
            .and_then(|connection| self.connections.get(connection))
            .is_some_and(|connection| !hung_up(&connection.stream))
    }
}

impl Tileception {
    /// The command being handled is answered by [`Tileception::reply_later`]
    /// with this number.
    pub(crate) fn defer_reply(&mut self, request: u64) {
        self.defer_reply_for(request, PLUGIN_WAIT, "plugin did not respond");
    }

    /// Like [`Tileception::defer_reply`], waiting up to `wait` and then
    /// answering `late`.
    pub(crate) fn defer_reply_for(&mut self, request: u64, wait: Duration, late: &'static str) {
        self.ipc.deferred = Some((request, Some((wait, late))));
    }

    /// Keeps the connection of the command being handled open after its
    /// reply, until its sender hangs up: [`Host::hung_up`] then gets this
    /// number.
    pub(crate) fn keep_connection(&mut self, request: u64) {
        self.ipc.deferred = Some((request, None));
    }

    /// Whether a deferred command is still waiting for its answer: not
    /// answered, timed out or given up by its sender.
    pub(crate) fn reply_awaited(&self, request: u64) -> bool {
        self.ipc.awaited(request)
    }

    /// Answers a deferred command; nothing when it already timed out or its
    /// sender hung up.
    pub(crate) fn reply_later(&mut self, request: u64, reply: Result<String, String>) {
        answer_later(self, request, reply);
    }
}

/// Whether the other side closed the connection. One that only shut down its
/// sending side still reads the reply.
fn hung_up(stream: &UnixStream) -> bool {
    let mut polled = [PollFd::new(stream, PollFlags::empty())];
    match poll(&mut polled, Some(&Timespec { tv_sec: 0, tv_nsec: 0 })) {
        Ok(_) => polled[0].revents().intersects(PollFlags::HUP | PollFlags::ERR),
        Err(_) => true,
    }
}

fn reply_text(reply: Result<String, String>) -> String {
    reply.unwrap_or_else(|err| format!("error: {err}\n"))
}

/// Serves the connections `listener` receives.
fn accept_from<State: Host>(handle: &LoopHandle<'static, State>, listener: UnixListener) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    handle
        .insert_source(Generic::new(listener, Interest::READ, Mode::Level), |_, listener, state: &mut State| {
            // The listener stays ready while more connections are queued.
            for _ in 0..ACCEPTS_MAX {
                let Ok((stream, _)) = listener.accept() else { break };
                if state.ipc().connections.len() >= CONNECTIONS_MAX {
                    tracing::debug!("ipc: refused a connection: {CONNECTIONS_MAX} are open");
                } else if let Err(err) = open(state, stream) {
                    tracing::warn!("ipc: {err}");
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    Ok(())
}

fn open<State: Host>(state: &mut State, stream: UnixStream) -> std::io::Result<()> {
    stream.set_nonblocking(true)?;
    let ipc = state.ipc();
    ipc.accepted += 1;
    let number = ipc.accepted;
    let phase = Phase::Reading(Vec::new());
    ipc.connections.insert(number, Connection { stream, phase, counted: false, source: None, deadline: None });
    let entered = watch(state, number, Interest::READ).and_then(|()| set_deadline(state, number));
    if entered.is_err() {
        close(state, number);
    }
    entered
}

/// Watches a connection for `interest`, instead of what it was watched for.
/// Without any interest that is only the other side hanging up.
fn watch<State: Host>(state: &mut State, number: u64, interest: Interest) -> std::io::Result<()> {
    let handle = state.event_loop();
    let Some(connection) = state.ipc().connections.get_mut(&number) else { return Ok(()) };
    if let Some(source) = connection.source.take() {
        handle.remove(source);
    }
    // A descriptor of its own: a source removed from its own callback is only
    // unregistered after that, by its descriptor.
    let stream = connection.stream.try_clone()?;
    let source = handle
        .insert_source(Generic::new(stream, interest, Mode::Level), move |_, _, state: &mut State| {
            if let Err(err) = ready(state, number) {
                tracing::warn!("ipc: {err}");
                close(state, number);
            }
            Ok(PostAction::Continue)
        })
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    connection.source = Some(source);
    Ok(())
}

/// Closes the connection unless its phase ends in time.
fn set_deadline<State: Host>(state: &mut State, number: u64) -> std::io::Result<()> {
    clear_deadline(state, number);
    let timer = Timer::from_duration(state.ipc().connect_wait);
    let deadline = state
        .event_loop()
        .insert_source(timer, move |_, _, state: &mut State| {
            tracing::debug!("ipc: closed a connection that took too long");
            close(state, number);
            TimeoutAction::Drop
        })
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    if let Some(connection) = state.ipc().connections.get_mut(&number) {
        connection.deadline = Some(deadline);
    }
    Ok(())
}

fn clear_deadline<State: Host>(state: &mut State, number: u64) {
    let deadline = state.ipc().connections.get_mut(&number).and_then(|connection| connection.deadline.take());
    if let Some(deadline) = deadline {
        state.event_loop().remove(deadline);
    }
}

fn close<State: Host>(state: &mut State, number: u64) {
    clear_deadline(state, number);
    let ipc = state.ipc();
    let Some(connection) = ipc.connections.remove(&number) else { return };
    let waiting = match connection.phase {
        Phase::Waiting(request) => ipc.by_request.remove(&request).map(|_| request),
        _ => None,
    };
    if let Some(source) = connection.source {
        state.event_loop().remove(source);
    }
    if let Some(request) = waiting {
        state.hung_up(request);
    }
}

/// Goes on with a connection whose stream is ready. The caller closes it
/// after an error.
fn ready<State: Host>(state: &mut State, number: u64) -> std::io::Result<()> {
    let Some(connection) = state.ipc().connections.get_mut(&number) else { return Ok(()) };
    match &mut connection.phase {
        Phase::Reading(input) => {
            let command = read_command(&connection.stream, input)?;
            match command {
                Input::Partial => Ok(()),
                Input::Nothing => {
                    close(state, number);
                    Ok(())
                }
                Input::TooLong => refuse(state, number),
                Input::Command(line) => serve(state, number, &line),
            }
        }
        // Watched without any interest: the sender hung up.
        Phase::Waiting(_) => {
            close(state, number);
            Ok(())
        }
        Phase::Writing { .. } => {
            if flush(connection)? {
                close(state, number);
            }
            Ok(())
        }
        Phase::Discarding => {
            // One piece at a time, so a client that keeps sending does not
            // hold up the rest of the loop.
            if receive(&connection.stream, &mut [0; 4096])? == Some(0) {
                close(state, number);
            }
            Ok(())
        }
    }
}

/// Reads what is there: `None` when nothing is yet, 0 at the end of the input.
fn receive(mut stream: &UnixStream, buffer: &mut [u8]) -> std::io::Result<Option<usize>> {
    loop {
        match stream.read(buffer) {
            Ok(count) => return Ok(Some(count)),
            Err(err) if err.kind() == ErrorKind::WouldBlock => return Ok(None),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

enum Input {
    /// More of the command is to come.
    Partial,
    /// The input ended without a command.
    Nothing,
    TooLong,
    Command(String),
}

/// Adds what the stream has ready to `input`, up to a whole command: a line,
/// or what came before the end of the input.
fn read_command(stream: &UnixStream, input: &mut Vec<u8>) -> std::io::Result<Input> {
    let mut buffer = [0; 4096];
    loop {
        // Allow a length-prefixed command the same payload limit as a plain
        // command so the trailing marker does not count against it.
        let marked = input.get(COMMAND_MAX - 1) == Some(&(COUNTED as u8));
        let max = COMMAND_MAX + usize::from(marked);
        if input.len() >= max {
            return Ok(Input::TooLong);
        }
        let room = (max - input.len()).min(buffer.len());
        let Some(count) = receive(stream, &mut buffer[..room])? else { return Ok(Input::Partial) };
        let newline = buffer[..count].iter().position(|byte| *byte == b'\n');
        input.extend_from_slice(&buffer[..newline.unwrap_or(count)]);
        if newline.is_some() || (count == 0 && !input.is_empty()) {
            let line = String::from_utf8(std::mem::take(input))
                .map_err(|err| std::io::Error::new(ErrorKind::InvalidData, err))?;
            return Ok(Input::Command(line));
        }
        if count == 0 {
            return Ok(Input::Nothing);
        }
    }
}

/// Runs a command and sends its reply, now or once there is one.
fn serve<State: Host>(state: &mut State, number: u64, line: &str) -> std::io::Result<()> {
    let ipc = state.ipc();
    ipc.deferred = None;
    if let Some(connection) = ipc.connections.get_mut(&number) {
        connection.counted = line.ends_with(COUNTED);
    }
    state.ipc().serving = true;
    let reply = state.run(line.trim());
    state.ipc().serving = false;
    let Some((request, limit)) = state.ipc().deferred.take() else {
        return send(state, number, reply_text(reply));
    };
    clear_deadline(state, number);
    let ipc = state.ipc();
    let Some(connection) = ipc.connections.get_mut(&number) else { return Ok(()) };
    connection.phase = Phase::Waiting(request);
    ipc.by_request.insert(request, number);
    let Some((wait, late)) = limit else {
        // Nothing was sent before, so the stream has room for this.
        (&connection.stream).write_all(reply_text(reply).as_bytes())?;
        return watch(state, number, Interest::EMPTY);
    };
    watch(state, number, Interest::EMPTY)?;
    state
        .event_loop()
        .insert_source(Timer::from_duration(wait), move |_, _, state: &mut State| {
            answer_later(state, request, Err(late.into()));
            state.gave_up(request);
            TimeoutAction::Drop
        })
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    Ok(())
}

fn answer_later<State: Host>(state: &mut State, request: u64, reply: Result<String, String>) {
    let Some(number) = state.ipc().by_request.remove(&request) else { return };
    if let Err(err) = send(state, number, reply_text(reply)) {
        tracing::warn!("ipc: {err}");
        close(state, number);
    }
}

/// Sends the reply and closes the connection: at once when the stream takes
/// all of it, else as the client reads.
fn send<State: Host>(state: &mut State, number: u64, reply: String) -> std::io::Result<()> {
    let Some(connection) = state.ipc().connections.get_mut(&number) else { return Ok(()) };
    let output = if connection.counted { format!("{COUNTED}{}\n{reply}", reply.len()) } else { reply };
    connection.phase = Phase::Writing { output: output.into_bytes(), written: 0 };
    if flush(connection)? {
        close(state, number);
        return Ok(());
    }
    watch(state, number, Interest::WRITE)?;
    set_deadline(state, number)
}

/// Writes what the stream takes of the reply; whether that was the last of it.
fn flush(connection: &mut Connection) -> std::io::Result<bool> {
    let Phase::Writing { output, written } = &mut connection.phase else { return Ok(true) };
    while *written < output.len() {
        match (&connection.stream).write(&output[*written..]) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(count) => *written += count,
            Err(err) if err.kind() == ErrorKind::WouldBlock => return Ok(false),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

/// Answers a command that is too long, without running any of it: cut off,
/// it could be another valid command.
fn refuse<State: Host>(state: &mut State, number: u64) -> std::io::Result<()> {
    let Some(connection) = state.ipc().connections.get_mut(&number) else { return Ok(()) };
    // Nothing was sent before, so the stream has room for this.
    (&connection.stream).write_all(reply_text(Err("command too long".into())).as_bytes())?;
    connection.stream.shutdown(Shutdown::Write)?;
    connection.phase = Phase::Discarding;
    set_deadline(state, number)
}

/// A readable dump of the tree, the framed node and focus, for scripts and tests.
pub fn describe(state: &Tileception) -> String {
    let world = &state.world;
    let tree = world.tree();
    let mut out = format!(
        "framed {} overview {} focus {}\n",
        world.framed().0,
        world.in_overview(),
        world.focus().map(|window| window.0.to_string()).unwrap_or("none".into())
    );
    out.push_str(&format!(
        "locked {} display-asleep {} selected {:?}\n",
        state.is_locked(),
        state.idle.off,
        state.selection.windows.iter().map(|window_id| window_id.0).collect::<Vec<_>>()
    ));
    out.push_str(&format!("minimized {:?}\n", world.minimized().map(|window_id| window_id.0).collect::<Vec<_>>()));
    if let Some(output) = &state.output {
        out.push_str(&format!("output {} pointer {:.1},{:.1}\n", output.name(), state.pointer.x, state.pointer.y));
    }
    if let Some(duck) = state.duck_shown_rect() {
        out.push_str(&format!("duck @ {:.0},{:.0} {:.0}x{:.0}\n", duck.x, duck.y, duck.w, duck.h));
    }
    fn walk(state: &Tileception, world: &World, node_id: NodeId, depth: usize, out: &mut String) {
        let tree = world.tree();
        let pad = "  ".repeat(depth);
        let rect = world
            .node_rect(node_id, world.target_view())
            .map(|bounds| format!(" @ {:.0},{:.0} {:.0}x{:.0}", bounds.x, bounds.y, bounds.w, bounds.h))
            .unwrap_or_else(|| " hidden".into());
        let line = match tree.node(node_id) {
            Node::Split { axis, weights, .. } => format!("split {} {:?} {:.2?}", node_id.0, axis, weights),
            Node::Tile { views, selected } => {
                let titles: Vec<String> = views
                    .iter()
                    .map(|window_id| {
                        let app = state
                            .windows
                            .get(window_id)
                            .map(crate::state::app_id)
                            .or_else(|| state.handoff.windows.remote_app(*window_id))
                            .unwrap_or_default();
                        let pin = if world.is_pinned(*window_id) { " pinned" } else { "" };
                        format!("{}:{}{pin}", window_id.0, app)
                    })
                    .collect();
                format!("tile {} [{}] selected {}", node_id.0, titles.join(", "), selected)
            }
            Node::Desktop { floats, shown } => {
                let float_ids: Vec<String> = floats.iter().map(|window| window.0.to_string()).collect();
                format!("desktop {} shown {} floats [{}]", node_id.0, shown, float_ids.join(", "))
            }
        };
        out.push_str(&format!("{pad}{line}{rect}\n"));
        for child in tree.children(node_id) {
            walk(state, world, *child, depth + 1, out);
        }
    }
    let area_name = |index: usize| {
        let output = state.output.clone()?;
        Some(state.area_name(&crate::outputs::AreaId { output, index }))
    };
    let areas = state.area_worlds();
    if areas.len() > 1 {
        // A split screen: the area in use first, as above, then the others.
        out.push_str(&format!(
            "area {} active {}\n",
            area_name(state.area_index()).unwrap_or_default(),
            state.is_active_output()
        ));
    }
    walk(state, world, tree.root(), 0, &mut out);
    for (index, other) in areas.into_iter().filter(|(index, _)| *index != state.area_index()) {
        out.push_str(&format!(
            "area {} framed {} overview {} focus {}\n",
            area_name(index).unwrap_or_default(),
            other.framed().0,
            other.in_overview(),
            other.focus().map(|window| window.0.to_string()).unwrap_or("none".into())
        ));
        out.push_str(&format!("minimized {:?}\n", other.minimized().map(|window_id| window_id.0).collect::<Vec<_>>()));
        walk(state, other, other.tree().root(), 0, &mut out);
    }
    out
}

fn only_socket() -> std::io::Result<PathBuf> {
    let dir = socket_path("x").parent().map(PathBuf::from).unwrap_or_default();
    match &sockets_in(&dir)?[..] {
        [one] => Ok(one.clone()),
        [] => Err(std::io::Error::other("no running Tileception instance found")),
        _ => Err(std::io::Error::other("multiple Tileception instances are running; set TILECEPTION_SOCKET")),
    }
}

/// The command sockets of the Tileceptions running from `dir`. A command
/// socket is named after its Wayland display, which lies beside it; anything
/// else called `tileception-*.sock`, such as the session's link to the SSH
/// agent, is not an instance.
fn sockets_in(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    Ok(std::fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.strip_prefix("tileception-")
                .and_then(|name| name.strip_suffix(".sock"))
                .is_some_and(|display| !display.is_empty() && dir.join(display).exists())
        })
        .collect())
}

/// `tileception msg ...`: sends a command to the running compositor.
pub fn client(args: &[String]) -> std::io::Result<()> {
    if let Some(error) = unsendable(args) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
    let reply = request(args)?;
    print!("{reply}");
    if reply.starts_with("error") {
        std::process::exit(1);
    }
    Ok(())
}

/// Commands go to the compositor as one line split at spaces, so an
/// argument that is empty or holds whitespace would arrive changed. For
/// `plugin add`, which writes the arguments to config.toml, that would
/// set up a different command than the one typed: refuse it here, where
/// the arguments are still whole.
fn unsendable(args: &[String]) -> Option<String> {
    let noun = args.first().filter(|noun| matches!(noun.as_str(), "plugin" | "plugins"))?;
    let word = args.get(1)?;
    if crate::plugins::Verb::parse(word) != Some(crate::plugins::Verb::Add) {
        return None;
    }
    let argument = args[2..].iter().find(|argument| argument.is_empty() || argument.contains(char::is_whitespace))?;
    Some(format!(
        "{noun} {word} cannot pass the argument {argument:?}: an argument that is empty or contains spaces \
         would be split; edit config.toml instead"
    ))
}

/// Sends one command to the running compositor and returns its reply.
pub fn request(args: &[String]) -> std::io::Result<String> {
    exchange(connect()?, &args.join(" "))
}

/// A connection the compositor keeps open until either side closes it.
pub struct Kept(BufReader<UnixStream>);

impl Kept {
    /// Whether the compositor still has the connection open.
    pub fn is_open(&self) -> bool {
        !hung_up(self.0.get_ref())
    }
}

/// Sends a command whose connection the compositor keeps open, and returns
/// that connection with the line it was answered with.
pub fn request_kept(args: &[String]) -> std::io::Result<(Kept, String)> {
    keep(connect()?, &args.join(" "))
}

fn keep(mut stream: UnixStream, command: &str) -> std::io::Result<(Kept, String)> {
    stream.set_read_timeout(Some(CONNECT_WAIT))?;
    stream.write_all(format!("{command}\n").as_bytes())?;
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    reader.read_line(&mut reply)?;
    Ok((Kept(reader), reply))
}

fn connect() -> std::io::Result<UnixStream> {
    let path = match std::env::var_os("TILECEPTION_SOCKET") {
        Some(socket) => PathBuf::from(socket),
        None => match std::env::var("WAYLAND_DISPLAY") {
            Ok(display) => socket_path(&display),
            // From a console there is no Wayland session in the environment:
            // use the running Tileception's socket if there is exactly one.
            Err(_) => only_socket()?,
        },
    };
    UnixStream::connect(&path)
}

/// Sends `command` and reads the whole reply; an error when the connection
/// closed before the end of it.
///
/// Only the first line is a command: the compositor ignores what follows, so
/// that is not sent, and the marker goes where the compositor looks for it.
fn exchange(mut stream: UnixStream, command: &str) -> std::io::Result<String> {
    let line = command.split('\n').next().unwrap_or_default();
    stream.write_all(format!("{line}{COUNTED}\n").as_bytes())?;
    let mut received = Vec::new();
    stream.read_to_end(&mut received)?;
    whole_reply(received)
}

/// The reply in what was `received`, without the line with its length.
fn whole_reply(mut received: Vec<u8>) -> std::io::Result<String> {
    // Sent without a length by an older compositor, or to refuse a command
    // before its end was read.
    if received.first() == Some(&(COUNTED as u8)) {
        let cut_off = || std::io::Error::new(ErrorKind::UnexpectedEof, "the reply was cut off");
        let end = received.iter().position(|byte| *byte == b'\n').ok_or_else(cut_off)?;
        let length = std::str::from_utf8(&received[1..end]).ok().and_then(|length| length.parse::<usize>().ok());
        received.drain(..=end);
        if length != Some(received.len()) {
            return Err(cut_off());
        }
    }
    String::from_utf8(received).map_err(|err| std::io::Error::new(ErrorKind::InvalidData, err))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn plugin_add_refuses_arguments_that_would_be_split() {
        let words = |words: &[&str]| words.iter().map(ToString::to_string).collect::<Vec<_>>();
        let error = unsendable(&words(&["plugin", "add", "python3", "/tmp/My Plugins/weather.py"])).unwrap();
        assert!(error.contains("\"/tmp/My Plugins/weather.py\""), "{error}");
        assert!(unsendable(&words(&["plugin", "add", "--id", "", "/bin/true"])).is_some());
        assert!(unsendable(&words(&["plugin", "add", "tool", "a\tb"])).is_some());
        assert_eq!(unsendable(&words(&["plugin", "add", "python3", "/tmp/weather.py"])), None);
        // Works for every `add` alias under both `plugin` and `plugins`.
        let error = unsendable(&words(&["plugins", "install", "tool", "a b"])).unwrap();
        assert!(error.starts_with("plugins install cannot pass"), "{error}");
        assert_eq!(unsendable(&words(&["plugin", "list", "a b"])), None);
        // Other commands join their words on purpose: `msg type "two words"`.
        assert_eq!(unsendable(&words(&["type", "two words"])), None);
    }

    #[test]
    fn only_command_sockets_count_as_instances() {
        let dir = std::env::temp_dir().join(format!("tileception-ipc-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let touch = |name: &str| std::fs::write(dir.join(name), "").unwrap();
        touch("wayland-1");
        touch("tileception-wayland-1.sock");
        // The session's stable link to the SSH agent, and a display that is gone.
        touch("tileception-ssh-agent.sock");
        touch("tileception-wayland-7.sock");
        touch("tileception-.sock");
        let found = sockets_in(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(found, vec![dir.join("tileception-wayland-1.sock")]);
    }

    /// Stands in for the compositor: `echo` answers, `later` is answered when
    /// the test does, and `big` has a reply no socket buffer holds.
    struct Fake {
        ipc: Waiting,
        handle: LoopHandle<'static, Fake>,
        ran: Vec<String>,
        gave_up: Vec<u64>,
        hung_up: Vec<u64>,
    }

    const BIG: usize = 8 * 1024 * 1024;
    const LATER: u64 = 7;

    impl Host for Fake {
        fn ipc(&mut self) -> &mut Waiting {
            &mut self.ipc
        }

        fn event_loop(&self) -> LoopHandle<'static, Self> {
            self.handle.clone()
        }

        fn run(&mut self, line: &str) -> Result<String, String> {
            self.ran.push(line.chars().take(40).collect());
            match line {
                "later" => self.ipc.deferred = Some((LATER, Some((Duration::from_secs(60), "too late")))),
                "soon" => self.ipc.deferred = Some((LATER, Some((Duration::from_millis(50), "too late")))),
                "stay" => self.ipc.deferred = Some((LATER, None)),
                "big" => return Ok("x".repeat(BIG)),
                "nothing" => return Ok(String::new()),
                "bad" => return Err("no such command".into()),
                _ => {}
            }
            Ok(format!("ran {line}\n"))
        }

        fn gave_up(&mut self, request: u64) {
            self.gave_up.push(request);
        }

        fn hung_up(&mut self, request: u64) {
            self.hung_up.push(request);
        }
    }

    struct Server {
        event_loop: EventLoop<'static, Fake>,
        fake: Fake,
        path: PathBuf,
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    impl Server {
        fn start(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("tileception-ipc-{name}-{}.sock", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let event_loop = EventLoop::try_new().unwrap();
            let handle = event_loop.handle();
            accept_from(&handle, UnixListener::bind(&path).unwrap()).unwrap();
            let fake = Fake { ipc: Waiting::default(), handle, ran: vec![], gave_up: vec![], hung_up: vec![] };
            Self { event_loop, fake, path }
        }

        fn connect(&self) -> UnixStream {
            let stream = UnixStream::connect(&self.path).unwrap();
            // A test that goes wrong fails instead of hanging.
            stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            stream
        }

        /// Handles everything that is ready now.
        fn settle(&mut self) {
            for _ in 0..10 {
                self.event_loop.dispatch(Duration::ZERO, &mut self.fake).unwrap();
            }
        }

        /// Runs the loop until `done`.
        fn run_until(&mut self, done: impl Fn(&Fake) -> bool) {
            let started = Instant::now();
            while !done(&self.fake) {
                assert!(started.elapsed() < Duration::from_secs(10), "took too long");
                self.event_loop.dispatch(Duration::from_millis(10), &mut self.fake).unwrap();
            }
        }

        fn ask(&mut self, command: &str) -> String {
            let mut client = self.connect();
            client.write_all(format!("{command}\n").as_bytes()).unwrap();
            self.settle();
            read_all(&mut client)
        }
    }

    /// Waits for a closed connection to be seen as closed. Another test that
    /// starts a program at that moment holds a copy of it until the program runs.
    fn wait_for(done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(1), "took too long");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn read_all(client: &mut UnixStream) -> String {
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        reply
    }

    #[test]
    fn a_command_may_arrive_in_pieces() {
        let mut server = Server::start("pieces");
        let mut client = server.connect();
        for piece in ["ec", "ho o", "ne"] {
            client.write_all(piece.as_bytes()).unwrap();
            server.settle();
            assert!(server.fake.ran.is_empty());
        }
        client.write_all(b"\nignored").unwrap();
        server.settle();
        assert_eq!(server.fake.ran, ["echo one"]);
        assert!(server.fake.ipc.connections.is_empty());
        assert_eq!(server.ask("bad"), "error: no such command\n");
    }

    #[test]
    fn a_command_may_end_with_the_input() {
        let mut server = Server::start("end");
        let mut client = server.connect();
        client.write_all(b"echo end").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        server.settle();
        assert_eq!(read_all(&mut client), "ran echo end\n");
        // Nothing at all is not a command.
        drop(server.connect());
        server.settle();
        server.run_until(|fake| fake.ipc.connections.is_empty());
        assert_eq!(server.fake.ran, ["echo end"]);
        assert!(server.fake.ipc.connections.is_empty());
    }

    #[test]
    fn a_silent_client_holds_up_no_one_and_is_dropped() {
        let mut server = Server::start("silent");
        server.fake.ipc.connect_wait = Duration::from_millis(300);
        let mut silent = server.connect();
        server.settle();
        server.fake.ipc.connect_wait = CONNECT_WAIT;
        assert_eq!(server.ask("echo other"), "ran echo other\n");
        assert_eq!(server.fake.ipc.connections.len(), 1);
        server.run_until(|fake| fake.ipc.connections.is_empty());
        assert_eq!(read_all(&mut silent), "");
        assert_eq!(server.fake.ran, ["echo other"]);
    }

    #[test]
    fn a_client_that_never_reads_is_dropped() {
        let mut server = Server::start("unread");
        server.fake.ipc.connect_wait = Duration::from_millis(300);
        let mut client = server.connect();
        client.write_all(b"big\n").unwrap();
        server.run_until(|fake| !fake.ran.is_empty());
        assert_eq!(server.fake.ipc.connections.len(), 1);
        assert_eq!(server.ask("echo other"), "ran echo other\n");
        server.run_until(|fake| fake.ipc.connections.is_empty());
        assert!(read_all(&mut client).len() < BIG);
    }

    /// The client's side in a thread, for the test to run the loop meanwhile.
    fn exchange_in_thread(
        server: &Server,
        command: impl Into<String>,
    ) -> std::thread::JoinHandle<std::io::Result<String>> {
        let (stream, command) = (server.connect(), command.into());
        std::thread::spawn(move || exchange(stream, &command))
    }

    #[test]
    fn the_client_gets_the_reply_without_its_length() {
        let mut server = Server::start("counted");
        for (command, reply) in [("echo one", "ran echo one\n"), ("bad", "error: no such command\n"), ("nothing", "")] {
            let client = exchange_in_thread(&server, command);
            server.run_until(|_| client.is_finished());
            assert_eq!(client.join().unwrap().unwrap(), reply);
        }
        let client = exchange_in_thread(&server, "big");
        server.run_until(|_| client.is_finished());
        assert_eq!(client.join().unwrap().unwrap().len(), BIG);
        let client = exchange_in_thread(&server, "later");
        server.run_until(|fake| fake.ipc.awaited(LATER));
        answer_later(&mut server.fake, LATER, Ok("done\n".into()));
        assert_eq!(client.join().unwrap().unwrap(), "done\n");
        assert_eq!(server.fake.ran, ["echo one", "bad", "nothing", "big", "later"]);
    }

    #[test]
    fn the_client_asks_for_the_length_on_the_first_line() {
        for command in ["echo one", "echo one\n", "echo one\necho two", "echo one\n\n"] {
            let (client, mut compositor) = UnixStream::pair().unwrap();
            compositor.write_all(format!("{COUNTED}9\ncut").as_bytes()).unwrap();
            compositor.shutdown(Shutdown::Write).unwrap();
            assert_eq!(exchange(client, command).unwrap_err().kind(), ErrorKind::UnexpectedEof);
            assert_eq!(read_all(&mut compositor), format!("echo one{COUNTED}\n"));
        }
        // The compositor counts the reply to such a command.
        let mut server = Server::start("lines");
        let client = exchange_in_thread(&server, "echo one\necho two\n");
        server.run_until(|_| client.is_finished());
        assert_eq!(client.join().unwrap().unwrap(), "ran echo one\n");
        assert_eq!(server.fake.ran, ["echo one"]);
    }

    #[test]
    fn the_client_may_send_the_longest_command() {
        let mut server = Server::start("longest");
        let longest = "a".repeat(COMMAND_MAX - 1);
        let client = exchange_in_thread(&server, longest.clone());
        server.run_until(|_| client.is_finished());
        assert_eq!(client.join().unwrap().unwrap(), format!("ran {longest}\n"));
        assert_eq!(server.fake.ran.len(), 1);
        // One more is as much too long as without the marker.
        let client = exchange_in_thread(&server, format!("{longest}a"));
        server.run_until(|_| client.is_finished());
        assert_eq!(client.join().unwrap().unwrap(), "error: command too long\n");
        // The marker makes room for the newline only.
        let mut client = server.connect();
        client.write_all(format!("{longest}{COUNTED}a\n").as_bytes()).unwrap();
        server.settle();
        assert_eq!(read_all(&mut client), "error: command too long\n");
        assert_eq!(server.fake.ran.len(), 1);
    }

    #[test]
    fn the_client_reports_a_reply_that_was_cut_off() {
        let mut server = Server::start("cut");
        server.fake.ipc.connect_wait = Duration::from_millis(300);
        let mut stream = server.connect();
        stream.write_all(format!("big{COUNTED}\n").as_bytes()).unwrap();
        // Reads nothing until the deadline closed the connection mid-reply.
        server.run_until(|fake| !fake.ran.is_empty() && fake.ipc.connections.is_empty());
        let mut received = Vec::new();
        stream.read_to_end(&mut received).unwrap();
        assert!(received.len() > 1000 && received.len() < BIG);
        assert_eq!(whole_reply(received).unwrap_err().kind(), ErrorKind::UnexpectedEof);
        // Even within the length.
        assert_eq!(whole_reply(b"\x0c12".to_vec()).unwrap_err().kind(), ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_reply_without_a_length_is_taken_as_it_is() {
        // What a compositor from before COUNTED makes of the command.
        assert_eq!(format!("tree{COUNTED}\n").trim(), "tree");
        for reply in ["framed 0\n", "error: command too long\n", ""] {
            assert_eq!(whole_reply(reply.into()).unwrap(), reply);
        }
    }

    #[test]
    fn many_connections_at_once_take_turns_with_the_loop() {
        let mut server = Server::start("turns");
        let clients: Vec<UnixStream> = (0..CONNECTIONS_MAX + 2 * ACCEPTS_MAX).map(|_| server.connect()).collect();
        server.event_loop.dispatch(Duration::ZERO, &mut server.fake).unwrap();
        assert_eq!(server.fake.ipc.accepted as usize, ACCEPTS_MAX);
        // The listener wakes the loop again for the rest.
        server.run_until(|fake| fake.ipc.connections.len() == CONNECTIONS_MAX);
        server.settle();
        for mut refused in clients.into_iter().skip(CONNECTIONS_MAX) {
            assert_eq!(read_all(&mut refused), "");
        }
    }

    #[test]
    fn a_large_reply_arrives_whole() {
        let mut server = Server::start("large");
        let mut client = server.connect();
        client.write_all(b"big\n").unwrap();
        let reader = std::thread::spawn(move || read_all(&mut client).len());
        server.run_until(|fake| !fake.ran.is_empty() && fake.ipc.connections.is_empty());
        assert_eq!(reader.join().unwrap(), BIG);
    }

    #[test]
    fn a_command_that_is_too_long_is_refused_and_not_run() {
        let mut server = Server::start("long");
        // Longer than is read before the refusal, which must still arrive.
        for length in [COMMAND_MAX, COMMAND_MAX + 50_000] {
            let mut client = server.connect();
            client.write_all(&vec![b'a'; length]).unwrap();
            client.write_all(b"\n").unwrap();
            server.run_until(|fake| fake.ipc.connections.values().any(|open| matches!(open.phase, Phase::Discarding)));
            assert_eq!(read_all(&mut client), "error: command too long\n");
            drop(client);
            server.run_until(|fake| fake.ipc.connections.is_empty());
        }
        assert!(server.fake.ran.is_empty());
        // The longest that fits, with its newline.
        let longest = "a".repeat(COMMAND_MAX - 1);
        assert_eq!(server.ask(&longest), format!("ran {longest}\n"));
    }

    #[test]
    fn a_deferred_reply_outlasts_the_deadline() {
        let mut server = Server::start("deferred");
        server.fake.ipc.connect_wait = Duration::from_millis(50);
        let mut client = server.connect();
        client.write_all(b"later\n").unwrap();
        // It can still read after ending its own side.
        client.shutdown(Shutdown::Write).unwrap();
        server.run_until(|fake| !fake.ran.is_empty());
        std::thread::sleep(Duration::from_millis(100));
        server.settle();
        assert!(server.fake.ipc.awaited(LATER));
        answer_later(&mut server.fake, LATER, Ok("done\n".into()));
        assert!(!server.fake.ipc.awaited(LATER));
        assert_eq!(read_all(&mut client), "done\n");
        assert!(server.fake.ipc.connections.is_empty());
    }

    #[test]
    fn a_deferred_command_is_told_when_it_took_too_long() {
        let mut server = Server::start("late");
        let mut client = server.connect();
        client.write_all(b"soon\n").unwrap();
        server.run_until(|fake| !fake.gave_up.is_empty());
        assert_eq!(server.fake.gave_up, [LATER]);
        assert!(server.fake.hung_up.is_empty());
        assert_eq!(read_all(&mut client), "error: too late\n");
    }

    #[test]
    fn a_deferred_reply_after_the_client_hung_up_goes_nowhere() {
        let mut server = Server::start("gone");
        let mut client = server.connect();
        client.write_all(b"later\n").unwrap();
        server.run_until(|fake| fake.ipc.awaited(LATER));
        drop(client);
        // Known without the loop, which cleans up after it.
        wait_for(|| !server.fake.ipc.awaited(LATER));
        server.settle();
        assert!(server.fake.ipc.connections.is_empty());
        assert!(server.fake.ipc.by_request.is_empty());
        assert_eq!(server.fake.hung_up, [LATER]);
        answer_later(&mut server.fake, LATER, Ok("done\n".into()));
        assert_eq!(server.ask("echo on"), "ran echo on\n");
    }

    #[test]
    fn a_kept_connection_is_answered_at_once_and_stays_until_it_hangs_up() {
        let mut server = Server::start("kept");
        server.fake.ipc.connect_wait = Duration::from_millis(50);
        let stream = server.connect();
        let client = std::thread::spawn(move || keep(stream, "stay"));
        server.run_until(|_| client.is_finished());
        let (kept, reply) = client.join().unwrap().unwrap();
        assert_eq!(reply, "ran stay\n");
        // No deadline applies to it.
        std::thread::sleep(Duration::from_millis(100));
        server.settle();
        assert!(server.fake.ipc.awaited(LATER) && kept.is_open());
        assert!(server.fake.hung_up.is_empty() && server.fake.gave_up.is_empty());
        drop(kept);
        server.run_until(|fake| !fake.hung_up.is_empty());
        assert_eq!(server.fake.hung_up, [LATER]);
        assert!(server.fake.ipc.connections.is_empty());
        // A command that is not kept is answered and closed, as before.
        let stream = server.connect();
        let client = std::thread::spawn(move || keep(stream, "bad"));
        server.run_until(|_| client.is_finished());
        let (kept, reply) = client.join().unwrap().unwrap();
        assert_eq!(reply, "error: no such command\n");
        wait_for(|| !kept.is_open());
    }

    #[test]
    fn connections_are_limited() {
        let mut server = Server::start("limit");
        let mut deferred = server.connect();
        deferred.write_all(b"later\n").unwrap();
        server.run_until(|fake| fake.ipc.awaited(LATER));
        let mut open: Vec<UnixStream> = (1..CONNECTIONS_MAX)
            .map(|_| {
                let client = server.connect();
                server.settle();
                client
            })
            .collect();
        assert_eq!(server.fake.ipc.connections.len(), CONNECTIONS_MAX);
        let mut refused = server.connect();
        server.settle();
        assert_eq!(read_all(&mut refused), "");
        assert_eq!(server.fake.ipc.connections.len(), CONNECTIONS_MAX);
        // One that leaves makes room.
        open.pop();
        server.run_until(|fake| fake.ipc.connections.len() < CONNECTIONS_MAX);
        assert_eq!(server.ask("echo room"), "ran echo room\n");
    }
}
