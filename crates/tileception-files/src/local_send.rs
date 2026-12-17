//! Sending files to a nearby device that runs LocalSend, over the local
//! network: finding the devices and the requests of an upload. Tileception
//! only sends; it is not listed as a receiver on other devices.
//!
//! This follows version 2 of the LocalSend protocol. Devices are found by
//! announcing on its multicast group; they answer with a request to a
//! small listener opened for the search, or on the group. The upload is
//! carried by `curl`, as a step of a file job (`file_jobs.rs`), so it is
//! cancelled like any other. Receivers use certificates they signed
//! themselves, which is why `curl` is told not to check them: as in
//! LocalSend itself, the network is trusted to be the one the device is on.

use std::{
    collections::HashMap,
    ffi::OsString,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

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

    /// The name with what tells two devices of one name apart.
    pub fn label(&self) -> String {
        match &self.model {
            Some(model) if !model.is_empty() && !self.alias.contains(model.as_str()) => {
                format!("{} ({model})", self.alias)
            }
            _ => self.alias.clone(),
        }
    }

    fn api(&self, route: &str) -> String {
        let scheme = if self.https { "https" } else { "http" };
        let host = match self.address {
            IpAddr::V4(address) => address.to_string(),
            IpAddr::V6(address) => format!("[{address}]"),
        };
        format!("{scheme}://{host}:{}/api/localsend/v2/{route}", self.port)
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

/// What every request to a device has: quiet, no certificate checked
/// (devices sign their own), the address taken as written, the answer's
/// code printed, and no proxy, which has no business between two devices
/// on one network.
const CURL: [&str; 9] = ["-sS", "-k", "-g", "--noproxy", "*", "--connect-timeout", "6", "-w", "%{http_code}"];

/// Runs `curl` with these arguments, what it prints going to the file.
pub type Curl<'a> = dyn FnMut(Vec<OsString>, &Path) -> Result<(), String> + 'a;

fn answer_code(file: &Path) -> Result<u32, String> {
    let said = std::fs::read_to_string(file).unwrap_or_default();
    said.trim().parse().map_err(|_| "the device did not answer".to_string())
}

/// `curl`'s arguments for a request whose answer's code is printed. No
/// certificate is checked: devices sign their own.
fn request(address: String, shown: &[OsString], rest: &[&std::ffi::OsStr]) -> Vec<OsString> {
    let mut args: Vec<OsString> = CURL.map(OsString::from).to_vec();
    args.extend(shown.iter().cloned());
    args.extend(rest.iter().map(|argument| argument.to_os_string()));
    args.push(address.into());
    args
}

/// The certificate this machine shows a device it sends to, which current
/// LocalSend asks every sender for, and the fingerprint that names it: the
/// one this machine is also received on (`local_receive.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub certificate: PathBuf,
    pub key: PathBuf,
    pub fingerprint: String,
}

/// Sends what was dragged to a device, which first asks its user. The
/// number of files it took: it may take only some, or have them all.
pub fn send(
    peer: &Peer,
    pin: Option<&str>,
    shown: Option<&Shown>,
    inputs: &[PathBuf],
    scratch: &Path,
    curl: &mut Curl<'_>,
) -> Result<usize, String> {
    let mut sender = Sender::new();
    let mut certificate: Vec<OsString> = Vec::new();
    if let Some(shown) = shown.filter(|_| peer.https) {
        // The device holds the name this machine gives itself against the
        // certificate it shows.
        sender.fingerprint = shown.fingerprint.clone();
        certificate = vec!["--cert".into(), shown.certificate.clone().into(), "--key".into(), shown.key.clone().into()];
    }
    let items = items(inputs)?;
    if items.is_empty() {
        return Err("there are no files in it to send".into());
    }
    let asked = scratch.join("send-request.json");
    let answer = scratch.join("send-answer.json");
    let code = scratch.join("send-code.txt");
    std::fs::write(&asked, prepare_body(&sender, &items)).map_err(|error| error.to_string())?;
    let mut body = OsString::from("@");
    body.push(&asked);
    // The address goes to curl in a file only this user reads: with a PIN
    // in it, it is not for the list of running programs.
    let address = match pin {
        Some(pin) => format!("{}?pin={}", peer.api("prepare-upload"), in_query(pin)),
        None => peer.api("prepare-upload"),
    };
    let settings = scratch.join("send-address.txt");
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&settings)
            .map_err(|error| error.to_string())?;
        file.write_all(format!("url = \"{address}\"\n").as_bytes()).map_err(|error| error.to_string())?;
    }
    // No time limit: the device waits for its user to say yes.
    let mut prepare: Vec<OsString> = CURL.map(OsString::from).to_vec();
    prepare.extend(certificate.iter().cloned());
    prepare.extend(["-H", "Content-Type: application/json", "--data-binary"].map(OsString::from));
    prepare.push(body);
    prepare.extend([OsString::from("-o"), answer.clone().into_os_string(), OsString::from("-K")]);
    prepare.push(settings.clone().into_os_string());
    let asked_device = curl(prepare, &code);
    let _ = std::fs::remove_file(&settings);
    asked_device?;
    match answer_code(&code)? {
        200 => {}
        204 => return Ok(0),
        other => return Err(refusal(other, &peer.alias)),
    }
    let (session, tokens) = accepted(&std::fs::read_to_string(&answer).unwrap_or_default())?;
    if tokens.is_empty() {
        return Err(format!("{} took none of the files", peer.alias));
    }
    let mut sent = 0;
    for item in &items {
        let Some(token) = tokens.get(&item.key) else { continue };
        let address = format!(
            "{}?sessionId={}&fileId={}&token={}",
            peer.api("upload"),
            in_query(&session),
            in_query(&item.key),
            in_query(token)
        );
        // -T sends the file as it is read, whatever its size.
        let upload = request(
            address,
            &certificate,
            &[
                "-o".as_ref(),
                "/dev/null".as_ref(),
                "-X".as_ref(),
                "POST".as_ref(),
                "-H".as_ref(),
                "Content-Type: application/octet-stream".as_ref(),
                "-H".as_ref(),
                "Expect:".as_ref(),
                "-T".as_ref(),
                item.path.as_os_str(),
            ],
        );
        let outcome = curl(upload, &code).and_then(|()| match answer_code(&code)? {
            200 => Ok(()),
            other => Err(format!("{} stopped at {} ({other})", peer.alias, item.name)),
        });
        if let Err(error) = outcome {
            // Tell the device, which otherwise keeps waiting.
            let address = format!("{}?sessionId={}", peer.api("cancel"), in_query(&session));
            let cancel = request(
                address,
                &certificate,
                &[
                    "-o".as_ref(),
                    "/dev/null".as_ref(),
                    "--max-time".as_ref(),
                    "3".as_ref(),
                    "-X".as_ref(),
                    "POST".as_ref(),
                ],
            );
            let _ = curl(cancel, &code);
            return Err(error);
        }
        sent += 1;
    }
    Ok(sent)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use std::{
        process::{Command, Stdio},
        sync::{Arc, Mutex},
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
        assert_eq!(peers[0].api("upload"), "http://127.0.0.1:8080/api/localsend/v2/upload");
        assert_eq!(peers[1].api("cancel"), "https://192.168.1.20:53317/api/localsend/v2/cancel");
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
                let (head, mut body) = loop {
                    let length = stream.read(&mut chunk).unwrap();
                    request.extend_from_slice(&chunk[..length]);
                    if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                        break (String::from_utf8_lossy(&request[..end]).into_owned(), request[end + 4..].to_vec());
                    }
                };
                let length: usize = head
                    .lines()
                    .find_map(|line| {
                        line.to_lowercase().strip_prefix("content-length:").map(|size| size.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                while body.len() < length {
                    let read = stream.read(&mut chunk).unwrap();
                    body.extend_from_slice(&chunk[..read]);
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
                stream.write_all(reply.as_bytes()).unwrap();
            }
        });
        port
    }

    fn real_curl(args: Vec<OsString>, printed: &Path) -> Result<(), String> {
        let out = std::fs::File::create(printed).unwrap();
        let status = Command::new("curl").args(args).stdin(Stdio::null()).stdout(out).status().unwrap();
        if status.success() { Ok(()) } else { Err(format!("curl failed: {status}")) }
    }

    fn has_curl() -> bool {
        Command::new("curl").arg("--version").stdout(Stdio::null()).status().is_ok_and(|status| status.success())
    }

    #[test]
    fn files_reach_a_receiver_that_takes_them() {
        if !has_curl() {
            return;
        }
        let folder = std::env::temp_dir().join(format!("tileception-send-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("tmp")).unwrap();
        // A name curl would read as a pattern, were it allowed to.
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
        let sent = send(&peer, None, None, &[odd, big, skipped], &folder.join("tmp"), &mut real_curl).unwrap();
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
        if !has_curl() {
            return;
        }
        let folder = std::env::temp_dir().join(format!("tileception-send-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let scratch = folder.join("tmp");
        std::fs::create_dir_all(&scratch).unwrap();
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
        assert_eq!(send(&peer, None, None, &files, &scratch, &mut real_curl).unwrap_err(), PIN_ASKED);
        assert_eq!(send(&peer, Some("0000"), None, &files, &scratch, &mut real_curl).unwrap_err(), PIN_ASKED);
        assert_eq!(send(&peer, Some("4821"), None, &files, &scratch, &mut real_curl), Ok(1));
        assert_eq!(taken.lock().unwrap().len(), 1);
        // The address with the PIN in it is not left behind.
        assert!(!scratch.join("send-address.txt").exists());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_receiver_that_declines_is_named() {
        if !has_curl() {
            return;
        }
        let folder = std::env::temp_dir().join(format!("tileception-send-no-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("tmp")).unwrap();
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
        let refused = send(&peer, None, None, &[file], &folder.join("tmp"), &mut real_curl).unwrap_err();
        assert_eq!(refused, "Phone declined");
        let _ = std::fs::remove_dir_all(&folder);
    }
}
