//! The file layer on chezmoi, which reads the store's `home/` folder. Nothing
//! else in this crate knows about chezmoi or the names it gives files.
//!
//! It never touches the user's own chezmoi setup: every call names its own
//! configuration, state, source and destination. It is always asked about
//! single files, never about everything at once, so it does not remove files
//! or run the scripts and externals a store may hold. Modify scripts and
//! templates that can run commands are refused before chezmoi reads them:
//! recipes are the only way for a store to run commands.
//!
//! What chezmoi 2.75 does, tried with the program, where its documentation
//! does not say:
//!
//! - The first column of `status` compares the file with what chezmoi last
//!   wrote, the second the file with the store. A file it never wrote and one
//!   that changed in the store are both ` M`; only its state tells them apart.
//!   A local edit and a change on both sides are both `MM`; only the hash of
//!   what the store has now does.
//! - Applying a file that is already the same records it as written.
//! - Without `--force`, applying fails for a file changed since it was
//!   written, and `--error-on-conflict` makes that an error, not a question.
//!   So an edit made after the status was read is still safe.
//! - `add --force` only warns about a plaintext secret, also with
//!   `--secrets=error`, and adds it.
//! - A single file is not applied when its folder is missing.
//! - `re-add` ignores templates and links without saying so.
//! - The `umask` setting replaces that of the process everywhere: in the
//!   permissions it gives, records and compares. Only `add` and `re-add`
//!   record the permissions the file has.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Capture, FileLayer, Protected, Report, State, Status, back_up, named_file};
use crate::machine::private_folder;
use crate::secrets::Unlock;
use crate::{Context, Machine, Received, Secrets, Store, store, transport};

pub struct Chezmoi<'a> {
    context: &'a Context<'a>,
    store: &'a Store,
    machine: &'a Machine,
    secrets: &'a dyn Secrets,
}

/// What `chezmoi managed` says of one file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Managed {
    absolute: PathBuf,
    source_absolute: PathBuf,
    /// The umask the file here got its permissions with, from [`Umasks`].
    #[serde(skip)]
    umask: u32,
}

/// The umasks that files here got their permissions with.
///
/// A shell can have another umask than the desktop session. Comparing with
/// that one would make files look changed in the store, so files are compared
/// with the umask of the first run, or with their own when they were written
/// under a stricter one, or captured with permissions that the first one does
/// not give. Writing also takes away what the current umask does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Umasks {
    first: u32,
    /// Only files for which it makes a difference.
    #[serde(default)]
    files: BTreeMap<PathBuf, u32>,
}

/// What chezmoi last wrote, from its state.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Written {
    #[serde(default, rename = "contentsSHA256")]
    contents: String,
    #[serde(default)]
    mode: u32,
}

/// What the name of a file in the store says about it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Attributes {
    encrypted: bool,
    template: bool,
    /// A script that gets the file and prints what it should become.
    modify: bool,
    link: bool,
    private: bool,
    readonly: bool,
    executable: bool,
}

impl Attributes {
    fn from_name(source: &Path) -> Attributes {
        let name = source.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let mut found = Attributes::default();
        let mut rest = name.as_str();
        while let Some((prefix, after)) = rest.split_once('_') {
            match prefix {
                "encrypted" => found.encrypted = true,
                "modify" => found.modify = true,
                "symlink" => found.link = true,
                "private" => found.private = true,
                "readonly" => found.readonly = true,
                "executable" => found.executable = true,
                "create" | "empty" => {}
                _ => break,
            }
            rest = after;
        }
        let rest = if found.encrypted { rest.strip_suffix(".age").unwrap_or(rest) } else { rest };
        found.template = rest.ends_with(".tmpl");
        found
    }

    /// The permissions chezmoi gives the file.
    fn mode(self, umask: u32) -> u32 {
        let mut mode = if self.executable { 0o777 } else { 0o666 };
        if self.private {
            mode &= !0o077;
        }
        if self.readonly {
            mode &= !0o222;
        }
        mode & !umask
    }

    /// The umask with which chezmoi gives the file exactly these permissions,
    /// or `None` when the first run's does. A name in the store cannot say
    /// that only the group may read a file.
    fn umask_for(self, mode: u32, first: u32) -> Option<u32> {
        let mode = mode & 0o777;
        if self.link || self.mode(first) == mode {
            return None;
        }
        let asked = self.mode(0);
        // What the name does not ask for now follows the first run's, should
        // the name change later.
        let mut umask = (asked & !mode) | (first & !asked);
        // Who may do nothing with it now does not get to run it later.
        for who in [0o700, 0o070, 0o007] {
            if mode & who == 0 {
                umask |= who;
            }
        }
        Some(umask)
    }
}

/// Every file in the store compared with this machine.
#[derive(Default)]
struct Compared {
    changes: Vec<(Managed, State)>,
    failed: Vec<(PathBuf, String)>,
    /// The same on both sides, but not noted by chezmoi as written. Until it
    /// is, a later edit looks like a file that was never applied.
    unrecorded: Vec<Managed>,
}

/// Prints the SHA-256 of what the store has for a file. The contents stay
/// out of the [`crate::Runner`], which reads output as text. The first run
/// is for its exit status, which a pipe would hide. A link's target is
/// printed with a newline that is not part of it.
const HASH: &str = r#"set -e
link=$1; shift
"$@" >/dev/null
if [ "$link" = link ]; then printf %s "$("$@")" | sha256sum; else "$@" | sha256sum; fi"#;

const MISSING: &str = "chezmoi is not installed; config files need it";
const NO_UMASK: &str = "the umask of the first run was not saved";

impl<'a> Chezmoi<'a> {
    pub fn new(
        context: &'a Context<'a>,
        store: &'a Store,
        machine: &'a Machine,
        secrets: &'a dyn Secrets,
    ) -> Chezmoi<'a> {
        Chezmoi { context, store, machine, secrets }
    }

    fn state(&self, name: &str) -> PathBuf {
        self.machine.sync_dir().join(name)
    }

    fn umasks(&self) -> Result<Option<Umasks>, String> {
        store::read(&self.state("umasks.toml"))
    }

    fn save_umasks(&self, umasks: &Umasks) -> Result<(), String> {
        let saved = toml::to_string(umasks).map_err(|error| format!("umasks: {error}"))?;
        store::replace(&self.state("umasks.toml"), saved.as_bytes(), 0o600)
    }

    /// Notes the umask a file gets its permissions with, and returns what was
    /// noted before. `None` is the umask of the first run.
    fn note_umask(&self, file: &Path, umask: Option<u32>) -> Result<Option<u32>, String> {
        let mut umasks = self.umasks()?.ok_or(NO_UMASK)?;
        let before = match umask {
            Some(umask) => umasks.files.insert(file.to_path_buf(), umask),
            None => umasks.files.remove(file),
        };
        if before != umask {
            self.save_umasks(&umasks)?;
        }
        Ok(before)
    }

    /// Writes chezmoi's configurations, and returns the current umask. Fails
    /// when chezmoi is not there.
    fn prepare(&self) -> Result<u32, String> {
        self.context.runner.run("chezmoi", &["--version"]).map_err(|error| format!("{MISSING} ({error})"))?;
        private_folder(&self.machine.sync_dir())?;
        let printed = self.context.runner.run("sh", &["-c", "umask"])?;
        let current = u32::from_str_radix(printed.trim(), 8).map_err(|error| format!("umask: {error}"))?;
        let umasks = match self.umasks()? {
            Some(umasks) => umasks,
            None => {
                let umasks = Umasks { first: current, files: BTreeMap::new() };
                self.save_umasks(&umasks)?;
                umasks
            }
        };
        // Everything is read with the one, and written with the other.
        let used = umasks.files.values().chain([&umasks.first]).flat_map(|umask| [*umask, umask | current]);
        for umask in used.collect::<BTreeSet<_>>() {
            self.configure(umask)?;
        }
        Ok(current)
    }

    fn config(&self, umask: u32) -> PathBuf {
        self.state(&format!("chezmoi-{umask:03o}.toml"))
    }

    /// Writes chezmoi's configuration with this umask.
    fn configure(&self, umask: u32) -> Result<(), String> {
        let mut config = toml::Table::new();
        config.insert("encryption".into(), "age".into());
        config.insert("useBuiltinAge".into(), true.into());
        config.insert("umask".into(), i64::from(umask).into());
        // Without a key, encrypted files are left out before chezmoi sees them.
        if let Ok(Unlock::Age { identity, recipient }) = self.secrets.unlock() {
            let mut age = toml::Table::new();
            age.insert("identity".into(), text(&identity)?.into());
            if let Some(recipient) = recipient {
                age.insert("recipient".into(), recipient.into());
            }
            config.insert("age".into(), age.into());
        }
        store::replace(&self.config(umask), config.to_string().as_bytes(), 0o600)
    }

    /// A chezmoi call with everything that keeps it apart from the user's own.
    fn args(&self, umask: u32, command: &[&str]) -> Result<Vec<String>, String> {
        let mut args = Vec::new();
        for (flag, path) in [
            ("--config", self.config(umask)),
            ("--persistent-state", self.state("chezmoi.boltdb")),
            ("--cache", self.state("cache")),
            ("--source", self.store.home_dir()),
            ("--destination", self.context.home.clone()),
        ] {
            args.extend([flag.to_string(), text(&path)?.to_string()]);
        }
        args.extend(["--no-tty", "--no-pager", "--color=false"].map(String::from));
        args.extend(command.iter().map(|arg| arg.to_string()));
        Ok(args)
    }

    fn run(&self, umask: u32, command: &[&str]) -> Result<String, String> {
        let args = self.args(umask, command)?;
        self.context.runner.run("chezmoi", &args.iter().map(String::as_str).collect::<Vec<_>>())
    }

    /// The files in the store, without scripts, externals and removals.
    fn managed(&self) -> Result<Vec<Managed>, String> {
        if !self.store.home_dir().is_dir() {
            return Ok(Vec::new());
        }
        // Before the first call: chezmoi fills these in to list the files.
        refuse_commands(&self.store.home_dir())?;
        let umasks = self.umasks()?.ok_or(NO_UMASK)?;
        let command =
            ["managed", "--include=files,symlinks", "--exclude=scripts,externals", "--path-style=all", "--format=json"];
        let listed = self.run(umasks.first, &command)?;
        let files: BTreeMap<String, Managed> =
            serde_json::from_str(&listed).map_err(|error| format!("chezmoi managed: {error}"))?;
        let umask = |file: &Managed| umasks.files.get(&file.absolute).copied().unwrap_or(umasks.first);
        Ok(files.into_values().map(|file| Managed { umask: umask(&file), ..file }).collect())
    }

    fn written(&self) -> Result<BTreeMap<PathBuf, Written>, String> {
        let umask = self.umasks()?.ok_or(NO_UMASK)?.first;
        let state = self.run(umask, &["state", "get-bucket", "--bucket=entryState", "--format=json"])?;
        serde_json::from_str(&state).map_err(|error| format!("chezmoi state: {error}"))
    }

    /// Why chezmoi must not be asked about a file, if it must not.
    fn refusal(&self, file: &Managed, protected: &Protected) -> Result<(), String> {
        protected.check(&file.absolute)?;
        let attributes = Attributes::from_name(&file.source_absolute);
        if attributes.modify {
            return Err("it is made by a script in the store, which is not run".into());
        }
        if attributes.encrypted {
            self.secrets.unlock().map_err(|error| format!("it is encrypted: {error}"))?;
        }
        if attributes.template {
            if attributes.encrypted {
                return Err("an encrypted template cannot be checked for commands, so it is not used".into());
            }
            let template = std::fs::read(&file.source_absolute).map_err(|error| error.to_string())?;
            if let Some(function) = runs_command(&String::from_utf8_lossy(&template)) {
                return Err(format!("its template uses `{function}`, which can run commands and is not allowed"));
            }
        }
        Ok(())
    }

    /// The two status letters of each of these files that differs. They all
    /// have this umask.
    fn letters(&self, umask: u32, files: &[&Managed]) -> Result<BTreeMap<PathBuf, (char, char)>, String> {
        let mut command =
            vec!["status", "--exclude=scripts,externals", "--recursive=false", "--path-style=absolute", "--"];
        for file in files {
            command.push(text(&file.absolute)?);
        }
        parse_status(&self.run(umask, &command)?)
    }

    /// Compares every file in the store.
    fn compare(&self) -> Result<Compared, String> {
        let protected = Protected::new(self.machine, self.store);
        let mut compared = Compared::default();
        let mut files = Vec::new();
        for file in self.managed()? {
            match self.refusal(&file, &protected) {
                Ok(()) => files.push(file),
                Err(error) => compared.failed.push((file.absolute, error)),
            }
        }
        let written = self.written()?;
        let all: BTreeMap<u32, _> =
            by_umask(&files).into_iter().map(|(umask, files)| (umask, self.letters(umask, &files))).collect();
        for file in files {
            // One file that cannot be read fails the whole call: ask again
            // for each.
            let letters = match all.get(&file.umask) {
                Some(Ok(letters)) => Ok(letters.get(&file.absolute).copied()),
                _ => self.letters(file.umask, &[&file]).map(|letters| letters.get(&file.absolute).copied()),
            };
            let last = written.get(&file.absolute);
            match letters.and_then(|letters| self.state_of(&file, letters, last)) {
                Ok(Some(state)) => compared.changes.push((file, state)),
                Ok(None) if last.is_none() => compared.unrecorded.push(file),
                Ok(None) => {}
                Err(error) => compared.failed.push((file.absolute, error)),
            }
        }
        Ok(compared)
    }

    /// Which side changed, or `None` when the file is as the store has it.
    fn state_of(
        &self,
        file: &Managed,
        letters: Option<(char, char)>,
        last: Option<&Written>,
    ) -> Result<Option<State>, String> {
        let Some((here, apply)) = letters.filter(|letters| letters.1 != ' ') else { return Ok(None) };
        // Also when it was applied before: there is no copy to go back to.
        if apply == 'D' {
            return Err("the store's version is empty, which would delete the file here; it was left alone".into());
        }
        let Some(last) = last else { return Ok(Some(State::New)) };
        if here == ' ' {
            return Ok(Some(State::ChangedInStore));
        }
        let attributes = Attributes::from_name(&file.source_absolute);
        let hash = self.store_hash(file, attributes)?;
        if hash != last.contents || (!attributes.link && attributes.mode(file.umask) != last.mode & 0o777) {
            return Ok(Some(State::ChangedInBoth));
        }
        Ok(Some(if here == 'D' {
            State::NotCapturable("it was deleted here; delete it from the store by hand to delete it everywhere".into())
        } else if attributes.template {
            State::NotCapturable("the store has a template for it; change that by hand".into())
        } else {
            State::ChangedHere
        }))
    }

    /// The SHA-256 of what applying would write.
    fn store_hash(&self, file: &Managed, attributes: Attributes) -> Result<String, String> {
        let args = self.args(file.umask, &["cat", "--", text(&file.absolute)?])?;
        let mut shell = vec!["-c", HASH, "sh", if attributes.link { "link" } else { "file" }, "chezmoi"];
        shell.extend(args.iter().map(String::as_str));
        let printed = self.context.runner.run("sh", &shell)?;
        Ok(printed.split_whitespace().next().ok_or("chezmoi cat: no hash")?.to_string())
    }

    fn write(&self, umask: u32, files: &[&Managed]) -> Result<(), String> {
        let mut command =
            vec!["apply", "--error-on-conflict", "--exclude=scripts,externals", "--recursive=false", "--"];
        for file in files {
            command.push(text(&file.absolute)?);
        }
        self.run(umask, &command).map(|_| ())
    }

    /// Makes the missing folders above a file, with the permissions the store
    /// gives them. Folders that are there stay as they are: chezmoi's own
    /// `--parent-dirs` would replace one that is a link, which hides
    /// everything in it.
    fn create_folders(&self, umask: u32, file: &Path) -> Result<(), String> {
        let missing: Vec<&Path> =
            file.ancestors().skip(1).take_while(|folder| folder.symlink_metadata().is_err()).collect();
        for folder in missing.into_iter().rev() {
            // Forced, because a folder that was written and deleted since is
            // a conflict too, while there is nothing to lose.
            let command = ["apply", "--force", "--exclude=scripts,externals", "--recursive=false", "--", text(folder)?];
            self.run(umask, &command)?;
        }
        Ok(())
    }

    /// Writes one file, without permissions that the current umask or the one
    /// it had before takes away.
    fn apply_file(&self, file: &Managed, state: &State, backup: &Path, current: u32) -> Result<(), String> {
        let umask = file.umask | current;
        let first = self.umasks()?.ok_or(NO_UMASK)?.first;
        // Not the file's own, which can take away what a folder needs.
        self.create_folders(first | current, &file.absolute)?;
        let is_there = file.absolute.symlink_metadata();
        if is_there.as_ref().is_ok_and(|found| found.is_dir()) {
            return Err("a folder is in its place; move it away first".into());
        }
        if *state == State::New && is_there.is_ok() {
            back_up(&file.absolute, &self.context.home, backup)?;
        }
        let attributes = Attributes::from_name(&file.source_absolute);
        let differs = !attributes.link && attributes.mode(umask) != attributes.mode(first);
        // Before writing: without the note, a next run could give more.
        let before = self.note_umask(&file.absolute, differs.then_some(umask))?;
        self.write(umask, &[file]).map_err(|error| {
            // When this fails too, the stricter one stays.
            let _ = self.note_umask(&file.absolute, before);
            // chezmoi says nothing about a conflict it was told to fail on.
            if error == "chezmoi: failed" { "it changed while it was being applied".into() } else { error }
        })
    }

    /// Takes one changed file that is already in the store. Needs
    /// [`Self::captured`] afterwards.
    fn take(&self, file: &Managed, current: u32) -> Result<(), String> {
        let attributes = Attributes::from_name(&file.source_absolute);
        if attributes.encrypted {
            self.secrets.encrypt()?;
        }
        let path = text(&file.absolute)?;
        let found = file.absolute.symlink_metadata().map_err(|error| error.to_string())?;
        let umask = file.umask | current;
        if attributes.link || found.is_symlink() {
            self.add(umask, &file.absolute, attributes.encrypted)
        } else {
            self.run(umask, &["re-add", "--recursive=false", "--", path]).map(|_| ())
        }
    }

    /// Notes the umasks that go with the permissions these files were just
    /// captured with, so that a later apply does not give them others.
    fn captured(&self, paths: &[PathBuf]) -> Result<(), String> {
        let first = self.umasks()?.ok_or(NO_UMASK)?.first;
        let written = self.written()?;
        // Capturing can change the name in the store.
        for file in self.managed()?.into_iter().filter(|file| paths.contains(&file.absolute)) {
            let Some(last) = written.get(&file.absolute) else { continue };
            let umask = Attributes::from_name(&file.source_absolute).umask_for(last.mode, first);
            if let Some(umask) = umask {
                self.configure(umask)?;
            }
            self.note_umask(&file.absolute, umask)?;
        }
        Ok(())
    }

    fn add(&self, umask: u32, path: &Path, encrypt: bool) -> Result<(), String> {
        let mut command = vec!["add", "--secrets=error", "--recursive=false"];
        if encrypt {
            self.secrets.encrypt()?;
            command.push("--encrypt");
        }
        // Replaces the store's version without asking. Never for plain
        // contents, where it would switch off the check for secrets.
        if encrypt || path.is_symlink() {
            command.push("--force");
        }
        command.extend(["--", text(path)?]);
        self.run(umask, &command).map(|_| ())
    }

    /// Captures one file by name, whether the store has it or not.
    fn capture_file(&self, path: &Path, encrypt: bool, current: u32, report: &mut Report) -> Result<(), String> {
        Protected::new(self.machine, self.store).check(path)?;
        let managed = self.managed()?.into_iter().find(|file| file.absolute == path);
        let Some(file) = managed else {
            let first = self.umasks()?.ok_or(NO_UMASK)?.first;
            self.add(first | current, path, encrypt)?;
            // An ignore list in the store makes chezmoi leave it out quietly.
            if !self.managed()?.iter().any(|file| file.absolute == path) {
                return Err("chezmoi did not add it; an ignore list in the store may name it".into());
            }
            self.captured(&[path.to_path_buf()])?;
            report.done.push(path.to_path_buf());
            return Ok(());
        };
        let Compared { changes, failed, .. } = self.compare()?;
        if let Some((_, error)) = failed.into_iter().find(|(name, _)| name == path) {
            return Err(error);
        }
        let state = changes.into_iter().find(|(changed, _)| changed.absolute == path).map(|(_, state)| state);
        let attributes = Attributes::from_name(&file.source_absolute);
        let encrypt = encrypt && !attributes.encrypted;
        match state {
            None | Some(State::ChangedHere) if encrypt && attributes.template => {
                return Err("the store has a template for it, which is not encrypted".into());
            }
            None | Some(State::ChangedHere) if encrypt => {
                self.add(file.umask | current, path, true)?;
                self.captured(&[path.to_path_buf()])?;
            }
            None => {}
            Some(State::ChangedHere) => {
                self.take(&file, current)?;
                self.captured(&[path.to_path_buf()])?;
            }
            Some(state) => {
                report.skipped.push((path.to_path_buf(), state));
                return Ok(());
            }
        }
        report.done.push(path.to_path_buf());
        Ok(())
    }
}

impl FileLayer for Chezmoi<'_> {
    fn apply(&self, received: &Received) -> Result<Report, String> {
        received.check(self.store)?;
        let current = self.prepare()?;
        let Compared { changes, failed, unrecorded } = self.compare()?;
        let mut report = Report { failed, ..Report::default() };
        let backup = self.machine.new_backup_dir();
        for (file, state) in changes {
            if !matches!(state, State::New | State::ChangedInStore) {
                report.skipped.push((file.absolute, state));
                continue;
            }
            match self.apply_file(&file, &state, &backup, current) {
                Ok(()) => report.done.push(file.absolute),
                Err(error) => report.failed.push((file.absolute, error)),
            }
        }
        // These have the permissions of their own umask already.
        for (umask, files) in by_umask(&unrecorded) {
            if let Err(error) = self.write(umask, &files) {
                report.failed.extend(files.into_iter().map(|file| (file.absolute.clone(), error.clone())));
            }
        }
        report.backup = backup.exists().then_some(backup);
        Ok(report)
    }

    fn status(&self) -> Result<Status, String> {
        self.prepare()?;
        let Compared { changes, failed, .. } = self.compare()?;
        Ok(Status { changes: changes.into_iter().map(|(file, state)| (file.absolute, state)).collect(), failed })
    }

    fn capture(&self, what: &Capture) -> Result<Report, String> {
        transport::refuse_conflict_copies(self.store)?;
        let current = self.prepare()?;
        let mut report = Report::default();
        if let Capture::File { path, encrypt } = what {
            let home = self.store.home_dir();
            std::fs::create_dir_all(&home).map_err(|error| format!("{}: {error}", home.display()))?;
            let result = named_file(self.context, path)
                .and_then(|path| self.capture_file(&path, *encrypt, current, &mut report));
            if let Err(error) = result {
                report.failed.push((self.context.real(path), error));
            }
            return Ok(report);
        }
        let Compared { changes, failed, .. } = self.compare()?;
        report.failed = failed;
        let mut taken = Vec::new();
        for (file, state) in changes {
            match state {
                State::ChangedHere => match self.take(&file, current) {
                    Ok(()) => taken.push(file.absolute),
                    Err(error) => report.failed.push((file.absolute, error)),
                },
                // Something to apply, not to capture.
                State::New | State::ChangedInStore => {}
                _ => report.skipped.push((file.absolute, state)),
            }
        }
        let mut left = Vec::new();
        if !taken.is_empty() {
            self.captured(&taken)?;
            // chezmoi leaves out what it cannot re-add without saying so.
            left = self.compare()?.changes;
        }
        for path in taken {
            if left.iter().any(|(file, _)| file.absolute == path) {
                report.failed.push((path, "chezmoi did not take the change".into()));
            } else {
                report.done.push(path);
            }
        }
        Ok(report)
    }
}

fn by_umask(files: &[Managed]) -> BTreeMap<u32, Vec<&Managed>> {
    let mut found = BTreeMap::<u32, Vec<&Managed>>::new();
    for file in files {
        found.entry(file.umask).or_default().push(file);
    }
    found
}

/// `status` as letters per file.
fn parse_status(text: &str) -> Result<BTreeMap<PathBuf, (char, char)>, String> {
    text.lines()
        .map(|line| {
            let mut letters = line.chars();
            let parsed = match (letters.next(), letters.next(), letters.next()) {
                (Some(here), Some(apply), Some(' ')) => Some((here, apply)),
                _ => None,
            };
            let known = |letter: char| " ADMR".contains(letter);
            parsed
                .filter(|(here, apply)| known(*here) && known(*apply) && letters.as_str().starts_with('/'))
                .map(|found| (PathBuf::from(letters.as_str()), found))
                .ok_or_else(|| format!("chezmoi status: unexpected line {line:?}"))
        })
        .collect()
}

/// Template functions that run a program the template names, or that fill in
/// a file which was not checked for those: `includeTemplate` takes any path.
/// The `template` action only takes the checked files in `.chezmoitemplates`.
const COMMANDS: [&str; 4] = ["output", "outputList", "exec", "includeTemplate"];

/// The function with which a template can run a command, if it has one.
fn runs_command(template: &str) -> Option<&'static str> {
    let find = |code: &str| {
        code.split(|character: char| !character.is_alphanumeric() && character != '_')
            .find_map(|word| COMMANDS.into_iter().find(|command| *command == word))
    };
    // A template can choose other delimiters than braces.
    if template.contains("chezmoi:template:") {
        return find(template);
    }
    let mut rest = template;
    while let Some((_, action)) = rest.split_once("{{") {
        let comment = action
            .strip_prefix("/*")
            .or_else(|| action.strip_prefix('-')?.strip_prefix([' ', '\t', '\r', '\n'])?.strip_prefix("/*"));
        if let Some(comment) = comment {
            rest = comment.split_once("*/").map_or("", |(_, rest)| rest);
            continue;
        }
        let (code, after) = action.split_at(action_end(action));
        if let Some(function) = find(code) {
            return Some(function);
        }
        rest = after;
    }
    None
}

/// Where a template action ends: at the first `}}` outside a quoted string,
/// as Go reads it. An action that does not end takes the rest.
fn action_end(action: &str) -> usize {
    let mut quote = None;
    let mut characters = action.char_indices();
    while let Some((index, character)) = characters.next() {
        match quote {
            None if action[index..].starts_with("}}") => return index,
            None if matches!(character, '"' | '\'' | '`') => quote = Some(character),
            Some(open) if character == open => quote = None,
            // A raw string has no escapes.
            Some('"' | '\'') if character == '\\' => {
                characters.next();
            }
            _ => {}
        }
    }
    action.len()
}

/// Refuses a store in which a file that chezmoi fills in for every call, or
/// that any template may include, runs a command.
fn refuse_commands(dir: &Path) -> Result<(), String> {
    fn walk(dir: &Path, shared: bool) -> Result<(), String> {
        let failed = |error: std::io::Error| format!("{}: {error}", dir.display());
        for entry in std::fs::read_dir(dir).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
            let special = [".chezmoiignore", ".chezmoiremove", ".chezmoiexternal", ".chezmoitemplates"];
            let shared = shared || special.iter().any(|special| name.starts_with(special));
            if entry.file_type().map_err(failed)?.is_dir() {
                walk(&path, shared)?;
            } else if shared {
                let text = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
                if let Some(function) = runs_command(&String::from_utf8_lossy(&text)) {
                    let path = path.display();
                    return Err(format!("{path}: uses `{function}`, which can run commands and is not allowed"));
                }
            }
        }
        Ok(())
    }
    walk(dir, false)
}

fn text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| format!("{}: its name is not UTF-8", path.display()))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::testing::{Sandbox, have};
    use crate::{AgeKey, Runner, System};

    #[test]
    fn status_lines_become_letters() {
        let parsed = parse_status(" M /home/robin/.bashrc\nMM /home/robin/a b\nDA /home/robin/.x\n").expect("parses");
        assert_eq!(parsed[Path::new("/home/robin/.bashrc")], (' ', 'M'));
        assert_eq!(parsed[Path::new("/home/robin/a b")], ('M', 'M'));
        assert_eq!(parsed[Path::new("/home/robin/.x")], ('D', 'A'));
        for unknown in ["MM", "M  /x", "ZM /x", " M .bashrc"] {
            assert_eq!(parse_status(unknown).is_err(), unknown != "M  /x", "{unknown}");
        }
    }

    #[test]
    fn names_in_the_store_say_what_a_file_is() {
        let named = |name: &str| Attributes::from_name(&Path::new("/store/home").join(name));
        assert_eq!(named("dot_bashrc"), Attributes::default());
        assert_eq!(
            named("encrypted_private_executable_dot_x.tmpl.age"),
            Attributes { encrypted: true, private: true, executable: true, template: true, ..Attributes::default() }
        );
        assert!(named("modify_dot_x").modify);
        assert!(!named("literal_modify_x").modify && !named("dot_modify_x").modify);
        assert!(named("symlink_dot_x").link && named("readonly_x").readonly);
        assert!(!named("dot_x.age").encrypted);
    }

    #[test]
    fn templates_that_run_commands_are_found() {
        assert_eq!(runs_command("a {{ output \"id\" }}"), Some("output"));
        assert_eq!(runs_command("{{- $x := (exec \"id\") -}}"), Some("exec"));
        assert_eq!(runs_command("exec foo\n{{ .chezmoi.hostname }}\noutput * scale 2\n"), None);
        assert_eq!(runs_command("{{ .outputs }}{{ .my_output }}"), None);
        assert!(runs_command("# chezmoi:template:left-delimiter=[[\n[[ output \"id\" ]]").is_some());
        // Braces in a string do not end the action, and a quote in a comment
        // does not start a string.
        for string in ["\"}}\"", "\"\\\"}}\"", "`}}\\`", "'}' \"}}\""] {
            assert_eq!(runs_command(&format!("{{{{ if eq {string} (output \"id\") }}}}")), Some("output"), "{string}");
        }
        assert_eq!(runs_command("{{/* \" */}}{{ output \"id\" }}{{/* \" */}}"), Some("output"));
        assert_eq!(runs_command("{{- /* it's output */ -}}\nexec {{ \"}}\" }} exec"), None);
        assert_eq!(runs_command("{{ includeTemplate \"dot_x\" . }}"), Some("includeTemplate"));
    }

    #[test]
    fn permissions_are_those_chezmoi_gives() {
        // As chezmoi 2.75 recorded them.
        for (name, modes) in [
            ("dot_x", [0o644, 0o600, 0o664]),
            ("private_dot_x", [0o600, 0o600, 0o600]),
            ("executable_dot_x", [0o755, 0o700, 0o775]),
            ("readonly_dot_x", [0o444, 0o400, 0o444]),
            ("private_readonly_executable_dot_x", [0o500, 0o500, 0o500]),
        ] {
            let attributes = Attributes::from_name(Path::new(name));
            assert_eq!([0o022, 0o077, 0o002].map(|umask| attributes.mode(umask)), modes, "{name}");
        }
    }

    #[test]
    fn a_captured_file_keeps_its_permissions() {
        for (name, mode, first, umask) in [
            ("dot_x", 0o644, 0o022, None),
            ("dot_x", 0o640, 0o022, Some(0o027)),
            ("dot_x", 0o640, 0o077, Some(0o037)),
            ("dot_x", 0o664, 0o022, Some(0o002)),
            ("private_dot_x", 0o600, 0o022, None),
            ("executable_dot_x", 0o750, 0o022, Some(0o027)),
            ("readonly_dot_x", 0o440, 0o022, Some(0o027)),
            ("symlink_dot_x", 0o777, 0o022, None),
        ] {
            let attributes = Attributes::from_name(Path::new(name));
            assert_eq!(attributes.umask_for(mode, first), umask, "{name} {mode:o}");
            if let Some(umask) = umask {
                assert_eq!(attributes.mode(umask), mode, "{name} {mode:o}");
            }
        }
    }

    /// Runs programs for real, with the sandbox as home and optionally a
    /// umask, and notes them.
    struct Real<'a>(&'a Sandbox, Option<&'a str>, RefCell<Vec<String>>);

    impl Runner for Real<'_> {
        fn run(&self, program: &str, args: &[&str]) -> Result<String, String> {
            self.2.borrow_mut().push(format!("{program} {}", args.join(" ")));
            let home = format!("HOME={}", self.0.home().display());
            let mut all = vec![home.as_str()];
            if let Some(umask) = self.1 {
                all.extend(["sh", "-c", "umask \"$1\"; shift; exec \"$@\"", "sh", umask]);
            }
            all.push(program);
            all.extend_from_slice(args);
            System.run("env", &all).map_err(|error| error.replacen("env: ", &format!("{program}: "), 1))
        }
    }

    fn with_layer(sandbox: &Sandbox, test: impl FnOnce(&Chezmoi)) {
        with_umask(sandbox, None, test);
    }

    fn with_umask(sandbox: &Sandbox, umask: Option<&str>, test: impl FnOnce(&Chezmoi)) {
        let runner = Real(sandbox, umask, RefCell::default());
        let context = sandbox.context(&runner);
        let key = AgeKey::new(&sandbox.machine, &sandbox.store);
        test(&Chezmoi::new(&context, &sandbox.store, &sandbox.machine, &key));
        for line in runner.2.borrow().iter().filter(|line| line.starts_with("chezmoi --config")) {
            assert!(line.contains("--persistent-state") && line.contains("--destination"), "{line}");
        }
    }

    fn apply(sandbox: &Sandbox) -> Report {
        let mut report = None;
        with_layer(sandbox, |layer| report = Some(layer.apply(&Received::for_store(&sandbox.store)).expect("applied")));
        report.expect("a report")
    }

    fn capture(sandbox: &Sandbox, what: &Capture) -> Report {
        let mut report = None;
        with_layer(sandbox, |layer| report = Some(layer.capture(what).expect("captured")));
        report.expect("a report")
    }

    fn status(sandbox: &Sandbox) -> Status {
        let mut status = None;
        with_layer(sandbox, |layer| status = Some(layer.status().expect("status")));
        status.expect("a status")
    }

    fn file(path: &str, encrypt: bool) -> Capture {
        Capture::File { path: path.into(), encrypt }
    }

    #[test]
    fn a_missing_chezmoi_is_a_clear_error() {
        let sandbox = Sandbox::new();
        let runner = crate::testing::Captured::default();
        let context = sandbox.context(&runner);
        let key = AgeKey::new(&sandbox.machine, &sandbox.store);
        let layer = Chezmoi::new(&context, &sandbox.store, &sandbox.machine, &key);
        assert!(layer.status().expect_err("missing").contains("chezmoi is not installed"));
    }

    #[test]
    fn a_first_apply_saves_what_was_there_and_keeps_later_edits() {
        if !have("chezmoi") {
            return;
        }
        let sandbox = Sandbox::new();
        sandbox.write(".bashrc", "ubuntu\n");
        sandbox.write(".same", "same\n");
        sandbox.write("Sync/store/home/dot_bashrc", "store\n");
        sandbox.write("Sync/store/home/dot_same", "same\n");
        sandbox.write("Sync/store/home/private_dot_ssh/config", "Host x\n");
        let bashrc = sandbox.home().join(".bashrc");
        assert!(status(&sandbox).changes.contains(&(bashrc.clone(), State::New)));

        let report = apply(&sandbox);
        assert!(report.succeeded(), "{report:?}");
        assert_eq!(report.done, [bashrc.clone(), sandbox.home().join(".ssh/config")]);
        assert_eq!(sandbox.read(".bashrc"), "store\n");
        let mode = |path: &Path| path.metadata().expect("there").permissions().mode() & 0o777;
        assert_eq!(mode(&sandbox.home().join(".ssh")), 0o700);
        let copy = report.backup.expect("a backup").join(".bashrc");
        assert_eq!(std::fs::read_to_string(&copy).expect("saved"), "ubuntu\n");
        assert_eq!((mode(&copy), mode(copy.parent().expect("folder"))), (0o600, 0o700));
        assert!(status(&sandbox).is_empty());

        // A file that was the same all along counts as applied as well.
        sandbox.write(".same", "edited\n");
        sandbox.write(".bashrc", "edited\n");
        sandbox.write("Sync/store/home/private_dot_ssh/config", "Host y\n");
        let report = apply(&sandbox);
        assert_eq!(report.done, [sandbox.home().join(".ssh/config")]);
        let edited = |name: &str| (sandbox.home().join(name), State::ChangedHere);
        assert_eq!(report.skipped, [edited(".bashrc"), edited(".same")]);
        assert_eq!((sandbox.read(".same").as_str(), report.backup), ("edited\n", None));

        assert_eq!(capture(&sandbox, &Capture::Changed).done.len(), 2);
        assert_eq!(sandbox.read("Sync/store/home/dot_same"), "edited\n");
        assert!(status(&sandbox).is_empty());
    }

    #[test]
    fn a_change_on_both_sides_is_neither_applied_nor_captured() {
        if !have("chezmoi") {
            return;
        }
        let sandbox = Sandbox::new();
        sandbox.write("Sync/store/home/dot_a", "1");
        sandbox.write("Sync/store/home/symlink_dot_link", "one");
        apply(&sandbox);
        sandbox.write(".a", "here");
        sandbox.write("Sync/store/home/dot_a", "there");
        std::fs::remove_file(sandbox.home().join(".link")).expect("removed");
        symlink("two", sandbox.home().join(".link")).expect("link");
        let (path, link) = (sandbox.home().join(".a"), sandbox.home().join(".link"));
        let both = (path, State::ChangedInBoth);
        assert_eq!(apply(&sandbox).skipped, [both.clone(), (link.clone(), State::ChangedHere)]);
        let report = capture(&sandbox, &Capture::Changed);
        assert_eq!((report.done, report.skipped), (vec![link], vec![both.clone()]));
        assert_eq!(capture(&sandbox, &file("~/.a", false)).skipped, [both]);
        assert_eq!((sandbox.read(".a"), sandbox.read("Sync/store/home/dot_a")), ("here".into(), "there".into()));
        assert_eq!(sandbox.read("Sync/store/home/symlink_dot_link").trim(), "two");

        // Only the permissions changed in the store, and only the text here.
        for (before, after) in [
            ("dot_a", "executable_dot_a"),
            ("dot_a", "private_dot_a"),
            ("private_dot_a", "dot_a"),
            ("private_executable_dot_a", "private_dot_a"),
        ] {
            let sandbox = Sandbox::new();
            sandbox.write(&format!("Sync/store/home/{before}"), "1");
            apply(&sandbox);
            sandbox.write(".a", "here");
            assert_eq!(status(&sandbox).changes[0].1, State::ChangedHere, "{before}");
            let name = |name: &str| sandbox.store.home_dir().join(name);
            std::fs::rename(name(before), name(after)).expect("renamed");
            let report = capture(&sandbox, &Capture::Changed);
            assert_eq!(report.skipped[0].1, State::ChangedInBoth, "{before} to {after}");
            assert!(name(after).exists() && !name(before).exists());
        }
    }

    #[test]
    fn another_umask_is_not_a_change_in_the_store() {
        if !have("chezmoi") {
            return;
        }
        for (first, later, mode) in [("022", "077", 0o644), ("077", "022", 0o600), ("002", "022", 0o664)] {
            let sandbox = Sandbox::new();
            sandbox.write("Sync/store/home/dot_a", "a");
            sandbox.write("Sync/store/home/dot_b", "b");
            let received = Received::for_store(&sandbox.store);
            with_umask(&sandbox, Some(first), |layer| {
                assert_eq!(layer.apply(&received).expect("applied").done.len(), 2);
            });
            let (edited, same) = (sandbox.home().join(".a"), sandbox.home().join(".b"));
            let mode_of = |path: &Path| path.metadata().expect("there").permissions().mode() & 0o777;
            assert_eq!(mode_of(&edited), mode, "{first}");
            sandbox.write(".a", "here");
            with_umask(&sandbox, Some(later), |layer| {
                // The file that was not edited has not changed at all.
                assert_eq!(layer.status().expect("status").changes, [(edited.clone(), State::ChangedHere)]);
                assert_eq!(layer.capture(&Capture::Changed).expect("captured").done, [edited]);
                assert!(layer.status().expect("status").is_empty());
                assert!(layer.apply(&received).expect("applied").done.is_empty());
            });
            assert_eq!(mode_of(&same), mode, "{first} to {later}");
        }

        // A change of permissions in the store still is one.
        let sandbox = Sandbox::new();
        sandbox.write("Sync/store/home/dot_a", "a");
        with_umask(&sandbox, Some("022"), |layer| {
            layer.apply(&Received::for_store(&sandbox.store)).expect("applied");
        });
        sandbox.write(".a", "here");
        let name = |name: &str| sandbox.store.home_dir().join(name);
        std::fs::rename(name("dot_a"), name("private_dot_a")).expect("renamed");
        with_umask(&sandbox, Some("077"), |layer| {
            let report = layer.capture(&Capture::Changed).expect("captured");
            assert_eq!(report.skipped, [(sandbox.home().join(".a"), State::ChangedInBoth)]);
        });
    }

    #[test]
    fn a_stricter_umask_later_is_respected_and_remembered() {
        if !have("chezmoi") {
            return;
        }
        let sandbox = Sandbox::new();
        let received = Received::for_store(&sandbox.store);
        let path = |name: &str| sandbox.home().join(name);
        let mode = |path: &Path| path.metadata().expect("there").permissions().mode() & 0o777;
        let stored = |name: &str| sandbox.store.home_dir().join(name);
        let apply = |umask: &str| {
            let mut done = Vec::new();
            with_umask(&sandbox, Some(umask), |layer| {
                let report = layer.apply(&received).expect("applied");
                assert!(report.succeeded(), "{report:?}");
                done = report.done;
            });
            done
        };
        let capture = |umask: &str, what: &Capture| {
            with_umask(&sandbox, Some(umask), |layer| {
                let report = layer.capture(what).expect("captured");
                assert_eq!((report.done.len(), report.failed.len()), (1, 0), "{report:?}");
            });
        };
        let changes = |umask: &str| {
            let mut changes = Vec::new();
            with_umask(&sandbox, Some(umask), |layer| changes = layer.status().expect("status").changes);
            changes
        };
        sandbox.write("Sync/store/home/dot_old", "old");
        sandbox.write("Sync/store/home/dot_same", "same");
        apply("022");

        // New files and folders, one that changed in the store, and one that
        // did not.
        sandbox.write("Sync/store/home/dot_new", "new");
        sandbox.write("Sync/store/home/dot_folder/executable_x", "x");
        sandbox.write("Sync/store/home/private_dot_private", "private");
        sandbox.write("Sync/store/home/dot_old", "changed");
        assert_eq!(apply("077").len(), 4);
        for (name, expected) in
            [(".new", 0o600), (".folder", 0o700), (".folder/x", 0o700), (".old", 0o600), (".same", 0o644)]
        {
            assert_eq!(mode(&path(name)), expected, "{name}");
        }

        // Nothing changed, whatever the umask is, and an edit is only that.
        for umask in ["022", "077", "002"] {
            assert_eq!(changes(umask), [], "{umask}");
            assert_eq!(apply(umask), Vec::<PathBuf>::new(), "{umask}");
        }
        sandbox.write(".folder/x", "edited");
        assert_eq!(changes("022"), [(path(".folder/x"), State::ChangedHere)]);
        std::fs::rename(stored("dot_folder/executable_x"), stored("dot_folder/x")).expect("renamed");
        assert_eq!(changes("022"), [(path(".folder/x"), State::ChangedInBoth)]);
        std::fs::rename(stored("dot_folder/x"), stored("dot_folder/executable_x")).expect("renamed");
        capture("022", &Capture::Changed);
        assert_eq!(changes("022"), []);

        // A later change does not widen them, and one that makes a private
        // file public is still seen.
        sandbox.write("Sync/store/home/dot_new", "newer");
        std::fs::rename(stored("private_dot_private"), stored("dot_private")).expect("renamed");
        assert_eq!(changes("077"), [".new", ".private"].map(|name| (path(name), State::ChangedInStore)));
        assert_eq!(apply("022").len(), 2);
        assert_eq!((mode(&path(".new")), mode(&path(".private"))), (0o600, 0o644));

        // Unless the user widens them here.
        std::fs::set_permissions(path(".new"), std::fs::Permissions::from_mode(0o644)).expect("changed");
        assert_eq!(changes("022"), [(path(".new"), State::ChangedHere)]);
        capture("022", &Capture::Changed);
        assert_eq!((changes("022"), apply("022").len(), mode(&path(".new"))), (vec![], 0, 0o644));

        // What capture writes in the store is not wider either.
        sandbox.write(".added", "added");
        std::fs::set_permissions(path(".added"), std::fs::Permissions::from_mode(0o644)).expect("changed");
        capture("077", &file("~/.added", false));
        assert_eq!((mode(&stored("dot_added")), mode(&path(".added"))), (0o600, 0o644));
        assert_eq!((changes("077"), changes("022")), (vec![], vec![]));
    }

    #[test]
    fn a_file_shared_with_the_group_stays_so_after_capture() {
        if !have("chezmoi") {
            return;
        }
        // How the file starts: as a new one here with these permissions,
        // captured, or from the store under this umask.
        enum Start {
            Captured(u32),
            Applied(&'static str),
        }
        for (start, all) in [
            // The first capture of a file that is 0640 already.
            (Start::Captured(0o640), false),
            // 0600 first, then shared with the group and captured again.
            (Start::Captured(0o600), true),
            (Start::Captured(0o600), false),
            // 0600 only because of a stricter umask than that of the first run.
            (Start::Applied("077"), true),
        ] {
            let sandbox = Sandbox::new();
            let received = Received::for_store(&sandbox.store);
            let path = sandbox.home().join(".a");
            let set = |mode| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("changed");
            let mode = || path.metadata().expect("there").permissions().mode() & 0o777;
            let take = |umask, what: &Capture| {
                with_umask(&sandbox, Some(umask), |layer| {
                    let report = layer.capture(what).expect("captured");
                    assert_eq!((report.done.as_slice(), report.failed.len()), (std::slice::from_ref(&path), 0));
                });
            };
            let unchanged = |expected| {
                for umask in ["022", "077", "002"] {
                    with_umask(&sandbox, Some(umask), |layer| {
                        assert!(layer.status().expect("status").is_empty(), "{umask}");
                        assert!(layer.apply(&received).expect("applied").done.is_empty(), "{umask}");
                    });
                    assert_eq!(mode(), expected, "{umask}");
                }
            };
            let apply_change = |umask, text: &str| {
                sandbox.write("Sync/store/home/dot_a", text);
                with_umask(&sandbox, Some(umask), |layer| {
                    let changes = layer.status().expect("status").changes;
                    assert_eq!(changes, [(path.clone(), State::ChangedInStore)]);
                    assert_eq!(layer.apply(&received).expect("applied").done, std::slice::from_ref(&path));
                });
                assert_eq!(sandbox.read(".a"), text);
            };
            with_umask(&sandbox, Some("022"), |layer| assert!(layer.status().expect("status").is_empty()));
            match start {
                Start::Captured(before) => {
                    sandbox.write(".a", "a");
                    set(before);
                    take("022", &file("~/.a", false));
                }
                Start::Applied(umask) => {
                    sandbox.write("Sync/store/home/dot_a", "a");
                    with_umask(&sandbox, Some(umask), |layer| {
                        assert_eq!(layer.apply(&received).expect("applied").done, std::slice::from_ref(&path));
                    });
                    assert_eq!(mode(), 0o600);
                }
            }
            if mode() != 0o640 {
                set(0o640);
                take("022", &if all { Capture::Changed } else { file("~/.a", false) });
            }
            assert!(sandbox.store.home_dir().join("dot_a").exists());
            unchanged(0o640);
            apply_change("022", "changed");
            assert_eq!(mode(), 0o640);

            // An edit here is only that, and a change of permissions in the
            // store is still seen.
            sandbox.write(".a", "edited");
            with_umask(&sandbox, Some("022"), |layer| {
                assert_eq!(layer.status().expect("status").changes, [(path.clone(), State::ChangedHere)]);
            });
            take("022", &Capture::Changed);
            let name = |name: &str| sandbox.store.home_dir().join(name);
            std::fs::rename(name("dot_a"), name("private_dot_a")).expect("renamed");
            with_umask(&sandbox, Some("022"), |layer| {
                assert_eq!(layer.status().expect("status").changes, [(path.clone(), State::ChangedInStore)]);
            });
            std::fs::rename(name("private_dot_a"), name("dot_a")).expect("renamed");

            // Shared with everyone by hand, it stays that way.
            set(0o644);
            take("022", &Capture::Changed);
            unchanged(0o644);
            apply_change("022", "again");
            assert_eq!(mode(), 0o644);
        }
    }

    #[test]
    fn a_failed_apply_forgets_the_stricter_umask() {
        if !have("chezmoi") {
            return;
        }
        let sandbox = Sandbox::new();
        sandbox.write("Sync/store/home/dot_a", "a");
        with_umask(&sandbox, Some("022"), |layer| {
            layer.apply(&Received::for_store(&sandbox.store)).expect("applied");
        });
        sandbox.write("Sync/store/home/dot_a", "changed");
        with_umask(&sandbox, Some("077"), |layer| {
            let current = layer.prepare().expect("prepared");
            let (file, state) = layer.compare().expect("compared").changes.remove(0);
            // Edited since the comparison.
            sandbox.write(".a", "here");
            let backup = sandbox.machine.new_backup_dir();
            assert!(layer.apply_file(&file, &state, &backup, current).expect_err("refused").contains("it changed"));
            assert_eq!(layer.umasks().expect("read").expect("saved").files, BTreeMap::new());
        });
        assert_eq!(sandbox.read(".a"), "here");
    }

    #[test]
    fn binary_and_encrypted_files_make_the_round_trip() {
        if !have("chezmoi") {
            return;
        }
        let sandbox = Sandbox::new();
        AgeKey::new(&sandbox.machine, &sandbox.store).create().expect("a key");
        let binary: Vec<u8> = (0..=255).collect();
        sandbox.write(".config/app/data", &binary);
        sandbox.write(".token", "hunter2\n");
        assert!(capture(&sandbox, &file("~/.config/app/data", false)).succeeded());
        assert!(capture(&sandbox, &file("~/.token", true)).succeeded());
        let stored = sandbox.read("Sync/store/home/encrypted_dot_token.age");
        assert!(stored.starts_with("-----BEGIN AGE") && !stored.contains("hunter2"), "{stored}");

        // Changed and captured again, it stays encrypted.
        sandbox.write(".token", "hunter3\n");
        sandbox.write(".config/app/data", [&binary[..], &[0xff]].concat());
        assert_eq!(status(&sandbox).changes.len(), 2);
        assert_eq!(capture(&sandbox, &file("~/.token", false)).done.len(), 1);
        assert_eq!(capture(&sandbox, &Capture::Changed).done.len(), 1);
        assert!(!sandbox.store.home_dir().join("dot_token").exists());

        // The same store on another machine: without the key first.
        let other = Sandbox::new();
        let copied = System
            .run("cp", &["-a", &format!("{}/.", sandbox.store.root.display()), text(&other.store.root).expect("text")]);
        copied.expect("copied");
        let report = apply(&other);
        assert_eq!(report.done, [other.home().join(".config/app/data")]);
        assert!(report.failed[0].1.contains("no age key"), "{report:?}");
        assert_eq!(std::fs::read(&report.done[0]).expect("read"), [&binary[..], &[0xff]].concat());
        AgeKey::new(&other.machine, &other.store).import(&sandbox.machine.age_key()).expect("imported");
        assert!(apply(&other).succeeded());
        assert_eq!(other.read(".token"), "hunter3\n");
        assert!(status(&other).is_empty());

        // One file that cannot be decrypted does not stop the rest.
        other.write("Sync/store/home/encrypted_dot_broken.age", "nonsense");
        other.write("Sync/store/home/dot_fine", "fine");
        let report = apply(&other);
        assert_eq!((report.done, report.failed.len()), (vec![other.home().join(".fine")], 1));

        // A key that is not the store's does not encrypt.
        let fresh = Sandbox::new();
        AgeKey::new(&fresh.machine, &fresh.store).create().expect("a key");
        std::fs::copy(sandbox.store.recipient_file(), fresh.store.recipient_file()).expect("copied");
        fresh.write(".token", "x");
        assert!(capture(&fresh, &file("~/.token", true)).failed[0].1.contains("does not belong"));
        assert!(std::fs::read_dir(fresh.store.home_dir()).expect("folder").next().is_none());
    }

    #[test]
    fn plain_secrets_folders_and_private_files_are_refused() {
        if !have("chezmoi") {
            return;
        }
        let sandbox = Sandbox::new();
        AgeKey::new(&sandbox.machine, &sandbox.store).create().expect("a key");
        sandbox.write(".netrc", "api_key = \"x9Kd72mQpL04vTzR81bW\"\n");
        sandbox.write(".t3/userdata/state.db", "x");
        sandbox.write(".t3/userdata/settings.json", "{}");
        symlink(sandbox.machine.age_key(), sandbox.home().join("key")).expect("link");
        for (path, why) in [
            ("~/.netrc", "Generic API Key"),
            ("~/.t3/userdata", "name the files"),
            ("~/key", "kept out"),
            ("~/.local/share/tileception/private/age.key", "kept out"),
            ("~/.local/share", "a folder"),
        ] {
            let report = capture(&sandbox, &file(path, false));
            assert!(report.done.is_empty() && report.failed[0].1.contains(why), "{path}: {report:?}");
        }
        assert!(capture(&sandbox, &file("~/.t3/userdata/settings.json", false)).succeeded());
        assert_eq!(status(&sandbox), Status::default());
        // Nor does a store that has one get to replace the key.
        let key = sandbox.read(".local/share/tileception/private/age.key");
        sandbox.write("Sync/store/home/dot_local/share/tileception/private/age.key", "other");
        assert!(apply(&sandbox).failed[0].1.contains("kept out"));
        assert_eq!(sandbox.read(".local/share/tileception/private/age.key"), key);
    }

    #[test]
    fn nothing_in_the_store_runs() {
        if !have("chezmoi") {
            return;
        }
        let sandbox = Sandbox::new();
        let ran = sandbox.home().join("RAN");
        let script = format!("#!/bin/sh\ntouch {}\n", ran.display());
        sandbox.write("Sync/store/home/run_once_x.sh", &script);
        sandbox.write("Sync/store/home/.chezmoiscripts/run_y.sh", &script);
        sandbox.write("Sync/store/home/modify_dot_modified", &script);
        let command = format!("{{{{ output \"touch\" \"{}\" }}}}", ran.display());
        sandbox.write("Sync/store/home/dot_command.tmpl", &command);
        let hidden = format!("{{{{ if eq \"}}}}\" (output \"touch\" \"{}\") }}}}{{{{ end }}}}", ran.display());
        sandbox.write("Sync/store/home/dot_hidden.tmpl", hidden);
        sandbox.write("outside", &command);
        let outside = format!("{{{{ includeTemplate \"{}\" . }}}}", sandbox.home().join("outside").display());
        sandbox.write("Sync/store/home/dot_outside.tmpl", outside);
        sandbox.write("Sync/store/home/dot_host.tmpl", "{{ .chezmoi.os }}");
        let external = "[\".external\"]\ntype = \"file\"\nurl = \"http://127.0.0.1:1/\"\n";
        sandbox.write("Sync/store/home/.chezmoiexternal.toml", external);
        let report = apply(&sandbox);
        assert_eq!((report.done.len(), report.failed.len()), (1, 4), "{report:?}");
        assert_eq!(sandbox.read(".host"), "linux");
        assert!(!ran.exists() && !sandbox.home().join(".external").exists());

        // The template's result was edited, which capture cannot take.
        sandbox.write(".host", "edited");
        let report = capture(&sandbox, &Capture::Changed);
        assert!(matches!(report.skipped[0].1, State::NotCapturable(_)), "{report:?}");

        // chezmoi fills this one in whatever it is asked.
        sandbox.write("Sync/store/home/.chezmoiignore", &command);
        with_layer(&sandbox, |layer| {
            assert!(layer.status().expect_err("refused").contains(".chezmoiignore"));
        });
        assert!(!ran.exists());
    }

    #[test]
    fn links_folders_and_deleted_files_are_handled_with_care() {
        if !have("chezmoi") {
            return;
        }
        let sandbox = Sandbox::new();
        // As stow leaves it: a linked file, and a linked folder.
        sandbox.write("dotfiles/bashrc", "stow");
        sandbox.write("dotfiles/app/other", "other");
        symlink("dotfiles/bashrc", sandbox.home().join(".bashrc")).expect("link");
        symlink("dotfiles/app", sandbox.home().join(".app")).expect("link");
        std::fs::create_dir_all(sandbox.home().join(".folder/x")).expect("folder");
        sandbox.write("Sync/store/home/dot_bashrc", "store");
        sandbox.write("Sync/store/home/dot_app/new", "new");
        sandbox.write("Sync/store/home/dot_folder", "a file");
        let report = apply(&sandbox);
        assert_eq!((report.done.len(), report.failed.len()), (2, 1), "{report:?}");
        assert!(report.failed[0].1.contains("a folder is in its place"));
        assert_eq!((sandbox.read(".bashrc"), sandbox.read("dotfiles/bashrc")), ("store".into(), "stow".into()));
        let copy = report.backup.expect("a backup").join(".bashrc");
        assert_eq!(std::fs::read_link(copy).expect("a link"), Path::new("dotfiles/bashrc"));
        assert_eq!((sandbox.read(".app/new"), sandbox.read(".app/other")), ("new".into(), "other".into()));

        // Deleted here, and then the folder it was in too.
        std::fs::remove_file(sandbox.home().join(".bashrc")).expect("removed");
        let report = apply(&sandbox);
        assert!(matches!(report.skipped[0].1, State::NotCapturable(_)), "{report:?}");
        assert!(!sandbox.home().join(".bashrc").exists());

        // An empty file in the store would delete one that was never applied.
        sandbox.write(".empty", "mine");
        sandbox.write("Sync/store/home/dot_empty", "");
        assert!(apply(&sandbox).failed.iter().any(|(_, error)| error.contains("left alone")));
        assert_eq!(sandbox.read(".empty"), "mine");

        // Nor one that was, edited since or not.
        let sandbox = Sandbox::new();
        sandbox.write("Sync/store/home/dot_a", "a");
        sandbox.write("Sync/store/home/dot_b", "b");
        apply(&sandbox);
        sandbox.write(".b", "edited");
        sandbox.write("Sync/store/home/dot_a", "");
        sandbox.write("Sync/store/home/dot_b", "");
        let report = apply(&sandbox);
        assert_eq!((report.done.len(), report.failed.len()), (0, 2), "{report:?}");
        assert!(report.failed.iter().all(|(_, error)| error.contains("left alone")));
        assert_eq!((sandbox.read(".a"), sandbox.read(".b")), ("a".into(), "edited".into()));
    }
}
