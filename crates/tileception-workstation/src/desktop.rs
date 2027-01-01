//! Syncs dconf settings, including GNOME application preferences. List the paths to sync in
//! `desktop/dconf.toml`.
//!
//! ```toml
//! [[settings]]
//! name = "interface"
//! path = "/org/gnome/desktop/interface/"
//! # Exclude keys or subfolders under `path`. End subfolder names with a slash.
//! # Tileception sets gtk-theme when switching between light and dark styles.
//! exclude = ["gtk-theme"]
//! ```
//!
//! Values in `desktop/<name>.ini` use the output format of `dconf dump`. Compare each key with the
//! value last applied on this machine. Use dconf's output to compare equivalent spellings such as
//! `"a"` and `'a'`. Applying settings leaves keys absent from the store alone.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::Permissions;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::machine::private_folder;
use crate::sync::State;
use crate::{Machine, Received, Runner, Store, store, sync, transport};

/// Settings are named by their full dconf path.
pub type Report = sync::Report<String>;
pub type Status = sync::Status<String>;

/// Values indexed by key relative to the entry path.
type Values = BTreeMap<String, String>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    settings: Vec<Entry>,
}

/// One dconf folder to sync, with everything below it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    /// Name of the file that holds the values.
    name: String,
    path: String,
    #[serde(default)]
    exclude: Vec<String>,
}

impl Entry {
    fn filter(&self, mut values: Values) -> Values {
        values.retain(|key, _| {
            !self
                .exclude
                .iter()
                .any(|left_out| key == left_out || (left_out.ends_with('/') && key.starts_with(left_out)))
        });
        values
    }

    fn full(&self, key: &str) -> String {
        format!("{}{key}", self.path)
    }
}

/// Store, local and last-applied values for one entry.
struct Versions {
    store: Values,
    here: Values,
    last: Values,
}

impl Versions {
    /// Reports which keys differ and where they changed.
    fn changes(&self) -> Vec<(String, State)> {
        let keys: BTreeSet<&String> = self.store.keys().chain(self.here.keys()).chain(self.last.keys()).collect();
        keys.into_iter().filter_map(|key| self.state(key).map(|state| (key.clone(), state))).collect()
    }

    fn state(&self, key: &str) -> Option<State> {
        let (store, here, last) = (self.store.get(key), self.here.get(key), self.last.get(key));
        if store == here {
            None
        } else if last.is_none() {
            Some(if store.is_some() { State::New } else { State::ChangedHere })
        } else if here == last {
            // Keep the local value when the key is removed from the store.
            store.map(|_| State::ChangedInStore)
        } else if store == last {
            Some(State::ChangedHere)
        } else {
            Some(State::ChangedInBoth)
        }
    }

    /// Records matching keys as applied.
    fn note_same(&mut self) {
        let same = self.store.iter().filter(|(key, value)| self.here.get(*key) == Some(value));
        self.last.extend(same.map(|(key, value)| (key.clone(), value.clone())));
        self.last.retain(|key, _| self.store.contains_key(key) || self.here.contains_key(key));
    }
}

/// Syncs dconf settings between the store and this machine.
pub struct Desktop<'a> {
    pub runner: &'a dyn Runner,
    pub store: &'a Store,
    pub machine: &'a Machine,
}

impl Desktop<'_> {
    /// Reports settings that differ from the store.
    pub fn status(&self) -> Result<Status, String> {
        let mut status = Status::default();
        for entry in self.entries()? {
            match self.versions(&entry) {
                Ok(versions) => {
                    status.changes.extend(versions.changes().into_iter().map(|(key, state)| (entry.full(&key), state)));
                }
                Err(error) => status.failed.push((entry.path, error)),
            }
        }
        Ok(status)
    }

    /// Applies new or updated settings from the store and skips locally changed settings.
    pub fn apply(&self, received: &Received) -> Result<Report, String> {
        received.check(self.store)?;
        let mut report = Report::default();
        let backup = self.machine.new_backup_dir();
        for entry in self.entries()? {
            if let Err(error) = self.apply_entry(&entry, &backup, &mut report) {
                report.failed.push((entry.path, error));
            }
        }
        report.backup = backup.exists().then_some(backup);
        Ok(report)
    }

    /// Captures local changes and resets. Skips keys that also changed in the store.
    pub fn capture(&self) -> Result<Report, String> {
        transport::refuse_conflict_copies(self.store)?;
        let mut report = Report::default();
        for entry in self.entries()? {
            if let Err(error) = self.capture_entry(&entry, &mut report) {
                report.failed.push((entry.path, error));
            }
        }
        Ok(report)
    }

    fn apply_entry(&self, entry: &Entry, backup: &Path, report: &mut Report) -> Result<(), String> {
        let mut versions = self.versions(entry)?;
        let (mut wanted, mut replaced) = (Values::new(), Values::new());
        for (key, state) in versions.changes() {
            match (&state, versions.store.get(&key)) {
                (State::New | State::ChangedInStore, Some(value)) => {
                    if let (State::New, Some(old)) = (&state, versions.here.get(&key)) {
                        replaced.insert(key.clone(), old.clone());
                    }
                    wanted.insert(key, value.clone());
                }
                _ => report.skipped.push((entry.full(&key), state)),
            }
        }
        if !replaced.is_empty() {
            write_private(&backup.join("desktop"), &format!("{}.ini", entry.name), &replaced)?;
        }
        if !wanted.is_empty() {
            let dir = self.temporary()?;
            let file = write_private(dir.path(), "load.ini", &wanted)?;
            let file = file.to_string_lossy();
            let loaded = self.runner.run("sh", &["-c", LOAD, "sh", &entry.path, &file]);
            loaded.map_err(|error| error.strip_prefix("sh: ").unwrap_or(&error).to_string())?;
        }
        versions.note_same();
        versions.last.extend(wanted.clone());
        self.write_last(entry, &versions.last)?;
        report.done.extend(wanted.keys().map(|key| entry.full(key)));
        Ok(())
    }

    fn capture_entry(&self, entry: &Entry, report: &mut Report) -> Result<(), String> {
        let mut versions = self.versions(entry)?;
        let mut taken = Vec::new();
        for (key, state) in versions.changes() {
            match state {
                State::ChangedHere => {
                    match versions.here.get(&key) {
                        Some(value) => versions.store.insert(key.clone(), value.clone()),
                        None => versions.store.remove(&key),
                    };
                    taken.push(entry.full(&key));
                }
                // Leave store-only changes for apply.
                State::New | State::ChangedInStore => {}
                _ => report.skipped.push((entry.full(&key), state)),
            }
        }
        if !taken.is_empty() {
            store::replace(&self.store_file(entry), write_values(&versions.store).as_bytes(), 0o666)?;
        }
        versions.note_same();
        self.write_last(entry, &versions.last)?;
        report.done.extend(taken);
        Ok(())
    }

    /// Reads and validates entries in `dconf.toml`.
    fn entries(&self) -> Result<Vec<Entry>, String> {
        let file = self.store.desktop_dir().join("dconf.toml");
        let Settings { settings } = store::read(&file)?.unwrap_or_default();
        let failed = |name: &str, error: &str| Err(format!("{}: {name}: {error}", file.display()));
        for (index, entry) in settings.iter().enumerate() {
            let (name, path) = (&entry.name, &entry.path);
            if !store::plain_name(name) {
                return failed(name, "use only letters, digits, '.', '_' and '-' in this name");
            }
            if !path.starts_with('/') || !path.ends_with('/') || path.contains("//") {
                return failed(name, "the dconf path must start and end with one slash");
            }
            for other in &settings[..index] {
                if other.name == *name {
                    return failed(name, "is listed twice");
                }
                if path.starts_with(&other.path) || other.path.starts_with(path.as_str()) {
                    return failed(name, &format!("the dconf path overlaps with the path for {}", other.name));
                }
            }
        }
        Ok(settings)
    }

    fn store_file(&self, entry: &Entry) -> PathBuf {
        self.store.desktop_dir().join(format!("{}.ini", entry.name))
    }

    fn last_dir(&self) -> PathBuf {
        self.machine.sync_dir().join("desktop")
    }

    fn write_last(&self, entry: &Entry, values: &Values) -> Result<(), String> {
        write_private(&self.last_dir(), &format!("{}.ini", entry.name), values).map(|_| ())
    }

    fn versions(&self, entry: &Entry) -> Result<Versions, String> {
        let dump = self.runner.run("dconf", &["dump", &entry.path])?;
        let here = read_values(&dump).map_err(|error| format!("dconf dump: {error}"))?;
        let read = |path: PathBuf| match std::fs::read_to_string(&path) {
            Ok(text) => {
                let values = read_values(&text).map_err(|error| format!("{}: {error}", path.display()))?;
                self.normalize(entry.filter(values)).map_err(|error| format!("{}: {error}", path.display()))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Values::new()),
            Err(error) => Err(format!("{}: {error}", path.display())),
        };
        Ok(Versions {
            store: read(self.store_file(entry))?,
            here: entry.filter(here),
            last: read(self.last_dir().join(format!("{}.ini", entry.name)))?,
        })
    }

    /// Normalizes values with `dconf dump` using a separate database that leaves the user's
    /// settings alone.
    fn normalize(&self, values: Values) -> Result<Values, String> {
        if values.is_empty() {
            return Ok(values);
        }
        let dir = self.temporary()?;
        // Keys at the top of a database have no folder to be listed in.
        let below = values.into_iter().map(|(key, value)| (format!("v/{key}"), value)).collect();
        write_private(&dir.path().join("keys"), "values", &below)?;
        let printed = self.runner.run("sh", &["-c", NORMALIZE, "sh", &dir.path().to_string_lossy()]);
        let printed = printed.map_err(|error| error.strip_prefix("sh: ").unwrap_or(&error).to_string())?;
        read_values(&printed).map_err(|error| format!("dconf dump: {error}"))
    }

    /// Creates a private temporary directory per call so status can run during apply. Dropping it
    /// removes the directory.
    fn temporary(&self) -> Result<tempfile::TempDir, String> {
        let dir = self.machine.sync_dir();
        private_folder(&dir)?;
        tempfile::Builder::new()
            .prefix("dconf-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(&dir)
            .map_err(|error| format!("{}: {error}", dir.display()))
    }
}

/// Loads a file into a dconf folder. Only the keys in the file change.
const LOAD: &str = r#"exec dconf load "$1" < "$2""#;

/// Prints the values in `keys/` of a folder as dconf writes them.
const NORMALIZE: &str = r#"set -e
dconf compile "$1/db" "$1/keys"
printf 'file-db:%s\n' "$1/db" > "$1/profile"
DCONF_PROFILE="$1/profile" exec dconf dump /v/"#;

fn write_private(dir: &Path, name: &str, values: &Values) -> Result<PathBuf, String> {
    private_folder(dir)?;
    let path = dir.join(name);
    store::replace(&path, write_values(values).as_bytes(), 0o600)?;
    Ok(path)
}

/// Parses `dconf dump` output. `[folder]` starts a section, `[/]` denotes the path itself, and
/// `key=value` sets a value.
fn read_values(text: &str) -> Result<Values, String> {
    let mut values = Values::new();
    let mut folder = None;
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|line| line.trim_end().strip_suffix(']')) {
            folder = Some(if name == "/" { String::new() } else { format!("{name}/") });
            continue;
        }
        // Omit the line from errors because it may contain private data.
        let entry = folder.as_ref().zip(line.split_once('='));
        let (folder, (key, value)) =
            entry.ok_or_else(|| format!("line {} must contain a key and value in a folder section", index + 1))?;
        values.insert(format!("{folder}{}", key.trim()), value.trim().to_string());
    }
    Ok(values)
}

/// Writes sorted settings in `dconf dump` format so matching settings produce identical files
/// across machines.
fn write_values(values: &Values) -> String {
    let mut folders: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for (path, value) in values {
        let (folder, key) = path.rsplit_once('/').unwrap_or(("", path));
        folders.entry(folder).or_default().push((key, value));
    }
    let folders: Vec<String> = folders
        .into_iter()
        .map(|(folder, keys)| {
            let keys: String = keys.into_iter().map(|(key, value)| format!("{key}={value}\n")).collect();
            format!("[{}]\n{keys}", if folder.is_empty() { "/" } else { folder })
        })
        .collect();
    folders.join("\n")
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::System;
    use crate::testing::{Captured, Sandbox, have};

    const DCONF: &str = include_str!("../tests/store/desktop/dconf.toml");
    const DUMP: &str = "[/]\nclock-format='24h'\ngtk-theme='Adwaita'\n\n[a11y/keyboard]\nenable=true\n";

    /// Simulates dconf with the same settings in every folder and values already in dconf output
    /// format.
    struct Pretend<'a> {
        sandbox: &'a Sandbox,
        dump: &'a str,
        /// Checks status during the next normalization.
        interrupt: Cell<bool>,
        loaded: RefCell<Vec<(String, String)>>,
    }

    impl<'a> Pretend<'a> {
        fn new(sandbox: &'a Sandbox, dump: &'a str) -> Pretend<'a> {
            Pretend { sandbox, dump, interrupt: Cell::new(false), loaded: RefCell::default() }
        }
    }

    impl Runner for Pretend<'_> {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
            let read = |path: PathBuf| std::fs::read_to_string(path).map_err(|error| error.to_string());
            match (program, args) {
                ("dconf", ["dump", _]) => Ok(self.dump.to_string()),
                ("sh", ["-c", NORMALIZE, "sh", dir]) => {
                    if self.interrupt.take() {
                        let Sandbox { store, machine, .. } = self.sandbox;
                        Desktop { runner: self, store, machine }.status()?;
                    }
                    let values = read(Path::new(dir).join("keys/values"))?;
                    Ok(values.replace("[v]", "[/]").replace("[v/", "["))
                }
                ("sh", ["-c", LOAD, "sh", path, file]) => {
                    self.loaded.borrow_mut().push((path.to_string(), read(file.into())?));
                    Ok(String::new())
                }
                _ => Err(format!("{program}: not expected")),
            }
        }
    }

    #[test]
    fn dumps_are_read_filtered_and_written_sorted() {
        let entry = Entry { name: "x".into(), path: "/x/".into(), exclude: vec!["gtk-theme".into(), "a11y/".into()] };
        let values =
            read_values("[b/c]\nz=1\na='x=y'\n\n[/]\nk=@as []\ngtk-theme='A'\n\n[a11y/x]\ny=2\n").expect("reads");
        assert_eq!(values["b/c/a"], "'x=y'");
        assert_eq!(write_values(&entry.filter(values)), "[/]\nk=@as []\n\n[b/c]\na='x=y'\nz=1\n");
        assert_eq!(write_values(&read_values(DUMP).expect("reads")), DUMP);
        let error = read_values("[/]\nsecret").expect_err("no value");
        assert!(error.contains("line 2") && !error.contains("secret"), "{error}");
        assert!(read_values("k=1").is_err());
    }

    #[test]
    fn each_side_is_compared_with_the_last_applied_values() {
        let values = |text: &str| read_values(&format!("[/]\n{text}")).expect("reads");
        let mut versions = Versions {
            store: values("same=1\nnew=1\nother=1\nstore=2\nhere=1\nboth=2\nreset=1"),
            here: values("same=1\nother=0\nstore=1\nhere=2\nboth=3\nadded=1\ndropped=1"),
            last: values("store=1\nhere=1\nboth=1\nreset=1\ndropped=1\ngone=1"),
        };
        let states: Vec<_> = versions.changes();
        let expected = [
            ("added", State::ChangedHere),
            ("both", State::ChangedInBoth),
            ("here", State::ChangedHere),
            ("new", State::New),
            ("other", State::New),
            ("reset", State::ChangedHere),
            ("store", State::ChangedInStore),
        ];
        assert_eq!(states, expected.map(|(key, state)| (key.to_string(), state)));
        versions.note_same();
        assert!(versions.last.contains_key("same") && versions.last.contains_key("dropped"));
        assert!(!versions.last.contains_key("gone"));
    }

    #[test]
    fn mistakes_in_the_list_are_refused() {
        let sandbox = Sandbox::new();
        let runner = Captured::default();
        let desktop = Desktop { runner: &runner, store: &sandbox.store, machine: &sandbox.machine };
        assert!(desktop.status().expect("nothing listed").is_empty());
        for (list, why) in [
            ("[[settings]]\nname = \"../x\"\npath = \"/x/\"", "letters"),
            ("[[settings]]\nname = \"x\"\npath = \"/x\"", "slash"),
            ("[[settings]]\nname = \"x\"\npath = \"x/\"", "slash"),
            ("[[settings]]\nname = \"x\"\npath = \"/x/\"\n[[settings]]\nname = \"x\"\npath = \"/y/\"", "twice"),
            ("[[settings]]\nname = \"x\"\npath = \"/x/\"\n[[settings]]\nname = \"y\"\npath = \"/x/y/\"", "overlaps"),
            ("[[settings]]\nname = \"x\"\npath = \"/x/\"\nkeys = []", "dconf.toml"),
        ] {
            sandbox.write("Sync/store/desktop/dconf.toml", list);
            let error = desktop.status().expect_err("refused");
            assert!(error.contains(why), "{error}");
        }
    }

    #[test]
    fn the_first_export_leaves_out_excluded_keys_and_loads_nothing() {
        let sandbox = Sandbox::new();
        sandbox.write("Sync/store/desktop/dconf.toml", DCONF);
        let exported = "[/]\nclock-format='24h'\n\n[a11y/keyboard]\nenable=true\n";
        let runner = Pretend::new(&sandbox, DUMP);
        let desktop = Desktop { runner: &runner, store: &sandbox.store, machine: &sandbox.machine };
        assert_eq!(desktop.capture().expect("captured").done.len(), 2);
        assert_eq!(sandbox.read("Sync/store/desktop/interface.ini"), exported);
        let report = desktop.apply(&Received::for_store(&sandbox.store)).expect("applied");
        assert_eq!(report, Report::default());
        assert!(runner.loaded.borrow().is_empty());
        // Not received: refused before anything is read.
        assert!(desktop.apply(&Received::for_tests()).is_err());
    }

    #[test]
    fn a_status_does_not_change_what_is_being_applied() {
        let sandbox = Sandbox::new();
        let list = "[[settings]]\nname = \"a\"\npath = \"/a/\"\n[[settings]]\nname = \"b\"\npath = \"/b/\"\n";
        sandbox.write("Sync/store/desktop/dconf.toml", list);
        sandbox.write("Sync/store/desktop/a.ini", "[/]\nclock-format='12h'\n");
        sandbox.write("Sync/store/desktop/b.ini", "[/]\nclock-format='24h'\n");
        let runner = Pretend::new(&sandbox, "");
        runner.interrupt.set(true);
        let desktop = Desktop { runner: &runner, store: &sandbox.store, machine: &sandbox.machine };
        let report = desktop.apply(&Received::for_store(&sandbox.store)).expect("applied");
        assert_eq!((report.done.len(), runner.interrupt.get()), (2, false), "{report:?}");
        let loaded = |path: &str, value: &str| (path.to_string(), format!("[/]\nclock-format={value}\n"));
        assert_eq!(*runner.loaded.borrow(), [loaded("/a/", "'12h'"), loaded("/b/", "'24h'")]);
        // Check that temporary files were removed.
        let left = std::fs::read_dir(sandbox.machine.sync_dir()).expect("folder");
        assert_eq!(left.map(|entry| entry.expect("entry").file_name()).collect::<Vec<_>>(), ["desktop"]);
    }

    /// Runs dconf with a separate configuration directory on the test's private bus.
    struct Bus(PathBuf);

    impl Runner for Bus {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
            let home = format!("HOME={}", self.0.display());
            let config = format!("XDG_CONFIG_HOME={}/.config", self.0.display());
            let runtime = format!("XDG_RUNTIME_DIR={}/run", self.0.display());
            let mut all = vec!["-u", "DCONF_PROFILE", &home, &config, &runtime, "dbus-run-session", "--", program];
            all.extend_from_slice(args);
            System.run("env", &all)
        }
    }

    #[test]
    fn real_dconf_keeps_local_changes_and_other_keys() {
        if !have("dconf") || !have("dbus-run-session") {
            return;
        }
        let sandbox = Sandbox::new();
        crate::machine::private_folder(&sandbox.home().join("run")).expect("folder");
        let bus = Bus(sandbox.home());
        let write = |key: &str, value: &str| {
            bus.run("dconf", &["write", &format!("/org/gnome/desktop/interface/{key}"), value]).expect("written");
        };
        let read = |key: &str| {
            let read = bus.run("dconf", &["read", &format!("/org/gnome/desktop/interface/{key}")]);
            read.expect("read").trim().to_string()
        };
        sandbox.write("Sync/store/desktop/dconf.toml", DCONF);
        sandbox.write(
            "Sync/store/desktop/interface.ini",
            "[/]\nclock-format='24h'\ntext-scaling-factor=1.25\ngtk-theme='Store'\n\n[deep/er]\nlist=['a b', \"it's\"]\n",
        );
        write("clock-format", "'12h'");
        write("cursor-size", "32");
        write("gtk-theme", "'Mine'");
        let desktop = Desktop { runner: &bus, store: &sandbox.store, machine: &sandbox.machine };
        let received = Received::for_store(&sandbox.store);

        let report = desktop.apply(&received).expect("applied");
        assert_eq!((report.done.len(), report.failed.len()), (3, 0), "{report:?}");
        assert_eq!((read("clock-format"), read("deep/er/list")), ("'24h'".into(), "['a b', \"it's\"]".into()));
        assert_eq!((read("cursor-size"), read("gtk-theme")), ("32".into(), "'Mine'".into()));
        let copy = report.backup.expect("a backup").join("desktop/interface.ini");
        assert_eq!(std::fs::read_to_string(copy).expect("saved"), "[/]\nclock-format='12h'\n");

        // Changed here, changed there, and changed on both sides.
        write("clock-format", "'12h'");
        write("deep/er/list", "['here']");
        sandbox.write(
            "Sync/store/desktop/interface.ini",
            "[/]\nclock-format='24h'\ntext-scaling-factor=1.5\n\n[deep/er]\nlist=['there']\n",
        );
        let report = desktop.apply(&received).expect("applied");
        assert_eq!(report.done, ["/org/gnome/desktop/interface/text-scaling-factor"]);
        assert_eq!(read("text-scaling-factor"), "1.5");
        assert_eq!((read("clock-format"), read("deep/er/list")), ("'12h'".into(), "['here']".into()));
        let report = desktop.capture().expect("captured");
        let both = ("/org/gnome/desktop/interface/deep/er/list".to_string(), State::ChangedInBoth);
        assert_eq!((report.done.len(), report.skipped), (2, vec![both.clone()]));
        assert_eq!(
            sandbox.read("Sync/store/desktop/interface.ini"),
            "[/]\nclock-format='12h'\ncursor-size=32\ntext-scaling-factor=1.5\n\n[deep/er]\nlist=['there']\n"
        );
        assert_eq!(desktop.status().expect("status").changes, [both]);

        // Equivalent spellings compare equal and stay clean after apply.
        let sandbox_store = |text: &str| sandbox.write("Sync/store/desktop/interface.ini", text);
        write("cursor-size", "48");
        write("deep/er/list", "['there']");
        assert_eq!(desktop.capture().expect("captured").done.len(), 1);
        sandbox_store(
            "[/]\nclock-format=\"24h\"\ncursor-size=0x30\ntext-scaling-factor=1.50\n\n[deep/er]\nlist=[\"there\"]\n",
        );
        let clock = "/org/gnome/desktop/interface/clock-format".to_string();
        assert_eq!(desktop.status().expect("status").changes, [(clock.clone(), State::ChangedInStore)]);
        assert_eq!(desktop.apply(&received).expect("applied").done, std::slice::from_ref(&clock));
        assert!(desktop.status().expect("status").is_empty());
        sandbox_store("[/]\nclock-format=\"12h\"\ncursor-size=48\ntext-scaling-factor=1.5\n");
        assert_eq!(desktop.apply(&received).expect("applied").done, [clock]);
        assert_eq!(read("clock-format"), "'12h'");

        // A value that dconf cannot read is reported and not noted as applied.
        sandbox.write("Sync/store/desktop/interface.ini", "[/]\ntext-scaling-factor=nonsense\n");
        assert_eq!(desktop.apply(&received).expect("ran").failed.len(), 1);
        assert_eq!(read("text-scaling-factor"), "1.5");
    }
}
