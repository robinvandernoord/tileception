//! The relay over real HTTP against a stand-in GitHub on localhost.
#![allow(clippy::unwrap_used, reason = "tests fail on unexpected values")]

mod support;

use std::{
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, OnceLock,
    },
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
    let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
    let url = format!("http://{}", server.server_addr().to_ip().unwrap());
    relay.serve(&server, 2);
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

#[test]
fn recovers_when_github_fails() {
    let setup = start(&[]);
    let body = json!({
        "title": "Bar",
        "body": "The bar hides itself when I do not want it to.",
        "screenshot": STANDARD.encode(picture(8, 8)),
    });
    setup.github.broken.store(true, Ordering::SeqCst);
    let (status, answer) = post(&setup, &body);
    assert_eq!((status, answer["error"].as_str().unwrap()), (502, "github"), "{answer}");
    assert!(!answer["message"].as_str().unwrap().contains("Server Error"), "GitHub's words stay in the log");
    // No picture is kept for an issue that was not filed, and the same
    // text can be sent again.
    assert_eq!(std::fs::read_dir(setup.data.join("screenshots")).unwrap().count(), 0);
    setup.github.broken.store(false, Ordering::SeqCst);
    assert_eq!(post(&setup, &body).0, 201);
    assert_eq!(std::fs::read_dir(setup.data.join("screenshots")).unwrap().count(), 1);

    // An installation token GitHub no longer takes is replaced.
    setup.github.expire_token.store(true, Ordering::SeqCst);
    assert_eq!(post(&setup, &feedback("Launcher", "Search could match the middle of names.")).0, 201);
    assert_eq!(setup.github.token_exchanges.load(Ordering::SeqCst), 2);
    assert_eq!(filed(&setup).len(), 2);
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
