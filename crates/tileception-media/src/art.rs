//! Cover art that players serve over http(s), fetched in the background with
//! curl into a small cache, so the compositor needs no HTTP stack of its own.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;

/// Files kept in the cache; older ones go first.
const KEEP: usize = 64;
/// URLs remembered as asked for, before those the worker is done with are
/// forgotten.
const ASKED: usize = 256;
const MAX_BYTES: &str = "8000000";
const MAX_SECONDS: &str = "8";

/// The URLs asked for already, fetched or not, so none is queued twice.
/// Failures are not retried until `ASKED` others made room for them.
#[derive(Clone, Default)]
struct Asked(Arc<Mutex<HashMap<String, Progress>>>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Progress {
    /// Queued or being fetched.
    Waiting,
    Done,
}

impl Asked {
    /// Remembers `url` and queues it with `queue`, unless it was asked for
    /// already. `queue` says whether the worker will get to it.
    fn ask(&self, url: &str, queue: impl FnOnce() -> bool) {
        // Held while queueing, so the worker cannot be done with it first.
        let mut asked = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if asked.contains_key(url) {
            return;
        }
        if asked.len() >= ASKED {
            asked.retain(|_, progress| *progress == Progress::Waiting);
        }
        let progress = if queue() { Progress::Waiting } else { Progress::Done };
        asked.insert(url.to_string(), progress);
    }

    /// The worker is done with `url`, fetched or not.
    fn done(&self, url: &str) {
        if let Some(progress) = self.0.lock().unwrap_or_else(PoisonError::into_inner).get_mut(url) {
            *progress = Progress::Done;
        }
    }
}

pub struct Fetcher {
    requests: Option<mpsc::Sender<String>>,
    asked: Asked,
    dir: PathBuf,
}

impl Fetcher {
    /// `done` is called with each URL once its file is in place.
    pub fn start(dir: PathBuf, done: impl Fn(String) + Send + 'static) -> Self {
        let (requests, incoming) = mpsc::channel::<String>();
        let worker_dir = dir.clone();
        let asked = Asked::default();
        let worker_asked = asked.clone();
        let started = thread::Builder::new().name("tileception-art".into()).spawn(move || {
            for url in incoming {
                let fetched = fetch(&worker_dir, &url);
                worker_asked.done(&url);
                match fetched {
                    Ok(()) => done(url),
                    Err(error) => tracing::debug!("no cover art from {url}: {error}"),
                }
            }
        });
        let requests = match started {
            Ok(_) => Some(requests),
            Err(error) => {
                tracing::warn!("cover art downloads unavailable: {error}");
                None
            }
        };
        Self { requests, asked, dir }
    }

    /// The local file for a cover art URL: `file://` as it is, http(s) from
    /// the cache, starting a download when it is not there yet.
    pub fn get(&mut self, url: &str) -> Option<PathBuf> {
        if let Some(path) = crate::mpris::local_path(url) {
            return Some(path);
        }
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return None;
        }
        let path = file_for(&self.dir, url);
        if path.exists() {
            return Some(path);
        }
        self.asked.ask(url, || self.requests.as_ref().is_some_and(|requests| requests.send(url.to_string()).is_ok()));
        None
    }
}

/// Where a URL's image is cached.
pub fn file_for(dir: &Path, url: &str) -> PathBuf {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    dir.join(format!("{:016x}", hasher.finish()))
}

pub fn cache_dir() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    base.join("tileception/art")
}

fn fetch(dir: &Path, url: &str) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let path = file_for(dir, url);
    let partial = path.with_extension("part");
    // Only http(s), also after redirects; bounded in size and time.
    let status = Command::new("curl")
        .args(["--fail", "--silent", "--location", "--max-redirs", "3"])
        .args([
            "--user-agent",
            concat!("Tileception/", env!("CARGO_PKG_VERSION"), " (cover art; +https://tileception.space)"),
        ])
        .args(["--proto", "=https,http", "--proto-redir", "=https,http"])
        .args(["--max-filesize", MAX_BYTES, "--max-time", MAX_SECONDS, "--output"])
        .arg(&partial)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("curl: {error}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(&partial);
        return Err(format!("curl exited with {status}"));
    }
    std::fs::rename(&partial, &path).map_err(|error| error.to_string())?;
    prune(dir);
    Ok(())
}

/// Keeps the newest few files.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    if files.len() <= KEEP {
        return;
    }
    files.sort();
    for (_, path) in &files[..files.len() - KEEP] {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_by_url_and_keeps_local_files() {
        let dir = Path::new("/cache");
        assert_eq!(file_for(dir, "https://a/1.jpg"), file_for(dir, "https://a/1.jpg"));
        assert_ne!(file_for(dir, "https://a/1.jpg"), file_for(dir, "https://a/2.jpg"));
        let mut fetcher = Fetcher { requests: None, asked: Asked::default(), dir: dir.into() };
        assert_eq!(fetcher.get("file:///tmp/a.png"), Some(PathBuf::from("/tmp/a.png")));
        assert_eq!(fetcher.get("ftp://host/a.png"), None);
        assert_eq!(fetcher.get("https://example.invalid/a.png"), None);
        assert!(fetcher.asked.0.lock().expect("lock").contains_key("https://example.invalid/a.png"));
    }

    #[test]
    fn remembers_a_bounded_number_of_urls() {
        let (requests, incoming) = mpsc::channel();
        let mut fetcher = Fetcher { requests: Some(requests), asked: Asked::default(), dir: "/nonexistent".into() };
        let url = |index: usize| format!("https://example.invalid/{index}.png");
        for index in 0..ASKED {
            fetcher.get(&url(index));
        }
        // Full, but one asked for already is not asked for again.
        fetcher.get(&url(0));
        // The worker gets to all but the first two.
        let queued: Vec<_> = incoming.try_iter().collect();
        assert_eq!(queued.len(), ASKED);
        for url in &queued[2..] {
            fetcher.asked.done(url);
        }
        fetcher.get(&url(ASKED));
        assert_eq!(fetcher.asked.0.lock().expect("lock").len(), 3);
        // Those still waiting are not queued again. One it was done with is
        // forgotten, so tried once more.
        for index in [0, 1, 2, 2] {
            fetcher.get(&url(index));
        }
        assert_eq!(incoming.try_iter().collect::<Vec<_>>(), [url(ASKED), url(2)]);
    }

    #[test]
    fn stays_bounded_without_a_worker() {
        let mut fetcher = Fetcher { requests: None, asked: Asked::default(), dir: "/nonexistent".into() };
        for index in 0..ASKED * 3 {
            fetcher.get(&format!("https://example.invalid/{index}.png"));
            assert!(fetcher.asked.0.lock().expect("lock").len() <= ASKED);
        }
    }

    #[test]
    fn prunes_the_oldest_files() {
        let dir = std::env::temp_dir().join(format!("tileception-art-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create cache");
        for index in 0..KEEP + 3 {
            std::fs::write(dir.join(format!("{index:03}")), b"x").expect("write file");
            let when = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000 + index as u64);
            std::fs::File::options()
                .write(true)
                .open(dir.join(format!("{index:03}")))
                .and_then(|file| file.set_modified(when))
                .expect("set time");
        }
        prune(&dir);
        let left = std::fs::read_dir(&dir).expect("read cache").count();
        assert_eq!(left, KEEP);
        assert!(!dir.join("000").exists() && dir.join(format!("{:03}", KEEP + 2)).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
