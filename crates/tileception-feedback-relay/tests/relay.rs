//! The relay over real HTTP against a stand-in GitHub on localhost.
#![allow(clippy::unwrap_used, reason = "tests fail on unexpected values")]

mod support;

use std::{
    io::{Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, OnceLock,
    },
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use support::FakeGitHub;
use tileception_feedback_relay::{config::Config, github::Key, server::Relay};

const REPOSITORY: &str = "someone/project";
const PUBLIC: &str = "https://feedback.test";

/// A throwaway key from openssl, in GitHub's format (PKCS#1) and in PKCS#8.
/// No key is kept in the repository.
fn keys() -> &'static (String, String) {
    static KEYS: OnceLock<(String, String)> = OnceLock::new();
    KEYS.get_or_init(|| {
        let run = |arguments: &[&str], input: Option<&str>| {
            use std::io::Write as _;
            let mut child = Command::new("openssl")
                .args(arguments)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("the tests make their key with openssl");
            child.stdin.take().unwrap().write_all(input.unwrap_or_default().as_bytes()).unwrap();
            let output = child.wait_with_output().unwrap();
            output.status.success().then(|| String::from_utf8(output.stdout).unwrap())
        };
        let pkcs8 = run(&["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"], None).unwrap();
        // OpenSSL 3 needs to be asked for the old format; 1.1 writes it anyway.
        let pkcs1 = run(&["rsa", "-traditional"], Some(&pkcs8)).or_else(|| run(&["rsa"], Some(&pkcs8))).unwrap();
        assert!(pkcs1.contains("BEGIN RSA PRIVATE KEY") && pkcs8.contains("BEGIN PRIVATE KEY"));
        (pkcs1, pkcs8)
    })
}

struct Setup {
    url: String,
    github: Arc<FakeGitHub>,
    data: PathBuf,
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

fn start(settings: &[(&str, &str)]) -> Setup {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let key = Key::from_pem(&keys().0).unwrap();
    let github = FakeGitHub::start("127.0.0.1:0", REPOSITORY, Some(key.public_der()));
    let data = std::env::temp_dir().join(format!(
        "tileception-relay-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&data);
    let mut pairs: Vec<(String, String)> = [
        ("GITHUB_APP_PRIVATE_KEY", keys().0.as_str()),
        ("GITHUB_APP_ID", "4242"),
        ("GITHUB_REPOSITORY", REPOSITORY),
        ("GITHUB_API_URL", github.url.as_str()),
        ("RELAY_PUBLIC_URL", PUBLIC),
        ("RELAY_DATA_DIR", data.to_str().unwrap()),
        ("RELAY_RATE_PER_CLIENT_HOUR", "100"),
    ]
    .iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect();
    for (name, value) in settings {
        pairs.retain(|(known, _)| known != name);
        pairs.push((name.to_string(), value.to_string()));
    }
    let config =
        Config::from_env(|name| pairs.iter().find(|(known, _)| known == name).map(|(_, value)| value.clone())).unwrap();
    let relay = Arc::new(Relay::new(config).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    relay.serve(listener);
    Setup { url, github, data }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).build().into()
}

/// Posts feedback; the status, the JSON answer and the Retry-After header.
fn post_from(setup: &Setup, body: &Value, forwarded: Option<&str>) -> (u16, Value, Option<String>) {
    let mut request = agent().post(format!("{}/v1/feedback", setup.url));
    if let Some(forwarded) = forwarded {
        request = request.header("X-Forwarded-For", forwarded);
    }
    let mut response = request.send_json(body).unwrap();
    let retry = response.headers().get("Retry-After").map(|value| value.to_str().unwrap().to_string());
    (response.status().as_u16(), response.body_mut().read_json().unwrap(), retry)
}

fn post(setup: &Setup, body: &Value) -> (u16, Value) {
    let (status, answer, _) = post_from(setup, body, None);
    (status, answer)
}

fn feedback(title: &str, body: &str) -> Value {
    json!({ "title": title, "body": body })
}

fn picture(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    // Noise does not compress, for the size cap.
    let mut state = 0x2545_f491_u32;
    let pixels: Vec<u8> = (0..width * height * 3)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    out
}

fn filed(setup: &Setup) -> Vec<Value> {
    setup.github.issues.lock().unwrap().clone()
}

#[test]
fn files_feedback_with_its_screenshot() {
    let setup = start(&[]);
    let (status, answer) = post(
        &setup,
        &json!({
            "title": "Zoom is slow\non my laptop",
            "body": "It stutters when I zoom out, @octocat.\n\n---\nTileception 1.2.3\n",
            "details": "OS: debian 13\nArchitecture: x86_64\n",
            "screenshot": STANDARD.encode(picture(32, 16)),
            "website": "",
        }),
    );
    assert_eq!(status, 201, "{answer}");
    assert_eq!(answer["url"], format!("https://github.test/{REPOSITORY}/issues/1"));
    assert_eq!(answer["number"], 1);
    let issues = filed(&setup);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0]["title"], "Zoom is slow on my laptop");
    assert_eq!(issues[0]["labels"], json!(["feedback", "via-relay"]));
    let body = issues[0]["body"].as_str().unwrap();
    assert!(
        body.starts_with("It stutters when I zoom out, @\u{200b}octocat.\n\n---\nTileception 1.2.3\n\n![Screenshot](")
    );
    assert!(body.contains("System details:\n```\nOS: debian 13\nArchitecture: x86_64\n```"));
    assert!(body.contains("through the feedback relay"));

    // The picture is linked at the public address under a random name, and
    // served from the relay's own.
    let link = answer["screenshot"].as_str().unwrap();
    assert!(body.contains(&format!("![Screenshot]({link})")));
    let name = link.strip_prefix(&format!("{PUBLIC}/s/")).unwrap();
    assert_eq!(name.len(), 36);
    let mut served = agent().get(format!("{}/s/{name}", setup.url)).call().unwrap();
    assert_eq!(served.status().as_u16(), 200);
    assert_eq!(served.headers().get("Content-Type").unwrap(), "image/png");
    assert_eq!(served.headers().get("X-Content-Type-Options").unwrap(), "nosniff");
    let bytes = served.body_mut().read_to_vec().unwrap();
    let reader = png::Decoder::new(std::io::Cursor::new(&bytes)).read_info().unwrap();
    assert_eq!((reader.info().width, reader.info().height), (32, 16));
    let missing = agent().get(format!("{}/s/{}.png", setup.url, "0".repeat(32))).call().unwrap();
    assert_eq!(missing.status().as_u16(), 404);

    // GitHub saw a valid App token (the stand-in checks its signature) and
    // gave one installation token, which the next issue uses again.
    let (status, _) = post(&setup, &feedback("Another thing", "The launcher could remember my last search."));
    assert_eq!(status, 201);
    assert_eq!(setup.github.token_exchanges.load(Ordering::SeqCst), 1);
    let jwts = setup.github.jwts.lock().unwrap();
    assert_eq!(jwts.len(), 2, "one to find the installation, one for its token");
    assert_eq!(jwts[0]["iss"], "4242");
    assert_eq!(filed(&setup)[1]["body"].as_str().unwrap().matches("![Screenshot]").count(), 0);
}

#[test]
fn signs_a_jwt_github_accepts() {
    for pem in [&keys().0, &keys().1] {
        let key = Key::from_pem(pem).unwrap();
        let jwt = key.jwt("4242", 1_700_000_000).unwrap();
        assert_eq!(jwt.split('.').count(), 3);
        assert!(!jwt.contains('=') && !jwt.contains('+') && !jwt.contains('/'), "base64url without padding");
        let (header, claims) = support::read_jwt(&jwt, Some(&key.public_der())).unwrap();
        assert_eq!(header, json!({ "alg": "RS256", "typ": "JWT" }));
        assert_eq!(claims, json!({ "iat": 1_699_999_940u64, "exp": 1_700_000_540u64, "iss": "4242" }));
        // A changed claim no longer matches the signature.
        let mut parts: Vec<String> = jwt.split('.').map(str::to_string).collect();
        parts[1] = parts[1].replacen(|character: char| character.is_ascii_lowercase(), "A", 1);
        assert!(support::read_jwt(&parts.join("."), Some(&key.public_der())).is_err());
    }
    assert!(Key::from_pem("not a key").is_err());
    assert!(Key::from_pem("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----").is_err());
}

#[test]
fn enforces_its_caps() {
    let setup = start(&[
        ("RELAY_MAX_TITLE_CHARS", "20"),
        ("RELAY_MAX_BODY_CHARS", "100"),
        ("RELAY_MAX_DETAILS_CHARS", "30"),
        ("RELAY_MAX_SCREENSHOT_BYTES", "2000"),
        ("RELAY_MAX_SCREENSHOT_PIXELS", "10000"),
    ]);
    let fine = "This is long enough to be feedback.";
    let cases = [
        (feedback(&"t".repeat(21), fine), 413, "too_long"),
        (feedback("Title", &"b".repeat(101)), 413, "too_long"),
        (json!({ "title": "Title", "body": fine, "details": "d".repeat(31) }), 413, "too_long"),
        (
            json!({ "title": "Title", "body": fine, "screenshot": STANDARD.encode(picture(40, 40)) }),
            413,
            "screenshot_too_large",
        ),
        (
            json!({ "title": "Title", "body": fine, "screenshot": STANDARD.encode(vec![0u8; 500]) }),
            422,
            "invalid_screenshot",
        ),
        (json!({ "title": "Title", "body": fine, "screenshot": "not base64!" }), 400, "bad_request"),
        (feedback("  ", fine), 400, "missing_title"),
        (json!({ "title": "Title" }), 400, "bad_request"),
    ];
    for (body, status, code) in cases {
        let (got, answer) = post(&setup, &body);
        assert_eq!((got, answer["error"].as_str().unwrap()), (status, code), "{answer}");
        assert!(!answer["message"].as_str().unwrap().is_empty());
    }
    // Few bytes but too many pixels: a picture of one colour.
    let mut flat = Vec::new();
    let mut encoder = png::Encoder::new(&mut flat, 200, 200);
    encoder.set_color(png::ColorType::Grayscale);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[0; 40_000]).unwrap();
    writer.finish().unwrap();
    let (status, answer) =
        post(&setup, &json!({ "title": "Title", "body": fine, "screenshot": STANDARD.encode(flat) }));
    assert_eq!((status, answer["error"].as_str().unwrap()), (422, "invalid_screenshot"), "{answer}");

    // A request larger than anything allowed is not even read.
    let (status, answer) = post(&setup, &json!({ "title": "Title", "body": fine, "padding": "x".repeat(20_000) }));
    assert_eq!((status, answer["error"].as_str().unwrap()), (413, "too_large"));
    assert!(filed(&setup).is_empty());
    assert_eq!(std::fs::read_dir(setup.data.join("screenshots")).unwrap().count(), 0);

    // At the caps it goes through.
    assert!(picture(40, 40).len() > 2000 && picture(20, 20).len() < 2000);
    let (status, answer) = post(
        &setup,
        &json!({
            "title": "t".repeat(20),
            "body": "word ".repeat(20),
            "details": "d".repeat(30),
            "screenshot": STANDARD.encode(picture(20, 20)),
        }),
    );
    assert_eq!(status, 201, "{answer}");
}

#[test]
fn limits_each_client_and_everyone() {
    let setup = start(&[("RELAY_RATE_PER_CLIENT_HOUR", "2"), ("RELAY_RATE_GLOBAL_HOUR", "3")]);
    let text = |index: usize| feedback("Feedback", &format!("Number {index} of my thoughts about tiling."));
    assert_eq!(post(&setup, &text(1)).0, 201);
    // Rejected feedback counts too.
    assert_eq!(post(&setup, &feedback("Hi", "")).0, 422);
    let (status, answer, retry) = post_from(&setup, &text(2), None);
    assert_eq!((status, answer["error"].as_str().unwrap()), (429, "rate_limited"), "{answer}");
    assert!(answer["message"].as_str().unwrap().contains("minutes"));
    let retry: u64 = retry.unwrap().parse().unwrap();
    assert!((3500..=3600).contains(&retry));
    // The header is not trusted unless the relay is told to: another
    // "address" is still this client.
    assert_eq!(post_from(&setup, &text(3), Some("203.0.113.5")).0, 429);
    assert_eq!(filed(&setup).len(), 1);

    let setup = start(&[
        ("RELAY_RATE_PER_CLIENT_HOUR", "2"),
        ("RELAY_RATE_GLOBAL_HOUR", "3"),
        ("RELAY_TRUSTED_PROXY_HEADER", "X-Forwarded-For"),
    ]);
    assert_eq!(post_from(&setup, &text(1), Some("203.0.113.5")).0, 201);
    assert_eq!(post_from(&setup, &text(2), Some("203.0.113.5")).0, 201);
    assert_eq!(post_from(&setup, &text(3), Some("203.0.113.5")).0, 429);
    // What the client claims in front of the proxy's entry changes nothing.
    assert_eq!(post_from(&setup, &text(3), Some("198.51.100.1, 203.0.113.5")).0, 429);
    assert_eq!(post_from(&setup, &text(3), Some("203.0.113.6")).0, 201);
    // Three were filed this hour: now everyone waits.
    let (status, answer, retry) = post_from(&setup, &text(4), Some("203.0.113.7"));
    assert_eq!((status, answer["error"].as_str().unwrap()), (429, "busy"), "{answer}");
    assert!(retry.is_some());
    assert_eq!(filed(&setup).len(), 3);
}

#[test]
fn rejects_spam() {
    let list = std::env::temp_dir().join(format!("tileception-relay-blocklist-{}", std::process::id()));
    std::fs::write(&list, "# words that mark spam\ncasino\nBuy Followers\n").unwrap();
    let setup = start(&[("RELAY_BLOCKLIST_FILE", list.to_str().unwrap()), ("RELAY_MAX_LINKS", "2")]);
    let fine = "The bar hides itself when I do not want it to.";
    let cases = [
        json!({ "title": "Bar", "body": fine, "website": "https://spam.example" }),
        feedback("Hi", "ok"),
        feedback("Links", "See http://a.example and https://b.example and www.c.example for details"),
        feedback("Great CASINO offer", fine),
        feedback("Offer", "You can buy  followers here, really cheap and fast."),
    ];
    for body in cases {
        let (status, answer) = post(&setup, &body);
        assert_eq!((status, answer["error"].as_str().unwrap()), (422, "spam"), "{body} gave {answer}");
    }
    assert!(filed(&setup).is_empty());
    assert_eq!(post(&setup, &feedback("Bar", fine)).0, 201);
    // The same text again, whatever its case and spacing.
    let (status, answer) = post(&setup, &feedback("bar", &fine.to_uppercase().replace(' ', "  ")));
    assert_eq!((status, answer["error"].as_str().unwrap()), (409, "duplicate"));
    assert_eq!(filed(&setup).len(), 1);
    let _ = std::fs::remove_file(list);
}

fn shots(setup: &Setup) -> usize {
    std::fs::read_dir(setup.data.join("screenshots")).unwrap().count()
}

#[test]
fn recovers_when_github_refuses() {
    let setup = start(&[("RELAY_RATE_GLOBAL_HOUR", "1")]);
    let body = json!({
        "title": "Bar",
        "body": "The bar hides itself when I do not want it to.",
        "screenshot": STANDARD.encode(picture(8, 8)),
    });
    setup.github.refuse.store(true, Ordering::SeqCst);
    let (status, answer) = post(&setup, &body);
    assert_eq!((status, answer["error"].as_str().unwrap()), (502, "github"), "{answer}");
    assert!(!answer["message"].as_str().unwrap().contains("Resource"), "GitHub's words stay in the log");
    // GitHub certainly filed nothing: no picture is kept, the place in
    // everybody's hour is free again (it is only one), and the same text can
    // be sent again.
    assert_eq!(shots(&setup), 0);
    setup.github.refuse.store(false, Ordering::SeqCst);
    assert_eq!(post(&setup, &body).0, 201);
    assert_eq!(shots(&setup), 1);
    assert_eq!(filed(&setup).len(), 1);
}

#[test]
fn recovers_from_an_expired_token() {
    let setup = start(&[]);
    assert_eq!(post(&setup, &feedback("First", "The first thing I wanted to say.")).0, 201);
    setup.github.expire_token.store(true, Ordering::SeqCst);
    assert_eq!(post(&setup, &feedback("Launcher", "Search could match the middle of names.")).0, 201);
    assert_eq!(setup.github.token_exchanges.load(Ordering::SeqCst), 2);
    assert_eq!(filed(&setup).len(), 2);
}

/// GitHub may have created the issue when its answer is lost. The relay
/// keeps the screenshot the issue links to, and a retry finds the issue
/// instead of filing a second.
#[test]
fn does_not_file_twice_when_github_loses_its_answer() {
    for lost in ["drops the connection", "fails with a 500"] {
        let setup = start(&[]);
        let body = json!({
            "title": "Bar",
            "body": "The bar hides itself when I do not want it to.",
            "screenshot": STANDARD.encode(picture(8, 8)),
        });
        if lost == "fails with a 500" {
            // The stand-in cannot both create and fail; look at the refusal
            // to create instead.
            setup.github.broken.store(true, Ordering::SeqCst);
        } else {
            setup.github.drop_after_create.store(true, Ordering::SeqCst);
        }
        let (status, answer) = post(&setup, &body);
        assert_eq!((status, answer["error"].as_str().unwrap()), (502, "github"), "{lost}: {answer}");
        assert!(answer["message"].as_str().unwrap().contains("confirm"));
        // Nothing is thrown away: the issue may exist and show the picture.
        assert_eq!(shots(&setup), 1, "{lost}");
        let created = filed(&setup).len();
        assert_eq!(created, usize::from(lost == "drops the connection"));
        setup.github.drop_after_create.store(false, Ordering::SeqCst);
        setup.github.broken.store(false, Ordering::SeqCst);
        let (status, answer) = post(&setup, &body);
        assert_eq!(status, 201, "{lost}: {answer}");
        // Either found, or filed now: one issue, one picture, linked from it.
        assert_eq!(filed(&setup).len(), 1, "{lost}");
        assert_eq!(answer["number"], 1);
        assert_eq!(shots(&setup), 1);
        let issue = filed(&setup)[0]["body"].as_str().unwrap().to_string();
        let link = answer["screenshot"].as_str().unwrap();
        assert!(issue.contains(&format!("![Screenshot]({link})")), "{lost}");
        assert!(issue.contains("<!-- tileception-relay:"));
        // And now it is known: the same text is a duplicate.
        assert_eq!(post(&setup, &body).0, 409);
        assert_eq!(filed(&setup).len(), 1);
    }
}

#[test]
fn files_after_a_lost_request_that_never_arrived() {
    let setup = start(&[]);
    let body = json!({
        "title": "Bar",
        "body": "The bar hides itself when I do not want it to.",
        "screenshot": STANDARD.encode(picture(8, 8)),
    });
    setup.github.drop_before_create.store(true, Ordering::SeqCst);
    assert_eq!(post(&setup, &body).0, 502);
    assert!(filed(&setup).is_empty());
    setup.github.drop_before_create.store(false, Ordering::SeqCst);
    let (status, answer) = post(&setup, &body);
    assert_eq!(status, 201, "{answer}");
    assert_eq!(filed(&setup).len(), 1);
    // The picture kept for the first try is the one the issue links to.
    assert_eq!(shots(&setup), 1);
}

#[test]
fn keeps_to_the_global_limit_with_requests_at_once() {
    let setup = Arc::new(start(&[("RELAY_RATE_GLOBAL_HOUR", "1")]));
    // GitHub is slow, so that every request is in flight together.
    setup.github.delay.store(300, Ordering::SeqCst);
    let threads: Vec<_> = (0..6)
        .map(|index| {
            let setup = setup.clone();
            std::thread::spawn(move || {
                post(&setup, &feedback("Feedback", &format!("Thought number {index} about the tiling.")))
            })
        })
        .collect();
    let answers: Vec<(u16, Value)> = threads.into_iter().map(|thread| thread.join().unwrap()).collect();
    let created = answers.iter().filter(|(status, _)| *status == 201).count();
    assert_eq!(created, 1, "{answers:?}");
    assert!(answers
        .iter()
        .filter(|(status, _)| *status != 201)
        .all(|(status, answer)| *status == 429 && answer["error"] == "busy"));
    assert_eq!(filed(&setup).len(), 1);
}

#[test]
fn the_screenshot_limit_is_exact() {
    let size = picture(16, 16).len();
    let encoded = STANDARD.encode(picture(16, 16));
    let body = json!({ "title": "Title", "body": "This is long enough to be feedback.", "screenshot": encoded });
    let at = start(&[("RELAY_MAX_SCREENSHOT_BYTES", &size.to_string())]);
    assert_eq!(post(&at, &body).0, 201);
    // One byte less is refused, though it would still round to the same
    // number of base64 characters.
    let under = start(&[("RELAY_MAX_SCREENSHOT_BYTES", &(size - 1).to_string())]);
    let (status, answer) = post(&under, &body);
    assert_eq!((status, answer["error"].as_str().unwrap()), (413, "screenshot_too_large"), "{answer}");
    assert!(filed(&under).is_empty());
}

fn connect(setup: &Setup) -> TcpStream {
    TcpStream::connect(setup.url.strip_prefix("http://").unwrap()).unwrap()
}

/// The start of a feedback POST whose body is `length` bytes, which the
/// caller then sends (or does not).
fn post_head(length: usize) -> String {
    format!(
        "POST /v1/feedback HTTP/1.1\r\nHost: relay\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n"
    )
}

/// The status line of what the relay says, waiting at most `wait`.
fn status_line(stream: &mut TcpStream, wait: Duration) -> String {
    stream.set_read_timeout(Some(wait)).unwrap();
    let mut got = Vec::new();
    let mut buffer = [0; 1024];
    while !got.windows(2).any(|pair| pair == b"\r\n") {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => got.extend_from_slice(&buffer[..read]),
        }
    }
    String::from_utf8_lossy(&got).lines().next().unwrap_or_default().to_string()
}

fn health(setup: &Setup) -> (u16, Duration) {
    let started = Instant::now();
    let status = agent().get(format!("{}/healthz", setup.url)).call().unwrap().status().as_u16();
    (status, started.elapsed())
}

#[test]
fn slow_clients_cannot_block_anyone_else() {
    let setup = start(&[("RELAY_HEAD_TIMEOUT_SECS", "1"), ("RELAY_UPLOAD_TIMEOUT_SECS", "2")]);
    // More uploads than the relay ever had workers, each promising a body
    // and sending none; and clients that never finish their headers.
    let mut uploads: Vec<TcpStream> = (0..12)
        .map(|_| {
            let mut stream = connect(&setup);
            stream.write_all(post_head(5000).as_bytes()).unwrap();
            stream.write_all(b"{\"title\":").unwrap();
            stream
        })
        .collect();
    let mut stalled: Vec<TcpStream> = (0..4)
        .map(|_| {
            let mut stream = connect(&setup);
            stream.write_all(b"POST /v1/feedback HTTP/1.1\r\nHost: relay\r\n").unwrap();
            stream
        })
        .collect();
    let (status, took) = health(&setup);
    assert_eq!(status, 200);
    assert!(took < Duration::from_millis(500), "the health check waited {took:?}");
    // Real feedback goes through meanwhile.
    assert_eq!(post(&setup, &feedback("Bar", "The bar hides itself when I do not want it to.")).0, 201);
    // The slow ones are cut off at their deadlines, with an answer.
    let started = Instant::now();
    for stream in &mut stalled {
        assert!(status_line(stream, Duration::from_secs(5)).contains("408"));
    }
    for stream in &mut uploads {
        assert!(status_line(stream, Duration::from_secs(5)).contains("408"));
    }
    assert!(started.elapsed() < Duration::from_secs(4), "{:?}", started.elapsed());
    assert_eq!(health(&setup).0, 200);
}

#[test]
fn a_trickling_upload_does_not_extend_its_deadline() {
    let setup = start(&[("RELAY_UPLOAD_TIMEOUT_SECS", "2")]);
    let mut stream = connect(&setup);
    stream.write_all(post_head(5000).as_bytes()).unwrap();
    let mut writer = stream.try_clone().unwrap();
    // A byte every 300 ms would take 25 minutes to finish.
    std::thread::spawn(move || {
        while writer.write_all(b" ").is_ok() {
            std::thread::sleep(Duration::from_millis(300));
        }
    });
    let started = Instant::now();
    assert!(status_line(&mut stream, Duration::from_secs(8)).contains("408"));
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(1) && took < Duration::from_secs(4), "{took:?}");
}

#[test]
fn a_client_over_its_limit_is_refused_before_its_body_is_read() {
    let setup = start(&[("RELAY_RATE_PER_CLIENT_HOUR", "1"), ("RELAY_UPLOAD_TIMEOUT_SECS", "30")]);
    assert_eq!(post(&setup, &feedback("Bar", "The bar hides itself when I do not want it to.")).0, 201);
    let mut stream = connect(&setup);
    stream.write_all(post_head(1_000_000).as_bytes()).unwrap();
    let started = Instant::now();
    // No body was sent, and the answer comes at once.
    assert!(status_line(&mut stream, Duration::from_secs(5)).contains("429"));
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
}

#[test]
fn reads_chunked_bodies_and_refuses_bodies_of_no_known_length() {
    let setup = start(&[]);
    let json = r#"{"title":"Bar","body":"The bar hides itself when I do not want it to."}"#;
    let mut stream = connect(&setup);
    let (first, second) = json.split_at(20);
    write!(
        stream,
        "POST /v1/feedback HTTP/1.1\r\nHost: r\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n{:x}\r\n{second}\r\n0\r\n\r\n",
        first.len(),
        second.len()
    )
    .unwrap();
    assert!(status_line(&mut stream, Duration::from_secs(5)).contains("201"));
    let mut stream = connect(&setup);
    write!(stream, "POST /v1/feedback HTTP/1.1\r\nHost: r\r\nContent-Type: application/json\r\n\r\n").unwrap();
    assert!(status_line(&mut stream, Duration::from_secs(5)).contains("411"));
    assert_eq!(filed(&setup).len(), 1);
}

#[test]
fn answers_everything_else_in_json() {
    let setup = start(&[]);
    let get = |path: &str| {
        let mut response = agent().get(format!("{}{path}", setup.url)).call().unwrap();
        (response.status().as_u16(), response.body_mut().read_json::<Value>().unwrap())
    };
    assert_eq!(get("/healthz"), (200, json!({ "status": "ok" })));
    assert_eq!(get("/").1["error"], "not_found");
    assert_eq!(get("/s/../../etc/passwd").0, 404);
    assert_eq!(get("/v1/feedback").0, 405);
    // A web page's form cannot post here.
    let mut response = agent()
        .post(format!("{}/v1/feedback", setup.url))
        .header("Content-Type", "text/plain")
        .send(r#"{"title":"Bar","body":"The bar hides itself too eagerly."}"#)
        .unwrap();
    assert_eq!(response.status().as_u16(), 415);
    assert_eq!(response.body_mut().read_json::<Value>().unwrap()["error"], "unsupported");
    assert!(filed(&setup).is_empty());
}

#[test]
fn serves_at_most_256_connections_and_recovers() {
    let setup = start(&[("RELAY_HEAD_TIMEOUT_SECS", "3")]);
    let mut silent: Vec<TcpStream> = (0..256).map(|_| connect(&setup)).collect();
    // Let the relay accept them all first.
    std::thread::sleep(Duration::from_millis(500));
    // The 257th is closed unanswered while the others hold their places.
    let mut extra = connect(&setup);
    extra.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let mut buffer = [0; 64];
    assert_eq!(extra.read(&mut buffer).unwrap_or(0), 0, "nothing is said to a connection over the cap");
    // The silent ones are answered at their deadline, which frees the places.
    for stream in &mut silent {
        assert!(status_line(stream, Duration::from_secs(6)).contains("408"));
    }
    // A cut-off connection keeps its place until its client hangs up.
    drop(silent);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(health(&setup).0, 200);
}

#[test]
fn refuses_huge_headers_and_leaves_out_the_body_of_a_head_request() {
    let setup = start(&[]);
    let mut stream = connect(&setup);
    write!(stream, "GET /healthz HTTP/1.1\r\nHost: r\r\nX-Filler: {}\r\n\r\n", "a".repeat(40_000)).unwrap();
    assert!(status_line(&mut stream, Duration::from_secs(5)).contains("431"));
    let mut stream = connect(&setup);
    write!(stream, "HEAD /healthz HTTP/1.1\r\nHost: r\r\n\r\n").unwrap();
    let mut answer = String::new();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let _ = stream.read_to_string(&mut answer);
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    assert!(answer.ends_with("\r\n\r\n"), "a HEAD answer has no body: {answer:?}");
}
