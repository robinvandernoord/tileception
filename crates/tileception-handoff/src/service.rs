//! Connections to other machines, off the compositor thread.
//!
//! A listener takes connections, a dialler keeps trying the machines it knows
//! of (from mDNS and from the config), and every secured connection gets a
//! reader and a writer thread. When two machines dial each other at once, the
//! connection dialled by the machine with the lower id is the one kept.
//!
//! Browsers come in over WebTransport (`bridge`) instead, with a key of
//! their own from pairing (`web`), and are peers like machines once their
//! handshake is done. They are never dialled.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{self, Read, Write},
    net::{IpAddr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use zeroize::Zeroizing;

use crate::{
    secure::{self, Channel, Hello},
    web::{self, ClientId, Paired},
    wire::{Features, Frame, Message, PROTOCOL},
};

pub type PeerId = u64;

/// The port both machines listen on unless the config says otherwise.
pub const DEFAULT_PORT: u16 = 24850;

const SERVICE_TYPE: &str = "_tileception._tcp.local.";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const PING_EVERY: Duration = Duration::from_secs(2);
/// Silence for this long means the other machine is gone (or asleep).
const SILENCE: Duration = Duration::from_secs(7);
/// The same for a browser. Its pings come from the page, which a phone stops
/// for a while when another app is in front or the page is busy, and its
/// Wi-Fi sleeps and roams: shorter gaps must not end the connection.
const BROWSER_SILENCE: Duration = Duration::from_secs(20);
/// Silence this long, though shorter than the limit, is worth a line in the
/// log when the other side is heard again.
const GAP_NOTED: Duration = Duration::from_secs(4);
const DIAL_EVERY: Duration = Duration::from_secs(3);
const FIRST_BACKOFF: Duration = Duration::from_secs(5);
const LONGEST_BACKOFF: Duration = Duration::from_secs(300);
/// Failed handshakes allowed per minute, all callers together. Each one is a
/// guess at the passphrase.
const FAILURES_PER_MINUTE: usize = 6;
/// How long a pairing code shown on the machine is good for.
const PAIRING: Duration = Duration::from_secs(120);

pub struct Settings {
    /// What the other machines call this one.
    pub name: String,
    pub passphrase: Zeroizing<String>,
    pub port: u16,
    /// Fixed addresses (`host` or `host:port`) for networks without mDNS.
    pub peers: Vec<String>,
    /// Announce and look for machines with mDNS.
    pub discovery: bool,
    /// This machine's id, kept between runs so others recognise it after a
    /// restart; a fresh one when not given.
    pub machine: Option<PeerId>,
    /// What this machine can do beyond the protocol's basics.
    pub features: Features,
    /// Let browsers connect, and where.
    pub web: Option<WebSettings>,
}

/// Browsers as clients.
pub struct WebSettings {
    /// The UDP port for WebTransport.
    pub port: u16,
    /// Where the paired browsers are kept.
    pub clients: PathBuf,
}

/// A paired browser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebClient {
    /// Its id among the peers.
    pub peer: PeerId,
    pub name: String,
    /// It shows this machine's screen (mirrors it) instead of extending it.
    pub mirror: bool,
    /// This machine's user ended sharing with it: it shares nothing, also
    /// when it connects again, until they take that back.
    pub stopped: bool,
    key: ClientId,
    secret: Zeroizing<[u8; web::SECRET]>,
}

#[derive(Debug)]
pub enum Event {
    /// A machine with the same passphrase is connected.
    Connected {
        peer: PeerId,
        name: String,
        address: SocketAddr,
        /// What it said it can do; nothing for a machine that does not say.
        features: Features,
        /// A browser, not a machine.
        browser: bool,
    },
    Received {
        peer: PeerId,
        message: Message,
    },
    Disconnected {
        peer: PeerId,
    },
    /// A handshake failed: a different passphrase, or a stranger.
    Refused {
        address: SocketAddr,
    },
    /// A machine with the same passphrase runs a version that speaks
    /// another protocol, so the two cannot share.
    Incompatible {
        address: SocketAddr,
        name: String,
        protocol: u32,
    },
    /// A browser asks to pair: whoever types this code there pairs it.
    PairCode {
        name: String,
        code: String,
    },
    /// The pairing asked for ended, whether it worked or not.
    PairEnded,
    /// A browser is paired and may connect from now on.
    Paired {
        peer: PeerId,
        name: String,
    },
}

pub struct Service {
    shared: Arc<Shared>,
    mdns: Option<mdns_sd::ServiceDaemon>,
    #[cfg(feature = "web")]
    bridge: Option<crate::bridge::Bridge>,
}

type Notify = Box<dyn Fn(Event) + Send + Sync>;

struct Shared {
    machine: PeerId,
    name: String,
    passphrase: Zeroizing<String>,
    features: Features,
    port: u16,
    notify: Notify,
    stopping: AtomicBool,
    /// No pictures go out, on any connection: see `Service::hold_pictures`.
    held: AtomicBool,
    serials: AtomicU64,
    links: Mutex<HashMap<PeerId, Link>>,
    candidates: Mutex<BTreeMap<String, Candidate>>,
    /// Wakes the dialler early when mDNS finds someone.
    dial_now: Condvar,
    failures: Mutex<VecDeque<Instant>>,
    web: Option<Web>,
}

struct Web {
    clients: Mutex<Vec<WebClient>>,
    path: PathBuf,
    /// A pairing is waiting for its code: only one at a time.
    pairing: Mutex<bool>,
    /// Whether the browser pairing now is to mirror this machine's screen,
    /// as the user chose while its code shows.
    pairing_mirror: AtomicBool,
}

struct Link {
    serial: u64,
    /// Which machine dialled; decides which of two parallel links stays.
    dialler: PeerId,
    stream: Socket,
    outbox: Arc<Outbox>,
}

/// A connection: TCP from a machine, or the service's end of a browser's
/// WebTransport stream.
enum Socket {
    Tcp(TcpStream),
    Bridged(UnixStream),
}

impl Socket {
    fn try_clone(&self) -> io::Result<Socket> {
        Ok(match self {
            Socket::Tcp(stream) => Socket::Tcp(stream.try_clone()?),
            Socket::Bridged(stream) => Socket::Bridged(stream.try_clone()?),
        })
    }

    fn shutdown(&self) {
        let _ = match self {
            Socket::Tcp(stream) => stream.shutdown(Shutdown::Both),
            Socket::Bridged(stream) => stream.shutdown(Shutdown::Both),
        };
    }

    /// How long a read and a write may wait; a write without a limit waits
    /// as long as it takes.
    fn set_timeouts(&self, read: Duration, write: Option<Duration>) -> io::Result<()> {
        match self {
            Socket::Tcp(stream) => {
                stream.set_read_timeout(Some(read))?;
                stream.set_write_timeout(write)
            }
            Socket::Bridged(stream) => {
                stream.set_read_timeout(Some(read))?;
                stream.set_write_timeout(write)
            }
        }
    }
}

impl Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Socket::Tcp(stream) => stream.read(buffer),
            Socket::Bridged(stream) => stream.read(buffer),
        }
    }
}

impl Write for Socket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Socket::Tcp(stream) => stream.write(bytes),
            Socket::Bridged(stream) => stream.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Socket::Tcp(stream) => stream.flush(),
            Socket::Bridged(stream) => stream.flush(),
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.outbox.close();
    }
}

/// Encoded frames waiting for a connection's writer. Control traffic has
/// priority; pictures and transfers take turns below it. Only worker threads
/// may wait for bulk queue space. A full control queue disconnects instead
/// of blocking the compositor or silently losing a key release.
#[derive(Default)]
struct Outbox {
    queues: Mutex<Queues>,
    ready: Condvar,
    space: Condvar,
}

#[derive(Default)]
struct Queues {
    urgent: Queue,
    pictures: Queue,
    transfers: Queue,
    picture_next: bool,
    /// Pictures are dropped instead of sent.
    held: bool,
    closed: bool,
}

const CONTROL_BYTES: usize = 256 * 1024;
const BULK_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct Queue {
    frames: VecDeque<Box<[u8]>>,
    bytes: usize,
}

impl Queue {
    fn cost(frame: &[u8]) -> usize {
        // Include a minimum charge for queue nodes and tiny messages.
        frame.len().max(64)
    }

    fn push(&mut self, frame: Box<[u8]>) {
        self.bytes += Self::cost(&frame);
        self.frames.push_back(frame);
    }

    fn pop(&mut self) -> Option<Box<[u8]>> {
        let frame = self.frames.pop_front()?;
        self.bytes -= Self::cost(&frame);
        Some(frame)
    }
}

impl Outbox {
    fn push(&self, frame: Frame, bulk: bool) -> bool {
        let picture = matches!(&frame, Frame::App(Message::WindowPicture(_) | Message::WindowVideo(_)));
        let Ok(bytes) = crate::wire::encode(&frame) else { return false };
        drop(frame);
        if bytes.len() + secure::TAG > secure::MAX_MESSAGE {
            return false;
        }
        let bytes = bytes.into_boxed_slice();
        let cost = Queue::cost(&bytes);
        let mut queues = lock(&self.queues);
        loop {
            if queues.closed {
                return false;
            }
            if picture && queues.held {
                return true;
            }
            let queue = if !bulk {
                &mut queues.urgent
            } else if picture {
                &mut queues.pictures
            } else {
                &mut queues.transfers
            };
            let limit = if bulk { BULK_BYTES } else { CONTROL_BYTES };
            if queue.bytes + cost <= limit {
                queue.push(bytes);
                self.ready.notify_one();
                return true;
            }
            if !bulk {
                return false;
            }
            queues = self.space.wait(queues).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Drops the pictures waiting, and those still to come, or lets them
    /// through again.
    fn hold_pictures(&self, held: bool) {
        let mut queues = lock(&self.queues);
        queues.held = held;
        if held {
            queues.pictures = Queue::default();
            self.space.notify_all();
        }
    }

    /// What waits to be written, in words; nothing once closed.
    fn waiting(&self) -> Option<String> {
        let queues = lock(&self.queues);
        let size = |queue: &Queue| format!("{} messages, {} kB", queue.frames.len(), queue.bytes / 1000);
        (!queues.closed).then(|| {
            format!(
                "waiting are {} of control, {} of pictures and {} of transfers",
                size(&queues.urgent),
                size(&queues.pictures),
                size(&queues.transfers)
            )
        })
    }

    fn close(&self) {
        lock(&self.queues).closed = true;
        self.ready.notify_all();
        self.space.notify_all();
    }

    /// The next frame to write, a ping after `quiet` without one (if given),
    /// or nothing once the connection is done.
    fn next(&self, quiet: impl Into<Option<Duration>>) -> Option<Box<[u8]>> {
        let quiet = quiet.into();
        let mut queues = lock(&self.queues);
        let since = Instant::now();
        loop {
            if queues.closed {
                return None;
            }
            let frame = queues.urgent.pop().or_else(|| {
                let frame = if queues.picture_next {
                    queues.pictures.pop().or_else(|| queues.transfers.pop())
                } else {
                    queues.transfers.pop().or_else(|| queues.pictures.pop())
                };
                queues.picture_next = !queues.picture_next;
                frame
            });
            if let Some(frame) = frame {
                self.space.notify_all();
                return Some(frame);
            }
            let Some(quiet) = quiet else {
                queues = self.ready.wait(queues).unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            };
            let left = quiet.saturating_sub(since.elapsed());
            if left.is_zero() {
                return crate::wire::encode(&Frame::Ping).ok().map(Vec::into_boxed_slice);
            }
            queues =
                self.ready.wait_timeout(queues, left).map_or_else(|error| error.into_inner().0, |(guard, _)| guard);
        }
    }
}

#[derive(Clone)]
struct Candidate {
    /// From mDNS, or learnt from the first connection to a configured address.
    peer: Option<PeerId>,
    /// From the config: dialled whichever machine has the lower id.
    configured: bool,
    addresses: Vec<SocketAddr>,
    host: Option<String>,
    next_try: Instant,
    backoff: Duration,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Service {
    /// Starts listening, announcing and dialling. `notify` is called from the
    /// service's threads.
    pub fn start(settings: Settings, notify: impl Fn(Event) + Send + Sync + 'static) -> io::Result<Service> {
        let listener = TcpListener::bind((IpAddr::V6(Ipv6Addr::UNSPECIFIED), settings.port))
            .or_else(|_| TcpListener::bind(("0.0.0.0", settings.port)))?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            machine: settings.machine.unwrap_or_else(random_id),
            name: settings.name,
            passphrase: settings.passphrase,
            features: settings.features,
            port,
            notify: Box::new(notify),
            stopping: AtomicBool::new(false),
            held: AtomicBool::new(false),
            serials: AtomicU64::new(0),
            links: Mutex::default(),
            candidates: Mutex::default(),
            dial_now: Condvar::new(),
            failures: Mutex::default(),
            web: settings.web.as_ref().map(|web| Web {
                clients: Mutex::new(load_clients(&web.clients)),
                path: web.clients.clone(),
                pairing: Mutex::new(false),
                pairing_mirror: AtomicBool::new(false),
            }),
        });
        {
            let mut candidates = lock(&shared.candidates);
            for peer in settings.peers {
                let host =
                    if peer.contains(':') && !peer.ends_with(']') { peer.clone() } else { format!("{peer}:{port}") };
                let mut candidate = Candidate::new(None, Vec::new(), Some(host));
                candidate.configured = true;
                candidates.insert(format!("config {peer}"), candidate);
            }
        }
        spawn("tileception-handoff-listen", {
            let shared = shared.clone();
            move || shared.listen(&listener)
        })?;
        spawn("tileception-handoff-dial", {
            let shared = shared.clone();
            move || shared.dial_loop()
        })?;
        let mdns = if settings.discovery {
            match shared.clone().announce() {
                Ok(daemon) => Some(daemon),
                Err(error) => {
                    tracing::warn!("handoff: mDNS discovery is off: {error}");
                    None
                }
            }
        } else {
            None
        };
        #[cfg(feature = "web")]
        let bridge = match &settings.web {
            Some(web) => {
                let shared = shared.clone();
                Some(crate::bridge::Bridge::start(web.port, move |stream, address| {
                    shared.clone().accept_browser(Socket::Bridged(stream), address);
                })?)
            }
            None => None,
        };
        Ok(Service {
            shared,
            mdns,
            #[cfg(feature = "web")]
            bridge,
        })
    }

    pub fn port(&self) -> u16 {
        self.shared.port
    }

    /// The UDP port browsers connect to, when they may.
    pub fn web_port(&self) -> Option<u16> {
        #[cfg(feature = "web")]
        return self.bridge.as_ref().map(crate::bridge::Bridge::port);
        #[cfg(not(feature = "web"))]
        None
    }

    /// The paired browsers.
    pub fn web_clients(&self) -> Vec<WebClient> {
        self.shared.web.as_ref().map(|web| lock(&web.clients).clone()).unwrap_or_default()
    }

    /// Whether the browser pairing now mirrors this machine's screen once
    /// paired, instead of extending it. Each pairing starts extending.
    pub fn set_pairing_mirror(&self, mirror: bool) {
        if let Some(web) = &self.shared.web {
            web.pairing_mirror.store(mirror, Ordering::Release);
        }
    }

    /// Changes whether a paired browser mirrors this machine's screen or
    /// extends it. False when there is no such browser.
    pub fn set_web_mirror(&self, peer: PeerId, mirror: bool) -> bool {
        let Some(web) = &self.shared.web else { return false };
        let mut clients = lock(&web.clients);
        let Some(client) = clients.iter_mut().find(|client| client.peer == peer) else { return false };
        if client.mirror == mirror {
            return true;
        }
        client.mirror = mirror;
        if let Err(error) = save_clients(&web.path, &clients) {
            tracing::warn!("handoff: cannot save the paired browsers: {error}");
        }
        true
    }

    /// Whether `peer` is connected now.
    pub fn connected(&self, peer: PeerId) -> bool {
        lock(&self.shared.links).contains_key(&peer)
    }

    /// Whether a paired browser mirrors this machine's screen.
    pub fn web_mirrors(&self, peer: PeerId) -> bool {
        self.shared
            .web
            .as_ref()
            .is_some_and(|web| lock(&web.clients).iter().any(|client| client.peer == peer && client.mirror))
    }

    /// Remembers that this machine's user ended sharing with a paired
    /// browser, or took that back. Does nothing for anyone else.
    pub fn set_web_stopped(&self, peer: PeerId, stopped: bool) {
        let Some(web) = &self.shared.web else { return };
        let mut clients = lock(&web.clients);
        let Some(client) = clients.iter_mut().find(|client| client.peer == peer && client.stopped != stopped) else {
            return;
        };
        client.stopped = stopped;
        if let Err(error) = save_clients(&web.path, &clients) {
            tracing::warn!("handoff: cannot save the paired browsers: {error}");
        }
    }

    /// Unpairs a browser, disconnecting it. False when there was none. An
    /// error means it is gone for now, but still in the file: it may connect
    /// again once the service starts anew.
    pub fn forget_web_client(&self, peer: PeerId) -> io::Result<bool> {
        let Some(web) = &self.shared.web else { return Ok(false) };
        let mut clients = lock(&web.clients);
        let before = clients.len();
        clients.retain(|client| client.peer != peer);
        if clients.len() == before {
            return Ok(false);
        }
        let saved = save_clients(&web.path, &clients);
        drop(clients);
        if let Some(link) = lock(&self.shared.links).get(&peer) {
            link.stream.shutdown();
        }
        saved.map(|()| true)
    }

    /// Sends no more pictures to anyone, dropping those still waiting for a
    /// slow connection, or sends them again. Whoever makes them starts over
    /// with a whole picture then.
    pub fn hold_pictures(&self, held: bool) {
        if self.shared.held.swap(held, Ordering::SeqCst) == held {
            return;
        }
        for link in lock(&self.shared.links).values() {
            link.outbox.hold_pictures(held);
        }
    }

    /// Queues control traffic without waiting; false when disconnected or
    /// overloaded (the connection is then shut down to release held input).
    pub fn send(&self, peer: PeerId, message: Message) -> bool {
        self.shared.send(peer, message, false)
    }

    /// A handle for sending from other threads.
    pub fn messenger(&self) -> Messenger {
        Messenger(self.shared.clone())
    }
}

/// Sends messages from any thread, for as long as the service runs.
#[derive(Clone)]
pub struct Messenger(Arc<Shared>);

impl Messenger {
    pub fn send(&self, peer: PeerId, message: Message) -> bool {
        !self.0.stopping() && self.0.send(peer, message, false)
    }

    /// Queues bulk data, waiting for bounded queue space. Call only from a
    /// worker thread, never the compositor. Pictures and transfers get
    /// separate budgets and alternate when no control traffic is waiting.
    pub fn send_bulk(&self, peer: PeerId, message: Message) -> bool {
        !self.0.stopping() && self.0.send(peer, message, true)
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.dial_now.notify_all();
        for (_, link) in lock(&self.shared.links).drain() {
            link.stream.shutdown();
        }
        // Wakes the listener so it notices.
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], self.shared.port)), HANDSHAKE_TIMEOUT);
        if let Some(mdns) = self.mdns.take() {
            let _ = mdns.shutdown();
        }
    }
}

impl Candidate {
    fn new(peer: Option<PeerId>, addresses: Vec<SocketAddr>, host: Option<String>) -> Self {
        Candidate { peer, configured: false, addresses, host, next_try: Instant::now(), backoff: FIRST_BACKOFF }
    }

    fn addresses(&self) -> Vec<SocketAddr> {
        let mut addresses = self.addresses.clone();
        if let Some(host) = &self.host {
            match host.to_socket_addrs() {
                Ok(resolved) => addresses.extend(resolved),
                Err(error) => tracing::debug!("handoff: cannot resolve {host}: {error}"),
            }
        }
        addresses.sort_by_key(|address| (address.is_ipv6(), *address));
        addresses.dedup();
        addresses
    }
}

impl Shared {
    fn send(&self, peer: PeerId, message: Message, bulk: bool) -> bool {
        let link = lock(&self.links).get(&peer).map(|link| (link.serial, link.outbox.clone()));
        let Some((serial, outbox)) = link else { return false };
        if outbox.push(Frame::App(message), bulk) {
            return true;
        }
        if let Some(waiting) = outbox.waiting() {
            tracing::warn!("handoff: {peer:016x} stopped reading incoming data; disconnecting ({waiting})");
        }
        outbox.close();
        // Never shut down a replacement connection after an old worker wakes.
        if let Some(link) = lock(&self.links).get(&peer).filter(|link| link.serial == serial) {
            link.stream.shutdown();
        }
        false
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    fn listen(self: Arc<Self>, listener: &TcpListener) {
        for stream in listener.incoming() {
            if self.stopping() {
                return;
            }
            let Ok(stream) = stream else { continue };
            if self.limited() {
                continue;
            }
            let shared = self.clone();
            let _ = spawn("tileception-handoff-accept", move || {
                let Ok(address) = stream.peer_addr() else { return };
                if let Err(error) = shared.clone().secure(Socket::Tcp(stream), address, false) {
                    shared.failed(address, &error);
                }
            });
        }
    }

    /// Whether too many handshakes failed lately to try another.
    fn limited(&self) -> bool {
        let mut failures = lock(&self.failures);
        let now = Instant::now();
        while failures.front().is_some_and(|failure| now.duration_since(*failure) > Duration::from_secs(60)) {
            failures.pop_front();
        }
        failures.len() >= FAILURES_PER_MINUTE
    }

    fn failed(&self, address: SocketAddr, error: &secure::Error) {
        if matches!(error, secure::Error::Incompatible) {
            // Not a guess at the passphrase: it was right.
            tracing::warn!("handoff: {address} runs {error}");
        } else if matches!(error, secure::Error::Refused) {
            lock(&self.failures).push_back(Instant::now());
            tracing::warn!("handoff: {address} {error}");
            (self.notify)(Event::Refused { address });
        } else {
            tracing::debug!("handoff: {address}: {error}");
        }
    }

    fn dial_loop(self: Arc<Self>) {
        while !self.stopping() {
            let due: Vec<(String, Candidate)> = {
                let links = lock(&self.links);
                let now = Instant::now();
                lock(&self.candidates)
                    .iter()
                    .filter(|(_, candidate)| candidate.next_try <= now)
                    .filter(|(_, candidate)| match candidate.peer {
                        Some(peer) if links.contains_key(&peer) => false,
                        // Of two machines that found each other, the lower id dials.
                        Some(peer) => candidate.configured || self.machine < peer,
                        None => true,
                    })
                    .map(|(key, candidate)| (key.clone(), candidate.clone()))
                    .collect()
            };
            for (key, candidate) in due {
                // DNS may block for seconds. Neither the connections mutex
                // used by compositor sends nor the candidates mutex is held.
                let addresses = candidate.addresses();
                let reached = self.dial(&addresses);
                let mut candidates = lock(&self.candidates);
                if let Some(candidate) = candidates.get_mut(&key) {
                    if reached == Some(self.machine) {
                        // Ourselves, through a configured address.
                        candidate.next_try = Instant::now() + LONGEST_BACKOFF;
                    } else if let Some(peer) = reached {
                        candidate.peer = Some(peer);
                        candidate.backoff = FIRST_BACKOFF;
                        candidate.next_try = Instant::now() + DIAL_EVERY;
                    } else {
                        candidate.next_try = Instant::now() + candidate.backoff;
                        candidate.backoff = (candidate.backoff * 2).min(LONGEST_BACKOFF);
                    }
                }
            }
            let candidates = lock(&self.candidates);
            let _ = self.dial_now.wait_timeout(candidates, DIAL_EVERY);
        }
    }

    /// Tries each address until one connects, returning the machine reached.
    fn dial(self: &Arc<Self>, addresses: &[SocketAddr]) -> Option<PeerId> {
        for address in addresses {
            if self.stopping() {
                return None;
            }
            let Ok(stream) = TcpStream::connect_timeout(address, HANDSHAKE_TIMEOUT) else { continue };
            return match self.clone().secure(Socket::Tcp(stream), *address, true) {
                Ok(peer) => Some(peer),
                Err(error) => {
                    self.failed(*address, &error);
                    None
                }
            };
        }
        None
    }

    /// Handshake, hello, then the connection's own threads. Returns the
    /// machine at the other end, which may turn out to be this one.
    fn secure(
        self: Arc<Self>,
        mut stream: Socket,
        address: SocketAddr,
        initiator: bool,
    ) -> Result<PeerId, secure::Error> {
        if let Socket::Tcp(tcp) = &stream {
            tcp.set_nodelay(true)?;
        }
        stream.set_timeouts(HANDSHAKE_TIMEOUT, Some(HANDSHAKE_TIMEOUT))?;
        let channel = secure::handshake(&mut stream, self.passphrase.as_bytes(), secure::MAGIC, initiator)?;
        self.establish(stream, address, channel, initiator, None)
    }

    /// A browser's stream: a pairing request, or a paired browser's
    /// handshake.
    fn accept_browser(self: Arc<Self>, mut stream: Socket, address: SocketAddr) {
        if self.stopping() || self.limited() {
            stream.shutdown();
            return;
        }
        let result = stream
            .set_timeouts(HANDSHAKE_TIMEOUT, Some(HANDSHAKE_TIMEOUT))
            .and_then(|()| secure::read_frame(&mut stream))
            .map_err(secure::Error::from)
            .and_then(|first| {
                if let Some(name) = web::read_pair_request(&first) {
                    self.pair(&mut stream, name).map(|()| None)
                } else if let Some(client) = web::client_of(&first) {
                    self.browser(stream.try_clone()?, address, client, &first).map(Some)
                } else {
                    Err(secure::Error::Refused)
                }
            });
        match result {
            // Connected: the connection's threads have the stream now.
            Ok(Some(_)) => {}
            // Paired: the browser connects again with its key.
            Ok(None) => stream.shutdown(),
            Err(error) => {
                self.failed(address, &error);
                stream.shutdown();
            }
        }
    }

    /// The handshake of a paired browser, from its first frame.
    fn browser(
        self: &Arc<Self>,
        mut stream: Socket,
        address: SocketAddr,
        client: ClientId,
        first: &[u8],
    ) -> Result<PeerId, secure::Error> {
        let web = self.web.as_ref().ok_or(secure::Error::Refused)?;
        let known = lock(&web.clients).iter().find(|known| known.key == client).cloned();
        // An unknown or unpaired browser goes through the same steps, with a
        // secret nobody has, so it cannot tell which it is.
        let secret = known.as_ref().map_or_else(|| Zeroizing::new(random_secret()), |known| known.secret.clone());
        let (handshake, ours) = secure::Handshake::start(secret.as_slice(), &web::client_context(&client), false);
        secure::write_frame(&mut stream, &ours)?;
        let channel = secure::finish(&mut stream, handshake, first)?;
        let known = known.ok_or(secure::Error::Refused)?;
        self.establish(stream, address, channel, false, Some(known))
    }

    /// Pairs a browser: shows a code on this machine, and gives the browser
    /// a key of its own once it proves it has the code.
    fn pair(&self, stream: &mut Socket, name: String) -> Result<(), secure::Error> {
        let web = self.web.as_ref().ok_or(secure::Error::Refused)?;
        {
            let mut pairing = lock(&web.pairing);
            if *pairing {
                return Err(secure::Error::Socket(io::Error::other("another pairing is waiting")));
            }
            *pairing = true;
        }
        let code = pairing_code();
        web.pairing_mirror.store(false, Ordering::Release);
        tracing::info!("handoff: {name} requested pairing");
        (self.notify)(Event::PairCode { name: name.clone(), code: code.clone() });
        let result = (|| {
            secure::write_frame(stream, web::PAIR_READY)?;
            // The user reads the code here and types it there. Writes keep
            // the handshake's limit.
            stream.set_timeouts(PAIRING, Some(HANDSHAKE_TIMEOUT))?;
            secure::handshake(stream, code.as_bytes(), web::PAIR, false)
        })();
        // Before another pairing may start, which has a mode and a code of
        // its own.
        let mirror = web.pairing_mirror.load(Ordering::Acquire);
        (self.notify)(Event::PairEnded);
        *lock(&web.pairing) = false;
        let mut channel = result?;
        let mut key = [0; web::CLIENT_ID];
        let mut secret = Zeroizing::new([0; web::SECRET]);
        getrandom::fill(&mut key).and_then(|()| getrandom::fill(secret.as_mut_slice())).map_err(io::Error::other)?;
        let peer = web::peer_of(&key);
        let client = WebClient { peer, name: name.clone(), mirror, stopped: false, key, secret: secret.clone() };
        {
            let mut clients = lock(&web.clients);
            clients.retain(|known| known.peer != client.peer);
            clients.push(client);
            save_clients(&web.path, &clients)?;
        }
        let paired = Zeroizing::new(
            Paired { client: key, secret: *secret, machine: self.machine, name: self.name.clone() }.encode(),
        );
        secure::write_frame(stream, &channel.seal_bytes(&paired)?)?;
        tracing::info!("handoff: paired with {name}");
        (self.notify)(Event::Paired { peer, name });
        Ok(())
    }

    /// Hellos, then the connection's own threads.
    fn establish(
        self: &Arc<Self>,
        mut stream: Socket,
        address: SocketAddr,
        mut channel: Channel,
        initiator: bool,
        browser: Option<WebClient>,
    ) -> Result<PeerId, secure::Error> {
        // Machines ping each other on their own; only a browser's pings are
        // answered, so two answering sides cannot ping each other forever.
        let ours = if browser.is_some() { self.features.with(Features::ANSWERS) } else { self.features };
        let hello = Hello { protocol: PROTOCOL, machine: self.machine, name: self.name.clone(), features: ours };
        secure::write_frame(&mut stream, &channel.seal_hello(&hello)?)?;
        let Hello { protocol, machine: peer, name, features } =
            channel.open_hello(&secure::read_frame(&mut stream)?)?;
        // A browser is known by its key, whatever it calls itself.
        let (peer, name) = match &browser {
            Some(client) => (client.peer, client.name.clone()),
            None => (peer, name),
        };
        if protocol != PROTOCOL {
            (self.notify)(Event::Incompatible { address, name, protocol });
            return Err(secure::Error::Incompatible);
        }
        if peer == self.machine {
            return Ok(peer);
        }
        // The handshake's limits were for the handshake. A write may wait as
        // long as the other side may be silent: shorter stalls must not end
        // the connection, as reads already allow.
        let silence = if browser.is_some() { BROWSER_SILENCE } else { SILENCE };
        stream.set_timeouts(silence, Some(silence))?;
        let dialler = if initiator { self.machine } else { peer };
        let serial = self.serials.fetch_add(1, Ordering::SeqCst);
        let outbox = Arc::new(Outbox::default());
        let link = Link { serial, dialler, stream: stream.try_clone()?, outbox: outbox.clone() };
        // Whether this is news, and whether a connection it replaces died.
        let (fresh, died) = {
            // A browser may have been forgotten since its handshake began.
            // Its key is checked with the clients locked until the link is
            // in place: `forget_web_client` either comes first, and it is
            // refused here, or finds the link to shut down.
            let clients = browser.as_ref().and(self.web.as_ref()).map(|web| lock(&web.clients));
            if let Some(client) = &browser
                && !clients.as_ref().is_some_and(|clients| clients.iter().any(|known| known.key == client.key))
            {
                stream.shutdown();
                return Err(secure::Error::Refused);
            }
            let mut links = lock(&self.links);
            link.outbox.hold_pictures(self.held.load(Ordering::SeqCst));
            match links.get(&peer) {
                // The lower id's connection wins over the other one's. A new
                // one from the same dialler means it saw the old one die.
                Some(existing) if existing.dialler == self.machine.min(peer) && dialler != existing.dialler => {
                    drop(links);
                    stream.shutdown();
                    return Ok(peer);
                }
                Some(existing) => {
                    let died = existing.dialler == dialler;
                    existing.stream.shutdown();
                    links.insert(peer, link);
                    (died, died)
                }
                None => {
                    links.insert(peer, link);
                    (true, false)
                }
            }
        };
        let channel = Arc::new(Mutex::new(channel));
        let writer_stream = stream.try_clone()?;
        spawn("tileception-handoff-write", {
            let channel = channel.clone();
            let outbox = outbox.clone();
            // A browser hears from this machine through the answers to its
            // pings: pings of this machine's own would look like answers
            // while the browser's pings are lost.
            let quiet = browser.is_none().then_some(PING_EVERY);
            move || write_loop(writer_stream, &channel, &outbox, peer, quiet)
        })?;
        if died {
            tracing::info!("handoff: {name} reconnected");
            (self.notify)(Event::Disconnected { peer });
        }
        if fresh {
            tracing::info!("handoff: connected to {name} at {address}");
            (self.notify)(Event::Connected { peer, name, address, features, browser: browser.is_some() });
        }
        let shared = self.clone();
        let answer = browser.is_some().then_some(outbox);
        spawn("tileception-handoff-read", move || shared.read_loop(stream, &channel, peer, serial, answer.as_deref()))?;
        Ok(peer)
    }

    /// Reads until the connection ends. A browser's pings are answered
    /// through `answer`, its outbox.
    fn read_loop(
        &self,
        mut stream: Socket,
        channel: &Mutex<Channel>,
        peer: PeerId,
        serial: u64,
        answer: Option<&Outbox>,
    ) {
        let mut heard = Instant::now();
        let reason = loop {
            let frame = secure::read_frame(&mut stream).and_then(|sealed| lock(channel).open_frame(&sealed));
            // It pings every two seconds: a longer gap shows its sending
            // stalled, or its page did not run, even when it comes back.
            if frame.is_ok() && heard.elapsed() >= GAP_NOTED {
                tracing::info!("handoff: heard from {peer:016x} again, after {:.1} s", heard.elapsed().as_secs_f64());
            }
            heard = Instant::now();
            match frame {
                Ok(Frame::App(message)) => (self.notify)(Event::Received { peer, message }),
                Ok(Frame::Ping) => {
                    if let Some(outbox) = answer {
                        outbox.push(Frame::Ping, false);
                    }
                }
                Ok(Frame::Hello { .. }) => break "it sent a second hello".to_owned(),
                Err(error) => {
                    break match error.kind() {
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
                            "nothing came from it for too long".into()
                        }
                        io::ErrorKind::UnexpectedEof => "the connection was closed".into(),
                        _ => error.to_string(),
                    };
                }
            }
        };
        stream.shutdown();
        let mut links = lock(&self.links);
        if links.get(&peer).is_some_and(|link| link.serial == serial) {
            links.remove(&peer);
            drop(links);
            tracing::info!("handoff: disconnected from {peer:016x}: {reason}");
            if !self.stopping() {
                (self.notify)(Event::Disconnected { peer });
            }
            self.dial_now.notify_all();
        }
    }

    fn announce(self: Arc<Self>) -> Result<mdns_sd::ServiceDaemon, mdns_sd::Error> {
        let daemon = mdns_sd::ServiceDaemon::new()?;
        let machine = format!("{:016x}", self.machine);
        let host = format!("tileception-{machine}.local.");
        let properties = [("id", machine.as_str())];
        let info = mdns_sd::ServiceInfo::new(SERVICE_TYPE, &machine, &host, "", self.port, &properties[..])?
            .enable_addr_auto();
        daemon.register(info)?;
        let events = daemon.browse(SERVICE_TYPE)?;
        let shared = self;
        let started = spawn("tileception-handoff-mdns", move || {
            while let Ok(event) = events.recv() {
                shared.discovered(event);
            }
        });
        if let Err(error) = started {
            tracing::warn!("handoff: cannot watch mDNS: {error}");
        }
        Ok(daemon)
    }

    fn discovered(&self, event: mdns_sd::ServiceEvent) {
        match event {
            mdns_sd::ServiceEvent::ServiceResolved(service) => {
                let Some(peer) =
                    service.get_property_val_str("id").and_then(|machine| PeerId::from_str_radix(machine, 16).ok())
                else {
                    return;
                };
                if peer == self.machine {
                    return;
                }
                // Link-local IPv6 addresses need an interface scope, which is
                // not kept here.
                let addresses: Vec<SocketAddr> = service
                    .get_addresses()
                    .iter()
                    .map(|address| address.to_ip_addr())
                    .filter(|address| !matches!(address, IpAddr::V6(ipv6) if ipv6.is_unicast_link_local()))
                    .map(|address| SocketAddr::new(address, service.get_port()))
                    .collect();
                tracing::debug!("handoff: found {peer:016x} at {addresses:?}");
                lock(&self.candidates).insert(service.fullname.clone(), Candidate::new(Some(peer), addresses, None));
                self.dial_now.notify_all();
            }
            mdns_sd::ServiceEvent::ServiceRemoved(_, fullname) => {
                lock(&self.candidates).remove(&fullname);
            }
            _ => {}
        }
    }
}

/// Writes what the outbox gives until the connection ends, with a ping after
/// `quiet` without anything else.
fn write_loop(mut stream: Socket, channel: &Mutex<Channel>, outbox: &Outbox, peer: PeerId, quiet: Option<Duration>) {
    while let Some(frame) = outbox.next(quiet) {
        // Socket writes can block. Release the cipher lock first so the
        // reader can keep receiving input and acknowledgements meanwhile.
        let sealed = lock(channel).seal_bytes(&frame);
        let written = sealed.and_then(|sealed| secure::write_frame(&mut stream, &sealed));
        if let Err(error) = written {
            // Once the reader ended the connection, its reason is the one
            // that counts.
            if !lock(&outbox.queues).closed {
                tracing::info!("handoff: cannot send to {peer:016x}: {error}");
            }
            break;
        }
    }
    outbox.close();
    stream.shutdown();
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(work).map(drop)
}

/// A secret nobody has.
fn random_secret() -> [u8; web::SECRET] {
    let mut secret = [0; web::SECRET];
    if getrandom::fill(&mut secret).is_err() {
        secret.iter_mut().zip(random_id().to_ne_bytes().iter().cycle()).for_each(|(byte, from)| *byte ^= from);
    }
    secret
}

/// A fresh pairing code of `web::CODE_DIGITS` digits.
fn pairing_code() -> String {
    let mut bytes = [0; 8];
    let _ = getrandom::fill(&mut bytes);
    // The bias of a 64-bit number modulo a million is negligible.
    format!("{:06}", u64::from_ne_bytes(bytes) % 1_000_000)
}

/// The paired browsers, one per line: id, secret (both hex), `extend` or
/// `mirror` (with `-stopped` once this machine's user ended the sharing),
/// and name. A line without the third is a browser that extends.
fn load_clients(path: &std::path::Path) -> Vec<WebClient> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, ' ');
            let key: ClientId = unhex(fields.next()?)?.try_into().ok()?;
            let secret: [u8; web::SECRET] = unhex(fields.next()?)?.try_into().ok()?;
            let rest = fields.next().unwrap_or_default();
            let (mirror, stopped, name) = match rest.split_once(' ').unwrap_or((rest, "")) {
                ("mirror", name) => (true, false, name),
                ("extend", name) => (false, false, name),
                ("mirror-stopped", name) => (true, true, name),
                ("extend-stopped", name) => (false, true, name),
                _ => (false, false, rest),
            };
            Some(WebClient {
                peer: web::peer_of(&key),
                name: name.to_string(),
                mirror,
                stopped,
                key,
                secret: Zeroizing::new(secret),
            })
        })
        .collect()
}

fn save_clients(path: &std::path::Path, clients: &[WebClient]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let mut text = Zeroizing::new(String::new());
    for client in clients {
        let name: String = client.name.chars().map(|letter| if letter.is_control() { ' ' } else { letter }).collect();
        let mode = if client.mirror { "mirror" } else { "extend" };
        let stopped = if client.stopped { "-stopped" } else { "" };
        text.push_str(&format!("{} {} {mode}{stopped} {name}\n", hex(&client.key), hex(client.secret.as_slice())));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let partial = path.with_extension("partial");
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&partial)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&partial, path)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|start| u8::from_str_radix(text.get(start..start + 2)?, 16).ok()).collect()
}

/// A fresh id: it only has to tell machines apart.
pub fn random_id() -> PeerId {
    let mut bytes = [0; 8];
    if getrandom::fill(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        return nanos.as_nanos() as u64 ^ u64::from(std::process::id());
    }
    u64::from_ne_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::secure::Incoming;

    #[test]
    fn held_pictures_are_dropped_and_do_not_block_their_worker() {
        let picture = || {
            Frame::App(Message::WindowVideo(crate::VideoPart {
                window: 1,
                width: 16,
                height: 16,
                area: crate::Area { left: 0, top: 0, width: 16, height: 16 },
                start: true,
                index: 0,
                last: true,
                data: vec![7; 40_000],
            }))
        };
        let outbox = Arc::new(Outbox::default());
        while lock(&outbox.queues).pictures.bytes + 41_000 < BULK_BYTES {
            assert!(outbox.push(picture(), true));
        }
        // No room for this one: it waits, as for a slow connection.
        let waiting = std::thread::spawn({
            let outbox = outbox.clone();
            move || (0..3).all(|_| outbox.push(picture(), true))
        });
        std::thread::sleep(Duration::from_millis(50));
        outbox.hold_pictures(true);
        assert!(waiting.join().expect("goes on"));
        assert!(outbox.push(Frame::App(Message::Paused), false));
        assert_eq!(outbox.next(Duration::ZERO), crate::wire::encode(&Frame::App(Message::Paused)).ok().map(Into::into));
        assert_eq!(outbox.next(Duration::ZERO), crate::wire::encode(&Frame::Ping).ok().map(Into::into));
        outbox.hold_pictures(false);
        assert!(outbox.push(picture(), true));
        assert_eq!(lock(&outbox.queues).pictures.frames.len(), 1);
    }

    #[test]
    fn bulk_frames_wait_for_everything_else() {
        let outbox = Outbox::default();
        outbox.push(Frame::App(Message::WindowGone { window: 1 }), true);
        outbox.push(Frame::App(Message::Leave), false);
        let quiet = Duration::from_millis(10);
        let next = || outbox.next(quiet).map(|bytes| crate::wire::decode(&bytes).expect("valid frame"));
        assert_eq!(next(), Some(Frame::App(Message::Leave)));
        assert_eq!(next(), Some(Frame::App(Message::WindowGone { window: 1 })));
        assert_eq!(next(), Some(Frame::Ping));
        outbox.close();
        assert_eq!(outbox.next(quiet), None);
        assert!(!outbox.push(Frame::Ping, false));
    }

    fn settings(passphrase: &str, peers: Vec<String>) -> Settings {
        Settings {
            name: "test".into(),
            passphrase: Zeroizing::new(passphrase.into()),
            port: 0,
            peers,
            discovery: false,
            machine: None,
            features: Features::default(),
            web: None,
        }
    }

    fn start(passphrase: &str, peers: Vec<String>) -> (Service, mpsc::Receiver<Event>) {
        let (sender, receiver) = mpsc::channel();
        let sender = Mutex::new(sender);
        let service = Service::start(settings(passphrase, peers), move |event| {
            let _ = lock(&sender).send(event);
        })
        .expect("starts");
        (service, receiver)
    }

    fn next(events: &mpsc::Receiver<Event>) -> Event {
        events.recv_timeout(Duration::from_secs(10)).expect("an event")
    }

    #[test]
    fn machines_with_the_same_passphrase_connect_and_talk() {
        let (first, first_events) = start("same", Vec::new());
        let (second, second_events) = start("same", vec![format!("127.0.0.1:{}", first.port())]);
        let Event::Connected { peer: second_id, .. } = next(&first_events) else { panic!("first did not connect") };
        let Event::Connected { peer: first_id, .. } = next(&second_events) else { panic!("second did not connect") };
        assert!(second.send(first_id, Message::Arranged));
        assert!(
            matches!(next(&first_events), Event::Received { peer, message: Message::Arranged } if peer == second_id)
        );
        drop(second);
        assert!(matches!(next(&first_events), Event::Disconnected { peer } if peer == second_id));
    }

    /// A service that lets browsers in, keeping them in a fresh file.
    fn start_web() -> (Service, mpsc::Receiver<Event>, PathBuf) {
        let clients = std::env::temp_dir().join(format!("tileception-handoff-test-{:016x}", random_id()));
        let mut settings = settings("machines only", Vec::new());
        settings.name = "desk".into();
        settings.web = Some(WebSettings { port: 0, clients: clients.clone() });
        let (sender, receiver) = mpsc::channel();
        let sender = Mutex::new(sender);
        let service = Service::start(settings, move |event| {
            let _ = lock(&sender).send(event);
        })
        .expect("starts");
        (service, receiver, clients)
    }

    /// A browser's stream into the service, as the bridge hands it over.
    fn browser_stream(service: &Service) -> UnixStream {
        let (ours, theirs) = UnixStream::pair().expect("socket pair");
        let shared = service.shared.clone();
        std::thread::spawn(move || {
            shared.accept_browser(Socket::Bridged(theirs), SocketAddr::from(([10, 0, 0, 2], 1)))
        });
        ours
    }

    /// Pairs as a browser would, typing the code `typed` gives.
    fn pair(service: &Service, events: &mpsc::Receiver<Event>, typed: impl Fn(&str) -> String) -> Option<Paired> {
        let mut stream = browser_stream(service);
        secure::write_frame(&mut stream, &web::pair_request("Test browser")).expect("asks");
        let Event::PairCode { name, code } = next(events) else { panic!("no code shown") };
        assert_eq!(name, "Test browser");
        assert_eq!(code.len(), web::CODE_DIGITS);
        assert_eq!(secure::read_frame(&mut stream).expect("an answer"), web::PAIR_READY);
        let channel = secure::handshake(&mut stream, typed(&code).as_bytes(), web::PAIR, true);
        assert!(matches!(next(events), Event::PairEnded));
        let mut channel = channel.ok()?;
        let paired = Paired::decode(&channel.open_bytes(&secure::read_frame(&mut stream).ok()?).ok()?)?;
        assert!(matches!(next(events), Event::Paired { name, .. } if name == "Test browser"));
        Some(paired)
    }

    /// Connects as a paired browser, returning its stream after the hellos.
    fn connect_browser(service: &Service, paired: &Paired) -> Result<(UnixStream, Channel, Hello), secure::Error> {
        let mut stream = browser_stream(service);
        let context = web::client_context(&paired.client);
        let mut channel = secure::handshake(&mut stream, &paired.secret, &context, true)?;
        let hello = Hello { protocol: PROTOCOL, machine: 1, name: "ignored".into(), features: Features::VIDEO };
        secure::write_frame(&mut stream, &channel.seal_hello(&hello)?)?;
        let theirs = channel.open_hello(&secure::read_frame(&mut stream)?)?;
        Ok((stream, channel, theirs))
    }

    #[test]
    fn a_browser_pairs_with_the_code_and_connects_with_its_key() {
        let (service, events, clients) = start_web();
        // Only the bridge listens; the rest goes through an in-process stream.
        assert_eq!(service.web_port().is_some_and(|port| port != 0), cfg!(feature = "web"));
        let paired = pair(&service, &events, str::to_string).expect("pairs");
        assert_eq!(paired.name, "desk");
        let (mut stream, mut channel, hello) = connect_browser(&service, &paired).expect("connects");
        assert_eq!(hello.name, "desk");
        let peer = web::peer_of(&paired.client);
        let Event::Connected { peer: connected, name, browser, features, .. } = next(&events) else {
            panic!("not connected")
        };
        assert_eq!((connected, name.as_str(), browser, features), (peer, "Test browser", true, Features::VIDEO));
        // It talks like a machine.
        secure::write_frame(&mut stream, &channel.seal(&Message::Arranged).expect("seals")).expect("sends");
        assert!(matches!(next(&events), Event::Received { message: Message::Arranged, .. }));
        assert!(service.send(peer, Message::Dismissed));
        let incoming = loop {
            match channel.open(&secure::read_frame(&mut stream).expect("a message")).expect("opens") {
                Incoming::Ping => {}
                Incoming::Message(message) => break message,
            }
        };
        assert_eq!(incoming, Message::Dismissed);
        // The machine keeps it until it is forgotten, which disconnects it.
        assert_eq!(load_clients(&clients).len(), 1);
        service.set_web_stopped(peer, true);
        assert!(load_clients(&clients)[0].stopped);
        assert!(service.forget_web_client(peer).expect("saves"));
        assert!(matches!(next(&events), Event::Disconnected { peer: gone } if gone == peer));
        assert!(load_clients(&clients).is_empty());
        assert!(connect_browser(&service, &paired).is_err());
        let _ = std::fs::remove_file(clients);
    }

    #[test]
    fn a_browser_hears_from_the_machine_through_answers_to_its_pings() {
        let (service, events, clients) = start_web();
        let paired = pair(&service, &events, str::to_string).expect("pairs");
        let (mut stream, mut channel, hello) = connect_browser(&service, &paired).expect("connects");
        assert!(hello.features.has(Features::ANSWERS));
        assert!(matches!(next(&events), Event::Connected { .. }));
        // No pings of its own, which would look like answers.
        stream.set_read_timeout(Some(PING_EVERY + Duration::from_secs(1))).expect("sets a timeout");
        let quiet = secure::read_frame(&mut stream).expect_err("nothing comes unasked");
        assert!(matches!(quiet.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut));
        for _ in 0..3 {
            secure::write_frame(&mut stream, &channel.seal_ping().expect("seals")).expect("pings");
            let answer = channel.open(&secure::read_frame(&mut stream).expect("an answer")).expect("opens");
            assert!(matches!(answer, Incoming::Ping));
        }
        let _ = std::fs::remove_file(clients);
    }

    #[test]
    fn a_browser_that_stops_reading_for_a_while_stays_connected() {
        let (service, events, clients) = start_web();
        let paired = pair(&service, &events, str::to_string).expect("pairs");
        let (mut stream, mut channel, _) = connect_browser(&service, &paired).expect("connects");
        let peer = web::peer_of(&paired.client);
        assert!(matches!(next(&events), Event::Connected { .. }));
        // Far more than the socket holds, so the machine's writes wait.
        let pieces = 40;
        let messenger = service.messenger();
        let sending = std::thread::spawn(move || {
            (0..pieces)
                .all(|request| messenger.send_bulk(peer, Message::Data { request, bytes: vec![7; crate::CHUNK] }))
        });
        // The browser still pings, as a page does, but reads nothing for
        // longer than a handshake may take.
        let stalled = Instant::now();
        while stalled.elapsed() < HANDSHAKE_TIMEOUT + Duration::from_secs(2) {
            secure::write_frame(&mut stream, &channel.seal_ping().expect("seals")).expect("pings");
            std::thread::sleep(Duration::from_secs(1));
        }
        assert!(service.connected(peer), "the machine gave up on a browser that only paused");
        // Everything it sent still arrives, in order.
        let mut next_request = 0;
        while next_request < pieces {
            match channel.open(&secure::read_frame(&mut stream).expect("a message")).expect("opens") {
                Incoming::Ping => {}
                Incoming::Message(Message::Data { request, .. }) => {
                    assert_eq!(request, next_request);
                    next_request += 1;
                }
                Incoming::Message(other) => panic!("unexpected {other:?}"),
            }
        }
        assert!(sending.join().expect("sends"));
        assert!(events.try_recv().is_err(), "nothing else happened");
        let _ = std::fs::remove_file(clients);
    }

    #[test]
    fn forgetting_a_browser_says_when_it_cannot_be_saved() {
        let (service, events, clients) = start_web();
        let paired = pair(&service, &events, str::to_string).expect("pairs");
        // Something in the way of the file it writes first.
        let blocked = clients.with_extension("partial");
        std::fs::create_dir(&blocked).expect("a folder");
        assert!(service.forget_web_client(web::peer_of(&paired.client)).is_err());
        assert!(connect_browser(&service, &paired).is_err(), "gone for now all the same");
        let _ = std::fs::remove_dir(blocked);
        let _ = std::fs::remove_file(clients);
    }

    #[test]
    fn a_browser_forgotten_during_its_handshake_is_refused() {
        let (service, events, clients) = start_web();
        let paired = pair(&service, &events, str::to_string).expect("pairs");
        let mut stream = browser_stream(&service);
        let context = web::client_context(&paired.client);
        let mut channel = secure::handshake(&mut stream, &paired.secret, &context, true).expect("its key is right");
        // The service took its key as known, and waits for its hello.
        channel.open_hello(&secure::read_frame(&mut stream).expect("a hello")).expect("opens");
        assert!(service.forget_web_client(web::peer_of(&paired.client)).expect("saves"));
        let hello = Hello { protocol: PROTOCOL, machine: 1, name: String::new(), features: Features::VIDEO };
        secure::write_frame(&mut stream, &channel.seal_hello(&hello).expect("seals")).expect("sends");
        assert!(matches!(next(&events), Event::Refused { .. }));
        assert!(secure::read_frame(&mut stream).is_err());
        let _ = std::fs::remove_file(clients);
    }

    #[test]
    fn a_wrong_code_pairs_nothing() {
        let (service, events, clients) = start_web();
        assert!(
            pair(&service, &events, |code| format!("{:06}", (code.parse::<u32>().unwrap_or(0) + 1) % 1_000_000))
                .is_none()
        );
        assert!(matches!(next(&events), Event::Refused { .. }));
        assert!(service.web_clients().is_empty());
        let _ = std::fs::remove_file(clients);
    }

    #[test]
    fn a_stranger_is_refused_like_a_wrong_key() {
        let (service, events, _) = start_web();
        let stranger =
            Paired { client: [3; web::CLIENT_ID], secret: [4; web::SECRET], machine: 0, name: String::new() };
        assert!(connect_browser(&service, &stranger).is_err());
        assert!(matches!(next(&events), Event::Refused { .. }));
    }

    #[test]
    fn clients_are_kept_between_runs() {
        let path = std::env::temp_dir().join(format!("tileception-handoff-test-{:016x}", random_id()));
        let client = WebClient {
            peer: web::peer_of(&[9; web::CLIENT_ID]),
            name: "Tablet\nwith a newline".into(),
            mirror: true,
            stopped: true,
            key: [9; web::CLIENT_ID],
            secret: Zeroizing::new([8; web::SECRET]),
        };
        save_clients(&path, std::slice::from_ref(&client)).expect("saves");
        let loaded = load_clients(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!((loaded[0].peer, loaded[0].name.as_str()), (client.peer, "Tablet with a newline"));
        assert!(loaded[0].mirror);
        assert_eq!(loaded[0].secret, client.secret);
        // A line from before modes were kept: the whole rest is its name.
        let old = format!("{} {} Old phone\n", hex(&[7; web::CLIENT_ID]), hex(&[6; web::SECRET]));
        std::fs::write(&path, old).expect("writes");
        let loaded = load_clients(&path);
        assert_eq!((loaded[0].name.as_str(), loaded[0].mirror), ("Old phone", false));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn different_passphrases_are_refused() {
        let (first, first_events) = start("one", Vec::new());
        let (_second, second_events) = start("two", vec![format!("127.0.0.1:{}", first.port())]);
        assert!(matches!(next(&first_events), Event::Refused { .. }));
        assert!(matches!(next(&second_events), Event::Refused { .. }));
    }
}
