//! GitHub as an App: a signed JWT is exchanged for an installation token,
//! which files the issue as the App's bot.

use std::{
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine as _,
};
use ring::{
    rand::SystemRandom,
    signature::{RsaKeyPair, RSA_PKCS1_SHA256},
};
use serde_json::{json, Value};

/// GitHub's tokens last an hour; a new one is asked for well before.
const TOKEN_LIFE: Duration = Duration::from_secs(50 * 60);

/// The App's private key.
pub struct Key(RsaKeyPair);

impl Key {
    /// Reads the key GitHub lets you download (`RSA PRIVATE KEY`, PKCS#1)
    /// or the same key converted to PKCS#8 (`PRIVATE KEY`).
    pub fn from_pem(pem: &str) -> Result<Self, String> {
        let mut label = None;
        let mut data = String::new();
        for line in pem.lines().map(str::trim) {
            if let Some(rest) = line.strip_prefix("-----BEGIN ") {
                label = Some(rest.trim_end_matches('-').to_string());
                data.clear();
            } else if line.starts_with("-----END ") {
                break;
            } else if label.is_some() {
                data.push_str(line);
            }
        }
        let label = label.ok_or("the private key is not a PEM file")?;
        let der = STANDARD.decode(data).map_err(|error| format!("the private key is not valid base64: {error}"))?;
        let pair = match label.as_str() {
            "RSA PRIVATE KEY" => RsaKeyPair::from_der(&der),
            "PRIVATE KEY" => RsaKeyPair::from_pkcs8(&der),
            other => return Err(format!("the private key is a {other}, not an RSA private key")),
        };
        pair.map(Self).map_err(|error| format!("the private key was rejected: {error}"))
    }

    /// The public half, as the DER `RSAPublicKey` that verifies a JWT.
    pub fn public_der(&self) -> Vec<u8> {
        self.0.public().as_ref().to_vec()
    }

    /// An RS256 JWT for the App, as GitHub asks: issued a minute ago to
    /// allow for clock drift, and valid for less than ten minutes.
    pub fn jwt(&self, app_id: &str, now: u64) -> Result<String, String> {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = json!({ "iat": now.saturating_sub(60), "exp": now + 9 * 60, "iss": app_id });
        let signed = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
        let mut signature = vec![0; self.0.public().modulus_len()];
        self.0
            .sign(&RSA_PKCS1_SHA256, &SystemRandom::new(), signed.as_bytes(), &mut signature)
            .map_err(|_| "could not sign the GitHub App token".to_string())?;
        Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}

/// A filed issue.
#[derive(Debug, PartialEq)]
pub struct Issue {
    pub url: String,
    pub number: u64,
}

pub struct Client {
    agent: ureq::Agent,
    api: String,
    app_id: String,
    key: Key,
    repository: String,
    installation: Mutex<Option<u64>>,
    token: Mutex<Option<(String, Instant)>>,
}

impl Client {
    pub fn new(api: &str, app_id: &str, key: Key, repository: &str, installation: Option<u64>) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            api: api.trim_end_matches('/').to_string(),
            app_id: app_id.to_string(),
            key,
            repository: repository.to_string(),
            installation: Mutex::new(installation),
            token: Mutex::new(None),
        }
    }

    fn call(&self, post: Option<&Value>, path: &str, authorization: &str) -> Result<Value, String> {
        let url = format!("{}{path}", self.api);
        let headers = [
            ("Authorization", authorization),
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
            ("User-Agent", "tileception-feedback-relay"),
        ];
        let sent = match post {
            Some(body) => {
                let mut request = self.agent.post(&url);
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                request.send_json(body)
            }
            None => {
                let mut request = self.agent.get(&url);
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                request.call()
            }
        };
        let mut response = sent.map_err(|error| format!("GitHub could not be reached: {error}"))?;
        let status = response.status().as_u16();
        let value: Value = response.body_mut().read_json().unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(value);
        }
        let message = value.get("message").and_then(Value::as_str).unwrap_or("no message");
        Err(format!("GitHub answered {status} to {path}: {message}"))
    }

    fn now() -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
    }

    /// The installation's token, from the last exchange while it is fresh.
    fn token(&self) -> Result<String, String> {
        let mut token = self.token.lock().map_err(|_| "token lock poisoned")?;
        if let Some((token, since)) = token.as_ref() {
            if since.elapsed() < TOKEN_LIFE {
                return Ok(token.clone());
            }
        }
        let bearer = format!("Bearer {}", self.key.jwt(&self.app_id, Self::now())?);
        let mut installation = self.installation.lock().map_err(|_| "installation lock poisoned")?;
        let id = match *installation {
            Some(id) => id,
            None => {
                let found = self.call(None, &format!("/repos/{}/installation", self.repository), &bearer)?;
                let id = found.get("id").and_then(Value::as_u64).ok_or("GitHub named no installation")?;
                *installation = Some(id);
                id
            }
        };
        let granted = self.call(Some(&json!({})), &format!("/app/installations/{id}/access_tokens"), &bearer)?;
        let fresh = granted.get("token").and_then(Value::as_str).ok_or("GitHub gave no installation token")?;
        *token = Some((fresh.to_string(), Instant::now()));
        Ok(fresh.to_string())
    }

    /// Files the issue. A token GitHub no longer accepts is replaced once.
    pub fn create_issue(&self, title: &str, body: &str, labels: &[String]) -> Result<Issue, String> {
        let issue = json!({ "title": title, "body": body, "labels": labels });
        let path = format!("/repos/{}/issues", self.repository);
        let mut filed = self.call(Some(&issue), &path, &format!("Bearer {}", self.token()?));
        if matches!(&filed, Err(error) if error.contains("answered 401")) {
            if let Ok(mut token) = self.token.lock() {
                *token = None;
            }
            filed = self.call(Some(&issue), &path, &format!("Bearer {}", self.token()?));
        }
        let filed = filed?;
        Ok(Issue {
            url: filed.get("html_url").and_then(Value::as_str).ok_or("GitHub gave no issue address")?.to_string(),
            number: filed.get("number").and_then(Value::as_u64).unwrap_or(0),
        })
    }
}
