//! Receiving files from nearby devices that run LocalSend, into a folder,
//! for as long as the user asked to listen (`local_send.rs` is the sending
//! side).
//!
//! While it listens, this machine is listed on other devices: it announces
//! itself on the protocol's multicast group, and devices then register
//! with the HTTPS server here, which is how they come to list it. As the
//! protocol has it, the server's certificate is one this machine signed
//! itself, and its SHA-256 is the fingerprint devices are told and hold
//! the connection to. Every transfer is taken without asking, which is
//! why listening is started by hand and stops by itself when nothing came
//! for a while.
//!
//! Nothing here knows about the compositor: what happens is reported as
//! [`Event`]s.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::local_send::{self, Sender};

/// `[localsend]` in the config file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReceiveConfig {
    /// Where received files go when the command names no folder. Unset:
    /// the Downloads folder.
    pub folder: Option<String>,
    /// Listening stops after this many minutes without a transfer.
    pub idle_minutes: u32,
}

impl Default for ReceiveConfig {
    fn default() -> Self {
        ReceiveConfig { folder: None, idle_minutes: 10 }
    }
}

/// The largest request head and the largest description of a transfer.
const HEAD_LIMIT: usize = 64 * 1024;
const OFFER_LIMIT: u64 = 8 * 1024 * 1024;
/// A device gets this long for each step of a request.
const PATIENCE: Duration = Duration::from_secs(30);
/// Devices that announce themselves are answered at most this often each.
const ANSWER_EVERY: Duration = Duration::from_secs(20);
/// This machine says again that it listens this often, for devices whose
/// LocalSend was opened without announcing.
const REMIND_EVERY: Duration = Duration::from_secs(30);

/// What happened while listening.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// Devices can now send here, under this name.
    Listening { alias: String, port: u16 },
    /// A device began sending this many files.
    Offered { from: String, count: usize },
    /// A transfer ended: what arrived of it, and whether that is all.
    Received { from: String, files: Vec<PathBuf>, complete: bool },
    /// Listening ended, by itself after a quiet while or because of an error.
    Stopped(Result<(), String>),
}

/// The certificate this machine shows devices, and its key.
pub struct Identity {
    certificate: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    /// The certificate's SHA-256 in capital hex, as LocalSend writes it.
    pub fingerprint: String,
}

impl Identity {
    /// The identity kept in `folder`, made there with `openssl` the first
    /// time: an RSA key and a certificate for "LocalSend User", as the
    /// LocalSend app makes its own.
    pub fn load_or_make(folder: &Path) -> Result<Identity, String> {
        let certificate = folder.join("cert.pem");
        let key = folder.join("key.pem");
        if !certificate.is_file() || !key.is_file() {
            std::fs::create_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
            let made = Command::new("openssl")
                .args(["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-sha256", "-days", "36500"])
                .args(["-subj", "/CN=LocalSend User", "-keyout"])
                .arg(&key)
                .arg("-out")
                .arg(&certificate)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()
                .map_err(|error| format!("receiving needs openssl for its certificate: {error}"))?;
            if !made.status.success() {
                let said = String::from_utf8_lossy(&made.stderr);
                return Err(format!("openssl made no certificate: {}", said.lines().last().unwrap_or_default()));
            }
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600));
        }
        let unreadable = |what: &str| format!("the {what} in {} cannot be read", folder.display());
        let certificate = CertificateDer::from_pem_file(&certificate).map_err(|_| unreadable("certificate"))?;
        let key = PrivateKeyDer::from_pem_file(&key).map_err(|_| unreadable("key"))?;
        let fingerprint = fingerprint_of(&certificate);
        Ok(Identity { certificate, key, fingerprint })
    }

    /// The certificate and its key for the sending side, which shows them
    /// to the devices it sends to.
    pub(crate) fn shown(&self) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        (self.certificate.clone(), self.key.clone_key())
    }

    fn tls(&self) -> Result<Arc<rustls::ServerConfig>, String> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .with_no_client_auth()
            .with_single_cert(vec![self.certificate.clone()], self.key.clone_key())
            .map_err(|error| format!("the certificate cannot be used: {error}"))?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }
}

/// A certificate's SHA-256 in capital hex: what LocalSend names a device
/// by over HTTPS.
pub(crate) fn fingerprint_of(certificate: &[u8]) -> String {
    Sha256::digest(certificate).iter().map(|byte| format!("{byte:02X}")).collect()
}

/// Where this machine keeps its LocalSend certificate.
pub fn identity_folder() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"))
        .join("tileception/localsend")
}

/// The downloads folder a `user-dirs.dirs` file names, or `Downloads` in
/// the home folder.
pub fn downloads_in(listed: &str, home: &Path) -> PathBuf {
    let named = listed.lines().find_map(|line| line.trim().strip_prefix("XDG_DOWNLOAD_DIR="));
    let named = named.map(|value| value.trim().trim_matches('"'));
    match named.map(|value| (value.strip_prefix("$HOME"), value)) {
        Some((Some(rest), _)) if !rest.trim_matches('/').is_empty() => home.join(rest.trim_start_matches('/')),
        Some((None, value)) if value.starts_with('/') => PathBuf::from(value),
        _ => home.join("Downloads"),
    }
}

/// A running receiver. Dropping it does not stop it; [`Receiver::stop`] does.
#[derive(Clone)]
pub struct Receiver {
    stop: Arc<AtomicBool>,
}

impl Receiver {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// A transfer a device announced, and what arrived of it.
struct Session {
    from: String,
    address: IpAddr,
    /// Each file's token and the name the device gave it.
    files: HashMap<String, (String, String)>,
    arrived: Vec<PathBuf>,
}

struct Shared {
    folder: PathBuf,
    answer: String,
    sessions: Mutex<HashMap<String, Session>>,
    /// When a device last asked for or sent something.
    active: Mutex<Instant>,
    /// Files arriving right now.
    arriving: AtomicUsize,
    /// The files they are written to until they are whole, which are
    /// removed when listening ends before that.
    partial: Mutex<std::collections::HashSet<PathBuf>>,
    report: Box<dyn Fn(Event) + Send + Sync>,
}

impl Shared {
    fn touch(&self) {
        if let Ok(mut active) = self.active.lock() {
            *active = Instant::now();
        }
    }
}

/// Listens for transfers into `folder` until stopped, or until nothing
/// came for `idle`. `port` is the one to listen on, the protocol's unless
/// a test wants its own.
pub fn start(
    folder: PathBuf,
    idle: Duration,
    identity: &Identity,
    port: Option<u16>,
    report: impl Fn(Event) + Send + Sync + 'static,
) -> Result<Receiver, String> {
    std::fs::create_dir_all(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    let tls = identity.tls()?;
    // The protocol's port, which devices also try by themselves; any other
    // when a LocalSend on this machine has it.
    let wanted = port.unwrap_or(local_send::PORT);
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, wanted))
        .or_else(|_| TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)))
        .map_err(|error| format!("cannot listen: {error}"))?;
    listener.set_nonblocking(true).map_err(|error| error.to_string())?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    let mut sender = Sender::new();
    sender.fingerprint = identity.fingerprint.clone();
    let alias = sender.alias.clone();
    let mut hello = sender.info(port, true);
    hello["announce"] = Value::Bool(true);
    let hello = hello.to_string();
    let shared = Arc::new(Shared {
        folder,
        answer: sender.info(port, true).to_string(),
        sessions: Mutex::default(),
        active: Mutex::new(Instant::now()),
        arriving: AtomicUsize::new(0),
        partial: Mutex::default(),
        report: Box::new(report),
    });
    let stop = Arc::new(AtomicBool::new(false));
    let receiver = Receiver { stop: stop.clone() };
    let own = sender.fingerprint;
    let spawned = std::thread::Builder::new().name("tileception-localsend".into()).spawn(move || {
        (shared.report)(Event::Listening { alias, port });
        let socket = local_send::group_socket(false);
        let addresses = local_send::addresses();
        if let Some(socket) = &socket {
            for address in &addresses {
                let _ = socket.join_multicast_v4(&local_send::GROUP, address);
            }
            if addresses.is_empty() {
                let _ = socket.join_multicast_v4(&local_send::GROUP, &Ipv4Addr::UNSPECIFIED);
            }
        }
        let mut said: Option<Instant> = None;
        let mut answered: HashMap<String, Instant> = HashMap::new();
        let mut packet = [0u8; 4096];
        let ended = loop {
            if stop.load(Ordering::SeqCst) {
                break Ok(());
            }
            let quiet = shared.active.lock().map_or(Duration::ZERO, |active| active.elapsed());
            if quiet >= idle && shared.arriving.load(Ordering::SeqCst) == 0 {
                break Ok(());
            }
            let mut say = said.is_none_or(|said| said.elapsed() >= REMIND_EVERY);
            // A device that announces itself lists this machine once it
            // hears of it: say so again, but not in a loop with a device
            // that does the same.
            while let Some((length, _)) = socket.as_ref().and_then(|socket| socket.recv_from(&mut packet).ok()) {
                let Ok(message) = serde_json::from_slice::<Value>(&packet[..length]) else { continue };
                let Some(theirs) = message.get("fingerprint").and_then(Value::as_str) else { continue };
                let fresh = answered.get(theirs).is_none_or(|last| last.elapsed() >= ANSWER_EVERY);
                if theirs != own && fresh {
                    answered.insert(theirs.to_string(), Instant::now());
                    say = true;
                }
            }
            if let (true, Some(socket)) = (say, &socket) {
                local_send::announce(socket, hello.as_bytes(), &addresses);
                said = Some(Instant::now());
            }
            match listener.accept() {
                Ok((stream, from)) => {
                    let (shared, tls) = (shared.clone(), tls.clone());
                    let served = std::thread::Builder::new()
                        .name("tileception-localsend-request".into())
                        .spawn(move || serve(stream, from.ip(), &tls, &shared));
                    if let Err(error) = served {
                        tracing::warn!("localsend: cannot serve a device: {error}");
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => break Err(format!("cannot take connections: {error}")),
            }
        };
        // What half arrived is still reported, so it is not lost sight of.
        let left: Vec<Session> =
            shared.sessions.lock().map(|mut all| all.drain().map(|(_, one)| one).collect()).unwrap_or_default();
        for session in left {
            if !session.arrived.is_empty() {
                (shared.report)(Event::Received { from: session.from, files: session.arrived, complete: false });
            }
        }
        let partial: Vec<PathBuf> = shared.partial.lock().map(|mut all| all.drain().collect()).unwrap_or_default();
        for file in partial {
            let _ = std::fs::remove_file(file);
        }
        (shared.report)(Event::Stopped(ended));
    });
    spawned.map_err(|error| format!("cannot start listening: {error}"))?;
    Ok(receiver)
}

/// One request of a device, over TLS.
fn serve(stream: TcpStream, from: IpAddr, tls: &Arc<rustls::ServerConfig>, shared: &Shared) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(PATIENCE));
    let _ = stream.set_write_timeout(Some(PATIENCE));
    let Ok(connection) = rustls::ServerConnection::new(tls.clone()) else { return };
    let mut stream = BufReader::new(rustls::StreamOwned::new(connection, stream));
    // A device may ask several things over one connection.
    while let Some(request) = Request::read(&mut stream) {
        let (code, body) = answer(&request, &mut stream, from, shared);
        let reason = match code {
            200 => "OK",
            204 => "No Content",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            _ => "Error",
        };
        let reply = format!(
            "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let sent = stream.get_mut().write_all(reply.as_bytes()).and_then(|()| stream.get_mut().flush());
        if sent.is_err() || code >= 400 {
            break;
        }
    }
    stream.get_mut().conn.send_close_notify();
    let _ = stream.get_mut().flush();
}

/// How much of a request's body is to come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Body {
    Length(u64),
    Chunked,
}

/// The head of a request.
#[derive(Debug, PartialEq, Eq)]
struct Request {
    method: String,
    route: String,
    query: HashMap<String, String>,
    body: Body,
    /// The device waits for a go-ahead before it sends the body.
    expects: bool,
}

impl Request {
    fn read(stream: &mut impl BufRead) -> Option<Request> {
        let mut head = Vec::new();
        loop {
            let before = head.len();
            let read = stream.take((HEAD_LIMIT - before) as u64 + 1).read_until(b'\n', &mut head).ok()?;
            if read == 0 || head.len() > HEAD_LIMIT {
                return None;
            }
            if &head[before..] == b"\r\n" || &head[before..] == b"\n" {
                break;
            }
        }
        Request::parse(&String::from_utf8_lossy(&head))
    }

    fn parse(head: &str) -> Option<Request> {
        let mut lines = head.lines();
        let mut first = lines.next()?.split_whitespace();
        let (method, target) = (first.next()?, first.next()?);
        let (route, query) = target.split_once('?').unwrap_or((target, ""));
        let query = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(name, value)| (unescaped(name), unescaped(value)))
            .collect();
        let mut body = Body::Length(0);
        let mut expects = false;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else { continue };
            let value = value.trim();
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => body = Body::Length(value.parse().ok()?),
                "transfer-encoding" if value.to_ascii_lowercase().contains("chunked") => body = Body::Chunked,
                "expect" => expects = value.eq_ignore_ascii_case("100-continue"),
                _ => {}
            }
        }
        Some(Request { method: method.to_string(), route: route.to_string(), query, body, expects })
    }
}

/// `%41` and `+` in an address, as what they stand for.
fn unescaped(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut place_now = 0;
    while place_now < bytes.len() {
        let hex = |place: usize| bytes.get(place).and_then(|byte| char::from(*byte).to_digit(16));
        match (bytes[place_now], hex(place_now + 1), hex(place_now + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                place_now += 3;
            }
            (b'+', ..) => {
                out.push(b' ');
                place_now += 1;
            }
            (byte, ..) => {
                out.push(byte);
                place_now += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Copies a request's body into `into`, at most `limit` bytes of it. The
/// bytes copied; an error also when the body is larger.
fn take_body(stream: &mut impl BufRead, body: Body, into: &mut impl Write, limit: u64) -> std::io::Result<u64> {
    let too_large = || std::io::Error::new(std::io::ErrorKind::InvalidData, "more was sent than announced");
    let broken = || std::io::Error::new(std::io::ErrorKind::InvalidData, "the body is not as HTTP has it");
    match body {
        Body::Length(length) if length > limit => Err(too_large()),
        Body::Length(length) => {
            let copied = std::io::copy(&mut stream.take(length), into)?;
            if copied == length { Ok(copied) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) }
        }
        Body::Chunked => {
            let mut total = 0u64;
            loop {
                let mut line = String::new();
                stream.take(1024).read_line(&mut line)?;
                let size = line.trim().split(';').next().unwrap_or_default();
                let size = u64::from_str_radix(size, 16).map_err(|_| broken())?;
                if size == 0 {
                    // The lines after the last piece, up to an empty one.
                    loop {
                        let mut last = String::new();
                        if stream.take(1024).read_line(&mut last)? == 0 || last.trim().is_empty() {
                            return Ok(total);
                        }
                    }
                }
                total = total.checked_add(size).filter(|total| *total <= limit).ok_or_else(too_large)?;
                if std::io::copy(&mut stream.take(size), into)? != size {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
                let mut end = String::new();
                stream.take(2).read_line(&mut end)?;
            }
        }
    }
}

/// Reads a device's answer to a request: its code and what came with it,
/// at most `limit` bytes.
pub(crate) fn read_answer(stream: &mut impl BufRead, limit: u64) -> std::io::Result<(u32, Vec<u8>)> {
    let broken = || std::io::Error::new(std::io::ErrorKind::InvalidData, "the answer is not as HTTP has it");
    loop {
        let mut head = Vec::new();
        loop {
            let before = head.len();
            let read = stream.take((HEAD_LIMIT - before) as u64 + 1).read_until(b'\n', &mut head)?;
            if read == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            if head.len() > HEAD_LIMIT {
                return Err(broken());
            }
            if &head[before..] == b"\r\n" || &head[before..] == b"\n" {
                break;
            }
        }
        let head = String::from_utf8_lossy(&head);
        let mut lines = head.lines();
        let first = lines.next().unwrap_or_default();
        let code: u32 = first.split_whitespace().nth(1).and_then(|code| code.parse().ok()).ok_or_else(broken)?;
        // A go-ahead before the answer itself.
        if (100..200).contains(&code) {
            continue;
        }
        let mut body = None;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else { continue };
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => body = Some(Body::Length(value.trim().parse().map_err(|_| broken())?)),
                "transfer-encoding" if value.to_ascii_lowercase().contains("chunked") => body = Some(Body::Chunked),
                _ => {}
            }
        }
        let mut said = Vec::new();
        match body {
            Some(body) => {
                take_body(stream, body, &mut said, limit)?;
            }
            None if code == 204 || code == 304 => {}
            // Neither said: what comes until the device closes the
            // connection, which some close without a word over TLS.
            None => match stream.take(limit).read_to_end(&mut said) {
                Err(error) if error.kind() != std::io::ErrorKind::UnexpectedEof => return Err(error),
                _ => {}
            },
        }
        return Ok((code, said));
    }
}

/// Carries a request out: the answer's code and body.
fn answer(
    request: &Request,
    stream: &mut BufReader<rustls::StreamOwned<rustls::ServerConnection, TcpStream>>,
    from: IpAddr,
    shared: &Shared,
) -> (u16, String) {
    if request.expects {
        let _ = stream.get_mut().write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.get_mut().flush();
    }
    let route = request.route.trim_start_matches("/api/localsend/v2/");
    if route == request.route {
        return (404, String::new());
    }
    match (request.method.as_str(), route) {
        ("GET", "info") => (200, shared.answer.clone()),
        ("POST", "register") => {
            // The device describes itself; this machine only receives.
            let read = take_body(stream, request.body, &mut std::io::sink(), OFFER_LIMIT);
            if read.is_ok() { (200, shared.answer.clone()) } else { (400, String::new()) }
        }
        ("POST", "prepare-upload") => {
            let mut offer = Vec::new();
            if take_body(stream, request.body, &mut offer, OFFER_LIMIT).is_err() {
                return (400, String::new());
            }
            shared.touch();
            match accept_offer(&offer, from, shared) {
                Some(reply) => (200, reply),
                None => (400, String::new()),
            }
        }
        ("POST", "upload") => {
            shared.arriving.fetch_add(1, Ordering::SeqCst);
            let code = take_file(request, stream, from, shared);
            shared.arriving.fetch_sub(1, Ordering::SeqCst);
            shared.touch();
            (code, String::new())
        }
        ("POST", "cancel") => {
            let _ = take_body(stream, request.body, &mut std::io::sink(), OFFER_LIMIT);
            let session = request.query.get("sessionId").and_then(|session| {
                let mut sessions = shared.sessions.lock().ok()?;
                // Only the device whose transfer it is may call it off.
                sessions.get(session).filter(|session| session.address == from)?;
                sessions.remove(session)
            });
            if let Some(session) = session.filter(|session| !session.arrived.is_empty()) {
                (shared.report)(Event::Received { from: session.from, files: session.arrived, complete: false });
            }
            (200, String::new())
        }
        _ => (404, String::new()),
    }
}

fn random_word() -> String {
    let mut random = [0u8; 16];
    let _ = getrandom::fill(&mut random);
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Takes all of what a device offers: the session and a token for each file.
fn accept_offer(offer: &[u8], from: IpAddr, shared: &Shared) -> Option<String> {
    let offer: Value = serde_json::from_slice(offer).ok()?;
    let alias = offer.get("info").and_then(|info| info.get("alias")).and_then(Value::as_str).unwrap_or("A device");
    let alias: String = alias.chars().filter(|letter| !letter.is_control()).take(60).collect();
    let offered = offer.get("files")?.as_object()?;
    let mut files = HashMap::new();
    let mut tokens = serde_json::Map::new();
    for (key, file) in offered {
        let name = file.get("fileName").and_then(Value::as_str).unwrap_or(key);
        let token = random_word();
        tokens.insert(key.clone(), Value::String(token.clone()));
        files.insert(key.clone(), (token, name.to_string()));
    }
    if files.is_empty() {
        return None;
    }
    let session = random_word();
    let count = files.len();
    shared
        .sessions
        .lock()
        .ok()?
        .insert(session.clone(), Session { from: alias.clone(), address: from, files, arrived: Vec::new() });
    (shared.report)(Event::Offered { from: alias, count });
    Some(json!({ "sessionId": session, "files": tokens }).to_string())
}

/// Where a file a device named goes under `folder`: never outside it, and
/// never a hidden file, which in a home folder could be one that programs
/// run or read their settings from.
fn place_for(folder: &Path, name: &str) -> PathBuf {
    let mut parts: Vec<String> = name
        .split(['/', '\\'])
        .map(|part| {
            let clean: String = part.chars().filter(|letter| !letter.is_control()).collect();
            clean.trim().trim_start_matches('.').trim().to_string()
        })
        .filter(|part| !part.is_empty())
        .collect();
    let last = parts.pop().unwrap_or_else(|| "file".to_string());
    let mut within = folder.to_path_buf();
    within.extend(parts);
    within.join(last)
}

/// Writes an uploaded file into the folder. The answer's code.
fn take_file(
    request: &Request,
    stream: &mut BufReader<rustls::StreamOwned<rustls::ServerConnection, TcpStream>>,
    from: IpAddr,
    shared: &Shared,
) -> u16 {
    let wanted = |name: &str| request.query.get(name).cloned().unwrap_or_default();
    let (session, file, token) = (wanted("sessionId"), wanted("fileId"), wanted("token"));
    let name = {
        let Ok(sessions) = shared.sessions.lock() else { return 500 };
        let known = sessions.get(&session).filter(|known| known.address == from);
        match known.and_then(|known| known.files.get(&file)) {
            Some((expected, name)) if *expected == token => name.clone(),
            _ => return 403,
        }
    };
    let place = place_for(&shared.folder, &name);
    let within = place.parent().unwrap_or(&shared.folder).to_path_buf();
    if std::fs::create_dir_all(&within).is_err() {
        return 500;
    }
    // Under a name of its own while it arrives, so a half file is not
    // taken for a whole one; then under a name nothing there has yet.
    let partial = within.join(format!(".{}.part", random_word()));
    if let Ok(mut all) = shared.partial.lock() {
        all.insert(partial.clone());
    }
    let written = std::fs::File::create(&partial).and_then(|mut into| {
        take_body(stream, request.body, &mut into, u64::MAX)?;
        into.flush()
    });
    if let Ok(mut all) = shared.partial.lock() {
        all.remove(&partial);
    }
    if let Err(error) = written {
        tracing::warn!("localsend: {name} did not arrive: {error}");
        let _ = std::fs::remove_file(&partial);
        return 500;
    }
    let last = place.file_name().map(|last| last.to_string_lossy().into_owned()).unwrap_or_default();
    let place = crate::jobs::unique_in(&within, &last, &mut std::collections::HashSet::new());
    if std::fs::rename(&partial, &place).is_err() {
        let _ = std::fs::remove_file(&partial);
        return 500;
    }
    let done = {
        let Ok(mut sessions) = shared.sessions.lock() else { return 500 };
        let Some(known) = sessions.get_mut(&session) else { return 200 };
        known.files.remove(&file);
        known.arrived.push(place);
        if known.files.is_empty() { sessions.remove(&session) } else { None }
    };
    if let Some(session) = done {
        (shared.report)(Event::Received { from: session.from, files: session.arrived, complete: true });
    }
    200
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use std::sync::mpsc;

    use crate::local_send::{Device, Peer, Wait};

    use super::*;

    #[test]
    fn received_files_go_to_the_downloads_folder_the_desktop_names() {
        let home = Path::new("/home/me");
        assert_eq!(downloads_in("", home), home.join("Downloads"));
        let listed = "XDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Inbox\"\n";
        assert_eq!(downloads_in(listed, home), home.join("Inbox"));
        assert_eq!(downloads_in("XDG_DOWNLOAD_DIR=\"/data/in\"", home), PathBuf::from("/data/in"));
        // Set to the home folder itself means there is none.
        assert_eq!(downloads_in("XDG_DOWNLOAD_DIR=\"$HOME/\"", home), home.join("Downloads"));
    }

    #[test]
    fn requests_are_read_with_their_address_and_body_kind() {
        let head = "POST /api/localsend/v2/upload?sessionId=a%20b&fileId=f+1&token=t HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n";
        let request = Request::read(&mut head.as_bytes()).unwrap();
        assert_eq!((request.method.as_str(), request.route.as_str()), ("POST", "/api/localsend/v2/upload"));
        assert_eq!(request.query["sessionId"], "a b");
        assert_eq!(request.query["fileId"], "f 1");
        assert_eq!(request.body, Body::Chunked);
        assert!(request.expects);
        let sized = Request::parse("POST /x HTTP/1.1\r\ncontent-length: 12\r\n\r\n").unwrap();
        assert_eq!(sized.body, Body::Length(12));
        assert!(Request::read(&mut "".as_bytes()).is_none());
    }

    #[test]
    fn bodies_arrive_whole_in_pieces_or_by_length() {
        let mut out = Vec::new();
        let pieces = "5\r\nhello\r\n6;note=1\r\n world\r\n0\r\n\r\nnext";
        let mut stream = pieces.as_bytes();
        assert_eq!(take_body(&mut stream, Body::Chunked, &mut out, 100).unwrap(), 11);
        assert_eq!(out, b"hello world");
        // The next request is left where it is.
        assert_eq!(stream, b"next");
        let mut out = Vec::new();
        assert_eq!(take_body(&mut "abcdef".as_bytes(), Body::Length(4), &mut out, 100).unwrap(), 4);
        assert_eq!(out, b"abcd");
        assert!(take_body(&mut "abc".as_bytes(), Body::Length(4), &mut Vec::new(), 100).is_err());
        assert!(take_body(&mut pieces.as_bytes(), Body::Chunked, &mut Vec::new(), 8).is_err());
        assert!(take_body(&mut "zz\r\n".as_bytes(), Body::Chunked, &mut Vec::new(), 8).is_err());
    }

    #[test]
    fn a_named_file_stays_in_the_folder_and_in_sight() {
        let folder = Path::new("/home/me/Downloads");
        assert_eq!(place_for(folder, "photo.jpg"), folder.join("photo.jpg"));
        assert_eq!(place_for(folder, "trip/day 1/a.jpg"), folder.join("trip/day 1/a.jpg"));
        assert_eq!(place_for(folder, "../../.ssh/authorized_keys"), folder.join("ssh/authorized_keys"));
        assert_eq!(place_for(folder, "/etc/passwd"), folder.join("etc/passwd"));
        assert_eq!(place_for(folder, "..\\..\\.bashrc"), folder.join("bashrc"));
        assert_eq!(place_for(folder, ".config/autostart/x.desktop"), folder.join("config/autostart/x.desktop"));
        assert_eq!(place_for(folder, "../.."), folder.join("file"));
    }

    fn has(program: &str) -> bool {
        Command::new(program).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
    }

    /// A receiver on a port of its own, and what it reports.
    fn listening(into: &Path, identity: &Identity) -> (Receiver, u16, mpsc::Receiver<Event>) {
        let (events, heard) = mpsc::channel();
        let events = Mutex::new(events);
        let receiver = start(into.to_path_buf(), Duration::from_secs(60), identity, Some(0), move |event| {
            let _ = events.lock().unwrap().send(event);
        })
        .unwrap();
        let Event::Listening { port, .. } = heard.recv_timeout(Duration::from_secs(20)).unwrap() else {
            panic!("not listening")
        };
        (receiver, port, heard)
    }

    /// The sending side of this very program, showing its certificate to a
    /// receiver that shows the one announced, and a device that sends in
    /// pieces as the LocalSend app does.
    #[test]
    fn files_sent_over_tls_arrive_in_the_folder() {
        if !has("openssl") {
            return;
        }
        let root = std::env::temp_dir().join(format!("tileception-receive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let identity = Identity::load_or_make(&root.join("identity")).unwrap();
        assert_eq!(identity.fingerprint.len(), 64);
        assert_eq!(identity.fingerprint, identity.fingerprint.to_uppercase());
        // Kept: a second start shows devices the same certificate.
        assert_eq!(Identity::load_or_make(&root.join("identity")).unwrap().fingerprint, identity.fingerprint);
        // The fingerprint is the one openssl gives for the certificate.
        let shown = Command::new("openssl")
            .args(["x509", "-noout", "-fingerprint", "-sha256", "-in"])
            .arg(root.join("identity/cert.pem"))
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&shown.stdout).replace(':', "");
        assert!(shown.trim().ends_with(&identity.fingerprint), "{shown}");

        let into = root.join("into");
        let (receiver, port, heard) = listening(&into, &identity);
        let wait = Duration::from_secs(20);
        std::fs::create_dir_all(root.join("out/trip")).unwrap();
        std::fs::write(root.join("out/trip/a.txt"), b"first").unwrap();
        std::fs::write(root.join("out/big.bin"), vec![9u8; 400_000]).unwrap();
        // One that is there already keeps its place.
        std::fs::create_dir_all(&into).unwrap();
        std::fs::write(into.join("big.bin"), b"old").unwrap();
        // Announced in small letters, which is the same fingerprint.
        let peer = Peer::for_test("This machine", IpAddr::V4(Ipv4Addr::LOCALHOST), port, true)
            .announcing(&identity.fingerprint.to_lowercase());
        let sent =
            local_send::send(&peer, None, Some(&identity), &[root.join("out/trip"), root.join("out/big.bin")], &|| {
                false
            });
        assert_eq!(sent, Ok(2));
        assert!(matches!(heard.recv_timeout(wait).unwrap(), Event::Offered { count: 2, .. }));
        let Event::Received { files, complete, .. } = heard.recv_timeout(wait).unwrap() else { panic!("not received") };
        assert!(complete);
        assert_eq!(files, [into.join("trip/a.txt"), into.join("big 2.bin")]);
        assert_eq!(std::fs::read(into.join("trip/a.txt")).unwrap(), b"first");
        assert_eq!(std::fs::read(into.join("big 2.bin")).unwrap(), vec![9u8; 400_000]);
        assert_eq!(std::fs::read(into.join("big.bin")).unwrap(), b"old");

        // In pieces, without a length, as the LocalSend app sends.
        let device = Device::new(&peer, None).unwrap();
        let offer = r#"{"info":{"alias":"Phone"},"files":{"x":{"id":"x","fileName":"../.hidden/note.txt","size":5}}}"#;
        let (code, reply) = device
            .post(
                "prepare-upload",
                "application/json",
                &mut offer.as_bytes(),
                offer.len() as u64,
                Wait::ForUser,
                &|| false,
            )
            .unwrap();
        assert_eq!(code, 200);
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        let (session, token) = (reply["sessionId"].as_str().unwrap(), reply["files"]["x"].as_str().unwrap());
        let within = Wait::Within(wait);
        let wrong = format!("upload?sessionId={session}&fileId=x&token=wrong");
        let (code, _) =
            device.post(&wrong, "application/octet-stream", &mut "nope".as_bytes(), 4, within, &|| false).unwrap();
        assert_eq!(code, 403);
        let mut link = device.connect().unwrap();
        let upload = format!(
            "POST /api/localsend/v2/upload?sessionId={session}&fileId=x&token={token} HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nhel\r\n2\r\nlo\r\n0\r\n\r\n"
        );
        link.write_all(upload.as_bytes()).unwrap();
        link.flush().unwrap();
        assert_eq!(read_answer(&mut BufReader::new(link), 1024).unwrap().0, 200);
        assert!(matches!(heard.recv_timeout(wait).unwrap(), Event::Offered { count: 1, .. }));
        let Event::Received { from, files, .. } = heard.recv_timeout(wait).unwrap() else { panic!("not received") };
        assert_eq!(from, "Phone");
        assert_eq!(files, [into.join("hidden/note.txt")]);
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"hello");

        receiver.stop();
        assert_eq!(heard.recv_timeout(wait).unwrap(), Event::Stopped(Ok(())));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A device that shows another certificate than the one it announced
    /// is not sent to, as LocalSend has it.
    #[test]
    fn a_device_that_shows_another_certificate_is_not_sent_to() {
        if !has("openssl") {
            return;
        }
        let root = std::env::temp_dir().join(format!("tileception-receive-other-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let identity = Identity::load_or_make(&root.join("identity")).unwrap();
        let other = Identity::load_or_make(&root.join("other")).unwrap();
        assert_ne!(identity.fingerprint, other.fingerprint);
        let into = root.join("into");
        let (receiver, port, heard) = listening(&into, &identity);
        std::fs::create_dir_all(root.join("out")).unwrap();
        std::fs::write(root.join("out/a.txt"), b"a").unwrap();
        let peer = Peer::for_test("Phone", IpAddr::V4(Ipv4Addr::LOCALHOST), port, true);
        let refused = local_send::send(
            &peer.clone().announcing(&other.fingerprint),
            None,
            Some(&identity),
            &[root.join("out/a.txt")],
            &|| false,
        );
        assert_eq!(
            refused,
            Err("Phone shows another certificate than the one it announced, so nothing was sent".into())
        );
        // Nothing was offered: the next event is the one the right
        // certificate brings.
        let sent = local_send::send(
            &peer.announcing(&identity.fingerprint),
            None,
            Some(&identity),
            &[root.join("out/a.txt")],
            &|| false,
        );
        assert_eq!(sent, Ok(1));
        assert!(matches!(heard.recv_timeout(Duration::from_secs(20)).unwrap(), Event::Offered { count: 1, .. }));
        receiver.stop();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn listening_stops_by_itself_when_nothing_comes() {
        if !has("openssl") {
            return;
        }
        let root = std::env::temp_dir().join(format!("tileception-receive-idle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let identity = Identity::load_or_make(&root.join("identity")).unwrap();
        let (events, heard) = mpsc::channel();
        let events = Mutex::new(events);
        start(root.join("into"), Duration::from_millis(200), &identity, Some(0), move |event| {
            let _ = events.lock().unwrap().send(event);
        })
        .unwrap();
        assert!(matches!(heard.recv_timeout(Duration::from_secs(5)).unwrap(), Event::Listening { .. }));
        assert_eq!(heard.recv_timeout(Duration::from_secs(5)).unwrap(), Event::Stopped(Ok(())));
        let _ = std::fs::remove_dir_all(&root);
    }
}
