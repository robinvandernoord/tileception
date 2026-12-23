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
/// Maximum number of tracked URLs before evicting completed requests.
const ASKED: usize = 256;
/// Maximum pending downloads. Keep this well below `ASKED` so completed
/// requests are available for eviction.
const QUEUED: usize = 16;
const MAX_BYTES: &str = "8000000";
const MAX_SECONDS: &str = "8";

/// Tracks URLs already requested, including pending and failed downloads.
/// Retry failures after `ASKED` other requests make room for them.
#[derive(Clone, Default)]
struct Asked(Arc<Mutex<HashMap<String, Progress>>>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Progress {
    /// Queued or being fetched.
    Waiting,
    Done,
}

impl Asked {
    /// Queues `url` on `requests` if it is new. When the queue is full, leave
    /// the URL untracked so a later request can retry it.
    fn ask(&self, url: &str, requests: Option<&mpsc::SyncSender<String>>) {
        // Hold the lock until the request is queued so the worker cannot finish first.
        let mut asked = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if asked.contains_key(url) {
            return;
        }
        let progress = match requests.map(|requests| requests.try_send(url.to_string())) {
            Some(Ok(())) => Progress::Waiting,
            Some(Err(mpsc::TrySendError::Full(_))) => return,
            // The request was not queued.
            Some(Err(mpsc::TrySendError::Disconnected(_))) | None => Progress::Done,
        };
        if asked.len() >= ASKED {
            asked.retain(|_, progress| *progress == Progress::Waiting);
        }
        asked.insert(url.to_string(), progress);
    }

    /// Marks the download for `url` complete, whether it succeeded or failed.
    fn done(&self, url: &str) {
        if let Some(progress) = self.0.lock().unwrap_or_else(PoisonError::into_inner).get_mut(url) {
            *progress = Progress::Done;
        }
    }
}

pub struct Fetcher {
    requests: Option<mpsc::SyncSender<String>>,
    asked: Asked,
    dir: PathBuf,
}

impl Fetcher {
    /// Starts the download worker. It calls `done` after every download,
    /// including failures. A later `get` can queue a skipped URL once there
    /// is room.
    pub fn start(dir: PathBuf, done: impl Fn() + Send + 'static) -> Self {
        let (requests, incoming) = mpsc::sync_channel::<String>(QUEUED);
        let worker_dir = dir.clone();
        let asked = Asked::default();
        let worker_asked = asked.clone();
        let started = thread::Builder::new().name("tileception-art".into()).spawn(move || {
            for url in incoming {
                let fetched = fetch(&worker_dir, &url);
                worker_asked.done(&url);
                if let Err(error) = fetched {
                    tracing::debug!("could not download cover art from {url}: {error}");
                }
                done();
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
    /// the cache, starting a download if the file is absent. If the queue is
    /// full, retry after the next `done`.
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
        self.asked.ask(url, self.requests.as_ref());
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

    fn url(index: usize) -> String {
        format!("https://example.invalid/{index}.png")
    }

    #[test]
    fn remembers_a_bounded_number_of_urls() {
        let (requests, incoming) = mpsc::sync_channel(QUEUED);
        let mut fetcher = Fetcher { requests: Some(requests), asked: Asked::default(), dir: "/nonexistent".into() };
        // Complete every request except the first two.
        for index in 0..ASKED {
            fetcher.get(&url(index));
            assert_eq!(incoming.try_recv(), Ok(url(index)));
            if index >= 2 {
                fetcher.asked.done(&url(index));
            }
        }
        // When the queue is full, skip duplicate requests.
        fetcher.get(&url(0));
        assert_eq!(fetcher.asked.0.lock().expect("lock").len(), ASKED);
        fetcher.get(&url(ASKED));
        assert_eq!(fetcher.asked.0.lock().expect("lock").len(), 3);
        // Keep pending URLs in the queue. An evicted completed request can be
        // queued again.
        for index in [0, 1, 2, 2] {
            fetcher.get(&url(index));
        }
        assert_eq!(incoming.try_iter().collect::<Vec<_>>(), [url(ASKED), url(2)]);
    }

    #[test]
    fn skips_urls_while_too_many_wait() {
        let (requests, incoming) = mpsc::sync_channel(QUEUED);
        let mut fetcher = Fetcher { requests: Some(requests), asked: Asked::default(), dir: "/nonexistent".into() };
        // The worker takes none of these.
        for index in 0..ASKED * 3 {
            fetcher.get(&url(index));
        }
        assert_eq!(fetcher.asked.0.lock().expect("lock").len(), QUEUED);
        // Once the worker takes a request, a skipped URL can be queued.
        assert_eq!(incoming.try_recv(), Ok(url(0)));
        fetcher.get(&url(ASKED));
        let queued: Vec<_> = incoming.try_iter().collect();
        assert_eq!(queued.len(), QUEUED);
        assert_eq!(queued.last(), Some(&url(ASKED)));
    }

    #[test]
    fn tells_when_a_download_failed() {
        let dir = std::env::temp_dir().join(format!("tileception-art-failed-{}", std::process::id()));
        let (sender, done) = mpsc::channel();
        let mut fetcher = Fetcher::start(dir.clone(), move || {
            let _ = sender.send(());
        });
        // Nothing listens on port 1.
        fetcher.get("http://127.0.0.1:1/a.png");
        assert_eq!(done.recv_timeout(std::time::Duration::from_secs(20)), Ok(()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stays_bounded_without_a_worker() {
        let mut fetcher = Fetcher { requests: None, asked: Asked::default(), dir: "/nonexistent".into() };
        for index in 0..ASKED * 3 {
            fetcher.get(&url(index));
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
