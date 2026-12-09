//! A stand-in for GitHub's API: installations, tokens and issues, as far
//! as the relay uses them. Nothing here talks to the real GitHub.
#![allow(clippy::unwrap_used, reason = "a test server fails loudly")]
#![allow(dead_code, reason = "the tests and the example each use a part")]

use std::{
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::signature::{UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};
use serde_json::{json, Value};
use tileception_feedback_relay::http;

pub const INSTALLATION: u64 = 7;
pub const TOKEN: &str = "ghs_stand_in_token";

/// A JWT's header and claims, after checking its three parts and, with the
/// public key (DER `RSAPublicKey`), its RS256 signature.
pub fn read_jwt(jwt: &str, public_key: Option<&[u8]>) -> Result<(Value, Value), String> {
    let parts: Vec<&str> = jwt.split('.').collect();
    let [header, claims, signature] = parts[..] else { return Err("a JWT has three parts".into()) };
    let decode = |part: &str| URL_SAFE_NO_PAD.decode(part).map_err(|error| format!("not base64url: {error}"));
    let json =
        |part: &str| serde_json::from_slice::<Value>(&decode(part)?).map_err(|error| format!("not JSON: {error}"));
    let (header_json, claims_json) = (json(header)?, json(claims)?);
    if header_json["alg"] != "RS256" {
        return Err("the algorithm must be RS256".into());
    }
    let signature = decode(signature)?;
    if let Some(key) = public_key {
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key)
            .verify(format!("{header}.{claims}").as_bytes(), &signature)
            .map_err(|_| "the signature does not match".to_string())?;
    }
    let (Some(iat), Some(exp)) = (claims_json["iat"].as_u64(), claims_json["exp"].as_u64()) else {
        return Err("iat and exp must be numbers".into());
    };
    if exp <= iat || exp - iat > 600 {
        return Err("the token must last ten minutes at most".into());
    }
    if !claims_json["iss"].is_string() {
        return Err("iss must name the App".into());
    }
    Ok((header_json, claims_json))
}

pub struct FakeGitHub {
    pub url: String,
    pub repository: String,
    /// The issues filed, as the relay sent them.
    pub issues: Mutex<Vec<Value>>,
    /// The claims of every App token shown.
    pub jwts: Mutex<Vec<Value>>,
    pub token_exchanges: AtomicUsize,
    /// Answer every new issue with an error.
    pub broken: AtomicBool,
    /// Refuse the installation token once, as if it had expired.
    pub expire_token: AtomicBool,
    /// Answer every new issue with 403, as for a refused request.
    pub refuse: AtomicBool,
    /// Create the next issues, then hang up without answering.
    pub drop_after_create: AtomicBool,
    /// Hang up on issues without creating them.
    pub drop_before_create: AtomicBool,
    /// Milliseconds to wait before creating an issue.
    pub delay: AtomicU64,
    public_key: Option<Vec<u8>>,
}

impl FakeGitHub {
    pub fn start(listen: &str, repository: &str, public_key: Option<Vec<u8>>) -> Arc<Self> {
        let listener = TcpListener::bind(listen).unwrap();
        let fake = Arc::new(Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            repository: repository.to_string(),
            issues: Mutex::default(),
            jwts: Mutex::default(),
            token_exchanges: AtomicUsize::new(0),
            broken: AtomicBool::new(false),
            expire_token: AtomicBool::new(false),
            refuse: AtomicBool::new(false),
            drop_after_create: AtomicBool::new(false),
            drop_before_create: AtomicBool::new(false),
            delay: AtomicU64::new(0),
            public_key,
        });
        let handler = fake.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let handler = handler.clone();
                std::thread::spawn(move || handler.connection(stream));
            }
        });
        fake
    }

    fn connection(&self, mut stream: TcpStream) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let Ok((head, rest)) = http::read_head(&mut stream, deadline) else { return };
        let body = if head.method == "POST" {
            let Ok(body) = http::read_body(&mut stream, &head, rest, 1 << 20, deadline) else { return };
            String::from_utf8_lossy(&body).into_owned()
        } else {
            String::new()
        };
        let authorization = head.header("Authorization").unwrap_or_default();
        // No answer: the connection is closed, as if it had been lost.
        let Some((status, answer)) = self.answer(&head.method, &head.path, authorization, &body) else { return };
        let headers = [("Content-Type", "application/json".to_string())];
        let _ = http::respond(&mut stream, status, &headers, answer.to_string().as_bytes(), true, deadline);
    }

    fn as_app(&self, authorization: &str) -> Result<(), (u16, Value)> {
        let jwt = authorization.strip_prefix("Bearer ").unwrap_or_default();
        match read_jwt(jwt, self.public_key.as_deref()) {
            Ok((_, claims)) => {
                self.jwts.lock().unwrap().push(claims);
                Ok(())
            }
            Err(error) => Err((401, json!({ "message": format!("A JSON web token could not be decoded: {error}") }))),
        }
    }

    fn answer(&self, method: &str, path: &str, authorization: &str, body: &str) -> Option<(u16, Value)> {
        let issues = format!("/repos/{}/issues", self.repository);
        if method == "POST"
            && path == issues
            && authorization == format!("Bearer {TOKEN}")
            && !self.broken.load(Ordering::SeqCst)
            && !self.refuse.load(Ordering::SeqCst)
        {
            if self.drop_before_create.load(Ordering::SeqCst) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(self.delay.load(Ordering::SeqCst)));
            let created = self.answer_inner(method, path, authorization, body);
            return if self.drop_after_create.load(Ordering::SeqCst) { None } else { Some(created) };
        }
        Some(self.answer_inner(method, path, authorization, body))
    }

    fn answer_inner(&self, method: &str, path: &str, authorization: &str, body: &str) -> (u16, Value) {
        let repository = &self.repository;
        if method == "GET" && path == format!("/repos/{repository}/installation") {
            return match self.as_app(authorization) {
                Ok(()) => (200, json!({ "id": INSTALLATION })),
                Err(refused) => refused,
            };
        }
        if method == "POST" && path == format!("/app/installations/{INSTALLATION}/access_tokens") {
            return match self.as_app(authorization) {
                Ok(()) => {
                    self.token_exchanges.fetch_add(1, Ordering::SeqCst);
                    (201, json!({ "token": TOKEN, "permissions": { "issues": "write" } }))
                }
                Err(refused) => refused,
            };
        }
        if method == "POST" && path == format!("/repos/{repository}/issues") {
            if authorization != format!("Bearer {TOKEN}") || self.expire_token.swap(false, Ordering::SeqCst) {
                return (401, json!({ "message": "Bad credentials" }));
            }
            if self.refuse.load(Ordering::SeqCst) {
                return (403, json!({ "message": "Resource not accessible by integration" }));
            }
            if self.broken.load(Ordering::SeqCst) {
                return (500, json!({ "message": "Server Error" }));
            }
            let Ok(issue) = serde_json::from_str::<Value>(body) else {
                return (400, json!({ "message": "Problems parsing JSON" }));
            };
            if !issue["title"].is_string() {
                return (422, json!({ "message": "Validation Failed" }));
            }
            let mut issues = self.issues.lock().unwrap();
            issues.push(issue);
            let number = issues.len();
            return (
                201,
                json!({ "number": number, "html_url": format!("https://github.test/{repository}/issues/{number}") }),
            );
        }
        if method == "GET" && path == format!("/repos/{repository}/issues") {
            if authorization != format!("Bearer {TOKEN}") {
                return (401, json!({ "message": "Bad credentials" }));
            }
            // Newest first, as GitHub lists them.
            let listed: Vec<Value> = self
                .issues
                .lock()
                .unwrap()
                .iter()
                .enumerate()
                .rev()
                .map(|(index, issue)| {
                    let number = index + 1;
                    let mut issue = issue.clone();
                    issue["number"] = json!(number);
                    issue["html_url"] = json!(format!("https://github.test/{repository}/issues/{number}"));
                    issue
                })
                .collect();
            return (200, json!(listed));
        }
        (404, json!({ "message": "Not Found" }))
    }
}
