//! Volume through the PulseAudio protocol, which PipeWire also serves.
//!
//! Two connections: one only listens for change events, the other sends
//! requests and reads the state back after each change.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::io::BufReader;
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use pulseaudio::protocol::{self, ChannelVolume, Command, CommandReply, Prop, Props, Volume};

use crate::{Audio, Change, Choice, Device, Event, Percent, Reporter, Stream, Target, changed};

/// 100%, `PA_VOLUME_NORM`.
const NORM: u64 = 0x10000;

/// `NATIVE_COOKIE_LENGTH`: pipewire-pulse refuses a cookie of any other
/// length, an empty one included.
const COOKIE_LENGTH: usize = 256;

/// How long the sound server may take to answer.
const TIMEOUT: Duration = Duration::from_secs(5);

enum Msg {
    Request(Target, Change, Percent),
    /// Make this output (true) or microphone the default.
    Choose(bool, String),
    /// The server reported a change.
    Dirty,
    /// The event connection closed.
    Lost,
    Stop,
}

pub struct Worker {
    messages: mpsc::Sender<Msg>,
    reporter: Reporter,
}

impl Worker {
    pub fn start(reporter: Reporter) -> Self {
        Self::with_socket(reporter, pulseaudio::socket_path_from_env)
    }

    /// Connects to the socket that `path` finds, asked anew at each attempt.
    fn with_socket(reporter: Reporter, path: impl Fn() -> Option<PathBuf> + Send + 'static) -> Self {
        let (messages, incoming) = mpsc::channel();
        let sender = messages.clone();
        let worker = reporter.clone();
        let started = thread::Builder::new()
            .name("tileception-audio".into())
            .spawn(move || run(&worker, &path, &sender, &incoming));
        if let Err(error) = started {
            tracing::error!("could not start the audio worker: {error}");
        }
        Self { messages, reporter }
    }

    pub fn send(&self, target: Target, change: Change, max: Percent) {
        let _ = self.messages.send(Msg::Request(target, change, max));
    }

    pub fn choose(&self, output: bool, name: String) {
        let _ = self.messages.send(Msg::Choose(output, name));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.reporter.stop();
        let _ = self.messages.send(Msg::Stop);
    }
}

fn run(
    reporter: &Reporter,
    path: &dyn Fn() -> Option<PathBuf>,
    sender: &mpsc::Sender<Msg>,
    incoming: &mpsc::Receiver<Msg>,
) {
    let mut backoff = Duration::from_secs(1);
    let mut reported = false;
    loop {
        match Session::open(path, sender.clone()) {
            Ok(mut session) => {
                backoff = Duration::from_secs(1);
                reported = false;
                let stopped = session.serve(reporter, incoming) || reporter.stopped();
                session.close();
                if stopped {
                    return;
                }
                tracing::info!("lost the sound server; reconnecting");
            }
            Err(_) if reporter.stopped() => return,
            Err(error) if !reported => {
                tracing::warn!("no sound server: {error}");
                reported = true;
            }
            Err(_) => {}
        }
        reporter.update(Event::Audio, Audio::default(), |snapshot| &mut snapshot.audio);
        // Wait before trying again, but stop at once if asked.
        let until = Instant::now() + backoff;
        loop {
            match incoming.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Msg::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
        backoff = (backoff * 2).min(Duration::from_secs(10));
    }
}

/// The cookie to authenticate with: the user's, or zeros where there is
/// none yet. A fresh login has no cookie file until some PulseAudio client
/// writes one, and PipeWire does not check what the cookie holds.
fn cookie(file: Option<Vec<u8>>) -> Vec<u8> {
    file.filter(|cookie| cookie.len() == COOKIE_LENGTH).unwrap_or_else(|| vec![0; COOKIE_LENGTH])
}

/// Connects, giving up when the server does not accept in time. Reads and
/// writes on the socket get the same timeout.
fn connect(path: &Path, timeout: Duration) -> std::io::Result<UnixStream> {
    use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
    let socket = rustix::net::socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC, None)?;
    let stream = UnixStream::from(socket);
    stream.set_read_timeout(Some(timeout))?;
    // Set before connecting: it also limits the wait for a place in the
    // server's queue, which `UnixStream::connect` does without end.
    stream.set_write_timeout(Some(timeout))?;
    let address = SocketAddrUnix::new(path)?;
    rustix::io::retry_on_intr(|| rustix::net::connect(&stream, &address))?;
    Ok(stream)
}

/// One authenticated connection.
struct Connection {
    socket: BufReader<UnixStream>,
    version: u16,
    seq: u32,
}

impl Connection {
    fn open(path: Option<PathBuf>, name: &CStr, timeout: Duration) -> Result<Self, String> {
        let path = path.ok_or("no PulseAudio socket")?;
        let stream = connect(&path, timeout).map_err(|error| format!("{}: {error}", path.display()))?;
        let cookie = cookie(pulseaudio::cookie_path_from_env().and_then(|path| std::fs::read(path).ok()));
        let mut connection = Self { socket: BufReader::new(stream), version: protocol::MAX_VERSION, seq: 0 };
        let auth =
            protocol::AuthParams { version: protocol::MAX_VERSION, supports_shm: false, supports_memfd: false, cookie };
        let reply: protocol::AuthReply = connection.request(Command::Auth(auth))?;
        connection.version = protocol::MAX_VERSION.min(reply.version);
        let mut props = Props::new();
        props.set(Prop::ApplicationName, name);
        props.set(Prop::ApplicationId, c"space.tileception.Tileception");
        let _: protocol::SetClientNameReply = connection.request(Command::SetClientName(props))?;
        Ok(connection)
    }

    fn write(&mut self, command: &Command) -> Result<(), String> {
        self.seq = self.seq.wrapping_add(1);
        protocol::write_command_message(self.socket.get_mut(), self.seq, command, self.version)
            .map_err(|error| error.to_string())
    }

    fn request<T: CommandReply>(&mut self, command: Command) -> Result<T, String> {
        self.write(&command)?;
        let (_, reply) =
            protocol::read_reply_message::<T>(&mut self.socket, self.version).map_err(|error| error.to_string())?;
        Ok(reply)
    }

    fn ack(&mut self, command: Command) -> Result<(), String> {
        self.write(&command)?;
        protocol::read_ack_message(&mut self.socket).map(|_| ()).map_err(|error| error.to_string())
    }
}

/// Mutes just the named capture stream at the sound server, before its client
/// receives audio. The caller supplies a unique name for its own stream.
pub fn mute_capture_stream(name: &str, muted: bool) -> Result<(), String> {
    let mut connection =
        Connection::open(pulseaudio::socket_path_from_env(), c"Tileception recording", Duration::from_secs(1))?;
    let streams: protocol::SourceOutputInfoList = connection.request(Command::GetSourceOutputInfoList)?;
    let stream = streams
        .iter()
        .find(|stream| stream.name.as_bytes() == name.as_bytes())
        .ok_or("microphone recording stream not found")?;
    connection.ack(Command::SetSourceOutputMute(protocol::SetStreamMuteParams { index: stream.index, mute: muted }))
}

/// What a request needs that the snapshot leaves out.
#[derive(Default)]
struct Known {
    output: Option<Level>,
    input: Option<Level>,
    streams: HashMap<u32, Level>,
}

#[derive(Clone, Copy)]
struct Level {
    index: u32,
    volume: ChannelVolume,
    muted: bool,
}

struct Session {
    requests: Connection,
    events: UnixStream,
    known: Known,
}

impl Session {
    fn open(path: &dyn Fn() -> Option<PathBuf>, sender: mpsc::Sender<Msg>) -> Result<Self, String> {
        // A stuck sound server must not keep this worker from hearing Stop.
        let requests = Connection::open(path(), c"Tileception", TIMEOUT)?;
        let mut listener = Connection::open(path(), c"Tileception events", TIMEOUT)?;
        let mask = protocol::SubscriptionMask::SINK
            | protocol::SubscriptionMask::SOURCE
            | protocol::SubscriptionMask::SINK_INPUT
            | protocol::SubscriptionMask::SERVER;
        listener.ack(Command::Subscribe(mask))?;
        // Events come whenever something changes; `close` ends the wait.
        listener.socket.get_ref().set_read_timeout(None).map_err(|error| error.to_string())?;
        let events = listener.socket.get_ref().try_clone().map_err(|error| error.to_string())?;
        let version = listener.version;
        thread::Builder::new()
            .name("tileception-audio-events".into())
            .spawn(move || {
                let mut socket = listener.socket;
                loop {
                    match protocol::read_command_message(&mut socket, version) {
                        Ok((_, Command::SubscribeEvent(_))) => {
                            if sender.send(Msg::Dirty).is_err() {
                                return;
                            }
                        }
                        Ok(_) => {}
                        Err(_) => {
                            let _ = sender.send(Msg::Lost);
                            return;
                        }
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(Self { requests, events, known: Known::default() })
    }

    fn close(&self) {
        let _ = self.events.shutdown(Shutdown::Both);
    }

    /// Handles messages until the connection fails (false) or a stop (true).
    fn serve(&mut self, reporter: &Reporter, incoming: &mpsc::Receiver<Msg>) -> bool {
        if self.refresh(reporter).is_err() {
            return false;
        }
        loop {
            let Ok(first) = incoming.recv() else { return true };
            let mut dirty = false;
            // Take everything queued, so a burst of events reads the state once.
            for msg in std::iter::once(first).chain(std::iter::from_fn(|| incoming.try_recv().ok())) {
                if reporter.stopped() {
                    return true;
                }
                match msg {
                    Msg::Stop => return true,
                    Msg::Lost => return false,
                    Msg::Dirty => dirty = true,
                    Msg::Request(target, change, max) => {
                        if let Err(error) = self.apply(reporter, target, change, max) {
                            tracing::warn!("volume change failed: {error}");
                        }
                        // Read the result back before the next one, so steps
                        // and toggles in a burst build on each other.
                        if self.refresh(reporter).is_err() {
                            return false;
                        }
                    }
                    Msg::Choose(output, name) => {
                        if let Err(error) = self.choose(reporter, output, &name) {
                            tracing::warn!("could not switch to {name}: {error}");
                        }
                        dirty = true;
                    }
                }
            }
            if reporter.stopped() {
                return true;
            }
            if dirty && self.refresh(reporter).is_err() {
                return false;
            }
        }
    }

    fn refresh(&mut self, reporter: &Reporter) -> Result<(), String> {
        let server: protocol::ServerInfo = self.requests.request(Command::GetServerInfo)?;
        let sinks: protocol::SinkInfoList = self.requests.request(Command::GetSinkInfoList)?;
        let sources: protocol::SourceInfoList = self.requests.request(Command::GetSourceInfoList)?;
        let inputs: protocol::SinkInputInfoList = self.requests.request(Command::GetSinkInputInfoList)?;

        let mut known = Known::default();
        let mut audio = Audio { connected: true, ..Audio::default() };
        if let Some(sink) = sinks.iter().find(|sink| Some(&sink.name) == server.default_sink_name.as_ref()) {
            known.output = Some(Level { index: sink.index, volume: sink.cvolume, muted: sink.muted });
            audio.output = Some(device(&sink.name, sink.description.as_deref(), &sink.cvolume, sink.muted));
        }
        let source = sources
            .iter()
            .find(|source| Some(&source.name) == server.default_source_name.as_ref())
            .filter(|source| source.monitor_of_sink_index.is_none());
        if let Some(source) = source {
            known.input = Some(Level { index: source.index, volume: source.cvolume, muted: source.muted });
            audio.input = Some(device(&source.name, source.description.as_deref(), &source.cvolume, source.muted));
        }
        audio.outputs = sinks.iter().map(|sink| choice(&sink.name, sink.description.as_deref())).collect();
        audio.inputs = sources
            .iter()
            .filter(|source| source.monitor_of_sink_index.is_none())
            .map(|source| choice(&source.name, source.description.as_deref()))
            .collect();
        for input in inputs.iter().filter(|input| input.has_volume && input.volume_writable) {
            known.streams.insert(input.index, Level { index: input.index, volume: input.cvolume, muted: input.muted });
            let app = prop(&input.props, Prop::ApplicationName)
                .or_else(|| prop(&input.props, Prop::ApplicationProcessBinary))
                .unwrap_or_else(|| text(&input.name));
            audio.apps.push(Stream {
                index: input.index,
                app,
                icon: prop(&input.props, Prop::ApplicationIconName),
                binary: prop(&input.props, Prop::ApplicationProcessBinary),
                title: prop(&input.props, Prop::MediaName).unwrap_or_else(|| text(&input.name)),
                percent: percent(&input.cvolume),
                muted: input.muted,
            });
        }
        self.known = known;

        reporter.update(Event::Audio, audio, |snapshot| &mut snapshot.audio);
        Ok(())
    }

    fn apply(&mut self, reporter: &Reporter, target: Target, change: Change, max: Percent) -> Result<(), String> {
        let level = match target {
            Target::Output => self.known.output.ok_or("no audio output")?,
            Target::Input => self.known.input.ok_or("no microphone")?,
            Target::App(index) => *self.known.streams.get(&index).ok_or("that program stopped playing")?,
        };
        if let Change::Mute(toggle) = change {
            return self.mute(target, level.index, toggle.apply(level.muted));
        }
        // Turning the volume up also unmutes, as it does on most desktops.
        if level.muted && matches!(change, Change::Step(step) if step > 0) {
            self.mute(target, level.index, false)?;
            // A newer worker may have set another volume meanwhile.
            if reporter.stopped() {
                return Ok(());
            }
        }
        let current = percent(&level.volume);
        let next = changed(current, change, max);
        if next == current {
            return Ok(());
        }
        let volume = scaled(&level.volume, next);
        let index = level.index;
        self.requests.ack(match target {
            Target::Output => Command::SetSinkVolume(device_volume(index, volume)),
            Target::Input => Command::SetSourceVolume(device_volume(index, volume)),
            Target::App(_) => Command::SetSinkInputVolume(protocol::SetStreamVolumeParams { index, volume }),
        })
    }

    /// Switches the default device and brings the streams along, as most
    /// desktops do, so the change is heard at once.
    fn choose(&mut self, reporter: &Reporter, output: bool, name: &str) -> Result<(), String> {
        let name = CString::new(name).map_err(|error| error.to_string())?;
        if output {
            self.requests.ack(Command::SetDefaultSink(name.clone()))?;
            let streams: protocol::SinkInputInfoList = self.requests.request(Command::GetSinkInputInfoList)?;
            for stream in streams {
                if reporter.stopped() {
                    break;
                }
                if let Err(error) = self.requests.ack(Command::MoveSinkInput(mover(stream.index, &name))) {
                    tracing::debug!("stream {} stays: {error}", stream.index);
                }
            }
        } else {
            self.requests.ack(Command::SetDefaultSource(name.clone()))?;
            let streams: protocol::SourceOutputInfoList = self.requests.request(Command::GetSourceOutputInfoList)?;
            for stream in streams {
                if reporter.stopped() {
                    break;
                }
                if let Err(error) = self.requests.ack(Command::MoveSourceOutput(mover(stream.index, &name))) {
                    tracing::debug!("recording {} stays: {error}", stream.index);
                }
            }
        }
        Ok(())
    }

    fn mute(&mut self, target: Target, index: u32, mute: bool) -> Result<(), String> {
        self.requests.ack(match target {
            Target::Output => Command::SetSinkMute(device_mute(index, mute)),
            Target::Input => Command::SetSourceMute(device_mute(index, mute)),
            Target::App(_) => Command::SetSinkInputMute(protocol::SetStreamMuteParams { index, mute }),
        })
    }
}

fn mover(index: u32, device: &CStr) -> protocol::MoveStreamParams {
    protocol::MoveStreamParams { index: Some(index), device_index: None, device_name: Some(device.to_owned()) }
}

fn choice(name: &CStr, description: Option<&CStr>) -> Choice {
    Choice { name: text(name), description: description.map(text).unwrap_or_else(|| text(name)) }
}

fn device_mute(index: u32, mute: bool) -> protocol::SetDeviceMuteParams {
    protocol::SetDeviceMuteParams { device_index: Some(index), device_name: None, mute }
}

fn device_volume(index: u32, volume: ChannelVolume) -> protocol::SetDeviceVolumeParams {
    protocol::SetDeviceVolumeParams { device_index: Some(index), device_name: None, volume }
}

fn device(name: &CStr, description: Option<&CStr>, volume: &ChannelVolume, muted: bool) -> Device {
    Device {
        name: text(name),
        description: description.map(text).unwrap_or_else(|| text(name)),
        percent: percent(volume),
        muted,
    }
}

fn text(value: &CStr) -> String {
    value.to_string_lossy().into_owned()
}

fn prop(props: &Props, key: Prop) -> Option<String> {
    let bytes = props.get(key)?;
    let value =
        CStr::from_bytes_until_nul(bytes).map(text).unwrap_or_else(|_| String::from_utf8_lossy(bytes).into_owned());
    Some(value).filter(|value| !value.is_empty())
}

/// The loudest channel, as pavucontrol and `wpctl` show it.
fn percent(volume: &ChannelVolume) -> Percent {
    let loudest = volume.channels().iter().map(|channel| u64::from(channel.as_u32())).max().unwrap_or(0);
    ((loudest * 100 + NORM / 2) / NORM) as Percent
}

/// The same balance between channels, with the loudest at `target` percent.
fn scaled(volume: &ChannelVolume, target: Percent) -> ChannelVolume {
    let want = u64::from(target) * NORM / 100;
    let loudest = volume.channels().iter().map(|channel| u64::from(channel.as_u32())).max().unwrap_or(0);
    let mut out = ChannelVolume::empty();
    for channel in volume.channels() {
        let raw = (u64::from(channel.as_u32()) * want).checked_div(loudest).unwrap_or(want);
        out.push(Volume::from_u32_clamped(u32::try_from(raw).unwrap_or(u32::MAX)));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::sync::Arc;

    use super::*;
    use crate::{Notifier, Shared, lock};

    #[test]
    fn dropping_does_not_wait_for_a_stuck_sound_server() {
        let path = std::env::temp_dir().join(format!("tileception-pulse-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let server = UnixListener::bind(&path).expect("listen");
        let (events, receiver) = mpsc::channel();
        let shared = Shared::default();
        let known = Audio { connected: true, ..Audio::default() };
        lock(&shared).audio = known.clone();
        let reporter = Reporter::new(shared.clone(), Notifier { events, wake: Arc::new(|| {}) });
        let found = path.clone();
        let worker = Worker::with_socket(reporter, move || Some(found.clone()));
        // It connects, and waits for an answer that never comes.
        let (connection, _) = server.accept().expect("the worker connects");
        std::thread::sleep(Duration::from_millis(100));

        let start = Instant::now();
        drop(worker);
        let took = start.elapsed();
        assert!(took < Duration::from_millis(200), "dropping the worker took {took:?}");
        // The connection fails: a running worker would report the audio gone
        // and try again. This one ends, which closes the event channel.
        drop(connection);
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)), Err(mpsc::RecvTimeoutError::Disconnected));
        assert_eq!(lock(&shared).audio, known);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn connecting_gives_up_when_the_server_accepts_nothing() {
        let path = std::env::temp_dir().join(format!("tileception-pulse-full-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let server = UnixListener::bind(&path).expect("listen");
        // Room for a single connection, which is then taken.
        rustix::net::listen(&server, 0).expect("shorten the queue");
        let _waiting = connect(&path, Duration::from_millis(200)).expect("the first connection is queued");
        let start = Instant::now();
        let error = connect(&path, Duration::from_millis(200)).expect_err("the queue is full");
        assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        let _ = std::fs::remove_file(&path);
    }

    /// Turns a muted output up and gives the commands the server receives.
    /// With `stop`, the worker is stopped before the first is acknowledged.
    fn turn_up_muted_output(stop: bool) -> Vec<Command> {
        let (client, server) = UnixStream::pair().expect("a socket pair");
        let (events, _receiver) = mpsc::channel();
        let reporter = Reporter::new(Shared::default(), Notifier { events, wake: Arc::new(|| {}) });
        let stopping = reporter.clone();
        let serving = thread::spawn(move || {
            let mut socket = BufReader::new(server);
            let mut commands = Vec::new();
            while let Ok((seq, command)) = protocol::read_command_message(&mut socket, protocol::MAX_VERSION) {
                commands.push(command);
                if stop {
                    stopping.stop();
                }
                protocol::write_ack_message(socket.get_mut(), seq).expect("acknowledge");
            }
            commands
        });
        let events = client.try_clone().expect("clone the socket");
        let requests = Connection { socket: BufReader::new(client), version: protocol::MAX_VERSION, seq: 0 };
        let level = Level { index: 1, volume: stereo(0x8000, 0x8000), muted: true };
        let known = Known { output: Some(level), ..Known::default() };
        let mut session = Session { requests, events, known };
        session.apply(&reporter, Target::Output, Change::Step(5), 100).expect("the server acknowledges");
        session.close();
        serving.join().expect("the server ends")
    }

    #[test]
    fn a_worker_stopped_while_unmuting_leaves_the_volume_alone() {
        assert!(matches!(turn_up_muted_output(false)[..], [Command::SetSinkMute(_), Command::SetSinkVolume(_)]));
        assert!(matches!(turn_up_muted_output(true)[..], [Command::SetSinkMute(_)]));
    }

    #[test]
    fn a_missing_or_malformed_cookie_becomes_zeros_of_the_length_pipewire_accepts() {
        assert_eq!(cookie(None), vec![0; COOKIE_LENGTH]);
        assert_eq!(cookie(Some(Vec::new())), vec![0; COOKIE_LENGTH]);
        assert_eq!(cookie(Some(vec![7; 12])), vec![0; COOKIE_LENGTH]);
        assert_eq!(cookie(Some(vec![7; COOKIE_LENGTH])), vec![7; COOKIE_LENGTH]);
    }

    fn stereo(left: u32, right: u32) -> ChannelVolume {
        let mut volume = ChannelVolume::empty();
        volume.push(Volume::from_u32_clamped(left));
        volume.push(Volume::from_u32_clamped(right));
        volume
    }

    #[test]
    fn percent_is_linear_on_the_loudest_channel() {
        assert_eq!(percent(&stereo(0x10000, 0x8000)), 100);
        assert_eq!(percent(&stereo(0x8000, 0x8000)), 50);
        assert_eq!(percent(&stereo(0x18000, 0)), 150);
        assert_eq!(percent(&ChannelVolume::empty()), 0);
    }

    #[test]
    fn scaling_keeps_the_balance() {
        let volume = scaled(&stereo(0x10000, 0x8000), 50);
        assert_eq!(volume.channels()[0].as_u32(), 0x8000);
        assert_eq!(volume.channels()[1].as_u32(), 0x4000);
        let volume = scaled(&stereo(0, 0), 120);
        assert_eq!(percent(&volume), 120);
        assert_eq!(volume.channels()[0], volume.channels()[1]);
    }
}
