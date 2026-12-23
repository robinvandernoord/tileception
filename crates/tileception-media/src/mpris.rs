//! Media players through MPRIS on the session bus.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use futures_lite::StreamExt;
use zbus::MatchRule;
use zbus::blocking::Connection;
use zbus::message::Type;
use zbus::zvariant::{OwnedValue, Value};

use crate::{Event, Media, Player, PlayerCommand, Reporter, Status, bus};

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

type Properties = HashMap<String, OwnedValue>;

enum Msg {
    Command(PlayerCommand),
    /// A bus name appeared, went away or changed owner.
    Owner {
        name: String,
        owner: Option<String>,
    },
    /// A player, by its unique bus name, reported a change.
    Changed(String),
    /// A cover art download ended, so there may be a file, or room to queue another.
    ArtReady,
    Stop,
}

pub struct Worker {
    messages: mpsc::Sender<Msg>,
    reporter: Reporter,
}

impl Worker {
    pub fn start(reporter: Reporter, bus_address: Option<String>) -> Self {
        let (messages, incoming) = mpsc::channel();
        let sender = messages.clone();
        let worker = reporter.clone();
        let started = thread::Builder::new().name("tileception-mpris".into()).spawn(move || {
            let connect = || {
                bus::connect(match bus_address.as_deref() {
                    Some(address) => address.parse()?,
                    None => zbus::Address::session()?,
                })
            };
            let art = {
                let sender = sender.clone();
                crate::art::Fetcher::start(crate::art::cache_dir(), move || {
                    let _ = sender.send(Msg::ArtReady);
                })
            };
            let mut connection = connect();
            // A bus that is only slow, as while logging in, gets another chance.
            while !worker.stopped() && connection.as_ref().is_err_and(bus::timed_out) {
                connection = connect();
            }
            match connection {
                _ if worker.stopped() => {}
                Ok(connection) => Players::new(connection, worker, art).run(&sender, &incoming),
                Err(error) => tracing::warn!("media players unavailable, no session bus: {error}"),
            }
        });
        if let Err(error) = started {
            tracing::error!("could not start the media worker: {error}");
        }
        Self { messages, reporter }
    }

    pub fn send(&self, command: PlayerCommand) {
        let _ = self.messages.send(Msg::Command(command));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.reporter.stop();
        let _ = self.messages.send(Msg::Stop);
    }
}

struct Players {
    connection: Connection,
    reporter: Reporter,
    /// Players by well-known name.
    players: BTreeMap<String, Player>,
    /// Unique name to well-known name.
    owners: HashMap<String, String>,
    /// When each player last started playing, as a counter.
    started: HashMap<String, u64>,
    /// The player last controlled from here.
    used: Option<String>,
    clock: u64,
    art: crate::art::Fetcher,
}

impl Players {
    fn new(connection: Connection, reporter: Reporter, art: crate::art::Fetcher) -> Self {
        Self {
            connection,
            reporter,
            players: BTreeMap::new(),
            owners: HashMap::new(),
            started: HashMap::new(),
            used: None,
            clock: 0,
            art,
        }
    }

    fn run(mut self, sender: &mpsc::Sender<Msg>, incoming: &mpsc::Receiver<Msg>) {
        self.follow(sender, incoming);
        // Ends the signal listeners, which hold the connection too.
        let _ = self.connection.close();
    }

    /// Handles messages until a stop.
    fn follow(&mut self, sender: &mpsc::Sender<Msg>, incoming: &mpsc::Receiver<Msg>) {
        if let Err(error) = self.listen(sender.clone()) {
            tracing::warn!("cannot follow media players: {error}");
            return;
        }
        if self.reporter.stopped() {
            return;
        }
        let names = self
            .call::<_, Vec<String>>(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "ListNames",
                &(),
            )
            .unwrap_or_default();
        for name in names.into_iter().filter(|name| is_player(name)) {
            if self.reporter.stopped() {
                return;
            }
            self.add(&name);
        }
        self.publish();

        loop {
            let Ok(first) = incoming.recv() else { return };
            let mut dirty = BTreeSet::new();
            for msg in std::iter::once(first).chain(std::iter::from_fn(|| incoming.try_recv().ok())) {
                if self.reporter.stopped() {
                    return;
                }
                match msg {
                    Msg::Stop => return,
                    Msg::Command(command) => self.command(command),
                    Msg::Owner { name, owner: None } => {
                        self.players.remove(&name);
                        self.started.remove(&name);
                        self.owners.retain(|_, player_name| *player_name != name);
                    }
                    Msg::Owner { name, owner: Some(_) } => {
                        self.owners.retain(|_, player_name| *player_name != name);
                        dirty.insert(name);
                    }
                    Msg::ArtReady => dirty.extend(self.players.keys().cloned()),
                    Msg::Changed(unique) => {
                        if let Some(name) = self.owners.get(&unique) {
                            dirty.insert(name.clone());
                        }
                    }
                }
            }
            for name in dirty {
                if self.reporter.stopped() {
                    return;
                }
                self.add(&name);
            }
            self.publish();
        }
    }

    /// Forwards the bus signals that matter onto the worker's queue.
    fn listen(&self, sender: mpsc::Sender<Msg>) -> zbus::Result<()> {
        let rules = [
            MatchRule::builder()
                .msg_type(Type::Signal)
                .sender("org.freedesktop.DBus")?
                .interface("org.freedesktop.DBus")?
                .member("NameOwnerChanged")?
                .arg0ns(ROOT)?
                .build(),
            MatchRule::builder()
                .msg_type(Type::Signal)
                .path(PATH)?
                .interface(PROPERTIES)?
                .member("PropertiesChanged")?
                .build(),
            MatchRule::builder().msg_type(Type::Signal).path(PATH)?.interface(PLAYER)?.member("Seeked")?.build(),
        ];
        for rule in rules {
            if self.reporter.stopped() {
                return Ok(());
            }
            let mut signals = bus::signals(&self.connection, rule)?;
            let sender = sender.clone();
            thread::Builder::new()
                .name("tileception-mpris-signals".into())
                .spawn(move || {
                    while let Some(message) = zbus::block_on(signals.next()) {
                        let Ok(message) = message else { continue };
                        let header = message.header();
                        let msg = if header.member().is_some_and(|member| member.as_str() == "NameOwnerChanged") {
                            let Ok((name, _, owner)) = message.body().deserialize::<(String, String, String)>() else {
                                continue;
                            };
                            if !is_player(&name) {
                                continue;
                            }
                            Msg::Owner { name, owner: Some(owner).filter(|owner| !owner.is_empty()) }
                        } else if let Some(unique) = header.sender() {
                            Msg::Changed(unique.to_string())
                        } else {
                            continue;
                        };
                        if sender.send(msg).is_err() {
                            return;
                        }
                    }
                })
                .map_err(|error| zbus::Error::Failure(error.to_string()))?;
        }
        Ok(())
    }

    fn call<B, R>(&self, destination: &str, path: &str, interface: &str, method: &str, body: &B) -> zbus::Result<R>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
    {
        let reply = bus::call(&self.connection, destination, path, interface, method, body)?;
        reply.body().deserialize::<R>()
    }

    /// Reads a player's state afresh, adding it if new.
    fn add(&mut self, name: &str) {
        let read = || -> zbus::Result<(String, Properties, Properties)> {
            let owner: String = self.call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetNameOwner",
                &(name,),
            )?;
            let root: HashMap<String, OwnedValue> = self.call(name, PATH, PROPERTIES, "GetAll", &(ROOT,))?;
            let player: HashMap<String, OwnedValue> = self.call(name, PATH, PROPERTIES, "GetAll", &(PLAYER,))?;
            Ok((owner, root, player))
        };
        let (owner, root, props) = match read() {
            Ok(read) => read,
            Err(error) => {
                tracing::debug!("media player {name} did not answer: {error}");
                self.players.remove(name);
                return;
            }
        };
        let art = &mut self.art;
        let player = parse(name, &root, &props, Instant::now(), &mut |url| art.get(url));
        let was_playing = self.players.get(name).is_some_and(|player| player.status == Status::Playing);
        if player.status == Status::Playing && (!was_playing || !self.started.contains_key(name)) {
            self.clock += 1;
            self.started.insert(name.to_string(), self.clock);
        }
        self.owners.insert(owner, name.to_string());
        self.players.insert(name.to_string(), player);
    }

    fn active(&self) -> Option<&str> {
        let playing = self
            .players
            .iter()
            .filter(|(_, player)| player.status == Status::Playing)
            .max_by_key(|(name, _)| self.started.get(*name).copied().unwrap_or(0))
            .map(|(name, _)| name.as_str());
        playing.or_else(|| self.used.as_deref().filter(|name| self.players.contains_key(*name))).or_else(|| {
            self.players.keys().max_by_key(|name| self.started.get(*name).copied().unwrap_or(0)).map(String::as_str)
        })
    }

    fn command(&mut self, command: PlayerCommand) {
        let Some(name) = self.active().map(str::to_string) else {
            // Nothing to control; the compositor still hears back.
            self.reporter.notify(Event::Media);
            return;
        };
        let method = match command {
            PlayerCommand::PlayPause => "PlayPause",
            PlayerCommand::Play => "Play",
            PlayerCommand::Pause => "Pause",
            PlayerCommand::Next => "Next",
            PlayerCommand::Previous => "Previous",
            PlayerCommand::Stop => "Stop",
        };
        if let Err(error) = bus::call(&self.connection, &name, PATH, PLAYER, method, &()) {
            tracing::warn!("{name} refused {method}: {error}");
        }
        self.used = Some(name);
    }

    fn publish(&self) {
        let active = self.active();
        let media = Media {
            connected: true,
            active: active.and_then(|active_name| self.players.keys().position(|name| name == active_name)),
            players: self.players.values().cloned().collect(),
        };
        self.reporter.update(Event::Media, media, |snapshot| &mut snapshot.media);
    }
}

/// A player's bus name. playerctld only relays the others, so it would show
/// every player twice.
fn is_player(name: &str) -> bool {
    name.starts_with(PREFIX) && name != "org.mpris.MediaPlayer2.playerctld"
}

fn parse(
    name: &str,
    root: &HashMap<String, OwnedValue>,
    props: &HashMap<String, OwnedValue>,
    now: Instant,
    art: &mut dyn FnMut(&str) -> Option<PathBuf>,
) -> Player {
    let get = |map: &HashMap<String, OwnedValue>, key: &str| map.get(key).map(|value| Value::from(value.clone()));
    let flag = |key: &str| get(props, key).and_then(|value| boolean(&value)).unwrap_or(false);
    let metadata = get(props, "Metadata").map(|value| dict(&value)).unwrap_or_default();
    let meta = |key: &str| metadata.get(key);
    let status = match get(props, "PlaybackStatus").and_then(|value| string(&value)).as_deref() {
        Some("Playing") => Status::Playing,
        Some("Paused") => Status::Paused,
        _ => Status::Stopped,
    };
    let micros =
        |value: Option<i64>| value.and_then(|microseconds| u64::try_from(microseconds).ok()).map(Duration::from_micros);
    Player {
        bus_name: name.to_string(),
        identity: get(root, "Identity")
            .and_then(|value| string(&value))
            .unwrap_or_else(|| name.trim_start_matches(PREFIX).split('.').next().unwrap_or(name).to_string()),
        desktop_entry: get(root, "DesktopEntry").and_then(|value| string(&value)).filter(|entry| !entry.is_empty()),
        status,
        title: meta("xesam:title").and_then(string).unwrap_or_default(),
        artist: meta("xesam:artist").map(strings).unwrap_or_default().join(", "),
        album: meta("xesam:album").and_then(string).unwrap_or_default(),
        art: meta("mpris:artUrl").and_then(string).and_then(|url| art(&url)),
        length: micros(meta("mpris:length").and_then(integer)).filter(|duration| !duration.is_zero()),
        can_next: flag("CanGoNext"),
        can_previous: flag("CanGoPrevious"),
        can_pause: flag("CanPause"),
        can_play: flag("CanPlay"),
        position: micros(get(props, "Position").and_then(|value| integer(&value))).unwrap_or_default(),
        position_at: now,
        rate: get(props, "Rate").and_then(|value| float(&value)).unwrap_or(1.0),
    }
}

fn string(value: &Value) -> Option<String> {
    match value {
        Value::Str(text) => Some(text.to_string()),
        Value::ObjectPath(path) => Some(path.to_string()),
        Value::Value(inner) => string(inner),
        _ => None,
    }
}

fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items.iter().filter_map(string).collect(),
        Value::Value(inner) => strings(inner),
        other => string(other).into_iter().collect(),
    }
}

fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::I64(number) => Some(*number),
        Value::U64(number) => i64::try_from(*number).ok(),
        Value::I32(number) => Some(i64::from(*number)),
        Value::U32(number) => Some(i64::from(*number)),
        Value::F64(number) => Some(*number as i64),
        Value::Value(inner) => integer(inner),
        _ => None,
    }
}

fn float(value: &Value) -> Option<f64> {
    match value {
        Value::F64(number) => Some(*number),
        Value::Value(inner) => float(inner),
        other => integer(other).map(|number| number as f64),
    }
}

fn boolean(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Value(inner) => boolean(inner),
        _ => None,
    }
}

fn dict<'a>(value: &Value<'a>) -> HashMap<String, Value<'a>> {
    match value {
        Value::Dict(entries) => {
            entries.iter().filter_map(|(key, value)| Some((string(key)?, value.try_clone().ok()?))).collect()
        }
        Value::Value(inner) => dict(inner),
        _ => HashMap::new(),
    }
}

/// A `file://` URL as a path.
pub(crate) fn local_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |byte: u8| (byte as char).to_digit(16);
        match (
            bytes[index],
            bytes.get(index + 1).and_then(|byte| hex(*byte)),
            bytes.get(index + 2).and_then(|byte| hex(*byte)),
        ) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                index += 3;
            }
            (byte, ..) => {
                out.push(byte);
                index += 1;
            }
        }
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_file_urls() {
        assert_eq!(local_path("file:///tmp/My%20Cover.jpg"), Some(PathBuf::from("/tmp/My Cover.jpg")));
        assert_eq!(local_path("https://i.scdn.co/image/abc"), None);
        assert_eq!(local_path("file:///a%2"), Some(PathBuf::from("/a%2")));
    }
}
