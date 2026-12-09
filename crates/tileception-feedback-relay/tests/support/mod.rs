//! A stand-in for GitHub's API: installations, tokens and issues, as far
//! as the relay uses them. Nothing here talks to the real GitHub.
#![allow(clippy::unwrap_used, reason = "a test server fails loudly")]
#![allow(dead_code, reason = "the tests and the example each use a part")]

use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use ring::signature::{UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};
use serde_json::{json, Value};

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
    public_key: Option<Vec<u8>>,
}

impl FakeGitHub {
    pub fn start(listen: &str, repository: &str, public_key: Option<Vec<u8>>) -> Arc<Self> {
        let server = tiny_http::Server::http(listen).unwrap();
        let fake = Arc::new(Self {
            url: format!("http://{}", server.server_addr().to_ip().unwrap()),
            repository: repository.to_string(),
            issues: Mutex::default(),
            jwts: Mutex::default(),
            token_exchanges: AtomicUsize::new(0),
            broken: AtomicBool::new(false),
            expire_token: AtomicBool::new(false),
            public_key,
        });
        let handler = fake.clone();
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                let _ = request.as_reader().read_to_string(&mut body);
                let authorization = request
                    .headers()
                    .iter()
                    .find(|header| header.field.equiv("Authorization"))
                    .map(|header| header.value.as_str().to_string())
                    .unwrap_or_default();
                let (status, answer) = handler.answer(request.method().as_str(), request.url(), &authorization, &body);
                let _ = request.respond(
                    tiny_http::Response::from_string(answer.to_string())
                        .with_status_code(status)
                        .with_header(tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap()),
                );
            }
        });
        fake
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

    fn answer(&self, method: &str, path: &str, authorization: &str, body: &str) -> (u16, Value) {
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
        (404, json!({ "message": "Not Found" }))
    }
}
