//! Settings, read from the environment. Secrets come from files or
//! variables given at run time, never from the image.

use std::{path::PathBuf, time::Duration};

/// Everything the relay can be told. [`Config::from_env`] documents the
/// variable behind each field.
#[derive(Clone, Debug)]
pub struct Config {
    pub listen: String,
    /// Where the relay is reached from outside, without a trailing slash.
    pub public_url: String,
    pub data_dir: PathBuf,
    pub github_api: String,
    pub app_id: String,
    /// Looked up from the repository when not given.
    pub installation_id: Option<u64>,
    /// `owner/name`.
    pub repository: String,
    pub private_key: String,
    pub labels: Vec<String>,
    /// The header a trusted reverse proxy puts the client's address in.
    /// None: the address of the connection counts.
    pub proxy_header: Option<String>,
    pub per_client_per_hour: usize,
    pub global_per_hour: usize,
    pub max_title_chars: usize,
    pub max_body_chars: usize,
    pub max_details_chars: usize,
    pub max_screenshot_bytes: usize,
    pub max_screenshot_pixels: u64,
    pub max_storage_bytes: u64,
    pub min_chars: usize,
    pub max_links: usize,
    /// Lower-case words and phrases that mark a submission as spam.
    pub blocklist: Vec<String>,
    /// How long a client may take to send the request line and headers.
    pub head_timeout: Duration,
    /// How long a client may take to send the whole body, however slowly
    /// it sends: the deadline does not move when bytes arrive.
    pub upload_timeout: Duration,
}

impl Config {
    /// Reads the settings through `get`, which is `std::env::var` outside
    /// tests.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |name: &str| get(name).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
        let required = |name: &str| get(name).ok_or_else(|| format!("{name} is not set"));
        let number = |name: &str, default: u64| match get(name) {
            Some(value) => value.parse::<u64>().map_err(|_| format!("{name} must be a whole number, not {value:?}")),
            None => Ok(default),
        };
        let private_key = match (get("GITHUB_APP_PRIVATE_KEY_FILE"), get("GITHUB_APP_PRIVATE_KEY")) {
            (Some(path), _) => {
                warn_if_shared(&path);
                std::fs::read_to_string(&path).map_err(|error| format!("{path}: {error}"))?
            }
            // A variable cannot always hold line breaks.
            (None, Some(key)) => key.replace("\\n", "\n"),
            (None, None) => return Err("GITHUB_APP_PRIVATE_KEY_FILE is not set".into()),
        };
        let repository = required("GITHUB_REPOSITORY")?;
        if !valid_repository(&repository) {
            return Err(format!("GITHUB_REPOSITORY must be owner/name, not {repository:?}"));
        }
        let public_url = required("RELAY_PUBLIC_URL")?.trim_end_matches('/').to_string();
        if !public_url.starts_with("https://") && !public_url.starts_with("http://") {
            return Err("RELAY_PUBLIC_URL must start with https:// or http://".into());
        }
        let blocklist = match get("RELAY_BLOCKLIST_FILE") {
            Some(path) => parse_blocklist(&std::fs::read_to_string(&path).map_err(|error| format!("{path}: {error}"))?),
            None => Vec::new(),
        };
        let labels = get("RELAY_LABELS").unwrap_or_else(|| "feedback,via-relay".into());
        Ok(Self {
            listen: get("RELAY_LISTEN").unwrap_or_else(|| "0.0.0.0:8080".into()),
            public_url,
            data_dir: get("RELAY_DATA_DIR").unwrap_or_else(|| "/data".into()).into(),
            github_api: get("GITHUB_API_URL")
                .unwrap_or_else(|| "https://api.github.com".into())
                .trim_end_matches('/')
                .to_string(),
            app_id: required("GITHUB_APP_ID")?,
            installation_id: match get("GITHUB_INSTALLATION_ID") {
                Some(id) => {
                    Some(id.parse().map_err(|_| format!("GITHUB_INSTALLATION_ID must be a number, not {id:?}"))?)
                }
                None => None,
            },
            repository,
            private_key,
            labels: labels.split(',').map(str::trim).filter(|label| !label.is_empty()).map(str::to_string).collect(),
            proxy_header: get("RELAY_TRUSTED_PROXY_HEADER"),
            per_client_per_hour: number("RELAY_RATE_PER_CLIENT_HOUR", 5)? as usize,
            global_per_hour: number("RELAY_RATE_GLOBAL_HOUR", 60)? as usize,
            max_title_chars: number("RELAY_MAX_TITLE_CHARS", 200)? as usize,
            max_body_chars: number("RELAY_MAX_BODY_CHARS", 16_000)? as usize,
            max_details_chars: number("RELAY_MAX_DETAILS_CHARS", 4_000)? as usize,
            max_screenshot_bytes: number("RELAY_MAX_SCREENSHOT_BYTES", 8 * 1024 * 1024)? as usize,
            max_screenshot_pixels: number("RELAY_MAX_SCREENSHOT_PIXELS", 36_000_000)?,
            max_storage_bytes: number("RELAY_MAX_STORAGE_BYTES", 2 * 1024 * 1024 * 1024)?,
            min_chars: number("RELAY_MIN_CHARS", 10)? as usize,
            max_links: number("RELAY_MAX_LINKS", 3)? as usize,
            blocklist,
            head_timeout: Duration::from_secs(number("RELAY_HEAD_TIMEOUT_SECS", 10)?.max(1)),
            upload_timeout: Duration::from_secs(number("RELAY_UPLOAD_TIMEOUT_SECS", 60)?.max(1)),
        })
    }

    /// The most a request may hold: the screenshot in base64, the text and
    /// room for the JSON around them.
    pub fn max_request_bytes(&self) -> usize {
        self.max_screenshot_bytes.div_ceil(3) * 4
            + 6 * (self.max_title_chars + self.max_body_chars + self.max_details_chars)
            + 4096
    }
}

/// Says so in the log when other users of the machine can read the key.
fn warn_if_shared(path: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Ok(metadata) = std::fs::metadata(path) {
        if metadata.permissions().mode() & 0o077 != 0 {
            eprintln!(
                "warning: {path} can be read by other users; the GitHub App's key should be readable by the relay's \
                 user only (mode 0600)"
            );
        }
    }
}

fn valid_repository(repository: &str) -> bool {
    let part = |part: &str| {
        !part.is_empty() && part.chars().all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character))
    };
    matches!(repository.split_once('/'), Some((owner, name)) if part(owner) && part(name))
}

/// One word or phrase per line; `#` starts a comment.
pub fn parse_blocklist(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.trim().to_lowercase())
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "tests fail on unexpected values")]
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> =
            pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect();
        move |name| pairs.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
    }

    const BASE: &[(&str, &str)] = &[
        ("GITHUB_APP_PRIVATE_KEY", "line one\\nline two"),
        ("GITHUB_REPOSITORY", "someone/project"),
        ("GITHUB_APP_ID", "42"),
        ("RELAY_PUBLIC_URL", "https://feedback.example.org/"),
    ];

    #[test]
    fn defaults_are_conservative() {
        let config = Config::from_env(env(BASE)).unwrap();
        assert_eq!(config.public_url, "https://feedback.example.org");
        assert_eq!(config.github_api, "https://api.github.com");
        assert_eq!(config.labels, ["feedback", "via-relay"]);
        assert_eq!(config.proxy_header, None);
        assert_eq!(config.installation_id, None);
        assert_eq!(config.private_key, "line one\nline two");
        assert_eq!((config.per_client_per_hour, config.global_per_hour), (5, 60));
        assert!(config.max_request_bytes() > config.max_screenshot_bytes);
    }

    #[test]
    fn says_what_is_missing_or_wrong() {
        assert_eq!(Config::from_env(env(&[])).unwrap_err(), "GITHUB_APP_PRIVATE_KEY_FILE is not set");
        let mut pairs = BASE.to_vec();
        pairs[1] = ("GITHUB_REPOSITORY", "no-slash");
        assert!(Config::from_env(env(&pairs)).unwrap_err().contains("owner/name"));
        let mut pairs = BASE.to_vec();
        pairs.push(("RELAY_RATE_GLOBAL_HOUR", "many"));
        assert!(Config::from_env(env(&pairs)).unwrap_err().contains("RELAY_RATE_GLOBAL_HOUR"));
        let mut pairs = BASE.to_vec();
        pairs[3] = ("RELAY_PUBLIC_URL", "feedback.example.org");
        assert!(Config::from_env(env(&pairs)).unwrap_err().contains("RELAY_PUBLIC_URL"));
    }

    #[test]
    fn reads_the_blocklist() {
        assert_eq!(parse_blocklist("# comment\n\n Casino \nbuy followers\n"), ["casino", "buy followers"]);
    }
}
