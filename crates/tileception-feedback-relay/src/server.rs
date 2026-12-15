//! The HTTP side: `POST /v1/feedback`, `GET /s/<name>.png` and
//! `GET /healthz`. Every answer but a picture is JSON.
//!
//! HTTP itself is [hyper]'s: it reads the request line, headers and chunked
//! bodies, and times out a client that is slow to send its headers. The
//! relay adds what a public service needs on top: a deadline for the whole
//! body that trickling cannot extend, a limit on the body's size, a cap on
//! connections, and a time limit on every connection. All of that runs on
//! one small async thread; everything that blocks (decoding pictures,
//! calling GitHub, reading files) runs on tokio's blocking threads, so slow
//! clients cannot keep the relay from answering anyone else.

use std::{
    convert::Infallible,
    net::{IpAddr, TcpListener},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use http_body_util::{BodyExt as _, Full, LengthLimitError, Limited};
use hyper::{
    body::{Bytes, Incoming},
    header::{self, HeaderMap, HeaderValue},
    http::request::Parts,
    server::conn::http1,
    service::service_fn,
    Request, Response, StatusCode,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
    time::timeout,
};

use crate::{
    config::Config,
    github::{Client, CreateError, Key},
    rate::{self, Limited as Overused, Limiter},
    shots::{self, Store, StoreError},
    spam::{self, Outcome, Recent, Spam},
};

/// The most connections served at once; more are closed unanswered.
const MAX_CONNECTIONS: usize = 256;
/// The longest a request's headers may be.
const MAX_HEAD: usize = 16 * 1024;
/// How long writing a short answer may take after the client's headers
/// timed out.
const TIMEOUT_REPLY_TIME: Duration = Duration::from_secs(5);
/// What a connection may take beyond its head and upload deadlines: the
/// time to file the issue (several GitHub calls) and to write the answer
/// to a client that reads slowly.
const ANSWER_TIME: Duration = Duration::from_secs(150);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A thread that panicked left nothing half-done that matters here.
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What Tileception sends.
#[derive(Deserialize)]
struct Submission {
    title: String,
    body: String,
    #[serde(default)]
    details: Option<String>,
    /// A PNG picture in base64.
    #[serde(default)]
    screenshot: Option<String>,
    /// Never shown to a person and never filled in by Tileception: a
    /// program that fills in every field gives itself away.
    #[serde(default)]
    website: String,
}

/// A JSON answer.
#[derive(Debug, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub body: Value,
    pub retry_after: Option<u64>,
}

impl Reply {
    fn error(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self { status, body: json!({ "error": code, "message": message.into() }), retry_after: None }
    }
}

pub struct Relay {
    config: Config,
    github: Client,
    store: Store,
    limiter: Mutex<Limiter>,
    recent: Mutex<Recent>,
}

/// The closing line for a code fence the text leaves open, if it does.
/// Fences inside quotes and lists end with them; only those that start at
/// the left margin could swallow what follows.
fn open_fence(text: &str) -> Option<String> {
    let mut open: Option<(char, usize)> = None;
    for line in text.lines() {
        let rest = line.trim_start_matches(' ');
        if line.len() - rest.len() > 3 {
            continue;
        }
        let Some(mark) = rest.chars().next().filter(|mark| matches!(mark, '`' | '~')) else { continue };
        let length = rest.chars().take_while(|character| *character == mark).count();
        if length < 3 {
            continue;
        }
        let after = &rest[length..];
        match open {
            None if mark == '`' && after.contains('`') => {}
            None => open = Some((mark, length)),
            Some((opened, size)) if mark == opened && length >= size && after.trim().is_empty() => open = None,
            Some(_) => {}
        }
    }
    open.map(|(mark, length)| mark.to_string().repeat(length))
}

/// The hidden line that lets the relay find an issue again.
fn marker(id: &str) -> String {
    format!("<!-- tileception-relay:{id} -->")
}

/// The issue as it is filed: the text, the picture, the details, a line
/// saying where it came from and a hidden marker.
pub fn issue_body(body: &str, screenshot: Option<&str>, details: Option<&str>, id: &str) -> String {
    let mut out = spam::defuse_mentions(body.trim_end());
    // What the text leaves open must not swallow what follows.
    if let Some(fence) = open_fence(&out) {
        out.push('\n');
        out.push_str(&fence);
    }
    if let Some(url) = screenshot {
        out.push_str(&format!("\n\n![Screenshot]({url})"));
    }
    if let Some(details) = details.map(str::trim).filter(|details| !details.is_empty()) {
        // The details stay inside their block whatever they hold.
        let details = spam::defuse_mentions(&details.replace("```", "'''"));
        out.push_str(&format!("\n\nSystem details:\n```\n{details}\n```"));
    }
    out.push_str("\n\n---\n*Sent from Tileception through the feedback relay, without a GitHub account.*\n");
    out.push_str(&format!("\n{}\n", marker(id)));
    out
}

/// One line without control characters.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|character| !character.is_control()).collect()
}

fn minutes(wait: Duration) -> u64 {
    wait.as_secs().div_ceil(60).max(1)
}

/// What a request gets back.
enum Answer {
    Json(Reply),
    Picture(Vec<u8>),
}

/// Counts a connection against the cap while it lives.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Relay {
    pub fn new(config: Config) -> Result<Self, String> {
        let key = Key::from_pem(&config.private_key)?;
        let github = Client::new(&config.github_api, &config.app_id, key, &config.repository, config.installation_id);
        let dir = config.data_dir.join("screenshots");
        let store =
            Store::open(&dir, config.max_storage_bytes).map_err(|error| format!("{}: {error}", dir.display()))?;
        Ok(Self { config, github, store, limiter: Mutex::default(), recent: Mutex::default() })
    }

    /// Counts a client's attempt, before its body is read, and refuses it
    /// when that client or everybody together sent too much.
    pub fn admit(&self, client: rate::Client, now: Instant) -> Result<(), Reply> {
        let config = &self.config;
        let mut limiter = lock(&self.limiter);
        match limiter
            .attempt(client, config.per_client_per_hour, now)
            .and_then(|()| limiter.full(config.global_per_hour, now))
        {
            Ok(()) => Ok(()),
            Err(Overused::Client(wait)) => Err(Reply {
                retry_after: Some(wait.as_secs().max(1)),
                ..Reply::error(
                    429,
                    "rate_limited",
                    format!("You sent feedback several times just now. Try again in {} minutes.", minutes(wait)),
                )
            }),
            Err(Overused::Everyone(wait)) => Err(busy(wait)),
        }
    }

    /// Checks one submission and files it. [`Self::admit`] came first.
    pub fn submit(&self, raw: &[u8], now: Instant) -> Reply {
        let config = &self.config;
        let submission: Submission = match serde_json::from_slice(raw) {
            Ok(submission) => submission,
            Err(error) => return Reply::error(400, "bad_request", format!("The request is not valid: {error}")),
        };
        let title = one_line(&submission.title);
        let body = submission.body.trim().to_string();
        let details = submission.details.as_deref().map(str::trim).filter(|details| !details.is_empty());
        if title.is_empty() {
            return Reply::error(400, "missing_title", "The feedback needs a title.");
        }
        for (name, text, max) in [
            ("title", title.as_str(), config.max_title_chars),
            ("feedback", body.as_str(), config.max_body_chars),
            ("system details", details.unwrap_or_default(), config.max_details_chars),
        ] {
            let length = text.chars().count();
            if length > max {
                return Reply::error(
                    413,
                    "too_long",
                    format!("The {name} is too long: {length} characters, and the relay takes {max}."),
                );
            }
        }
        if let Err(reason) =
            spam::check(&title, &body, &submission.website, config.min_chars, config.max_links, &config.blocklist)
        {
            let message = match reason {
                Spam::TooShort => format!("The feedback is too short. Write at least {} characters.", config.min_chars),
                Spam::TooManyLinks => {
                    format!("The feedback has too many links. The relay takes {} at most.", config.max_links)
                }
                Spam::Honeypot | Spam::Blocked => "The relay took this feedback for spam and did not file it.".into(),
            };
            eprintln!("rejected as spam: {reason:?}");
            return Reply::error(422, "spam", message);
        }
        // Decoded and checked before the text is claimed, so a refused
        // picture leaves the text free to send again.
        let picture = match submission.screenshot.as_deref().filter(|encoded| !encoded.is_empty()) {
            Some(encoded) => {
                let too_large = || {
                    Reply::error(
                        413,
                        "screenshot_too_large",
                        format!(
                            "The screenshot is too large. The relay takes {} MB at most.",
                            config.max_screenshot_bytes / (1024 * 1024)
                        ),
                    )
                };
                // Padded base64 of the most allowed is this long; the exact
                // size is checked once it is decoded.
                if encoded.len() > config.max_screenshot_bytes.div_ceil(3) * 4 {
                    return too_large();
                }
                let Ok(bytes) = STANDARD.decode(encoded) else {
                    return Reply::error(400, "bad_request", "The screenshot is not valid base64.");
                };
                if bytes.len() > config.max_screenshot_bytes {
                    return too_large();
                }
                match shots::sanitize(&bytes, config.max_screenshot_pixels) {
                    Ok(png) => Some(png),
                    Err(error) => {
                        let mut message = error;
                        if let Some(first) = message.get_mut(..1) {
                            first.make_ascii_uppercase();
                        }
                        return Reply::error(422, "invalid_screenshot", format!("{message}."));
                    }
                }
            }
            None => None,
        };
        let key = spam::fingerprint(&title, &body);
        // Claimed, so that the same text cannot be filed twice at once; an
        // earlier try whose outcome is unknown is picked up where it was.
        let earlier = {
            let mut recent = lock(&self.recent);
            match recent.outcome(&key, now) {
                Some(Outcome::Filed { .. }) => {
                    return Reply::error(409, "duplicate", "This feedback was sent already.");
                }
                Some(Outcome::Filing) => {
                    return Reply::error(409, "duplicate", "This feedback is being sent right now.");
                }
                Some(Outcome::Unknown { id, screenshot, slot }) => {
                    recent.set(key, Outcome::Filing, now);
                    Some((id, screenshot, slot))
                }
                None => {
                    recent.set(key, Outcome::Filing, now);
                    None
                }
            }
        };
        let forget = || lock(&self.recent).forget(&key);
        let (id, stored, slot) = match earlier {
            Some((id, stored, slot)) => {
                // GitHub may have filed it: look before filing again.
                match self.github.find_issue(&marker(&id), &config.labels) {
                    Ok(Some(issue)) => {
                        eprintln!("found issue #{}, filed by an earlier try", issue.number);
                        let screenshot = stored.as_ref().map(|name| format!("{}/s/{name}", config.public_url));
                        lock(&self.recent).set(
                            key,
                            Outcome::Filed { url: issue.url.clone(), number: issue.number },
                            now,
                        );
                        return Reply {
                            status: 201,
                            body: json!({ "url": issue.url, "number": issue.number, "screenshot": screenshot }),
                            retry_after: None,
                        };
                    }
                    Ok(None) => (id, stored, slot),
                    Err(error) => {
                        eprintln!("could not look for an earlier issue: {error}");
                        lock(&self.recent).set(key, Outcome::Unknown { id, screenshot: stored, slot }, now);
                        return unconfirmed();
                    }
                }
            }
            None => {
                // The place in everybody's hour is taken now, in one step
                // with the check, and given back when nothing is filed.
                if let Err(Overused::Everyone(wait) | Overused::Client(wait)) =
                    lock(&self.limiter).reserve(config.global_per_hour, now)
                {
                    forget();
                    return busy(wait);
                }
                let id = match shots::random_id() {
                    Ok(id) => id,
                    Err(error) => {
                        eprintln!("no random numbers: {error}");
                        lock(&self.limiter).release(now);
                        forget();
                        return Reply::error(500, "internal", "The relay has a problem. Try again later.");
                    }
                };
                let stored = match picture.map(|png| self.store.save(&png)).transpose() {
                    Ok(stored) => stored,
                    Err(error) => {
                        lock(&self.limiter).release(now);
                        forget();
                        return match error {
                            StoreError::Full => Reply::error(
                                507,
                                "storage_full",
                                "The relay has no room for more screenshots. Send the feedback without one.",
                            ),
                            StoreError::Io(error) => {
                                eprintln!("could not store a screenshot: {error}");
                                Reply::error(
                                    500,
                                    "internal",
                                    "The relay could not store the screenshot. Try again later.",
                                )
                            }
                        };
                    }
                };
                (id, stored, now)
            }
        };
        let screenshot = stored.as_ref().map(|name| format!("{}/s/{name}", config.public_url));
        let text = issue_body(&body, screenshot.as_deref(), details, &id);
        match self.github.create_issue(&spam::defuse_mentions(&title), &text, &config.labels) {
            Ok(issue) => {
                eprintln!("filed issue #{}{}", issue.number, if stored.is_some() { " with a screenshot" } else { "" });
                lock(&self.recent).set(key, Outcome::Filed { url: issue.url.clone(), number: issue.number }, now);
                Reply {
                    status: 201,
                    body: json!({ "url": issue.url, "number": issue.number, "screenshot": screenshot }),
                    retry_after: None,
                }
            }
            Err(CreateError::Refused(error)) => {
                // GitHub's words stay in the log: they may name the setup.
                eprintln!("could not file an issue: {error}");
                if let Some(name) = &stored {
                    self.store.remove(name);
                }
                lock(&self.limiter).release(slot);
                forget();
                Reply::error(502, "github", "The relay could not file the issue on GitHub. Try again later.")
            }
            Err(CreateError::Unknown(error)) => {
                // The issue may exist, with a link to the picture: both stay
                // until a try finds out, and the place in the hour stays
                // taken.
                eprintln!("could not tell whether the issue was filed: {error}");
                lock(&self.recent).set(key, Outcome::Unknown { id, screenshot: stored, slot }, now);
                unconfirmed()
            }
        }
    }

    /// Whose request this is: the connection's address, or what the
    /// trusted proxy wrote in its header. A proxy appends to a list a
    /// client may have started, so only the last entry is the proxy's own.
    fn client(&self, peer: Option<IpAddr>, headers: &HeaderMap) -> rate::Client {
        // With several headers of this name, the one written last is the
        // proxy's own.
        let forwarded = self
            .config
            .proxy_header
            .as_deref()
            .and_then(|name| headers.get_all(name).iter().next_back())
            .and_then(|value| value.to_str().ok())
            .and_then(forwarded_address);
        forwarded.or(peer).unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)).into()
    }

    async fn answer(self: &Arc<Self>, peer: Option<IpAddr>, request: Request<Incoming>) -> Answer {
        let (head, body) = request.into_parts();
        let reply = match (head.method.as_str(), head.uri.path()) {
            ("GET" | "HEAD", "/healthz") => Reply { status: 200, body: json!({ "status": "ok" }), retry_after: None },
            ("GET" | "HEAD", path) if path.starts_with("/s/") => {
                let (relay, name) = (self.clone(), path[3..].to_string());
                let picture = tokio::task::spawn_blocking(move || {
                    relay.store.path(&name).and_then(|path| std::fs::read(path).ok())
                })
                .await
                .ok()
                .flatten();
                match picture {
                    Some(picture) => return Answer::Picture(picture),
                    None => Reply::error(404, "not_found", "There is no such screenshot."),
                }
            }
            ("POST", "/v1/feedback") => self.post(peer, &head, body).await,
            (_, "/healthz" | "/v1/feedback") => {
                Reply::error(405, "method_not_allowed", "That method is not allowed here.")
            }
            _ => Reply::error(404, "not_found", "There is nothing here."),
        };
        Answer::Json(reply)
    }

    async fn post(self: &Arc<Self>, peer: Option<IpAddr>, head: &Parts, body: Incoming) -> Reply {
        let json = head
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|kind| kind.to_str().ok())
            .is_some_and(|kind| kind.to_ascii_lowercase().starts_with("application/json"));
        if !json {
            // Also keeps web pages from posting here unasked: a browser
            // asks first for this content type, and the relay never says
            // yes.
            return Reply::error(415, "unsupported", "Send the feedback as application/json.");
        }
        let max = self.config.max_request_bytes();
        let announced = head
            .headers
            .get(header::CONTENT_LENGTH)
            .and_then(|length| length.to_str().ok())
            .and_then(|length| length.parse::<usize>().ok());
        if announced.is_some_and(|length| length > max) {
            return too_large();
        }
        // The client's hour is used up before its body is read, so a client
        // that has had its share cannot make the relay wait for more.
        if let Err(reply) = self.admit(self.client(peer, &head.headers), Instant::now()) {
            return reply;
        }
        // Without a length, hyper takes a request for one without a body.
        if announced.is_none() && !head.headers.contains_key(header::TRANSFER_ENCODING) {
            return Reply::error(411, "bad_request", "The request needs a Content-Length.");
        }
        // One deadline for the whole body, however slowly it trickles in.
        let raw = match timeout(self.config.upload_timeout, Limited::new(body, max).collect()).await {
            Err(_) => return Reply::error(408, "timeout", "The request took too long to arrive."),
            Ok(Err(error)) if error.is::<LengthLimitError>() => return too_large(),
            Ok(Err(_)) => return Reply::error(400, "bad_request", "The request could not be read."),
            Ok(Ok(collected)) => collected.to_bytes(),
        };
        let relay = self.clone();
        match tokio::task::spawn_blocking(move || relay.submit(&raw, Instant::now())).await {
            Ok(reply) => reply,
            Err(error) => {
                eprintln!("filing feedback failed: {error}");
                Reply::error(500, "internal", "The relay has a problem. Try again later.")
            }
        }
    }

    async fn handle(
        self: Arc<Self>,
        peer: Option<IpAddr>,
        request: Request<Incoming>,
    ) -> Result<Response<Full<Bytes>>, Infallible> {
        let (status, headers, body) = match self.answer(peer, request).await {
            Answer::Picture(picture) => (
                200,
                vec![
                    ("Content-Type", "image/png".to_string()),
                    ("X-Content-Type-Options", "nosniff".to_string()),
                    ("Content-Security-Policy", "default-src 'none'".to_string()),
                    // Short, so that a picture taken down stops being served
                    // from caches soon.
                    ("Cache-Control", "public, max-age=3600".to_string()),
                ],
                picture,
            ),
            Answer::Json(reply) => {
                let mut headers = vec![("Content-Type", "application/json".to_string())];
                if let Some(seconds) = reply.retry_after {
                    headers.push(("Retry-After", seconds.to_string()));
                }
                (reply.status, headers, reply.body.to_string().into_bytes())
            }
        };
        let mut response = Response::new(Full::new(Bytes::from(body)));
        *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        for (name, value) in headers {
            if let Ok(value) = HeaderValue::from_str(&value) {
                response.headers_mut().insert(name, value);
            }
        }
        Ok(response)
    }

    /// One connection, one request. Headers that do not arrive in time get
    /// `408`; what the client is still sending after its answer is let
    /// through for a moment, so that it reads the answer instead of a
    /// broken connection.
    async fn connection(self: Arc<Self>, mut stream: TcpStream, peer: Option<IpAddr>) {
        let _ = stream.set_nodelay(true);
        let mut http = http1::Builder::new();
        http.timer(TokioTimer::new())
            .header_read_timeout(self.config.head_timeout)
            .max_buf_size(MAX_HEAD)
            .keep_alive(false);
        let relay = self.clone();
        let service = service_fn(move |request| relay.clone().handle(peer, request));
        if let Err(error) = http.serve_connection(TokioIo::new(&mut stream), service).await {
            if error.is_timeout() {
                let body = Reply::error(408, "timeout", "The request took too long to arrive").body.to_string();
                let answer = format!(
                    "HTTP/1.1 408 Request Timeout\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = timeout(TIMEOUT_REPLY_TIME, stream.write_all(answer.as_bytes())).await;
            }
        }
        let _ = timeout(TIMEOUT_REPLY_TIME, stream.shutdown()).await;
        let mut buffer = [0; 16 * 1024];
        let mut drained = 0;
        let linger = async {
            while drained < 1024 * 1024 {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => drained += read,
                }
            }
        };
        let _ = timeout(Duration::from_secs(1), linger).await;
    }

    async fn accept(self: Arc<Self>, listener: TcpListener) -> std::io::Result<()> {
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let active = Arc::new(AtomicUsize::new(0));
        // A connection's deadlines in total, so that nothing lingers.
        let lifetime = self.config.head_timeout + self.config.upload_timeout + ANSWER_TIME;
        loop {
            let Ok((stream, address)) = listener.accept().await else {
                // Out of file descriptors, perhaps: do not spin.
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                active.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            let (relay, slot) = (self.clone(), Slot(active.clone()));
            tokio::spawn(async move {
                let _ = timeout(lifetime, relay.connection(stream, Some(address.ip()))).await;
                drop(slot);
            });
        }
    }

    /// Answers connections until the process ends. The thread it returns
    /// runs a one-threaded async runtime for the network; the work that
    /// blocks goes to tokio's blocking threads.
    pub fn serve(self: &Arc<Self>, listener: TcpListener) -> JoinHandle<()> {
        let relay = self.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build();
            match runtime.map(|runtime| runtime.block_on(relay.accept(listener))) {
                Ok(Ok(())) => {}
                Ok(Err(error)) | Err(error) => eprintln!("the relay stopped listening: {error}"),
            }
        })
    }
}

fn busy(wait: Duration) -> Reply {
    Reply {
        retry_after: Some(wait.as_secs().max(1)),
        ..Reply::error(
            429,
            "busy",
            format!("The relay received a lot of feedback this hour. Try again in {} minutes.", minutes(wait)),
        )
    }
}

fn unconfirmed() -> Reply {
    Reply::error(
        502,
        "github",
        "The relay could not confirm that GitHub filed the issue. Try again: it checks before it files again.",
    )
}

fn too_large() -> Reply {
    Reply::error(413, "too_large", "The request is too large.")
}

/// The last address in a forwarding header, with or without a port.
fn forwarded_address(value: &str) -> Option<IpAddr> {
    let last = value.rsplit(',').next()?.trim();
    last.parse::<IpAddr>()
        .ok()
        .or_else(|| last.parse::<std::net::SocketAddr>().ok().map(|address| address.ip()))
        .or_else(|| last.trim_start_matches('[').trim_end_matches(']').parse().ok())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests fail on unexpected values")]
    use super::*;

    #[test]
    fn lays_out_the_issue() {
        assert_eq!(
            issue_body(
                "It broke, @octocat\n\n",
                Some("https://r.example/s/a.png"),
                Some("OS: test\n```\n# Title\n"),
                "ab"
            ),
            "It broke, @\u{200b}octocat\n\n![Screenshot](https://r.example/s/a.png)\n\nSystem details:\n```\nOS: \
             test\n'''\n# Title\n```\n\n---\n*Sent from Tileception through the feedback relay, without a GitHub \
             account.*\n\n<!-- tileception-relay:ab -->\n"
        );
        assert_eq!(
            issue_body("Text", None, Some("  "), "cd"),
            "Text\n\n---\n*Sent from Tileception through the feedback relay, without a GitHub account.*\n\n<!-- \
             tileception-relay:cd -->\n"
        );
    }

    #[test]
    fn closes_a_code_block_the_text_leaves_open() {
        let url = Some("https://r.example/s/a.png");
        let body = issue_body("My log:\n```\nerror: x\nmore", url, None, "ab");
        assert!(body.contains("more\n```\n\n![Screenshot](https://r.example/s/a.png)\n\n---\n"), "{body}");
        // The picture is outside any fence: the fences before it pair up.
        assert_eq!(body.split("![Screenshot]").next().unwrap().matches("```").count() % 2, 0);
        assert_eq!(open_fence("a\n```rust\nb\n```\nc"), None);
        assert_eq!(open_fence("~~~\nb"), Some("~~~".into()));
        // A longer fence is closed by a fence at least as long, of its kind.
        assert_eq!(open_fence("````\n```\nb\n```"), Some("````".into()));
        assert_eq!(open_fence("````\n```\nb\n`````"), None);
        assert_eq!(open_fence("```\nb\n~~~"), Some("```".into()));
        // An info string does not close, and a backtick one does not open.
        assert_eq!(open_fence("```\nb\n```js"), Some("```".into()));
        assert_eq!(open_fence("```js `x`\nb"), None);
        assert_eq!(open_fence("    ```\nindented code"), None);
        assert_eq!(open_fence("Inline ``` is no fence"), None);
    }

    #[test]
    fn a_title_is_one_line() {
        assert_eq!(one_line("  Zoom\nis\tslow\u{7} "), "Zoom is slow");
    }

    #[test]
    fn trusts_only_the_proxys_own_entry() {
        let address = |text: &str| text.parse::<IpAddr>().ok();
        assert_eq!(forwarded_address("203.0.113.9"), address("203.0.113.9"));
        // The client wrote the first entry itself.
        assert_eq!(forwarded_address("10.0.0.1, 203.0.113.9"), address("203.0.113.9"));
        assert_eq!(forwarded_address("203.0.113.9:4711"), address("203.0.113.9"));
        assert_eq!(forwarded_address("[2001:db8::1]"), address("2001:db8::1"));
        assert_eq!(forwarded_address("unknown"), None);
    }
}
