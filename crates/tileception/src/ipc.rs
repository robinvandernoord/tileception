//! A line-based command socket, the counterpart of TrellisWM's `trelliswm://`
//! links. `tileception msg <command>` sends one command and prints the reply.

use std::{
    cell::RefCell,
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use smithay::reexports::calloop::{
    EventLoop, Interest, Mode, PostAction, RegistrationToken,
    generic::Generic,
    timer::{TimeoutAction, Timer},
};
use tileception_core::{Node, NodeId, World};

use crate::Tileception;

pub fn socket_path(wayland_display: &str) -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join(format!("tileception-{wayland_display}.sock"))
}

pub fn listen(event_loop: &mut EventLoop<'static, Tileception>, path: &PathBuf) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path)?;
    listener.set_nonblocking(true)?;
    event_loop
        .handle()
        .insert_source(Generic::new(listener, Interest::READ, Mode::Level), |_, listener, state| {
            while let Ok((stream, _)) = listener.accept() {
                if let Err(err) = accept(state, stream) {
                    tracing::warn!("ipc: {err}");
                }
            }
            Ok(PostAction::Continue)
        })
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    Ok(())
}

/// Commands a plugin answers later.
#[derive(Default)]
pub struct Waiting {
    /// Set while handling a command that will be answered later: its
    /// number, how long it may wait and what it is told after that.
    deferred: Option<(u64, Duration, &'static str)>,
    /// Connections waiting, by request number.
    streams: HashMap<u64, UnixStream>,
    /// The last number given by [`Waiting::next_request`].
    requests: u64,
}

impl Waiting {
    /// A number for a command the compositor answers itself later, apart
    /// from the numbers plugins use.
    pub(crate) fn next_request(&mut self) -> u64 {
        self.requests += 1;
        (1 << 62) | self.requests
    }
}

/// How long a command waits for a plugin, beyond the plugin's own deadline.
const PLUGIN_WAIT: Duration = Duration::from_secs(5);

impl Tileception {
    /// The command being handled is answered by [`Tileception::reply_later`]
    /// with this number.
    pub(crate) fn defer_reply(&mut self, request: u64) {
        self.defer_reply_for(request, PLUGIN_WAIT, "plugin did not respond");
    }

    /// Like [`Tileception::defer_reply`], waiting up to `wait` and then
    /// answering `late`.
    pub(crate) fn defer_reply_for(&mut self, request: u64, wait: Duration, late: &'static str) {
        self.ipc.deferred = Some((request, wait, late));
    }

    /// Whether a deferred command is still waiting for its answer: not
    /// answered, timed out or given up by its sender.
    pub(crate) fn reply_awaited(&self, request: u64) -> bool {
        let Some(stream) = self.ipc.streams.get(&request) else { return false };
        // The sender only reads now: end of file means it hung up.
        if stream.set_nonblocking(true).is_err() {
            return false;
        }
        let waiting =
            matches!((&*stream).read(&mut [0u8]), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock);
        let _ = stream.set_nonblocking(false);
        waiting
    }

    /// Answers a deferred command; nothing when it already timed out.
    pub(crate) fn reply_later(&mut self, request: u64, reply: Result<String, String>) {
        let Some(stream) = self.ipc.streams.remove(&request) else { return };
        let text = match reply {
            Ok(text) => text,
            Err(err) => format!("error: {err}\n"),
        };
        if let Err(err) = (&stream).write_all(text.as_bytes()) {
            tracing::warn!("ipc: {err}");
        }
    }
}

/// How long a client may take to send its command.
const REQUEST_WAIT: Duration = Duration::from_millis(500);
/// Long enough for the screens and windows `pick-source` lists.
const REQUEST_LIMIT: usize = 64 * 1024;

/// A connection whose command has not fully arrived.
struct Incoming {
    stream: UnixStream,
    bytes: Vec<u8>,
    /// The source that reads it, removed when [`REQUEST_WAIT`] is over.
    source: Option<RegistrationToken>,
    /// The timer for [`REQUEST_WAIT`], removed once the command is read.
    timer: Option<RegistrationToken>,
}

/// Reads a new connection's command as it arrives, without waiting for it:
/// a client that connects and is then slow to write (a busy computer
/// scheduling it late) must not hold up the compositor.
fn accept(state: &mut Tileception, stream: UnixStream) -> std::io::Result<()> {
    stream.set_nonblocking(true)?;
    let watched = stream.try_clone()?;
    let incoming = Rc::new(RefCell::new(Some(Incoming { stream, bytes: Vec::new(), source: None, timer: None })));
    let reading = Rc::clone(&incoming);
    let source = state
        .loop_handle
        .insert_source(Generic::new(watched, Interest::READ, Mode::Level), move |_, _, state| {
            let mut slot = reading.borrow_mut();
            let Some(pending) = slot.as_mut() else { return Ok(PostAction::Remove) };
            match read_request(&pending.stream, &mut pending.bytes) {
                Ok(false) => return Ok(PostAction::Continue),
                Ok(true) => {}
                Err(err) => tracing::warn!("ipc: {err}"),
            }
            let Some(Incoming { stream, bytes, timer, .. }) = slot.take() else { return Ok(PostAction::Remove) };
            drop(slot);
            if let Some(timer) = timer {
                state.loop_handle.remove(timer);
            }
            if let Err(err) = request_line(&bytes).and_then(|line| serve(state, stream, &line)) {
                tracing::warn!("ipc: {err}");
            }
            Ok(PostAction::Remove)
        })
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    let expiring = Rc::clone(&incoming);
    let timer = state.loop_handle.insert_source(Timer::from_duration(REQUEST_WAIT), move |_, _, state| {
        if let Some(Incoming { source: Some(source), .. }) = expiring.borrow_mut().take() {
            state.loop_handle.remove(source);
            tracing::warn!("ipc: no whole command within {} ms", REQUEST_WAIT.as_millis());
        }
        TimeoutAction::Drop
    });
    if let Some(pending) = incoming.borrow_mut().as_mut() {
        pending.source = Some(source);
        pending.timer = timer.ok();
    }
    Ok(())
}

/// Reads what has arrived of a command; `true` once it is whole: a line,
/// [`REQUEST_LIMIT`] bytes, or everything up to the end of the stream.
fn read_request(mut stream: &UnixStream, bytes: &mut Vec<u8>) -> std::io::Result<bool> {
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(true),
            Ok(read) => {
                bytes.extend_from_slice(&chunk[..read]);
                if chunk[..read].contains(&b'\n') || bytes.len() >= REQUEST_LIMIT {
                    return Ok(true);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// The command in what a client sent: its first line, at most
/// [`REQUEST_LIMIT`] bytes.
fn request_line(bytes: &[u8]) -> std::io::Result<String> {
    let mut line = String::new();
    BufReader::new(bytes).take(REQUEST_LIMIT as u64).read_line(&mut line)?;
    Ok(line)
}

fn serve(state: &mut Tileception, stream: UnixStream, line: &str) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    state.ipc.deferred = None;
    let reply = match handle(state, line.trim()) {
        Ok(text) => text,
        Err(err) => format!("error: {err}\n"),
    };
    if let Some((request, wait, late)) = state.ipc.deferred.take() {
        stream.set_write_timeout(Some(Duration::from_secs(1)))?;
        state.ipc.streams.insert(request, stream);
        let timer = Timer::from_duration(wait);
        let _ = state.loop_handle.insert_source(timer, move |_, _, state| {
            state.reply_later(request, Err(late.into()));
            state.drop_screenshot(request);
            TimeoutAction::Drop
        });
        return Ok(());
    }
    (&stream).write_all(reply.as_bytes())
}

fn handle(state: &mut Tileception, line: &str) -> Result<String, String> {
    let command = crate::commands::parse(line)?;
    state.execute(command)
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
    let path = match std::env::var_os("TILECEPTION_SOCKET") {
        Some(socket) => PathBuf::from(socket),
        None => match std::env::var("WAYLAND_DISPLAY") {
            Ok(display) => socket_path(&display),
            // From a console there is no Wayland session in the environment:
            // use the running Tileception's socket if there is exactly one.
            Err(_) => only_socket()?,
        },
    };
    let mut stream = UnixStream::connect(&path)?;
    stream.write_all(format!("{}\n", args.join(" ")).as_bytes())?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_read_as_it_arrives() {
        let (mut client, server) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        let mut bytes = Vec::new();
        // Nothing sent yet: not whole, and reading does not wait.
        assert!(!read_request(&server, &mut bytes).unwrap());
        client.write_all(b"focus ").unwrap();
        assert!(!read_request(&server, &mut bytes).unwrap());
        client.write_all(b"left\nignored").unwrap();
        assert!(read_request(&server, &mut bytes).unwrap());
        assert_eq!(request_line(&bytes).unwrap(), "focus left\n");
    }

    #[test]
    fn a_command_ends_with_the_stream_or_the_limit() {
        let (mut client, server) = UnixStream::pair().unwrap();
        server.set_nonblocking(true).unwrap();
        client.write_all(b"tree").unwrap();
        drop(client);
        let mut bytes = Vec::new();
        assert!(read_request(&server, &mut bytes).unwrap());
        assert_eq!(request_line(&bytes).unwrap(), "tree");
        let long = vec![b'x'; REQUEST_LIMIT + 10];
        assert_eq!(request_line(&long).unwrap().len(), REQUEST_LIMIT);
    }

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
}
