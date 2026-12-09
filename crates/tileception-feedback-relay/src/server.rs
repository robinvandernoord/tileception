//! The HTTP side: `POST /v1/feedback`, `GET /s/<name>.png` and
//! `GET /healthz`. Every answer but a picture is JSON.

use std::{
    io::Read as _,
    net::IpAddr,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::Instant,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::Deserialize;
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::{
    config::Config,
    github::{Client, Key},
    rate::{self, Limited, Limiter},
    shots::{self, Store, StoreError},
    spam::{self, Recent, Spam},
};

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

/// The issue as it is filed: the text, the picture, the details and a line
/// saying where it came from.
pub fn issue_body(body: &str, screenshot: Option<&str>, details: Option<&str>) -> String {
    let mut out = spam::defuse_mentions(body.trim_end());
    if let Some(url) = screenshot {
        out.push_str(&format!("\n\n![Screenshot]({url})"));
    }
    if let Some(details) = details.map(str::trim).filter(|details| !details.is_empty()) {
        // The details stay inside their block whatever they hold.
        let details = spam::defuse_mentions(&details.replace("```", "'''"));
        out.push_str(&format!("\n\nSystem details:\n```\n{details}\n```"));
    }
    out.push_str("\n\n---\n*Sent from Tileception through the feedback relay, without a GitHub account.*\n");
    out
}

/// One line without control characters.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().filter(|character| !character.is_control()).collect()
}

fn minutes(wait: std::time::Duration) -> u64 {
    wait.as_secs().div_ceil(60).max(1)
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

    /// Checks one submission and files it.
    pub fn submit(&self, client: rate::Client, raw: &[u8], now: Instant) -> Reply {
        let config = &self.config;
        let limited = match self.limiter.lock() {
            Ok(mut limiter) => limiter.attempt(client, config.per_client_per_hour, config.global_per_hour, now),
            Err(_) => return Reply::error(500, "internal", "The relay has a problem. Try again later."),
        };
        match limited {
            Ok(()) => {}
            Err(Limited::Client(wait)) => {
                return Reply {
                    retry_after: Some(wait.as_secs().max(1)),
                    ..Reply::error(
                        429,
                        "rate_limited",
                        format!("You sent feedback several times just now. Try again in {} minutes.", minutes(wait)),
                    )
                };
            }
            Err(Limited::Everyone(wait)) => {
                return Reply {
                    retry_after: Some(wait.as_secs().max(1)),
                    ..Reply::error(
                        429,
                        "busy",
                        format!(
                            "The relay received a lot of feedback this hour. Try again in {} minutes.",
                            minutes(wait)
                        ),
                    )
                };
            }
        }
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
                if encoded.len() > config.max_screenshot_bytes.div_ceil(3) * 4 + 4 {
                    return Reply::error(
                        413,
                        "screenshot_too_large",
                        format!(
                            "The screenshot is too large. The relay takes {} MB at most.",
                            config.max_screenshot_bytes / (1024 * 1024)
                        ),
                    );
                }
                let Ok(bytes) = STANDARD.decode(encoded) else {
                    return Reply::error(400, "bad_request", "The screenshot is not valid base64.");
                };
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
        {
            let Ok(mut recent) = self.recent.lock() else {
                return Reply::error(500, "internal", "The relay has a problem. Try again later.");
            };
            if recent.seen(&title, &body, now) {
                return Reply::error(409, "duplicate", "This feedback was sent already.");
            }
            recent.remember(&title, &body, now);
        }
        let forget = || {
            if let Ok(mut recent) = self.recent.lock() {
                recent.forget(&title, &body);
            }
        };
        let stored = match picture.map(|png| self.store.save(&png)).transpose() {
            Ok(stored) => stored,
            Err(error) => {
                forget();
                return match error {
                    StoreError::Full => Reply::error(
                        507,
                        "storage_full",
                        "The relay has no room for more screenshots. Send the feedback without one.",
                    ),
                    StoreError::Io(error) => {
                        eprintln!("could not store a screenshot: {error}");
                        Reply::error(500, "internal", "The relay could not store the screenshot. Try again later.")
                    }
                };
            }
        };
        let screenshot = stored.as_ref().map(|name| format!("{}/s/{name}", config.public_url));
        if let Ok(mut limiter) = self.limiter.lock() {
            limiter.filed(now);
        }
        let text = issue_body(&body, screenshot.as_deref(), details);
        match self.github.create_issue(&spam::defuse_mentions(&title), &text, &config.labels) {
            Ok(issue) => {
                eprintln!("filed issue #{}{}", issue.number, if stored.is_some() { " with a screenshot" } else { "" });
                Reply {
                    status: 201,
                    body: json!({ "url": issue.url, "number": issue.number, "screenshot": screenshot }),
                    retry_after: None,
                }
            }
            Err(error) => {
                // GitHub's words stay in the log: they may name the setup.
                eprintln!("could not file an issue: {error}");
                if let Some(name) = &stored {
                    self.store.remove(name);
                }
                forget();
                Reply::error(502, "github", "The relay could not file the issue on GitHub. Try again later.")
            }
        }
    }

    /// Whose request this is: the connection's address, or what the
    /// trusted proxy wrote in its header. A proxy appends to a list a
    /// client may have started, so only the last entry is the proxy's own.
    fn client(&self, request: &Request) -> rate::Client {
        let peer = request.remote_addr().map(|address| address.ip());
        let forwarded = self.config.proxy_header.as_deref().and_then(|name| {
            request
                .headers()
                .iter()
                .rev()
                .find(|header| header.field.as_str().as_str().eq_ignore_ascii_case(name))
                .and_then(|header| forwarded_address(header.value.as_str()))
        });
        forwarded.or(peer).unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)).into()
    }

    fn handle(&self, mut request: Request) {
        let path = request.url().split('?').next().unwrap_or_default().to_string();
        let reply = match (request.method(), path.as_str()) {
            (Method::Get | Method::Head, "/healthz") => {
                Reply { status: 200, body: json!({ "status": "ok" }), retry_after: None }
            }
            (Method::Get | Method::Head, path) if path.starts_with("/s/") => {
                let file = self.store.path(&path[3..]).and_then(|path| std::fs::File::open(path).ok());
                match file {
                    Some(file) => {
                        let mut response = Response::from_file(file);
                        for (name, value) in [
                            ("Content-Type", "image/png"),
                            ("X-Content-Type-Options", "nosniff"),
                            ("Content-Security-Policy", "default-src 'none'"),
                            ("Cache-Control", "public, max-age=31536000, immutable"),
                        ] {
                            response.add_header(header(name, value));
                        }
                        let _ = request.respond(response);
                        return;
                    }
                    None => Reply::error(404, "not_found", "There is no such screenshot."),
                }
            }
            (Method::Post, "/v1/feedback") => {
                let json = request.headers().iter().any(|header| {
                    header.field.equiv("Content-Type")
                        && header.value.as_str().to_ascii_lowercase().starts_with("application/json")
                });
                let max = self.config.max_request_bytes();
                if !json {
                    // Also keeps web pages from posting here unasked: a
                    // browser asks first for this content type, and the
                    // relay never says yes.
                    Reply::error(415, "unsupported", "Send the feedback as application/json.")
                } else if request.body_length().is_some_and(|length| length > max) {
                    Reply::error(413, "too_large", "The request is too large.")
                } else {
                    let mut raw = Vec::new();
                    match request.as_reader().take(max as u64 + 1).read_to_end(&mut raw) {
                        Ok(read) if read > max => Reply::error(413, "too_large", "The request is too large."),
                        Ok(_) => self.submit(self.client(&request), &raw, Instant::now()),
                        Err(_) => Reply::error(400, "bad_request", "The request could not be read."),
                    }
                }
            }
            (_, "/healthz" | "/v1/feedback") => {
                Reply::error(405, "method_not_allowed", "That method is not allowed here.")
            }
            _ => Reply::error(404, "not_found", "There is nothing here."),
        };
        let mut response = Response::from_string(reply.body.to_string())
            .with_status_code(reply.status)
            .with_header(header("Content-Type", "application/json"));
        if let Some(seconds) = reply.retry_after {
            response.add_header(header("Retry-After", &seconds.to_string()));
        }
        let _ = request.respond(response);
    }

    /// Answers requests on `threads` threads until the server is unblocked.
    pub fn serve(self: &Arc<Self>, server: &Arc<Server>, threads: usize) -> Vec<JoinHandle<()>> {
        (0..threads.max(1))
            .map(|_| {
                let (relay, server) = (self.clone(), server.clone());
                std::thread::spawn(move || {
                    while let Ok(request) = server.recv() {
                        relay.handle(request);
                    }
                })
            })
            .collect()
    }
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("a header of plain ASCII")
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
    use super::*;

    #[test]
    fn lays_out_the_issue() {
        assert_eq!(
            issue_body("It broke, @octocat\n\n", Some("https://r.example/s/a.png"), Some("OS: test\n```\n# Title\n")),
            "It broke, @\u{200b}octocat\n\n![Screenshot](https://r.example/s/a.png)\n\nSystem details:\n```\nOS: \
             test\n'''\n# Title\n```\n\n---\n*Sent from Tileception through the feedback relay, without a GitHub \
             account.*\n"
        );
        assert_eq!(
            issue_body("Text", None, Some("  ")),
            "Text\n\n---\n*Sent from Tileception through the feedback relay, without a GitHub account.*\n"
        );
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
