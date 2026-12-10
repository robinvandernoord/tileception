//! Light or dark for GTK3 applications. GTK3 does not read the portal's
//! `color-scheme` (see `appearance`): it follows the name of the GTK theme,
//! `gtk-theme` in GSettings' `org.gnome.desktop.interface`. In the desktop
//! session, Application appearance switches that name between a theme and its
//! `-dark` twin when both are installed: Adwaita and Adwaita-dark, Yaru-blue
//! and Yaru-blue-dark. Other themes, such as HighContrast or one without a
//! twin, are left alone.
//!
//! GSettings belongs to the account, so other desktops see the name too.
//! What Tileception replaced is therefore put back when Application
//! appearance is set to `default` and when the session ends. It is kept in
//! `$XDG_STATE_HOME/tileception/gtk-theme.toml` until then, so that the next
//! login puts back the right name after a crash. Going back resets the key
//! when that gives the replaced name: a theme that was only a default, such
//! as Ubuntu's Yaru in its own session, stays a default.
//!
//! Only the desktop session does this; nested and headless instances run on
//! a desktop that has its own say.

use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::{Condvar, Mutex, MutexGuard},
};

use serde::{Deserialize, Serialize};

use crate::theme::ColourScheme;

const SCHEMA: &str = "org.gnome.desktop.interface";
const KEY: &str = "gtk-theme";
const DARK: &str = "-dark";
/// Themes that GTK3 carries inside itself, without a folder.
const BUILT_IN: [&str; 3] = ["Adwaita", "HighContrast", "HighContrastInverse"];

/// Single-worker coalescer for theme updates.
static CHANGES: Latest<ColourScheme> = Latest::new();

/// Serializes requests onto a single on-demand worker thread, coalescing
/// queued updates so only the latest pending value runs. [`Self::finish`]
/// drains the in-flight item, runs a final value synchronously, and ignores
/// subsequent requests.
struct Latest<T> {
    state: Mutex<Requests<T>>,
    idle: Condvar,
}

struct Requests<T> {
    wanted: Option<T>,
    working: bool,
    finished: bool,
}

impl<T: Send + 'static> Latest<T> {
    const fn new() -> Self {
        Latest { state: Mutex::new(Requests { wanted: None, working: false, finished: false }), idle: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Requests<T>> {
        // Plain state; recover from poison rather than panicking.
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Enqueues `value` for the worker, replacing any pending unstarted value.
    fn request(&'static self, value: T, apply: fn(T)) {
        let mut state = self.lock();
        if state.finished {
            return;
        }
        state.wanted = Some(value);
        if state.working {
            return;
        }
        state.working = true;
        drop(state);
        let spawned = std::thread::Builder::new().name("gtk-theme".into()).spawn(move || self.work(apply));
        if let Err(err) = spawned {
            tracing::warn!("could not follow the colour scheme in GTK applications: {err}");
            let mut state = self.lock();
            state.wanted = None;
            state.working = false;
            self.idle.notify_all();
        }
    }

    fn work(&self, apply: fn(T)) {
        loop {
            let mut state = self.lock();
            let Some(value) = state.wanted.take() else {
                state.working = false;
                self.idle.notify_all();
                return;
            };
            drop(state);
            apply(value);
        }
    }

    /// Drops any pending value, waits for the worker to go idle, and runs `value` synchronously.
    fn finish(&self, value: T, apply: fn(T)) {
        let mut state = self.lock();
        state.finished = true;
        state.wanted = None;
        while state.working {
            state = self.idle.wait(state).unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        drop(state);
        apply(value);
    }
}

/// The name Tileception replaced, and the name it wrote in its place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Saved {
    previous: String,
    wrote: String,
}

/// What to do with the theme name.
#[derive(Debug, PartialEq)]
enum Step {
    Keep,
    /// Write this name, remembering what it replaces.
    Set(String),
    /// Put back the name Tileception replaced.
    Restore,
}

/// The step for this colour scheme, given the current name, what Tileception
/// wrote before (only while the name is still what it wrote: a name chosen
/// since is the person's own) and which themes are installed.
fn plan(current: &str, scheme: ColourScheme, saved: Option<&Saved>, installed: impl Fn(&str) -> bool) -> Step {
    let base = current.strip_suffix(DARK).unwrap_or(current);
    let wanted = match scheme {
        ColourScheme::Default => return if saved.is_some() { Step::Restore } else { Step::Keep },
        ColourScheme::Dark => format!("{base}{DARK}"),
        ColourScheme::Light => base.to_string(),
    };
    if wanted == current || !installed(base) || !installed(&wanted) {
        return Step::Keep;
    }
    match saved {
        Some(saved) if saved.previous == wanted => Step::Restore,
        _ => Step::Set(wanted),
    }
}

/// Whether GTK3 finds a theme by this name, where it looks for one.
fn installed(name: &str, roots: &[PathBuf]) -> bool {
    BUILT_IN.contains(&name)
        || (!name.contains('/') && roots.iter().any(|root| root.join(name).join("gtk-3.0").is_dir()))
}

/// The folders GTK3 looks in for themes, in its order.
fn theme_roots() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let data_home = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let mut roots = vec![data_home.join("themes"), home.join(".themes")];
    roots.extend(data_dirs.split(':').filter(|dir| !dir.is_empty()).map(|dir| Path::new(dir).join("themes")));
    roots
}

fn saved_path() -> PathBuf {
    let root = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    root.join("tileception/gtk-theme.toml")
}

fn load(path: &Path) -> Option<Saved> {
    toml::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Persists `saved` to `path`; returns `false` on error.
fn store(path: &Path, saved: &Saved) -> bool {
    let written = toml::to_string(saved).map_err(|err| err.to_string()).and_then(|text| {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        std::fs::write(path, text).map_err(|err| err.to_string())
    });
    if let Err(err) = &written {
        tracing::warn!("could not remember the replaced GTK theme in {}: {err}", path.display());
    }
    written.is_ok()
}

fn forget(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// `gsettings` with these arguments: its output, or None when it failed (no
/// gsettings, no such schema, no session bus).
fn gsettings(args: &[&str]) -> Option<String> {
    let output = Command::new("gsettings").args(args).output().ok()?;
    if !output.status.success() {
        tracing::debug!("gsettings {args:?}: {}", String::from_utf8_lossy(&output.stderr).trim());
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The theme name, from gsettings' printed string ('Adwaita').
fn current() -> Option<String> {
    let printed = gsettings(&["get", SCHEMA, KEY])?;
    Some(printed.trim_matches('\'').to_string())
}

fn set(name: &str) -> bool {
    gsettings(&["set", SCHEMA, KEY, name]).is_some()
}

/// GSettings operations abstracted for testing.
trait Settings {
    fn current(&mut self) -> Option<String>;
    fn set(&mut self, name: &str) -> bool;
    fn reset(&mut self) -> bool;
}

struct GSettings;

impl Settings for GSettings {
    fn current(&mut self) -> Option<String> {
        current()
    }

    fn set(&mut self, name: &str) -> bool {
        set(name)
    }

    fn reset(&mut self) -> bool {
        gsettings(&["reset", SCHEMA, KEY]).is_some()
    }
}

/// Restores `saved.previous` via `reset` (preserving schema defaults) or `set`.
/// Returns `true` only if the resulting value matches `saved.previous`; on
/// failure, re-applies `saved.wrote` so the saved record stays consistent for
/// a later retry.
fn restore(settings: &mut impl Settings, saved: &Saved) -> bool {
    if !settings.reset() {
        return false;
    }
    let back = settings.current().as_deref() == Some(saved.previous.as_str())
        || (settings.set(&saved.previous) && settings.current().as_deref() == Some(saved.previous.as_str()));
    if back {
        tracing::info!("GTK theme back to {}", saved.previous);
    } else {
        tracing::warn!("could not put the GTK theme back to {}; trying again later", saved.previous);
        settings.set(&saved.wrote);
    }
    back
}

/// Brings the theme name in line with the colour scheme, at once.
fn apply(scheme: ColourScheme) {
    let roots = theme_roots();
    apply_to(&mut GSettings, &saved_path(), scheme, |name| installed(name, &roots));
}

/// Testable core of [`apply`].
fn apply_to(settings: &mut impl Settings, path: &Path, scheme: ColourScheme, installed: impl Fn(&str) -> bool) {
    let Some(current) = settings.current() else { return };
    let saved = load(path).filter(|saved| saved.wrote == current);
    if saved.is_none() {
        // Missing record, or user changed the theme externally.
        forget(path);
    }
    match plan(&current, scheme, saved.as_ref(), installed) {
        Step::Keep => {}
        Step::Restore => {
            // Only remove the record after restore succeeds.
            if saved.as_ref().is_some_and(|saved| restore(settings, saved)) {
                forget(path);
            }
        }
        Step::Set(name) => {
            let previous = saved.as_ref().map_or_else(|| current.clone(), |saved| saved.previous.clone());
            // Persist before mutating GSettings so a crash can still restore the original theme.
            if !store(path, &Saved { previous, wrote: name.clone() }) {
                return;
            }
            if settings.set(&name) {
                tracing::info!("GTK theme {name}, for {scheme:?} applications");
            } else if let Some(saved) = &saved {
                // Revert record to previous written state.
                store(path, saved);
            } else {
                forget(path);
            }
        }
    }
}

/// Updates the GTK theme asynchronously to match `scheme`, coalescing rapid changes.
pub fn follow(scheme: ColourScheme) {
    CHANGES.request(scheme, apply);
}

/// Restores the original GTK theme synchronously on session exit, after any in-flight update.
pub fn end_session() {
    CHANGES.finish(ColourScheme::Default, apply);
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    fn with(names: &'static [&'static str]) -> impl Fn(&str) -> bool {
        move |name| names.contains(&name)
    }

    const PAIRS: &[&str] = &["Adwaita", "Adwaita-dark", "Yaru-blue", "Yaru-blue-dark", "HighContrast"];

    fn saved(previous: &str, wrote: &str) -> Saved {
        Saved { previous: previous.into(), wrote: wrote.into() }
    }

    #[test]
    fn dark_takes_the_dark_twin() {
        assert_eq!(plan("Adwaita", ColourScheme::Dark, None, with(PAIRS)), Step::Set("Adwaita-dark".into()));
        assert_eq!(plan("Yaru-blue", ColourScheme::Dark, None, with(PAIRS)), Step::Set("Yaru-blue-dark".into()));
        assert_eq!(plan("Adwaita-dark", ColourScheme::Dark, None, with(PAIRS)), Step::Keep);
    }

    #[test]
    fn light_takes_the_light_twin() {
        assert_eq!(plan("Yaru-blue-dark", ColourScheme::Light, None, with(PAIRS)), Step::Set("Yaru-blue".into()));
        assert_eq!(plan("Adwaita", ColourScheme::Light, None, with(PAIRS)), Step::Keep);
    }

    #[test]
    fn themes_without_a_twin_stay() {
        assert_eq!(plan("HighContrast", ColourScheme::Dark, None, with(PAIRS)), Step::Keep);
        assert_eq!(plan("Mine", ColourScheme::Dark, None, with(&["Mine"])), Step::Keep);
        // Adwaita-dark comes from gnome-themes-extra; without it, Adwaita stays.
        assert_eq!(plan("Adwaita", ColourScheme::Dark, None, with(&["Adwaita"])), Step::Keep);
    }

    #[test]
    fn going_back_puts_back_what_was_replaced() {
        let wrote = saved("Adwaita", "Adwaita-dark");
        assert_eq!(plan("Adwaita-dark", ColourScheme::Light, Some(&wrote), with(PAIRS)), Step::Restore);
        assert_eq!(plan("Adwaita-dark", ColourScheme::Default, Some(&wrote), with(PAIRS)), Step::Restore);
        assert_eq!(plan("Adwaita", ColourScheme::Default, None, with(PAIRS)), Step::Keep);
    }

    #[test]
    fn the_first_replaced_name_is_kept() {
        // Dark, then light over a theme that was dark to begin with.
        let wrote = saved("Yaru-blue-dark", "Yaru-blue");
        assert_eq!(plan("Yaru-blue", ColourScheme::Dark, Some(&wrote), with(PAIRS)), Step::Restore);
    }

    #[test]
    fn built_in_and_installed_themes() {
        let root = std::env::temp_dir().join(format!("tileception-gtk-theme-{}", std::process::id()));
        std::fs::create_dir_all(root.join("Yaru-blue/gtk-3.0")).unwrap();
        std::fs::create_dir_all(root.join("Shell-only/gnome-shell")).unwrap();
        let roots = [root.join("missing"), root.clone()];
        assert!(installed("Adwaita", &roots));
        assert!(installed("Yaru-blue", &roots));
        assert!(!installed("Shell-only", &roots));
        assert!(!installed("Adwaita-dark", &roots));
        assert!(!installed("../Yaru-blue", &roots));
        std::fs::remove_dir_all(root).unwrap();
    }

    /// In-memory GSettings stub with injectable failures.
    struct Fake {
        name: String,
        default: String,
        reset_works: bool,
        set_works: bool,
    }

    impl Settings for Fake {
        fn current(&mut self) -> Option<String> {
            Some(self.name.clone())
        }

        fn set(&mut self, name: &str) -> bool {
            if self.set_works {
                self.name = name.into();
            }
            self.set_works
        }

        fn reset(&mut self) -> bool {
            if self.reset_works {
                self.name = self.default.clone();
            }
            self.reset_works
        }
    }

    fn fake(name: &str) -> Fake {
        Fake { name: name.into(), default: "Yaru".into(), reset_works: true, set_works: true }
    }

    fn record(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("tileception-gtk-theme-{name}-{}.toml", std::process::id()))
    }

    #[test]
    fn a_failed_restore_keeps_the_record() {
        let path = record("failed-restore");
        let installed = with(PAIRS);
        let mut settings = fake("Adwaita");
        apply_to(&mut settings, &path, ColourScheme::Dark, &installed);
        assert_eq!(settings.name, "Adwaita-dark");
        assert_eq!(load(&path), Some(saved("Adwaita", "Adwaita-dark")));
        // At logout the session bus is already gone.
        settings.reset_works = false;
        settings.set_works = false;
        apply_to(&mut settings, &path, ColourScheme::Default, &installed);
        assert_eq!(load(&path), Some(saved("Adwaita", "Adwaita-dark")));
        settings.reset_works = true;
        settings.set_works = true;
        // Succeeds on next login.
        apply_to(&mut settings, &path, ColourScheme::Default, &installed);
        assert_eq!(settings.name, "Adwaita");
        assert_eq!(load(&path), None);
    }

    #[test]
    fn a_reset_that_gives_another_name_is_undone_when_writing_fails() {
        // Reset yields default ("Yaru"), then set("Adwaita") fails once; restore
        // reverts to "Adwaita-dark" so the record stays valid.
        struct Once(Fake, usize);
        impl Settings for Once {
            fn current(&mut self) -> Option<String> {
                self.0.current()
            }
            fn set(&mut self, name: &str) -> bool {
                self.1 += 1;
                if self.1 == 1 {
                    return false;
                }
                self.0.set(name)
            }
            fn reset(&mut self) -> bool {
                self.0.reset()
            }
        }
        let mut settings = Once(fake("Adwaita-dark"), 0);
        assert!(!restore(&mut settings, &saved("Adwaita", "Adwaita-dark")));
        assert_eq!(settings.0.name, "Adwaita-dark");
        assert!(restore(&mut settings, &saved("Adwaita", "Adwaita-dark")));
        assert_eq!(settings.0.name, "Adwaita");
    }

    #[test]
    fn no_record_no_change() {
        // Unwritable record path leaves the existing theme untouched.
        let file = record("not-a-folder");
        std::fs::write(&file, "").unwrap();
        let mut settings = fake("Adwaita");
        apply_to(&mut settings, &file.join("gtk-theme.toml"), ColourScheme::Dark, with(PAIRS));
        assert_eq!(settings.name, "Adwaita");
        std::fs::remove_file(file).unwrap();
    }

    struct Signal(Mutex<bool>, Condvar);

    impl Signal {
        const fn new() -> Self {
            Signal(Mutex::new(false), Condvar::new())
        }

        fn wait(&self) {
            let mut set = self.0.lock().unwrap();
            while !*set {
                set = self.1.wait(set).unwrap();
            }
        }

        fn raise(&self) {
            *self.0.lock().unwrap() = true;
            self.1.notify_all();
        }
    }

    #[test]
    fn only_the_newest_change_is_applied() {
        static LATEST: Latest<u32> = Latest::new();
        static APPLIED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        static STARTED: Signal = Signal::new();
        static RESUME: Signal = Signal::new();
        fn apply(value: u32) {
            if value == 1 {
                // Block first update so subsequent ones coalesce.
                STARTED.raise();
                RESUME.wait();
            }
            APPLIED.lock().unwrap().push(value);
        }
        LATEST.request(1, apply);
        STARTED.wait();
        // Queued while update 1 is in flight; 2 should be dropped.
        LATEST.request(2, apply);
        LATEST.request(3, apply);
        RESUME.raise();
        while LATEST.lock().working {
            std::thread::yield_now();
        }
        assert_eq!(*APPLIED.lock().unwrap(), [1, 3]);
    }

    #[test]
    fn logging_out_comes_after_the_change_under_way() {
        static LATEST: Latest<u32> = Latest::new();
        static APPLIED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        static STARTED: Signal = Signal::new();
        static RESUME: Signal = Signal::new();
        fn apply(value: u32) {
            if value == 1 {
                STARTED.raise();
                RESUME.wait();
            }
            APPLIED.lock().unwrap().push(value);
        }
        LATEST.request(1, apply);
        STARTED.wait();
        LATEST.request(2, apply);
        let logout = std::thread::spawn(|| LATEST.finish(0, apply));
        while !LATEST.lock().finished {
            std::thread::yield_now();
        }
        // Blocked on update 1; updates requested after finish are ignored.
        LATEST.request(3, apply);
        assert!(APPLIED.lock().unwrap().is_empty());
        RESUME.raise();
        logout.join().unwrap();
        assert_eq!(*APPLIED.lock().unwrap(), [1, 0]);
    }

    #[test]
    fn saved_names_round_trip() {
        let path = std::env::temp_dir().join(format!("tileception-gtk-theme-{}.toml", std::process::id()));
        store(&path, &saved("Adwaita", "Adwaita-dark"));
        assert_eq!(load(&path), Some(saved("Adwaita", "Adwaita-dark")));
        forget(&path);
        assert_eq!(load(&path), None);
    }
}
