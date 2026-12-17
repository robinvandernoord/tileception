//! Sending files to a nearby device that runs LocalSend, over the local
//! network: finding the devices and the requests of an upload
//! (`local_receive.rs` is the receiving side).
//!
//! This follows version 2 of the LocalSend protocol. Devices are found by
//! announcing on its multicast group; they answer with a request to a
//! small listener opened for the search, or on the group. Files go
//! straight to the device over HTTPS, in a step of a file job, so they
//! are cancelled like any other. Devices sign their own certificates, so
//! none is checked against an authority: as in LocalSend itself, what is
//! checked is that the device shows the certificate whose fingerprint it
//! announced, and this machine shows its own, which current LocalSend
//! asks every sender for.

use std::{
    collections::HashMap,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::local_receive::Identity;

/// The protocol's multicast group and port.
pub(crate) const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
pub(crate) const PORT: u16 = 53317;
const VERSION: &str = "2.1";
/// How long a search listens for devices.
pub const SEARCH: Duration = Duration::from_millis(2000);
/// The search announces itself again after this, for devices that missed
/// the first time.
const AGAIN: Duration = Duration::from_millis(500);
/// The largest register request read from a device.
const REQUEST_LIMIT: usize = 64 * 1024;

/// A device that takes files.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Peer {
    pub alias: String,
    pub address: IpAddr,
    pub port: u16,
    pub https: bool,
    /// What the device says it is, such as "Pixel 8" or "Windows".
    pub model: Option<String>,
    fingerprint: String,
}

impl Peer {
    /// The device a message describes, sent from `address`.
    fn from_message(message: &Value, address: IpAddr) -> Option<Peer> {
        let alias = message.get("alias")?.as_str()?.trim();
        if alias.is_empty() {
            return None;
        }
        let port = message.get("port").and_then(Value::as_u64).and_then(|port| u16::try_from(port).ok());
        Some(Peer {
            alias: alias.chars().filter(|letter| !letter.is_control()).take(60).collect(),
            address,
            port: port.filter(|port| *port != 0).unwrap_or(PORT),
            https: message.get("protocol").and_then(Value::as_str) != Some("http"),
            model: message.get("deviceModel").and_then(Value::as_str).map(str::to_string),
            fingerprint: message.get("fingerprint").and_then(Value::as_str).unwrap_or_default().to_string(),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(alias: &str, address: IpAddr, port: u16, https: bool) -> Peer {
        Peer { alias: alias.into(), address, port, https, model: None, fingerprint: String::new() }
    }

    /// The same device, announcing this fingerprint.
    #[cfg(test)]
    pub(crate) fn announcing(self, fingerprint: &str) -> Peer {
        Peer { fingerprint: fingerprint.into(), ..self }
    }

    /// The name with what tells two devices of one name apart.
    pub fn label(&self) -> String {
        match &self.model {
            Some(model) if !model.is_empty() && !self.alias.contains(model.as_str()) => {
                format!("{} ({model})", self.alias)
            }
            _ => self.alias.clone(),
        }
    }
}

/// How this machine introduces itself.
pub(crate) struct Sender {
    pub(crate) alias: String,
    pub(crate) fingerprint: String,
}

impl Sender {
    pub(crate) fn new() -> Sender {
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        let name = name.trim();
        let mut random = [0u8; 16];
        // Without random bytes the fingerprint is still unlike a device's.
        let _ = getrandom::fill(&mut random);
        Sender {
            alias: if name.is_empty() { "Tileception".into() } else { name.to_string() },
            fingerprint: random.iter().map(|byte| format!("{byte:02x}")).collect(),
        }
    }

    /// What devices are told: where this machine listens, and whether
    /// over HTTPS.
    pub(crate) fn info(&self, port: u16, https: bool) -> Value {
        json!({
            "alias": self.alias,
            "version": VERSION,
            "deviceModel": "Linux",
            "deviceType": "desktop",
            "fingerprint": self.fingerprint,
            "port": port,
            "protocol": if https { "https" } else { "http" },
            "download": false,
        })
    }
}

/// The devices found so far, without this machine and without doubles.
#[derive(Default)]
struct Found {
    peers: Vec<Peer>,
}

impl Found {
    fn add(&mut self, sender: &Sender, message: &[u8], address: IpAddr) {
        let Ok(message) = serde_json::from_slice::<Value>(message) else { return };
        let Some(peer) = Peer::from_message(&message, address) else { return };
        let known = |other: &Peer| {
            (other.address == peer.address && other.port == peer.port)
                || (!peer.fingerprint.is_empty() && other.fingerprint == peer.fingerprint)
        };
        if peer.fingerprint != sender.fingerprint && !self.peers.iter().any(known) {
            self.peers.push(peer);
        }
    }

    fn sorted(mut self) -> Vec<Peer> {
        self.peers.sort_by_key(|peer| (peer.alias.to_lowercase(), peer.address));
        self.peers
    }
}

/// This machine's addresses on its networks.
pub(crate) fn addresses() -> Vec<Ipv4Addr> {
    let interfaces = if_addrs::get_if_addrs().unwrap_or_default();
    let mut addresses: Vec<Ipv4Addr> = interfaces
        .iter()
        .filter(|interface| !interface.is_loopback())
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(address) => Some(address),
            IpAddr::V6(_) => None,
        })
        .collect();
    addresses.sort();
    addresses.dedup();
    addresses
}

/// A socket on the protocol's port, shared with a LocalSend that runs
/// here, or on any port when that one cannot be had: answers on the group
/// are then missed, and devices are heard through the listener only.
pub(crate) fn group_socket(own: bool) -> Option<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let shared = || {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).ok()?;
        socket.set_reuse_address(true).ok()?;
        socket.bind(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, PORT)).into()).ok()?;
        Some(UdpSocket::from(socket))
    };
    let socket = shared().or_else(|| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok())?;
    socket.set_nonblocking(true).ok()?;
    // A LocalSend on this machine is not somewhere to send to.
    let _ = socket.set_multicast_loop_v4(own);
    Some(socket)
}

/// Says on every network that this machine looks for devices.
pub(crate) fn announce(socket: &UdpSocket, message: &[u8], addresses: &[Ipv4Addr]) {
    let group = SocketAddrV4::new(GROUP, PORT);
    if addresses.is_empty() {
        let _ = socket.send_to(message, group);
    }
    let socket = socket2::SockRef::from(socket);
    for address in addresses {
        if socket.set_multicast_if_v4(address).is_ok() {
            let _ = socket.send_to(message, &SocketAddr::V4(group).into());
        }
    }
}

/// Looks for devices for `wait`. Blocks, so it is run off the main thread.
/// `own` also finds a LocalSend that runs on this machine, which is not
/// somewhere to send to except to try things out.
pub fn discover(wait: Duration, own: bool) -> Vec<Peer> {
    let sender = Sender::new();
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).ok();
    if let Some(listener) = &listener {
        let _ = listener.set_nonblocking(true);
    }
    let port = listener.as_ref().and_then(|listener| listener.local_addr().ok()).map_or(PORT, |address| address.port());
    let Some(socket) = group_socket(own) else { return Vec::new() };
    let addresses = addresses();
    for address in &addresses {
        let _ = socket.join_multicast_v4(&GROUP, address);
    }
    if addresses.is_empty() {
        let _ = socket.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED);
    }
    let mut hello = sender.info(port, false);
    hello["announce"] = Value::Bool(true);
    let hello = hello.to_string();
    let answer = sender.info(port, false).to_string();
    let started = Instant::now();
    let mut found = Found::default();
    let mut said = 0;
    let mut packet = [0u8; 4096];
    while started.elapsed() < wait {
        if said == 0 || (said == 1 && started.elapsed() >= AGAIN) {
            announce(&socket, hello.as_bytes(), &addresses);
            said += 1;
        }
        while let Ok((length, from)) = socket.recv_from(&mut packet) {
            found.add(&sender, &packet[..length], from.ip());
        }
        while let Some((stream, from)) = listener.as_ref().and_then(|listener| listener.accept().ok()) {
            if let Some(body) = registered(stream, &answer) {
                found.add(&sender, &body, from.ip());
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    found.sorted()
}

/// Reads a device's register request and answers it. The request's body,
/// which describes the device.
fn registered(mut stream: TcpStream, answer: &str) -> Option<Vec<u8>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_millis(300))).ok()?;
    stream.set_write_timeout(Some(Duration::from_millis(300))).ok()?;
    let mut request = Vec::new();
    let mut chunk = [0u8; 2048];
    let body = loop {
        match request_body(&request) {
            Some(Ok(body)) => break Some(body),
            Some(Err(())) => break None,
            None if request.len() > REQUEST_LIMIT => break None,
            None => {}
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break None,
            Ok(length) => request.extend_from_slice(&chunk[..length]),
        }
    };
    let reply = match &body {
        Some(_) => format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
            answer.len()
        ),
        None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
    };
    let _ = stream.write_all(reply.as_bytes());
    body
}

/// The body of a register request, once all of it has arrived: none while
/// more is to come, an error for any other request.
fn request_body(request: &[u8]) -> Option<Result<Vec<u8>, ()>> {
    let end = request.windows(4).position(|window| window == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&request[..end]);
    let mut lines = head.lines();
    let first = lines.next().unwrap_or_default();
    if !first.starts_with("POST ") || !first.contains("/api/localsend/") || !first.contains("/register") {
        return Some(Err(()));
    }
    let length = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok());
    let Some(length) = length.filter(|length| *length <= REQUEST_LIMIT) else { return Some(Err(())) };
    let body = &request[end + 4..];
    (body.len() >= length).then(|| Ok(body[..length].to_vec()))
}

/// A file to send, under the name the device gets it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    key: String,
    path: PathBuf,
    name: String,
    size: u64,
}

/// The files of what was dragged: a folder gives the files in it, named
/// with the folders they are in.
pub fn items(inputs: &[PathBuf]) -> Result<Vec<Item>, String> {
    fn walk(path: &Path, name: String, items: &mut Vec<Item>) -> Result<(), String> {
        let about = std::fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
        if about.is_dir() {
            let listed = std::fs::read_dir(path).map_err(|error| format!("{}: {error}", path.display()))?;
            let mut inside: Vec<PathBuf> = listed.filter_map(|entry| entry.ok().map(|entry| entry.path())).collect();
            inside.sort();
            for path in inside {
                let Some(last) = path.file_name() else { continue };
                walk(&path, format!("{name}/{}", last.to_string_lossy()), items)?;
            }
        } else if about.is_file() {
            items.push(Item { key: format!("file{}", items.len()), path: path.to_path_buf(), name, size: about.len() });
        }
        Ok(())
    }
    let mut items = Vec::new();
    for input in inputs {
        let name = input.file_name().ok_or("a file without a name cannot be sent")?;
        walk(input, name.to_string_lossy().into_owned(), &mut items)?;
    }
    Ok(items)
}

/// The kind of file, which the device shows an icon for.
fn kind(name: &str) -> &'static str {
    let extension = name.rsplit_once('.').map(|(_, extension)| extension.to_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "svg" => "image/svg+xml",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "apk" => "application/vnd.android.package-archive",
        "txt" | "md" | "log" => "text/plain",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
}

/// What asks a device whether it takes the files.
fn prepare_body(sender: &Sender, items: &[Item]) -> String {
    let files: serde_json::Map<String, Value> = items
        .iter()
        .map(|item| {
            let file =
                json!({ "id": item.key, "fileName": item.name, "size": item.size, "fileType": kind(&item.name) });
            (item.key.clone(), file)
        })
        .collect();
    json!({ "info": sender.info(PORT, false), "files": files }).to_string()
}

/// The session and the token of each file the device takes.
fn accepted(answer: &str) -> Result<(String, HashMap<String, String>), String> {
    let answer: Value = serde_json::from_str(answer).map_err(|_| "the device gave an answer that is not understood")?;
    let session = answer.get("sessionId").and_then(Value::as_str).ok_or("the device opened no session")?;
    let tokens = answer.get("files").and_then(Value::as_object).ok_or("the device named no files")?;
    let tokens = tokens.iter().filter_map(|(file, token)| Some((file.clone(), token.as_str()?.to_string()))).collect();
    Ok((session.to_string(), tokens))
}

/// The failure of a send to a device that wants a PIN first, or another
/// one than it was given. Tileception then asks for it and sends again.
pub const PIN_ASKED: &str = "the device asks for a PIN";

/// Why a device did not take what it was asked to.
fn refusal(code: u32, alias: &str) -> String {
    match code {
        401 => PIN_ASKED.to_string(),
        403 => format!("{alias} declined"),
        409 => format!("{alias} is busy with another transfer"),
        429 => format!("{alias} was asked too often; try again in a moment"),
        code => format!("{alias} answered with an error ({code})"),
    }
}

/// Keeps a value whole inside an address.
fn in_query(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// How long a device gets to take a connection, and to take or give each
/// piece of a request after that.
const CONNECT: Duration = Duration::from_secs(6);
const PATIENCE: Duration = Duration::from_secs(60);
/// How often a send that waits for the device's user looks whether it was
/// stopped.
const LOOK: Duration = Duration::from_millis(250);
/// The pieces a file is sent in, and the largest answer read from a device.
const PIECE: usize = 256 * 1024;
const ANSWER_LIMIT: u64 = 1024 * 1024;

/// Takes the certificate a device shows, which it signed itself, but only
/// the one it announced when it announced one: over HTTPS a device's
/// fingerprint is the SHA-256 of its certificate.
#[derive(Debug)]
struct Announced {
    fingerprint: Option<String>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for Announced {
    fn verify_server_cert(
        &self,
        shown: &rustls::pki_types::CertificateDer<'_>,
        _between: &[rustls::pki_types::CertificateDer<'_>],
        _name: &rustls::pki_types::ServerName<'_>,
        _stapled: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        match &self.fingerprint {
            Some(announced) if !announced.eq_ignore_ascii_case(&crate::local_receive::fingerprint_of(shown)) => {
                Err(rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure))
            }
            _ => Ok(rustls::client::danger::ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        shown: &rustls::pki_types::CertificateDer<'_>,
        signed: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, shown, signed, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        shown: &rustls::pki_types::CertificateDer<'_>,
        signed: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, shown, signed, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// A device's fingerprint when it is one of a certificate: 64 hex digits.
/// Over plain HTTP it is any random word.
fn of_certificate(fingerprint: &str) -> Option<String> {
    let hex = fingerprint.len() == 64 && fingerprint.bytes().all(|byte| byte.is_ascii_hexdigit());
    hex.then(|| fingerprint.to_string())
}

/// A connection to a device, plain or over TLS.
pub(crate) enum Link {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Link {
    fn socket(&self) -> &TcpStream {
        match self {
            Link::Plain(stream) => stream,
            Link::Tls(stream) => &stream.sock,
        }
    }
}

impl Read for Link {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Link::Plain(stream) => stream.read(buf),
            Link::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Link {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Link::Plain(stream) => stream.write(buf),
            Link::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Link::Plain(stream) => stream.flush(),
            Link::Tls(stream) => stream.flush(),
        }
    }
}

/// How long the answer to a request may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// As long as the device's user takes, unless the send is stopped.
    ForUser,
    Within(Duration),
}

/// How requests reach one device.
pub(crate) struct Device<'a> {
    peer: &'a Peer,
    tls: Option<Arc<rustls::ClientConfig>>,
}

impl<'a> Device<'a> {
    /// `identity` is the certificate this machine shows: current LocalSend
    /// takes files only from a sender that shows one.
    pub(crate) fn new(peer: &'a Peer, identity: Option<&Identity>) -> Result<Device<'a>, String> {
        if !peer.https {
            return Ok(Device { peer, tls: None });
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let announced = Announced { fingerprint: of_certificate(&peer.fingerprint), provider: provider.clone() };
        let builder = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(announced));
        let mut config = match identity {
            Some(identity) => {
                let (certificate, key) = identity.shown();
                builder
                    .with_client_auth_cert(vec![certificate], key)
                    .map_err(|error| format!("this machine's certificate cannot be used: {error}"))?
            }
            None => builder.with_no_client_auth(),
        };
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Device { peer, tls: Some(Arc::new(config)) })
    }

    /// What a broken connection is reported as.
    fn lost(&self, error: std::io::Error) -> String {
        let inner = error.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>());
        let refused = rustls::Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure);
        if inner == Some(&refused) {
            format!("{} shows another certificate than the one it announced, so nothing was sent", self.peer.alias)
        } else {
            format!("the connection to {} broke: {error}", self.peer.alias)
        }
    }

    /// A connection straight to the device, with its TLS handshake done.
    /// The device is on this network, so no proxy the environment names
    /// comes between.
    pub(crate) fn connect(&self) -> Result<Link, String> {
        let unreachable = |error: std::io::Error| format!("{} cannot be reached: {error}", self.peer.alias);
        let mut stream = TcpStream::connect_timeout(&SocketAddr::new(self.peer.address, self.peer.port), CONNECT)
            .map_err(unreachable)?;
        stream.set_read_timeout(Some(PATIENCE)).map_err(unreachable)?;
        stream.set_write_timeout(Some(PATIENCE)).map_err(unreachable)?;
        let _ = stream.set_nodelay(true);
        let Some(tls) = &self.tls else { return Ok(Link::Plain(stream)) };
        let name = rustls::pki_types::ServerName::IpAddress(self.peer.address.into());
        let mut connection = rustls::ClientConnection::new(tls.clone(), name).map_err(|error| error.to_string())?;
        while connection.is_handshaking() {
            connection.complete_io(&mut stream).map_err(|error| self.lost(error))?;
        }
        Ok(Link::Tls(Box::new(rustls::StreamOwned::new(connection, stream))))
    }

    /// One request, on a connection of its own. `body` is what to send and
    /// `length` how much of it; `stopped` is asked between its pieces, and
    /// while the device's user is waited for. The answer's code and what
    /// came with it.
    pub(crate) fn post(
        &self,
        route: &str,
        kind: &str,
        body: &mut dyn Read,
        length: u64,
        wait: Wait,
        stopped: &dyn Fn() -> bool,
    ) -> Result<(u32, Vec<u8>), String> {
        if stopped() {
            return Err("stopped".into());
        }
        let mut link = self.connect()?;
        let host = match self.peer.address {
            IpAddr::V4(address) => address.to_string(),
            IpAddr::V6(address) => format!("[{address}]"),
        };
        let head = format!(
            "POST /api/localsend/v2/{route} HTTP/1.1\r\nHost: {host}:{}\r\nContent-Type: {kind}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n",
            self.peer.port
        );
        link.write_all(head.as_bytes()).map_err(|error| self.lost(error))?;
        // In pieces, so a large file is not held in memory and a stop is
        // heard between them.
        let mut piece = vec![0u8; usize::try_from(length).unwrap_or(PIECE).min(PIECE)];
        let mut left = length;
        while left > 0 {
            if stopped() {
                return Err("stopped".into());
            }
            let wanted = piece.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let read = body.read(&mut piece[..wanted]).map_err(|error| error.to_string())?;
            if read == 0 {
                return Err("a file became shorter while it was sent".into());
            }
            link.write_all(&piece[..read]).map_err(|error| self.lost(error))?;
            left -= read as u64;
        }
        link.flush().map_err(|error| self.lost(error))?;
        let mut answer = BufReader::new(link);
        match wait {
            Wait::Within(patience) => answer.get_ref().socket().set_read_timeout(Some(patience)),
            Wait::ForUser => answer.get_ref().socket().set_read_timeout(Some(LOOK)),
        }
        .map_err(|error| self.lost(error))?;
        if wait == Wait::ForUser {
            // No time limit: the device waits for its user to say yes.
            loop {
                match answer.fill_buf() {
                    Ok(_) => break,
                    Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        if stopped() {
                            return Err("stopped".into());
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(error) => return Err(self.lost(error)),
                }
            }
            answer.get_ref().socket().set_read_timeout(Some(PATIENCE)).map_err(|error| self.lost(error))?;
        }
        crate::local_receive::read_answer(&mut answer, ANSWER_LIMIT).map_err(|error| self.lost(error))
    }
}

/// Sends what was dragged to a device, which first asks its user. The
/// number of files it took: it may take only some, or have them all.
/// `identity` is the certificate this machine shows, and `stopped` is asked
/// along the way whether to go on.
pub fn send(
    peer: &Peer,
    pin: Option<&str>,
    identity: Option<&Identity>,
    inputs: &[PathBuf],
    stopped: &dyn Fn() -> bool,
) -> Result<usize, String> {
    let items = items(inputs)?;
    if items.is_empty() {
        return Err("there are no files in it to send".into());
    }
    let mut sender = Sender::new();
    if let Some(identity) = identity.filter(|_| peer.https) {
        // The device holds the name this machine gives itself against the
        // certificate it shows.
        sender.fingerprint = identity.fingerprint.clone();
    }
    let device = Device::new(peer, identity)?;
    let asked = prepare_body(&sender, &items);
    // Inside TLS, the PIN can go in the address.
    let route = match pin {
        Some(pin) => format!("prepare-upload?pin={}", in_query(pin)),
        None => "prepare-upload".to_string(),
    };
    let length = asked.len() as u64;
    let (code, answer) =
        device.post(&route, "application/json", &mut asked.as_bytes(), length, Wait::ForUser, stopped)?;
    match code {
        200 => {}
        204 => return Ok(0),
        other => return Err(refusal(other, &peer.alias)),
    }
    let (session, tokens) = accepted(&String::from_utf8_lossy(&answer))?;
    if tokens.is_empty() {
        return Err(format!("{} took none of the files", peer.alias));
    }
    let mut sent = 0;
    for item in &items {
        let Some(token) = tokens.get(&item.key) else { continue };
        let route =
            format!("upload?sessionId={}&fileId={}&token={}", in_query(&session), in_query(&item.key), in_query(token));
        let outcome = std::fs::File::open(&item.path)
            .map_err(|error| format!("{}: {error}", item.path.display()))
            .and_then(|mut file| {
                let kind = "application/octet-stream";
                device.post(&route, kind, &mut file, item.size, Wait::Within(PATIENCE), stopped)
            })
            .and_then(|(code, _)| match code {
                200 => Ok(()),
                other => Err(format!("{} stopped at {} ({other})", peer.alias, item.name)),
            });
        if let Err(error) = outcome {
            // Tell the device, which otherwise keeps waiting.
            let route = format!("cancel?sessionId={}", in_query(&session));
            let _ = device.post(&route, "application/json", &mut std::io::empty(), 0, Wait::Within(CONNECT), &|| false);
            return Err(error);
        }
        sent += 1;
    }
    Ok(sent)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    fn local() -> IpAddr {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }

    #[test]
    fn devices_are_listed_once_and_without_this_machine() {
        let sender = Sender { alias: "desk".into(), fingerprint: "mine".into() };
        let mut found = Found::default();
        let phone = br#"{"alias":"Nice Orange","deviceModel":"Pixel 8","fingerprint":"abc","port":53317,"protocol":"https","announce":false}"#;
        found.add(&sender, phone, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)));
        // Heard again on the group, and this machine's own announcement.
        found.add(&sender, phone, IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)));
        found.add(&sender, br#"{"alias":"desk","fingerprint":"mine","port":4000}"#, local());
        found.add(&sender, br#"{"alias":"Apple","fingerprint":"def","port":8080,"protocol":"http"}"#, local());
        found.add(&sender, b"not a message", local());
        let peers = found.sorted();
        assert_eq!(peers.iter().map(Peer::label).collect::<Vec<_>>(), ["Apple", "Nice Orange (Pixel 8)"]);
        assert!(!peers[0].https);
        assert_eq!((peers[0].address, peers[0].port), (local(), 8080));
        assert!(peers[1].https);
    }

    #[test]
    fn a_register_request_is_read_once_it_is_whole() {
        let head = "POST /api/localsend/v2/register HTTP/1.1\r\nHost: x\r\ncontent-length: 7\r\n\r\n";
        assert!(request_body(head.as_bytes()).is_none());
        assert!(request_body(format!("{head}{{\"a\"").as_bytes()).is_none());
        assert_eq!(request_body(format!("{head}{{\"a\":1}}").as_bytes()), Some(Ok(b"{\"a\":1}".to_vec())));
        assert_eq!(request_body(b"GET / HTTP/1.1\r\n\r\n"), Some(Err(())));
        assert_eq!(request_body(b"POST /api/localsend/v2/register HTTP/1.1\r\n\r\n"), Some(Err(())));
    }

    #[test]
    fn a_device_that_registers_is_answered_and_found() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let device = std::thread::spawn(move || {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            let body = r#"{"alias":"Tablet","fingerprint":"t","port":53317,"protocol":"https"}"#;
            let request = format!(
                "POST /api/localsend/v2/register HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(request.as_bytes()).unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            reply
        });
        let (stream, from) = listener.accept().unwrap();
        let sender = Sender { alias: "desk".into(), fingerprint: "mine".into() };
        let body = registered(stream, &sender.info(port, false).to_string()).unwrap();
        let mut found = Found::default();
        found.add(&sender, &body, from.ip());
        assert_eq!(found.sorted()[0].alias, "Tablet");
        let reply = device.join().unwrap();
        assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
        assert!(reply.contains("\"alias\":\"desk\""), "{reply}");
    }

    /// Needs a network that carries multicast, which a build machine may
    /// not have.
    #[test]
    #[ignore = "needs a network interface that carries multicast"]
    fn a_device_on_the_network_is_found() {
        let device = group_socket(true).unwrap();
        for address in addresses() {
            device.join_multicast_v4(&GROUP, &address).unwrap();
        }
        device.set_nonblocking(false).unwrap();
        device.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let answering = std::thread::spawn(move || {
            let mut packet = [0u8; 4096];
            let (length, from) = device.recv_from(&mut packet).unwrap();
            let hello: Value = serde_json::from_slice(&packet[..length]).unwrap();
            assert_eq!(hello["announce"], true);
            let port = u16::try_from(hello["port"].as_u64().unwrap()).unwrap();
            let mut stream = TcpStream::connect((from.ip(), port)).unwrap();
            let body = r#"{"alias":"Fake Phone","fingerprint":"fake","port":53317,"protocol":"https"}"#;
            let request =
                format!("POST /api/localsend/v2/register HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            stream.write_all(request.as_bytes()).unwrap();
            let mut reply = String::new();
            let _ = stream.read_to_string(&mut reply);
        });
        let peers = discover(Duration::from_millis(1200), true);
        answering.join().unwrap();
        assert!(peers.iter().any(|peer| peer.alias == "Fake Phone" && peer.https), "{peers:?}");
    }

    #[test]
    fn folders_are_sent_as_the_files_in_them() {
        let folder = std::env::temp_dir().join(format!("tileception-send-items-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("trip/day 1")).unwrap();
        std::fs::write(folder.join("trip/day 1/a.jpg"), b"12345").unwrap();
        std::fs::write(folder.join("trip/notes.txt"), b"hi").unwrap();
        std::fs::write(folder.join("alone.pdf"), b"%PDF").unwrap();
        let items = items(&[folder.join("trip"), folder.join("alone.pdf")]).unwrap();
        let named: Vec<(&str, u64)> = items.iter().map(|item| (item.name.as_str(), item.size)).collect();
        assert_eq!(named, [("trip/day 1/a.jpg", 5), ("trip/notes.txt", 2), ("alone.pdf", 4)]);
        let sender = Sender { alias: "desk".into(), fingerprint: "mine".into() };
        let body: Value = serde_json::from_str(&prepare_body(&sender, &items)).unwrap();
        assert_eq!(body["info"]["alias"], "desk");
        assert_eq!(body["files"]["file0"]["fileName"], "trip/day 1/a.jpg");
        assert_eq!(body["files"]["file0"]["fileType"], "image/jpeg");
        assert_eq!(body["files"]["file2"]["size"], 4);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn answers_and_refusals_are_understood() {
        let (session, tokens) = accepted(r#"{"sessionId":"s 1","files":{"file0":"t&0","file1":null}}"#).unwrap();
        assert_eq!(session, "s 1");
        assert_eq!(tokens.len(), 1);
        assert_eq!(in_query("s 1&t=0"), "s%201%26t%3D0");
        assert!(accepted("{}").is_err());
        assert_eq!(refusal(403, "Phone"), "Phone declined");
        assert_eq!(refusal(401, "Phone"), PIN_ASKED);
    }

    /// The requests a receiver got: their first line and what came with it.
    type Taken = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    /// A receiver that takes every file but the one named "skip.txt".
    fn receiver(taken: Taken, answers: u32) -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0u8; 4096];
                let Some((head, mut body)) = (loop {
                    let length = stream.read(&mut chunk).unwrap_or(0);
                    if length == 0 {
                        break None;
                    }
                    request.extend_from_slice(&chunk[..length]);
                    if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                        break Some((
                            String::from_utf8_lossy(&request[..end]).into_owned(),
                            request[end + 4..].to_vec(),
                        ));
                    }
                }) else {
                    continue;
                };
                let length: usize = head
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase().strip_prefix("content-length:").map(|size| size.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                while body.len() < length {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => body.extend_from_slice(&chunk[..read]),
                    }
                }
                // A request the sender broke off is not taken.
                if body.len() < length {
                    continue;
                }
                let first = head.lines().next().unwrap().to_string();
                // One that answers 401 wants the PIN 4821.
                let answers = if answers == 401 && first.contains("?pin=4821 ") { 200 } else { answers };
                let reply = if first.contains("/prepare-upload") && answers != 200 {
                    String::new()
                } else if first.contains("/prepare-upload") {
                    let asked: Value = serde_json::from_slice(&body).unwrap();
                    let files: serde_json::Map<String, Value> = asked["files"]
                        .as_object()
                        .unwrap()
                        .iter()
                        .filter(|(_, file)| file["fileName"] != "skip.txt")
                        .map(|(file, _)| (file.clone(), Value::String(format!("token for {file}"))))
                        .collect();
                    json!({ "sessionId": "session 1", "files": files }).to_string()
                } else {
                    taken.lock().unwrap().push((first.clone(), body));
                    String::new()
                };
                let code = if first.contains("/prepare-upload") { answers } else { 200 };
                let reply =
                    format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len());
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        port
    }

    #[test]
    fn files_reach_a_receiver_that_takes_them() {
        let folder = std::env::temp_dir().join(format!("tileception-send-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let odd = folder.join("report [final] {v2}.txt");
        std::fs::write(&odd, b"the report").unwrap();
        let big = folder.join("big.bin");
        std::fs::write(&big, vec![7u8; 300_000]).unwrap();
        let skipped = folder.join("skip.txt");
        std::fs::write(&skipped, b"no").unwrap();
        let taken = Arc::new(Mutex::new(Vec::new()));
        let port = receiver(taken.clone(), 200);
        let peer = Peer {
            alias: "Phone".into(),
            address: local(),
            port,
            https: false,
            model: None,
            fingerprint: String::new(),
        };
        let sent = send(&peer, None, None, &[odd, big, skipped], &|| false).unwrap();
        assert_eq!(sent, 2);
        let taken = taken.lock().unwrap();
        assert_eq!(taken.len(), 2);
        assert!(
            taken[0].0.contains("/upload?sessionId=session%201&fileId=file0&token=token%20for%20file0"),
            "{}",
            taken[0].0
        );
        assert_eq!(taken[0].1, b"the report");
        assert_eq!(taken[1].1.len(), 300_000);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_receiver_with_a_pin_takes_files_sent_with_it() {
        let folder = std::env::temp_dir().join(format!("tileception-send-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, b"a").unwrap();
        let taken = Taken::default();
        let port = receiver(taken.clone(), 401);
        let peer = Peer {
            alias: "Phone".into(),
            address: local(),
            port,
            https: false,
            model: None,
            fingerprint: String::new(),
        };
        let files = [file];
        assert_eq!(send(&peer, None, None, &files, &|| false).unwrap_err(), PIN_ASKED);
        assert_eq!(send(&peer, Some("0000"), None, &files, &|| false).unwrap_err(), PIN_ASKED);
        assert_eq!(send(&peer, Some("4821"), None, &files, &|| false), Ok(1));
        assert_eq!(taken.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_receiver_that_declines_is_named() {
        let folder = std::env::temp_dir().join(format!("tileception-send-no-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.txt");
        std::fs::write(&file, b"a").unwrap();
        let port = receiver(Arc::default(), 403);
        let peer = Peer {
            alias: "Phone".into(),
            address: local(),
            port,
            https: false,
            model: None,
            fingerprint: String::new(),
        };
        let refused = send(&peer, None, None, &[file], &|| false).unwrap_err();
        assert_eq!(refused, "Phone declined");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_send_that_is_stopped_goes_no_further_and_tells_the_device() {
        let folder = std::env::temp_dir().join(format!("tileception-send-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.bin");
        std::fs::write(&file, vec![1u8; 3 * PIECE]).unwrap();
        let taken = Taken::default();
        let port = receiver(taken.clone(), 200);
        let peer = Peer::for_test("Phone", local(), port, false);
        // Asked before the request that asks the device and its one piece,
        // before the upload, and before each of its pieces: it stops
        // after the first.
        let asked = AtomicUsize::new(0);
        let stopped = || asked.fetch_add(1, Ordering::SeqCst) >= 4;
        assert_eq!(send(&peer, None, None, &[file], &stopped).unwrap_err(), "stopped");
        // Only the cancel came whole.
        let taken = taken.lock().unwrap();
        assert_eq!(taken.len(), 1);
        assert!(taken[0].0.contains("/cancel?sessionId=session%201 "), "{}", taken[0].0);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn only_a_certificate_fingerprint_holds_a_device_to_its_certificate() {
        let hash = "a1".repeat(32);
        assert_eq!(of_certificate(&hash), Some(hash));
        assert_eq!(of_certificate("3f9c2e1d7b"), None);
        assert_eq!(of_certificate(&"g".repeat(64)), None);
        assert_eq!(of_certificate(""), None);
    }
}
