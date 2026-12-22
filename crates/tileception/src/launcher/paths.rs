//! Path completion in the launcher. Folders are read on threads of their own,
//! so a slow or hung mount never holds up input or drawing. Only the listing
//! of the folder being typed in is kept, and typing a name filters it at once.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use smithay::reexports::calloop::{
    channel::{self, Sender},
    timer::{TimeoutAction, Timer},
};

use super::Entry;
use crate::{
    Tileception,
    answers::{self, DirQuery, Listing, PathQuery},
};

/// How long a folder may take before a row says it is being read.
const READING_AFTER: Duration = Duration::from_millis(250);

/// What a thread read: the generation it was asked for in, the folder, and
/// its listing unless it could not be read.
type Reply = (u64, PathBuf, Option<Listing>);

/// The folder being typed in and the folders being read.
#[derive(Default)]
pub(super) struct Paths {
    sender: Option<Sender<Reply>>,
    /// Counts changes of `folder`, so late replies and timers are recognised.
    generation: u64,
    folder: Option<Folder>,
    /// Folders with a thread still reading them, one each.
    reading: HashSet<PathBuf>,
}

struct Folder {
    dir: PathBuf,
    since: Instant,
    state: State,
}

enum State {
    Reading,
    Read(Listing),
    /// Missing, not a folder, or not ours to read.
    Unreadable,
}

impl Paths {
    /// Makes `dir` the folder to list, dropping the listing of another one.
    /// Returns whether the folder changed.
    fn select(&mut self, dir: Option<PathBuf>) -> bool {
        if self.folder.as_ref().map(|folder| &folder.dir) == dir.as_ref() {
            return false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.folder = dir.map(|dir| Folder { dir, since: Instant::now(), state: State::Reading });
        true
    }

    /// Forgets the listing, so the next search reads the folder afresh.
    pub(super) fn clear(&mut self) {
        self.select(None);
    }

    /// Forgets a folder no thread could be started for, so the next key
    /// typed tries again.
    fn not_started(&mut self, dir: &Path) {
        self.reading.remove(dir);
        self.clear();
    }

    /// Keeps a reply for the current folder, even one asked for before the
    /// text went elsewhere and came back. Returns whether it was kept.
    fn arrived(&mut self, (generation, dir, listing): Reply) -> bool {
        self.reading.remove(&dir);
        let current = self.generation;
        let Some(folder) = &mut self.folder else { return false };
        if generation != current && folder.dir != dir {
            return false;
        }
        folder.state = listing.map_or(State::Unreadable, State::Read);
        true
    }

    /// Whether the typed folder has yet to be read.
    pub(super) fn pending(&self) -> bool {
        self.folder.as_ref().is_some_and(|folder| matches!(folder.state, State::Reading))
    }

    /// The rows for a typed path, from what has been read so far.
    pub(super) fn rows(&self, query: &DirQuery) -> Vec<Entry> {
        let folder = self.folder.as_ref().filter(|folder| folder.dir == query.dir);
        match folder.map(|folder| (&folder.state, folder.since)) {
            Some((State::Read(listing), _)) => {
                answers::places_from(query, listing).into_iter().map(Entry::Place).collect()
            }
            Some((State::Unreadable, _)) => Vec::new(),
            Some((State::Reading, since)) => {
                let slow = since.elapsed() >= READING_AFTER;
                let open = query.open_folder().map(Entry::Place);
                open.into_iter().chain(slow.then(|| Entry::ReadingFolder(query.shown_dir.clone()))).collect()
            }
            None => query.open_folder().map(Entry::Place).into_iter().collect(),
        }
    }
}

/// The folder paths under `~` are in.
pub(super) fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

impl Tileception {
    pub(super) fn init_launcher_paths(&mut self) {
        let (sender, receiver) = channel::channel::<Reply>();
        self.launcher.paths.sender = Some(sender);
        self.loop_handle
            .insert_source(receiver, |event, _, state| {
                if let channel::Event::Msg(reply) = event
                    && state.launcher.paths.arrived(reply)
                {
                    state.path_rows_changed();
                    state.launcher.selected = 0;
                    state.launcher.first = 0;
                }
            })
            .expect("folder listing event source");
    }

    /// Has the folder of a typed path read, unless its listing is here or on
    /// its way.
    pub(super) fn request_paths(&mut self) {
        // Plugin searches and the share picker list something else.
        let elsewhere = self.launcher.plugin_query.is_some() || self.launcher.pick.is_some();
        let dir = match answers::path_query(&self.launcher.input.text, &home()) {
            Some(PathQuery::Dir(query)) if !elsewhere => Some(query.dir),
            _ => None,
        };
        let paths = &mut self.launcher.paths;
        if !paths.select(dir.clone()) {
            return;
        }
        let (Some(dir), Some(sender)) = (dir, paths.sender.clone()) else { return };
        let generation = paths.generation;
        if paths.reading.insert(dir.clone()) {
            let folder = dir.clone();
            let thread = std::thread::Builder::new().spawn(move || {
                let listing = answers::scan_dir(&dir);
                let _ = sender.send((generation, dir, listing));
            });
            // Threads stuck on hung mounts can use up what the system allows.
            if let Err(error) = thread {
                tracing::warn!("could not start reading {}: {error}", folder.display());
                paths.not_started(&folder);
                return;
            }
        }
        let timer = self.loop_handle.insert_source(Timer::from_duration(READING_AFTER), move |_, _, state| {
            if state.launcher.paths.generation == generation && state.launcher.paths.pending() {
                state.path_rows_changed();
            }
            TimeoutAction::Drop
        });
        if let Err(error) = timer {
            tracing::warn!("could not wait for {}: {error}", self.launcher.input.text);
        }
    }

    fn path_rows_changed(&mut self) {
        self.launcher.entries = self.launcher_entries();
        self.schedule_render();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(text: &str) -> DirQuery {
        match answers::path_query(text, Path::new("/home/me")) {
            Some(PathQuery::Dir(query)) => query,
            other => panic!("{text}: {other:?}"),
        }
    }

    fn titles(paths: &Paths, text: &str) -> Vec<String> {
        let title = |entry| match entry {
            Entry::Place(place) => place.title,
            Entry::ReadingFolder(dir) => format!("reading {dir}"),
            _ => panic!("not a path row"),
        };
        paths.rows(&query(text)).into_iter().map(title).collect()
    }

    fn listing(name: &str) -> Option<Listing> {
        Some(vec![(true, name.to_string())])
    }

    #[test]
    fn a_listing_serves_every_prefix_in_its_folder() {
        let mut paths = Paths::default();
        assert!(paths.select(Some(query("~/").dir)));
        assert!(paths.pending());
        assert_eq!(titles(&paths, "~/"), ["~/"]);
        assert!(titles(&paths, "~/D").is_empty());
        assert!(paths.arrived((paths.generation, query("~/").dir, listing("Documents"))));
        assert!(!paths.select(Some(query("~/Do").dir)), "the same folder is not read again");
        assert_eq!(titles(&paths, "~/Do"), ["Documents/"]);
    }

    #[test]
    fn rows_never_come_from_another_folder() {
        let mut paths = Paths::default();
        paths.select(Some("/a/".into()));
        let old = paths.generation;
        paths.select(Some("/b/".into()));
        assert!(!paths.arrived((old, "/a/".into(), listing("stale"))));
        assert!(paths.pending());
        assert_eq!(titles(&paths, "/b/"), ["/b/"]);
        // Back in a folder whose first reply is still under way.
        paths.select(Some("/a/".into()));
        assert!(paths.arrived((old, "/a/".into(), listing("kept"))));
        assert_eq!(titles(&paths, "/a/"), ["/a/", "kept/"]);
        paths.clear();
        assert!(!paths.arrived((old, "/a/".into(), listing("late"))));
        assert_eq!(titles(&paths, "/a/"), ["/a/"]);
    }

    #[test]
    fn a_folder_no_thread_could_read_is_tried_again() {
        let mut paths = Paths::default();
        paths.select(Some("/a/".into()));
        paths.reading.insert("/a/".into());
        paths.not_started(Path::new("/a/"));
        assert!(!paths.pending());
        assert_eq!(titles(&paths, "/a/"), ["/a/"]);
        assert!(paths.select(Some("/a/".into())), "the next key selects it afresh");
        assert!(paths.reading.insert("/a/".into()), "and starts a thread again");
    }

    #[test]
    fn slow_and_unreadable_folders() {
        let mut paths = Paths::default();
        paths.select(Some("/slow/".into()));
        paths.folder.as_mut().expect("selected").since -= READING_AFTER;
        assert_eq!(titles(&paths, "/slow/"), ["/slow/", "reading /slow/"]);
        assert_eq!(titles(&paths, "/slow/x"), ["reading /slow/"]);
        assert!(paths.arrived((paths.generation, "/slow/".into(), None)));
        assert!(titles(&paths, "/slow/").is_empty());
    }
}
