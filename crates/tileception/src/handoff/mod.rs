//! Handoff: one mouse, keyboard, clipboard and windows across Tileception
//! machines.
//!
//! Machines with the same `[handoff] passphrase` find each other and connect
//! (see the tileception-handoff crate). Each user then drags a card naming
//! the other machine to an edge of one of their screens; once both have,
//! the pointer crosses at those edges. Nothing about the arrangement is
//! saved: every new connection asks again. Locking pauses sharing until it
//! is resumed by hand. Windows shown on a machine whose connection is lost
//! wait for it to link again.

pub(crate) mod browser_screen;
mod clipboard;
mod drag;
mod edges;
mod files;
mod forward;
mod keymap;
pub(crate) mod mirror;
pub mod pair;
mod prompt;
mod screens;
mod stream;
mod windows;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use smithay::reexports::calloop::{RegistrationToken, channel};
use tileception_handoff::{
    DEFAULT_PORT, Event, Features, Held, Message, PeerId, Service, Settings, WebSettings, video::codec::Codec,
};
use zeroize::Zeroizing;

pub use clipboard::RemoteClip;
pub(crate) use keymap::Locks;
pub(crate) use screens::PEER_SCREEN;

use tileception_notify::Urgency;

use crate::Tileception;

/// `[handoff]` in config.toml.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HandoffConfig {
    pub enabled: bool,
    /// The same on every machine that may share. Nothing listens without one.
    pub passphrase: Option<String>,
    /// What the other machines call this one; the host name by default.
    pub name: Option<String>,
    pub port: u16,
    /// Fixed addresses (`host` or `host:port`) for networks that block mDNS.
    pub peers: Vec<String>,
    /// Announce this machine and look for others on the local network.
    pub discovery: bool,
    /// Let browsers on the local network connect (web.tileception.space),
    /// over WebTransport on UDP `port`. Each pairs once with a code shown
    /// here.
    pub web: bool,
}

impl Default for HandoffConfig {
    fn default() -> Self {
        HandoffConfig {
            enabled: false,
            passphrase: None,
            name: None,
            port: DEFAULT_PORT,
            peers: Vec::new(),
            discovery: true,
            web: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn parse(name: &str) -> Option<Side> {
        match name {
            "left" => Some(Side::Left),
            "right" => Some(Side::Right),
            "top" => Some(Side::Top),
            "bottom" => Some(Side::Bottom),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
            Side::Top => "top",
            Side::Bottom => "bottom",
        }
    }
}

/// One edge of one of this machine's screens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edge {
    pub output: String,
    pub side: Side,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pause {
    /// This machine locked; its user resumes.
    Ours,
    /// The other machine locked.
    Theirs,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Link {
    /// Waiting for the edges: ours once this user dropped the card, theirs
    /// once the other machine's user did.
    Asking {
        ours: Option<Edge>,
        theirs: bool,
    },
    Linked {
        edge: Edge,
        paused: Option<Pause>,
    },
    /// Someone said no; asked again only after `handoff retry` or when the
    /// other machine's user places this one. A browser cannot ask again: it
    /// waits for this machine's user.
    Dismissed,
    /// A browser that shows this machine's whole screen instead of being
    /// placed at an edge of it.
    Mirror,
}

pub(crate) struct Peer {
    pub name: String,
    pub link: Link,
    /// What it said it can do beyond the protocol's basics.
    pub features: Features,
    /// A browser rather than a machine.
    pub browser: bool,
}

/// A browser asking to pair, and how it is to share once paired.
struct Pairing {
    /// The notification showing its code.
    notification: u32,
    name: String,
    code: String,
    mirror: bool,
}

#[derive(Default)]
pub struct Handoff {
    service: Option<Service>,
    token: Option<RegistrationToken>,
    pub(crate) peers: BTreeMap<PeerId, Peer>,
    /// Where this machine's own mouse and keyboard go instead of here.
    pub(crate) forwarding: Option<PeerId>,
    /// The pointer here went back to the machine that was using it: hidden
    /// until it is used here again, so only the machine with input shows one.
    pub(crate) away: bool,
    /// How far the pointer has pushed past a shared edge so far.
    pub(crate) push: f64,
    /// Keys and buttons held, per machine they came from.
    pub(crate) held: Held,
    pub(crate) prompt: prompt::Prompt,
    pub(crate) clipboard: clipboard::Clipboard,
    /// Windows shown on other machines, and theirs shown here.
    pub(crate) windows: windows::Windows,
    /// Machines that know the passphrase but run another protocol, by name.
    incompatible: BTreeMap<String, u32>,
    /// Drag and drop across machines.
    pub(crate) drags: drag::Drags,
    /// Dragged or copied files on their way here.
    pub(crate) files: files::Files,
    /// The last absolute pointer position, to turn absolute motion into steps.
    pub(crate) absolute: Option<smithay::utils::Point<f64, smithay::utils::Logical>>,
    /// How long each side's part of a shared edge is.
    pub(crate) edges: edges::Edges,
    /// The keyboard layout each machine types with.
    pub(crate) layouts: keymap::Layouts,
    /// The video codec, where its library is installed: None means windows
    /// go and come as tiles only.
    pub(crate) codec: Option<Codec>,
    /// The browser waiting to pair, while its code shows.
    pairing: Option<Pairing>,
    /// Machines and browsers that see this machine's screen.
    pub(crate) watches: mirror::Watches,
    /// Where each browser was placed last, until this session ends: a
    /// browser reconnects whenever its tab was asleep, and goes back there
    /// instead of asking again.
    browser_edges: BTreeMap<PeerId, Edge>,
    /// The screens that browsers extending this machine are.
    pub(crate) screens: browser_screen::BrowserScreens,
}

impl Handoff {
    /// No picture of a window or the screen leaves this machine while
    /// `held`, not even one already waiting for a slow connection.
    pub(crate) fn hold_pictures(&self, held: bool) {
        if let Some(service) = &self.service {
            service.hold_pictures(held);
        }
    }
}

impl Handoff {
    pub(crate) fn send(&self, peer: PeerId, message: Message) -> bool {
        self.service.as_ref().is_some_and(|service| service.send(peer, message))
    }

    pub(crate) fn messenger(&self) -> Option<tileception_handoff::Messenger> {
        self.service.as_ref().map(Service::messenger)
    }

    /// The codec for sending video to `peer`, when both machines have it.
    pub(crate) fn video_with(&self, peer: PeerId) -> Option<Codec> {
        let theirs = self.peers.get(&peer).is_some_and(|entry| entry.features.has(Features::VIDEO));
        self.codec.clone().filter(|_| theirs)
    }

    /// The edge where the pointer may cross to this machine, when it may.
    pub(crate) fn active_edge(&self, peer: PeerId) -> Option<&Edge> {
        match &self.peers.get(&peer)?.link {
            Link::Linked { edge, paused: None } => Some(edge),
            _ => None,
        }
    }

    /// Whether `peer` is connected now: one this user declined or stopped
    /// stays in `peers` while it is away.
    pub(crate) fn connected(&self, peer: PeerId) -> bool {
        self.service.as_ref().is_some_and(|service| service.connected(peer))
    }

    /// The browsers paired with this machine, connected or not.
    pub(crate) fn paired_browsers(&self) -> Vec<tileception_handoff::WebClient> {
        self.service.as_ref().map(Service::web_clients).unwrap_or_default()
    }

    /// Whether clipboards go between this machine and `peer` now: linked
    /// at an edge, or one of them showing the other's screen.
    pub(crate) fn shares_clipboard(&self, peer: PeerId) -> bool {
        self.active_edge(peer).is_some() || self.watches.watching(peer) || self.windows.mirror_of(peer).is_some()
    }

    /// The machine linked at this edge, when sharing with it is on.
    pub(crate) fn peer_at(&self, output: &str, side: Side) -> Option<PeerId> {
        // A browser's screen lies there itself: input stays on this machine.
        self.peers.iter().filter(|(peer, _)| !self.screens.has(**peer)).find_map(|(peer, entry)| match &entry.link {
            Link::Linked { edge, paused: None } if edge.output == output && edge.side == side => Some(*peer),
            _ => None,
        })
    }

    /// Whether an edge is spoken for already, chosen or linked.
    pub(crate) fn edge_taken(&self, output: &str, side: Side) -> bool {
        self.peers.values().any(|entry| match &entry.link {
            Link::Linked { edge, .. } | Link::Asking { ours: Some(edge), .. } => {
                edge.output == output && edge.side == side
            }
            _ => false,
        })
    }

    /// A machine (not a browser) by name or hex id; the only one when none
    /// is given.
    fn find_machine(&self, name: Option<&str>) -> Result<PeerId, String> {
        if name.is_some() {
            return self.find(name);
        }
        let mut machines = self.peers.iter().filter(|(_, entry)| !entry.browser).map(|(peer, _)| *peer);
        match (machines.next(), machines.next()) {
            (Some(peer), None) => Ok(peer),
            (None, _) => Err("no machine is connected".into()),
            _ => Err("more than one machine is connected; name one".into()),
        }
    }

    /// Finds a peer by hex ID first, then by case-insensitive name.
    /// With no argument, returns the sole connected peer if there is one.
    fn find(&self, name: Option<&str>) -> Result<PeerId, String> {
        let Some(name) = name else {
            let mut peers = self.peers.keys();
            return match (peers.next(), peers.next()) {
                (Some(peer), None) => Ok(*peer),
                (None, _) => Err("no machine is connected".into()),
                _ => Err("more than one machine is connected; name one".into()),
            };
        };
        let by_id = self.peers.keys().find(|peer| format!("{peer:016x}") == name);
        by_id
            .or_else(|| {
                let mut peers = self.peers.iter();
                peers.find(|(_, entry)| entry.name.eq_ignore_ascii_case(name)).map(|(peer, _)| peer)
            })
            .copied()
            .ok_or_else(|| format!("no connected machine called {name:?}"))
    }

    /// Finds a peer for Unwatch by hex ID or case-insensitive name.
    /// Includes disconnected browsers that still have a screen. ID matches
    /// take priority over name matches.
    fn find_viewer(&self, name: &str) -> Result<PeerId, String> {
        let screens = self.screens.peers();
        if let Some(peer) = screens.iter().find(|peer| format!("{peer:016x}") == name) {
            return Ok(*peer);
        }
        self.find(Some(name)).or_else(|error| {
            let named =
                |peer: &PeerId| self.screens.name_of(*peer).is_some_and(|known| known.eq_ignore_ascii_case(name));
            screens.into_iter().find(named).ok_or(error)
        })
    }

    /// Returns whether `peer` extends the desktop. This includes browsers
    /// with a screen retained for reconnect and older pages that display
    /// individual windows.
    pub(crate) fn extends(&self, peer: PeerId) -> bool {
        match self.peers.get(&peer) {
            Some(Peer { link: Link::Mirror, .. }) => false,
            Some(Peer { link: Link::Linked { .. }, browser: true, .. }) => true,
            _ => self.screens.has(peer),
        }
    }

    /// Returns the placement edge for an extending browser.
    pub(crate) fn extending_edge(&self, peer: PeerId) -> Option<&Edge> {
        match self.peers.get(&peer).map(|entry| &entry.link) {
            Some(Link::Linked { edge, .. }) => Some(edge),
            _ => self.screens.edge_at(peer),
        }
    }

    /// Returns the IDs and names of browsers extending the desktop.
    pub(crate) fn extending(&self) -> Vec<(PeerId, String)> {
        let peers: BTreeSet<PeerId> = self.peers.keys().copied().chain(self.screens.peers()).collect();
        let extending = peers.into_iter().filter(|peer| self.extends(*peer));
        extending
            .map(|peer| {
                let name = self.peers.get(&peer).map(|entry| entry.name.clone());
                (peer, name.or_else(|| self.screens.name_of(peer)).unwrap_or_default())
            })
            .collect()
    }
}

/// `handoff ...` commands, for bindings and `tileception msg`.
#[derive(Debug, Clone, PartialEq)]
pub enum HandoffCommand {
    Status,
    /// Places a machine at an edge, as dropping its card there does.
    Edge {
        peer: Option<String>,
        output: String,
        side: Side,
    },
    Dismiss(Option<String>),
    /// Shares again with the machines and browsers declined or stopped
    /// before, or with one.
    Retry(Option<String>),
    Resume,
    /// Brings this machine's input back from another machine.
    Home,
    /// Brings this machine's windows back from other machines, or from one.
    Reclaim(Option<String>),
    /// Lists the paired browsers.
    Browsers,
    /// Unpairs a browser, by name or hex id.
    Forget(String),
    /// Shows another machine's screen here, as a window.
    Mirror(Option<String>),
    /// Stops showing it.
    Unmirror(Option<String>),
    /// Stops a machine or browser (or all) seeing this machine's screen.
    Unwatch(Option<String>),
    /// Whether a paired browser mirrors this machine's screen or extends it.
    Mode {
        browser: String,
        mirror: bool,
    },
    /// Whether the browser pairing now will mirror or extend.
    Pairing(bool),
}

/// `mirror` or `extend`.
fn parse_mode(word: &str) -> Option<bool> {
    match word {
        "mirror" => Some(true),
        "extend" => Some(false),
        _ => None,
    }
}

pub fn parse(args: &[&str]) -> Result<HandoffCommand, String> {
    let peer = |name: Option<&&str>| name.map(|name| (*name).to_string());
    match args {
        [] | ["status"] => Ok(HandoffCommand::Status),
        ["edge", rest @ ..] => {
            let (peer, output, side) = match rest {
                [output, side] => (None, output, side),
                [name, output, side] => (Some((*name).to_string()), output, side),
                _ => return Err("handoff edge needs [machine] <output> <left|right|top|bottom>".into()),
            };
            let side = Side::parse(side).ok_or("handoff edge: the side is left, right, top or bottom")?;
            Ok(HandoffCommand::Edge { peer, output: (*output).to_string(), side })
        }
        ["dismiss"] | ["dismiss", _] => Ok(HandoffCommand::Dismiss(peer(args.get(1)))),
        ["retry"] => Ok(HandoffCommand::Retry(None)),
        ["retry", name @ ..] => Ok(HandoffCommand::Retry(Some(name.join(" ")))),
        ["resume"] => Ok(HandoffCommand::Resume),
        ["home"] => Ok(HandoffCommand::Home),
        ["reclaim"] => Ok(HandoffCommand::Reclaim(None)),
        // A machine's name may have spaces.
        ["reclaim", name @ ..] => Ok(HandoffCommand::Reclaim(Some(name.join(" ")))),
        ["browsers"] => Ok(HandoffCommand::Browsers),
        ["forget", name @ ..] if !name.is_empty() => Ok(HandoffCommand::Forget(name.join(" "))),
        ["mirror"] => Ok(HandoffCommand::Mirror(None)),
        ["mirror", name @ ..] => Ok(HandoffCommand::Mirror(Some(name.join(" ")))),
        ["unmirror"] => Ok(HandoffCommand::Unmirror(None)),
        ["unmirror", name @ ..] => Ok(HandoffCommand::Unmirror(Some(name.join(" ")))),
        ["unwatch"] => Ok(HandoffCommand::Unwatch(None)),
        ["unwatch", name @ ..] => Ok(HandoffCommand::Unwatch(Some(name.join(" ")))),
        ["mode", name @ .., mode] if !name.is_empty() => {
            let mirror = parse_mode(mode).ok_or("handoff mode needs <browser> <mirror|extend>")?;
            Ok(HandoffCommand::Mode { browser: name.join(" "), mirror })
        }
        ["pairing", mode] => {
            Ok(HandoffCommand::Pairing(parse_mode(mode).ok_or("handoff pairing needs mirror or extend")?))
        }
        _ => Err("handoff takes status, edge, dismiss, retry, resume, home, reclaim, browsers, forget, mirror, \
                  unmirror, unwatch, mode or pairing"
            .into()),
    }
}

/// The EFF's large list for passphrases (CC BY 3.0 US, eff.org/dice): 7776
/// words, so each one adds almost 13 bits.
const WORDS: &str = include_str!("words.txt");

/// Three random words to suggest as a passphrase. Guessing is only possible
/// against a live machine (SPAKE2), slowed to a few tries a minute, which
/// makes about 39 bits plenty.
pub fn suggest_passphrase() -> Result<String, String> {
    let words: Vec<&str> = WORDS.lines().filter(|word| !word.is_empty()).collect();
    let count = u32::try_from(words.len()).map_err(|_| "word list too long")?;
    // Rejection sampling keeps every word equally likely.
    let limit = u32::MAX - u32::MAX % count;
    let mut chosen = Vec::new();
    while chosen.len() < 3 {
        let mut bytes = [0; 4];
        getrandom::fill(&mut bytes).map_err(|error| format!("no randomness: {error}"))?;
        let number = u32::from_ne_bytes(bytes);
        if number < limit {
            chosen.push(words[(number % count) as usize]);
        }
    }
    Ok(chosen.join(" "))
}

/// This machine's id, kept in the state directory so that other machines
/// recognise it after a restart: windows waiting for it are then cleared up
/// instead of waiting for good. One per port, as instances on one machine
/// (when trying things out) each listen on their own.
fn machine_id(port: u16) -> PeerId {
    let path = state_path(port, "machine");
    let kept = std::fs::read_to_string(&path).ok().and_then(|text| PeerId::from_str_radix(text.trim(), 16).ok());
    if let Some(machine) = kept.filter(|machine| *machine != 0) {
        return machine;
    }
    let machine = tileception_handoff::random_id();
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, format!("{machine:016x}\n")));
    if let Err(error) = written {
        tracing::warn!("handoff: cannot keep this machine's id in {}: {error}", path.display());
    }
    machine
}

/// A file of handoff's in the state directory, one per port.
fn state_path(port: u16, what: &str) -> std::path::PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"))
        .join(format!("tileception/handoff-{what}-{port}"))
}

/// What other machines call this one when the config does not say.
fn host_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Tileception".into())
}

impl Tileception {
    /// Starts (or restarts) sharing as configured.
    pub fn start_handoff(&mut self) {
        self.stop_handoff();
        let config = self.config.file.handoff.clone();
        if !config.enabled {
            return;
        }
        let Some(passphrase) = config.passphrase.filter(|passphrase| !passphrase.trim().is_empty()) else {
            tracing::warn!("handoff: enabled without a passphrase; not sharing");
            return;
        };
        if passphrase.chars().count() < 12 {
            tracing::warn!("handoff: the passphrase is short; several random words are much harder to guess");
        }
        // Network readers wait here when the compositor is busy, instead of
        // accumulating decoded pictures and transfers without a bound.
        let (sender, receiver) = channel::sync_channel::<Event>(128);
        let token = self.loop_handle.insert_source(receiver, |event, _, state| {
            if let channel::Event::Msg(event) = event {
                state.handoff_event(event);
            }
        });
        let token = match token {
            Ok(token) => token,
            Err(error) => return tracing::error!("handoff: {error}"),
        };
        let sender = Mutex::new(sender);
        self.handoff.codec = match Codec::load() {
            Ok(codec) => {
                tracing::info!("handoff: video goes through OpenH264 {}", codec.version());
                Some(codec)
            }
            Err(error) => {
                tracing::info!("handoff: windows are shared without video compression: {error}");
                None
            }
        };
        let features = Features::MIRROR.with(Features::SCREEN).with(Features::NUM_LOCK);
        let features = if self.handoff.codec.is_some() { features.with(Features::VIDEO) } else { features };
        let web = config.web.then(|| WebSettings { port: config.port, clients: state_path(config.port, "browsers") });
        let settings = Settings {
            name: config.name.unwrap_or_else(host_name),
            passphrase: Zeroizing::new(passphrase),
            port: config.port,
            peers: config.peers,
            discovery: config.discovery,
            machine: Some(machine_id(config.port)),
            features,
            web,
        };
        let started = Service::start(settings, move |event| {
            let _ = sender.lock().unwrap_or_else(std::sync::PoisonError::into_inner).send(event);
        });
        match started {
            Ok(service) => {
                tracing::info!("handoff: listening on port {}", service.port());
                if let Some(port) = service.web_port() {
                    tracing::info!("handoff: browsers may connect on UDP port {port}");
                }
                // Browsers stopped before stay so, until this user allows them.
                let stopped = service.web_clients().into_iter().filter(|client| client.stopped);
                self.handoff.prompt.dismissed.extend(stopped.map(|client| client.peer));
                self.handoff.service = Some(service);
                self.handoff.token = Some(token);
            }
            Err(error) => {
                tracing::warn!("handoff: cannot listen on port {}: {error}", config.port);
                self.loop_handle.remove(token);
            }
        }
    }

    /// Ends all sharing: input comes home, other machines' input and
    /// clipboards are let go.
    pub fn stop_handoff(&mut self) {
        if self.handoff.forwarding.is_some() {
            self.stop_forwarding(forward::Back::Home);
        }
        let peers: Vec<PeerId> = self.handoff.peers.keys().copied().collect();
        for peer in peers {
            self.withdraw_stop_extending(peer);
            self.stop_watch(peer, false);
            self.forget_input(peer);
            self.clipboard_peer_gone(peer);
            self.drags_peer_gone(peer);
            self.windows_peer_gone(peer);
        }
        for peer in self.handoff.screens.peers() {
            self.drop_browser_screen(peer);
        }
        // Still connected until the service ends below, which reports none
        // of them as disconnected.
        self.handoff.screens.forget_sizes();
        // Including windows still waiting for a machine that went away.
        self.reclaim_windows(None);
        for peer in self.handoff.windows.mirrored_peers() {
            if let Some(window) = self.handoff.windows.mirror_of(peer) {
                self.drop_remote(window);
            }
        }
        let waiting: Vec<PeerId> = self.handoff.windows.remote.values().map(|remote| remote.peer).collect();
        for peer in waiting {
            self.windows_peer_gone(peer);
        }
        self.handoff.peers.clear();
        self.handoff.prompt = prompt::Prompt::default();
        self.handoff.service = None;
        self.handoff.codec = None;
        if let Some(pairing) = self.handoff.pairing.take() {
            self.close_local_notification(pairing.notification);
        }
        if let Some(token) = self.handoff.token.take() {
            self.loop_handle.remove(token);
        }
    }

    /// After a config reload.
    pub fn apply_handoff_config(&mut self, old: &HandoffConfig) {
        if *old != self.config.file.handoff {
            self.start_handoff();
        }
    }

    fn handoff_event(&mut self, event: Event) {
        match event {
            Event::Incompatible { address, name, protocol } => {
                if self.handoff.incompatible.insert(name.clone(), protocol) != Some(protocol) {
                    let summary = format!("{name} is running a different Tileception version");
                    let body = format!(
                        "It uses handoff protocol {protocol}, while this computer uses {}. Update both machines \
                         to the same version to share.",
                        tileception_handoff::PROTOCOL
                    );
                    tracing::warn!("handoff: {name} at {address} speaks protocol {protocol}");
                    self.notify_locally(&summary, &body, Urgency::Normal);
                }
            }
            Event::Connected { peer, name, features, browser, .. } => {
                self.handoff.incompatible.remove(&name);
                // A new connection is told everything again.
                self.handoff.edges.forget(peer);
                self.keymap_peer_gone(peer);
                // A new connection asks again, unless this user said no.
                let entry = self.handoff.peers.entry(peer).or_insert(Peer {
                    name: name.clone(),
                    link: Link::Dismissed,
                    features,
                    browser,
                });
                entry.name = name;
                entry.features = features;
                entry.browser = browser;
                let asking = entry.link != Link::Dismissed || !self.handoff.prompt.dismissed.contains(&peer);
                // Prompt the local user before mirroring if the browser lacks approval.
                let mirror =
                    browser && asking && self.handoff.service.as_ref().is_some_and(|service| service.web_mirrors(peer));
                if mirror && !self.handoff.watches.may_mirror(peer) {
                    self.ask_before_mirroring(peer);
                    return;
                }
                if mirror {
                    // A new connection: its picture starts over.
                    self.stop_watch(peer, false);
                    self.set_browser_mirror(peer, true);
                    self.schedule_render();
                    return;
                }
                if asking {
                    entry.link = Link::Asking { ours: None, theirs: false };
                } else if browser {
                    // Its page says so, and this user may allow it again.
                    self.handoff.send(peer, Message::Dismissed);
                    self.offer_retry(peer);
                }
                if let Some(edge) = self.handoff.browser_edges.get(&peer).cloned().filter(|_| browser && asking)
                    && let Err(error) = self.place_peer(peer, edge)
                {
                    tracing::info!("handoff: {peer:016x} cannot go back to its edge: {error}");
                }
            }
            Event::Received { peer, message } => self.handoff_message(peer, message),
            Event::Disconnected { peer } => {
                self.handoff.watches.left(peer);
                self.stop_watch(peer, false);
                self.withdraw_retry(peer);
                if self.handoff.forwarding == Some(peer) {
                    self.stop_forwarding(forward::Back::Gone);
                }
                self.forget_input(peer);
                self.clipboard_peer_gone(peer);
                self.drags_peer_gone(peer);
                self.windows_peer_lost(peer);
                self.browser_screen_lost(peer);
                if !self.handoff.screens.has(peer) {
                    self.handoff.screens.forget_size(peer);
                    self.withdraw_stop_extending(peer);
                }
                self.handoff.edges.forget(peer);
                self.keymap_peer_gone(peer);
                if !self.handoff.prompt.dismissed.contains(&peer) {
                    self.handoff.peers.remove(&peer);
                }
            }
            Event::Refused { .. } => {}
            Event::PairCode { name, code } => {
                if let Some(old) = self.handoff.pairing.take() {
                    self.close_local_notification(old.notification);
                }
                self.handoff.pairing = Some(Pairing { notification: 0, name, code, mirror: false });
                self.show_pairing();
            }
            Event::PairEnded => {
                if let Some(pairing) = self.handoff.pairing.take() {
                    self.close_local_notification(pairing.notification);
                }
            }
            Event::Paired { peer, name } => {
                // Entering the pairing code approves mirroring on the first connection.
                self.handoff.watches.allow(peer, false);
                let body = "It can connect from now on. To remove it, choose Forget in Settings > Sharing.";
                self.notify_locally(&format!("Paired with {name}"), body, Urgency::Normal);
            }
        }
        self.schedule_render();
    }

    /// The notification with the code of the browser waiting to pair, and
    /// a button that switches how it is to share.
    fn show_pairing(&mut self) {
        let Some(pairing) = self.handoff.pairing.as_ref() else { return };
        let (name, code, mirror) = (pairing.name.clone(), pairing.code.clone(), pairing.mirror);
        self.close_local_notification(pairing.notification);
        let summary = format!("Pairing code: {} {}", &code[..3.min(code.len())], &code[3.min(code.len())..]);
        let sharing = if mirror {
            "It will mirror this screen and can use its pointer and keyboard."
        } else {
            "It will extend this screen: you place it at an edge."
        };
        let body = format!(
            "{name} asks to connect to this computer. To allow it, type this code there. {sharing} If you did not \
             ask for this, ignore it."
        );
        let switch = if mirror { "Extend instead" } else { "Mirror instead" };
        let command = crate::commands::Command::Handoff(HandoffCommand::Pairing(!mirror));
        let buttons = vec![(switch, Some(command)), ("Ignore", None)];
        let notification = self.notify_locally_with(&summary, &body, Urgency::Critical, buttons);
        if let Some(pairing) = self.handoff.pairing.as_mut() {
            pairing.notification = notification;
        }
    }

    fn handoff_message(&mut self, peer: PeerId, message: Message) {
        let session_locked = self.is_locked();
        let Some(entry) = self.handoff.peers.get_mut(&peer) else { return };
        match message {
            Message::Arranged => match &mut entry.link {
                Link::Asking { ours, theirs } => {
                    *theirs = true;
                    if let Some(edge) = ours.take() {
                        entry.link = Link::Linked { edge, paused: None };
                        self.linked(peer);
                    }
                }
                // A browser says this whenever it connects, so it asks nothing.
                Link::Dismissed if entry.browser => {}
                Link::Dismissed => {
                    // The other user placed this machine: that is asking again.
                    self.handoff.prompt.dismissed.remove(&peer);
                    entry.link = Link::Asking { ours: None, theirs: true };
                }
                Link::Linked { .. } | Link::Mirror => {}
            },
            Message::Dismissed => {
                entry.link = Link::Dismissed;
                self.handoff.prompt.dismissed.insert(peer);
                self.unlink(peer);
                self.windows_peer_gone(peer);
                self.drop_browser_screen(peer);
                self.handoff.edges.forget(peer);
            }
            Message::Mirror { wanted } => self.mirror_asked(peer, wanted),
            Message::Paused => {
                if let Link::Linked { paused, .. } = &mut entry.link
                    && paused.is_none()
                {
                    *paused = Some(Pause::Theirs);
                }
                self.unlink(peer);
                self.pause_streams(Some(peer));
            }
            Message::Resumed => {
                // Still paused from here: locked now, or locked before and
                // not yet resumed for this machine. A lock that paused
                // nobody leaves nothing to wait for.
                let ours = matches!(entry.link, Link::Linked { paused: Some(Pause::Ours), .. });
                if session_locked || ours {
                    self.handoff.send(peer, Message::Paused);
                } else if let Link::Linked { paused, .. } = &mut entry.link {
                    *paused = None;
                }
            }
            Message::Enter { along } => self.remote_enter(peer, along),
            Message::Return { along } => {
                if self.handoff.forwarding == Some(peer) {
                    self.stop_forwarding(forward::Back::Return(along));
                }
            }
            Message::Leave => {
                self.forget_input(peer);
                self.handoff.away = true;
                // Its keys stop coming: a pick it was making here ends.
                self.cancel_colour_pick();
                self.hand_over_shot();
            }
            // Only right after the pointer arrived here from that machine.
            Message::PickColour => {
                if self.handoff.forwarding.is_none() && !self.handoff.away && self.handoff.active_edge(peer).is_some() {
                    self.pick_colour();
                }
            }
            Message::Motion { right, down } => self.remote_motion(peer, right, down),
            Message::Button { button, pressed } => self.remote_button(peer, button, pressed),
            Message::Scroll(scroll) => self.remote_scroll(peer, scroll),
            Message::Key { key, pressed } => self.remote_key(peer, key, pressed),
            Message::CarriedModifiers { keys } => {
                for key in keys {
                    self.remote_key(peer, key, true);
                }
                // Crossing while a modifier is held is not a fresh tap.
                // Ordinary Key presses after arrival still arm tap bindings.
                self.tap_armed = None;
            }
            Message::Selection { target, version, mime_types } => {
                self.remote_selection(peer, target, version, mime_types);
            }
            Message::Fetch { request, target, version, mime_type } => {
                self.serve_fetch(peer, request, target, version, mime_type);
            }
            Message::FetchFiles { request, target, version } => self.serve_fetch_files(peer, request, target, version),
            Message::Data { request, bytes } => {
                if self.handoff.files.receives(peer, request) {
                    self.handoff.files.data(peer, request, bytes);
                } else {
                    self.handoff.clipboard.data(peer, request, bytes);
                }
            }
            Message::DataEnd { request, failed } => {
                if self.handoff.files.receives(peer, request) {
                    self.handoff.files.end(peer, request, failed);
                } else {
                    self.handoff.clipboard.end(peer, request, failed);
                }
            }
            message @ (Message::DragStart { .. }
            | Message::DragFetch { .. }
            | Message::DragFiles { .. }
            | Message::DragFile { .. }
            | Message::DragLink { .. }
            | Message::DragEnd { .. }
            | Message::DragUpdate { .. }) => self.drag_message(peer, message),
            Message::Span { length } => self.peer_span(peer, length),
            Message::Keymap(keymap) => self.peer_keymap(peer, keymap),
            Message::NumLock { enabled } => self.peer_num_lock(peer, enabled),
            // Its screen here is a real one.
            Message::ScreenSize { .. } if entry.browser && entry.features.has(Features::SCREEN) => {}
            Message::ScreenSize { width, height } => {
                let room = tileception_handoff::Room {
                    left: 0,
                    top: 0,
                    width: width.min(16384) as i32,
                    height: height.min(16384) as i32,
                };
                self.peer_screen(peer, room);
            }
            message => {
                if let Some(message) = self.watch_message(peer, message) {
                    self.window_message(peer, message);
                }
            }
        }
    }

    fn linked(&mut self, peer: PeerId) {
        let Some(entry) = self.handoff.peers.get(&peer) else { return };
        let Link::Linked { edge, .. } = &entry.link else { return };
        if self.becomes_screen(peer) {
            let edge = edge.clone();
            tracing::info!("handoff: linked with {} at {} {}", entry.name, edge.output, edge.side.name());
            self.link_browser_screen(peer, edge);
            return;
        }
        let body =
            format!("Move the pointer past the {} edge of {} to use {}.", edge.side.name(), edge.output, entry.name);
        let summary = format!("Sharing with {}", entry.name);
        if entry.browser {
            self.handoff.browser_edges.insert(peer, edge.clone());
        }
        // A browser has no edges to choose, so it is told where it is.
        let placed = entry.browser.then_some(match edge.side {
            Side::Left => tileception_handoff::Side::Left,
            Side::Right => tileception_handoff::Side::Right,
            Side::Top => tileception_handoff::Side::Top,
            Side::Bottom => tileception_handoff::Side::Bottom,
        });
        tracing::info!("handoff: linked with {} at {} {}", entry.name, edge.output, edge.side.name());
        self.notify_locally(&summary, &body, Urgency::Normal);
        // Older X programs learn the X screen's size once, as they start:
        // the stand-in for that machine's screen is there from linking on.
        // The room windows have, below the bar, as `Room` measures it.
        let screen = self.usable_rect();
        self.handoff.send(
            peer,
            Message::ScreenSize { width: screen.w.round().max(1.0) as u32, height: screen.h.round().max(1.0) as u32 },
        );
        if let Some(side) = placed {
            self.handoff.send(peer, Message::Placed { side });
        }
        // Where the pointer crosses, and what keys from here mean.
        self.handoff.edges.retell(peer);
        self.share_edges();
        self.tell_keymap(peer);
        self.resume_windows(peer);
    }

    /// Stops input from and to a machine, keeping the link itself.
    fn unlink(&mut self, peer: PeerId) {
        if self.handoff.forwarding == Some(peer) {
            self.stop_forwarding(forward::Back::Gone);
        }
        self.drags_peer_gone(peer);
        self.forget_input(peer);
    }

    /// Called whenever the session locks or unlocks.
    pub fn handoff_lock_changed(&mut self) {
        // A browser that shows a screen of this machine goes dark with the
        // others, and comes back with them.
        let dark = self.is_locked();
        for peer in self.handoff.watches.by_peer.keys().copied().collect::<Vec<_>>() {
            if self.handoff.peers.get(&peer).is_some_and(|entry| entry.features.has(Features::SCREEN) && entry.browser)
            {
                self.handoff.send(peer, if dark { Message::Paused } else { Message::Resumed });
            }
        }
        if !dark {
            // Unlocking leaves sharing paused; the card offers to resume.
            return;
        }
        // The lock screen needs the mouse and keyboard where it is seen.
        self.mouse_comes_home();
        if self.handoff.forwarding.is_some() {
            self.stop_forwarding(forward::Back::Home);
        }
        let peers: Vec<PeerId> = self.handoff.peers.keys().copied().collect();
        for peer in peers {
            self.drags_peer_gone(peer);
            self.forget_input(peer);
            self.forget_touches(peer);
            if self.handoff.screens.has(peer) {
                continue;
            }
            if let Some(Peer { link: Link::Linked { paused, .. }, .. }) = self.handoff.peers.get_mut(&peer) {
                *paused = Some(Pause::Ours);
                self.handoff.send(peer, Message::Paused);
            }
        }
        // Restore the local keyboard after releasing remote keys with their own
        // layout and locks.
        self.lock_screen_types_here();
        self.handoff.clipboard.fail_all();
        self.pause_streams(None);
        self.pause_watches();
        self.handoff.hold_pictures(true);
    }

    fn handoff_resume(&mut self) -> Result<(), String> {
        if self.is_locked() {
            return Err("the session is locked".into());
        }
        let mut resumed = false;
        for (peer, entry) in &mut self.handoff.peers {
            if let Link::Linked { paused: paused @ Some(Pause::Ours), .. } = &mut entry.link {
                *paused = None;
                self.handoff.service.as_ref().map(|service| service.send(*peer, Message::Resumed));
                resumed = true;
            }
        }
        self.schedule_render();
        if resumed { Ok(()) } else { Err("nothing is paused".into()) }
    }

    pub(crate) fn place_peer(&mut self, peer: PeerId, edge: Edge) -> Result<(), String> {
        let Some(output) = self.output_named(&edge.output) else {
            return Err(format!("unknown output {:?}", edge.output));
        };
        if browser_screen::is_browser_screen(&output) {
            return Err("that is another browser's screen; choose one of this machine".into());
        }
        if self.handoff.edge_taken(&edge.output, edge.side) {
            return Err("another machine is at that edge".into());
        }
        // Its own screen may still stand there, waiting for it.
        if !self.handoff.screens.has(peer) && self.edge_span(&edge.output, edge.side).is_none() {
            return Err("other screens of this machine cover that edge".into());
        }
        let entry = self.handoff.peers.get(&peer).ok_or("that machine is gone")?;
        let theirs = match &entry.link {
            Link::Asking { theirs, .. } => *theirs,
            // A browser has no edges to choose, so nothing more comes from it.
            Link::Dismissed => entry.browser,
            Link::Linked { .. } => return Err("already sharing with that machine".into()),
            Link::Mirror => return Err("it shows this screen; switch it to extend first".into()),
        };
        self.set_dismissed(peer, false);
        // A dismissed peer is kept while it is away: nothing to link with yet.
        let theirs = self.handoff.send(peer, Message::Arranged) && theirs;
        if let Some(entry) = self.handoff.peers.get_mut(&peer) {
            entry.link = if theirs {
                Link::Linked { edge, paused: None }
            } else {
                Link::Asking { ours: Some(edge), theirs: false }
            };
        }
        if theirs {
            self.linked(peer);
        }
        self.schedule_render();
        Ok(())
    }

    /// Keeps that this user said no to a peer, or took it back; for a
    /// browser also across restarts.
    fn set_dismissed(&mut self, peer: PeerId, dismissed: bool) {
        if dismissed {
            self.handoff.prompt.dismissed.insert(peer);
        } else {
            self.handoff.prompt.dismissed.remove(&peer);
            self.withdraw_retry(peer);
        }
        if let Some(service) = &self.handoff.service {
            service.set_web_stopped(peer, dismissed);
        }
    }

    pub(crate) fn dismiss_peer(&mut self, peer: PeerId) {
        self.handoff.browser_edges.remove(&peer);
        if let Some(entry) = self.handoff.peers.get_mut(&peer) {
            entry.link = Link::Dismissed;
        }
        self.set_dismissed(peer, true);
        self.handoff.send(peer, Message::Dismissed);
        self.unlink(peer);
        self.windows_peer_gone(peer);
        // Showing screens is apart from the edges, except for a browser,
        // whose only link is mirroring. A retained screen also identifies
        // a disconnected browser.
        if self.handoff.screens.has(peer) || self.handoff.peers.get(&peer).is_some_and(|entry| entry.browser) {
            self.stop_watch(peer, true);
            self.drop_browser_screen(peer);
        }
        self.schedule_render();
    }

    /// Takes back that this user declined or stopped these peers. A browser
    /// paired to mirror is shown the screen again; any other is asked about
    /// its edge.
    pub(crate) fn retry_peers(&mut self, peers: &[PeerId]) {
        for &peer in peers {
            self.set_dismissed(peer, false);
            if !self.handoff.connected(peer) {
                // Wait for the peer to reconnect. If it is a browser set to
                // mirror, approve mirroring for its next connection.
                if self.handoff.service.as_ref().is_some_and(|service| service.web_mirrors(peer)) {
                    self.handoff.watches.allow(peer, false);
                }
                self.handoff.peers.remove(&peer);
                continue;
            }
            let Some(entry) = self.handoff.peers.get_mut(&peer) else { continue };
            if entry.link != Link::Dismissed {
                continue;
            }
            let browser = entry.browser;
            entry.link = Link::Asking { ours: None, theirs: browser };
            if !browser {
                continue;
            }
            if self.handoff.service.as_ref().is_some_and(|service| service.web_mirrors(peer)) {
                self.handoff.watches.allow(peer, true);
                self.set_browser_mirror(peer, true);
            } else {
                // Its page stops saying that sharing was stopped.
                self.handoff.send(peer, Message::Arranged);
            }
        }
        self.schedule_render();
    }

    /// Unpairs a browser, connected or not.
    pub(crate) fn forget_browser(&mut self, peer: PeerId) -> Result<(), String> {
        let service = self.handoff.service.as_ref().ok_or("handoff is off")?;
        service.forget_web_client(peer).map_err(|error| {
            format!(
                "It is disconnected, but the list of paired browsers could not be saved ({error}): it may connect \
                 again after handoff restarts"
            )
        })?;
        self.handoff.prompt.dismissed.remove(&peer);
        self.withdraw_retry(peer);
        self.drop_browser_screen(peer);
        self.handoff.screens.forget_size(peer);
        // Connected, it goes once its connection ends.
        if !self.handoff.send(peer, Message::Dismissed) {
            self.handoff.peers.remove(&peer);
        }
        self.schedule_render();
        Ok(())
    }

    pub fn handoff_command(&mut self, command: HandoffCommand) -> Result<String, String> {
        match command {
            HandoffCommand::Status => return Ok(self.handoff_status()),
            HandoffCommand::Edge { peer, output, side } => {
                let peer = self.handoff.find(peer.as_deref())?;
                self.place_peer(peer, Edge { output, side })?;
            }
            HandoffCommand::Dismiss(name) => {
                let peer = self.handoff.find(name.as_deref())?;
                self.dismiss_peer(peer);
            }
            HandoffCommand::Retry(Some(name)) => {
                let peer = self.handoff.find(Some(&name))?;
                self.retry_peers(&[peer]);
            }
            HandoffCommand::Retry(None) => {
                let peers: Vec<PeerId> = self.handoff.prompt.dismissed.iter().copied().collect();
                self.retry_peers(&peers);
            }
            HandoffCommand::Resume => self.handoff_resume()?,
            HandoffCommand::Home => {
                if self.mouse_comes_home() {
                    return Ok(String::new());
                }
                if self.handoff.forwarding.is_none() {
                    return Err("input is already here".into());
                }
                self.stop_forwarding(forward::Back::Home);
            }
            HandoffCommand::Browsers => return Ok(self.handoff_browsers()),
            HandoffCommand::Forget(name) => {
                let service = self.handoff.service.as_ref().ok_or("handoff is off")?;
                let client = service
                    .web_clients()
                    .into_iter()
                    .find(|client| client.name.eq_ignore_ascii_case(&name) || format!("{:016x}", client.peer) == name)
                    .ok_or_else(|| format!("no paired browser called {name:?}"))?;
                self.forget_browser(client.peer)?;
            }
            HandoffCommand::Mirror(machine) => {
                let peer = self.handoff.find_machine(machine.as_deref())?;
                self.mirror_peer(peer)?;
            }
            HandoffCommand::Unmirror(machine) => {
                let peer = match machine {
                    Some(name) => self.handoff.find(Some(&name))?,
                    None => {
                        self.handoff.windows.mirrored_peers().into_iter().next().ok_or("no screen is shown here")?
                    }
                };
                self.unmirror_peer(peer)?;
            }
            HandoffCommand::Unwatch(name) => {
                let peer = name.map(|name| self.handoff.find_viewer(&name)).transpose()?;
                self.unwatch(peer)?;
            }
            HandoffCommand::Mode { browser, mirror } => {
                let service = self.handoff.service.as_ref().ok_or("handoff is off")?;
                let client = service
                    .web_clients()
                    .into_iter()
                    .find(|client| {
                        client.name.eq_ignore_ascii_case(&browser) || format!("{:016x}", client.peer) == browser
                    })
                    .ok_or_else(|| format!("no paired browser called {browser:?}"))?;
                if mirror {
                    self.handoff.watches.allow(client.peer, self.handoff.connected(client.peer));
                }
                self.switch_browser_mirror(client.peer, mirror);
            }
            HandoffCommand::Pairing(mirror) => {
                let pairing = self.handoff.pairing.as_mut().ok_or("no browser is pairing")?;
                pairing.mirror = mirror;
                if let Some(service) = &self.handoff.service {
                    service.set_pairing_mirror(mirror);
                }
                self.show_pairing();
            }
            HandoffCommand::Reclaim(machine) => {
                if self.reclaim_windows(machine.as_deref()) == 0 {
                    return Err(match machine {
                        Some(machine) => format!("no window of this machine is on {machine}"),
                        None => "no window of this machine is on another".into(),
                    });
                }
            }
        }
        Ok(String::new())
    }

    fn handoff_browsers(&self) -> String {
        let Some(service) = &self.handoff.service else { return "handoff is off\n".into() };
        if !cfg!(feature = "handoff-web") {
            return "Browser handoff requires a build with the `handoff-web` feature.\n".into();
        }
        let Some(port) = service.web_port() else { return "browsers are disabled ([handoff] web = false)\n".into() };
        let mut list = format!("browsers connect on UDP port {port}\n");
        for client in service.web_clients() {
            let connected = if self.handoff.peers.contains_key(&client.peer) { " (connected)" } else { "" };
            let mode = if client.mirror { "mirrors" } else { "extends" };
            let stopped = if client.stopped { ", stopped here" } else { "" };
            list.push_str(&format!("{} {:016x} {mode}{stopped}{connected}\n", client.name, client.peer));
        }
        list
    }

    fn handoff_status(&self) -> String {
        if self.handoff.service.is_none() {
            return "handoff is off\n".into();
        }
        let mut status = String::new();
        if let Some(service) = &self.handoff.service {
            status.push_str(&format!("listening on port {}\n", service.port()));
            if let Some(port) = service.web_port() {
                status.push_str(&format!("browsers on UDP port {port}\n"));
            }
        }
        match &self.handoff.codec {
            Some(codec) => status.push_str(&format!("video: OpenH264 {}\n", codec.version())),
            None => status.push_str("video: off (libopenh264 was not found), windows are shared as tiles\n"),
        }
        for (peer, entry) in &self.handoff.peers {
            let state = match &entry.link {
                Link::Asking { ours: None, .. } => "asking".to_string(),
                Link::Asking { ours: Some(edge), .. } => {
                    format!("waiting (placed at {} {})", edge.output, edge.side.name())
                }
                Link::Linked { edge, paused } => format!(
                    "linked at {} {}{}",
                    edge.output,
                    edge.side.name(),
                    match paused {
                        None => "",
                        Some(Pause::Ours) => " (paused here)",
                        Some(Pause::Theirs) => " (paused there)",
                    }
                ),
                Link::Dismissed => "dismissed".to_string(),
                Link::Mirror => "mirrors this screen".to_string(),
            };
            let input = if self.handoff.forwarding == Some(*peer) { ", has this machine's input" } else { "" };
            let video = if entry.features.has(Features::VIDEO) { "" } else { ", takes no video" };
            let browser = if entry.browser { ", a browser" } else { "" };
            let watching = match self.handoff.watches.by_peer.get(peer) {
                Some(watch) if self.handoff.screens.is_of(*peer, &watch.output) => {
                    format!(", is the screen {}; {}", watch.output, watch.health())
                }
                Some(watch) => format!(", watches {}; {}", watch.output, watch.health()),
                None => String::new(),
            };
            let shown = if self.handoff.windows.mirror_of(*peer).is_some() { ", its screen is shown here" } else { "" };
            status.push_str(&format!("{} {peer:016x} {state}{input}{video}{browser}{watching}{shown}\n", entry.name));
        }
        for (name, protocol) in &self.handoff.incompatible {
            status.push_str(&format!(
                "{name} runs a different Tileception (protocol {protocol}, this one {})\n",
                tileception_handoff::PROTOCOL
            ));
        }
        for line in self.windows_status() {
            status.push_str(&line);
            status.push('\n');
        }
        status
    }
}

/// A screen in the shared desktop's logical coordinates.
pub(crate) fn output_bounds(output: &smithay::output::Output) -> Option<tileception_core::Rect> {
    let mode = output.current_mode()?;
    let origin = output.current_location();
    let size = output
        .current_transform()
        .transform_size(mode.size.to_f64().to_logical(output.current_scale().fractional_scale()));
    Some(tileception_core::Rect::new(f64::from(origin.x), f64::from(origin.y), size.w, size.h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_is_shown_only_when_asked_for_and_never_a_browser_s() {
        use tileception_handoff::MIRROR;
        let mut handoff = Handoff::default();
        for (peer, browser) in [(1, false), (2, true)] {
            let edge = Edge { output: "eDP-1".into(), side: Side::Left };
            let link = Link::Linked { edge, paused: None };
            handoff.peers.insert(peer, Peer { name: String::new(), link, features: Features::MIRROR, browser });
        }
        // A linked machine's windows come; its screen not by itself.
        assert!(handoff.shows(1, 7) && !handoff.shows(1, MIRROR));
        assert!(!handoff.shows(2, 7) && !handoff.shows(2, MIRROR));
        handoff.windows.screens_asked.extend([1, 2, 3]);
        assert!(handoff.shows(1, MIRROR) && !handoff.shows(2, MIRROR) && !handoff.shows(3, MIRROR));
    }

    #[test]
    fn only_a_linked_browser_extends_this_desktop() {
        let mut handoff = Handoff::default();
        let edge = Edge { output: "eDP-1".into(), side: Side::Left };
        let linked = |paused| Link::Linked { edge: edge.clone(), paused };
        let links = [
            (1, linked(None), true),
            (2, linked(Some(Pause::Ours)), true),
            (3, Link::Mirror, true),
            (4, Link::Dismissed, true),
            (5, Link::Asking { ours: Some(edge.clone()), theirs: false }, true),
            // A linked machine also occupies an edge.
            (6, linked(None), false),
        ];
        for (peer, link, browser) in links {
            let name = format!("browser {peer}");
            handoff.peers.insert(peer, Peer { name, link, features: Features::MIRROR, browser });
        }
        assert_eq!(handoff.extending(), [(1, "browser 1".into()), (2, "browser 2".into())]);
    }

    #[test]
    fn suggestions_are_three_listed_words() {
        assert_eq!(WORDS.lines().count(), 7776);
        let phrase = suggest_passphrase().expect("randomness");
        let words: Vec<&str> = phrase.split(' ').collect();
        assert_eq!(words.len(), 3);
        assert!(words.iter().all(|word| WORDS.lines().any(|listed| listed == *word)));
    }

    #[test]
    fn commands_parse() {
        assert_eq!(parse(&[]), Ok(HandoffCommand::Status));
        assert_eq!(
            parse(&["edge", "HDMI-A-1", "left"]),
            Ok(HandoffCommand::Edge { peer: None, output: "HDMI-A-1".into(), side: Side::Left })
        );
        assert_eq!(
            parse(&["edge", "laptop", "eDP-1", "top"]),
            Ok(HandoffCommand::Edge { peer: Some("laptop".into()), output: "eDP-1".into(), side: Side::Top })
        );
        assert!(parse(&["edge", "eDP-1", "middle"]).is_err());
        assert_eq!(parse(&["dismiss", "laptop"]), Ok(HandoffCommand::Dismiss(Some("laptop".into()))));
        assert_eq!(parse(&["home"]), Ok(HandoffCommand::Home));
        assert_eq!(parse(&["reclaim"]), Ok(HandoffCommand::Reclaim(None)));
        assert_eq!(
            parse(&["reclaim", "Robin's", "laptop"]),
            Ok(HandoffCommand::Reclaim(Some("Robin's laptop".into())))
        );
        assert_eq!(parse(&["mirror", "big", "desk"]), Ok(HandoffCommand::Mirror(Some("big desk".into()))));
        assert_eq!(parse(&["unwatch"]), Ok(HandoffCommand::Unwatch(None)));
        assert_eq!(
            parse(&["mode", "Chrome", "on", "Android", "mirror"]),
            Ok(HandoffCommand::Mode { browser: "Chrome on Android".into(), mirror: true })
        );
        assert!(parse(&["mode", "Chrome", "sideways"]).is_err());
        assert_eq!(parse(&["pairing", "extend"]), Ok(HandoffCommand::Pairing(false)));
    }
}
