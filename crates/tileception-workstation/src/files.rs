//! Config files: which ones the store has, how they differ from this
//! machine's, applying them and capturing changes.
//!
//! Only files that were deliberately added are in the store. No folder is
//! captured as a whole, so an app's `state_dirs` (see [`crate::recipe`])
//! never end up in it.

pub mod chezmoi;

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use crate::machine::private_folder;
use crate::{Context, Machine, Received, Store, sync};

pub use crate::sync::State;
pub type Report = sync::Report<PathBuf>;
pub type Status = sync::Status<PathBuf>;

/// The tool that keeps config files in the store. Files are named by their
/// full path on this machine.
pub trait FileLayer {
    /// Writes what is new or changed in the store. A file that changed on
    /// this machine is skipped, and one that was never applied is copied to
    /// a backup folder first.
    fn apply(&self, received: &Received) -> Result<Report, String>;

    /// The files that differ from the store.
    fn status(&self) -> Result<Status, String>;

    /// Takes changes on this machine into the store. A file that changed in
    /// the store too is refused.
    fn capture(&self, what: &Capture) -> Result<Report, String>;
}

/// What to take into the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capture {
    /// Every file of the store that changed on this machine.
    Changed,
    /// One file, which is added when the store does not have it.
    File {
        /// A full path, or one that starts with `~/`.
        path: String,
        /// Encrypts it in the store. A file that is encrypted there stays so
        /// either way.
        encrypt: bool,
    },
}

/// The folders whose files are never captured or applied: the private folder
/// with the keys, Tileception's state, and the store itself.
struct Protected(Vec<PathBuf>);

impl Protected {
    fn new(machine: &Machine, store: &Store) -> Protected {
        let folders = [machine.private_dir(), machine.state.clone(), store.root.clone()];
        Protected(folders.iter().flat_map(|folder| [folder.clone(), resolve(folder)]).collect())
    }

    /// Fails for a path that is in a protected folder, holds one, or leads to
    /// one through a link.
    fn check(&self, path: &Path) -> Result<(), String> {
        for path in [path, &resolve(path)] {
            if let Some(folder) = self.0.iter().find(|folder| path.starts_with(folder) || folder.starts_with(path)) {
                return Err(format!("{} is kept out of the files in the store", folder.display()));
            }
        }
        Ok(())
    }
}

/// A path with its links followed, also when its last parts do not exist.
fn resolve(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|existing| {
            let real = existing.canonicalize().ok()?;
            let rest = path.strip_prefix(existing).ok()?;
            Some(if rest.as_os_str().is_empty() { real } else { real.join(rest) })
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// The full path of a file to capture: one existing file in the home folder.
fn named_file(context: &Context, path: &str) -> Result<PathBuf, String> {
    let real = context.real(path);
    if !real.is_absolute() || real.components().any(|part| part == Component::ParentDir) {
        return Err("give its full path, or one that starts with ~/".into());
    }
    if !real.starts_with(&context.home) {
        return Err(format!("only files in {} are kept in the store", context.home.display()));
    }
    let found = real.symlink_metadata().map_err(|error| error.to_string())?;
    if found.is_dir() {
        return Err("a folder is not added as a whole; name the files in it".into());
    }
    if !found.is_file() && !found.is_symlink() {
        return Err("not a regular file or a link".into());
    }
    Ok(real)
}

/// Copies a file or a link into `dir`, at its path below the home folder.
fn back_up(path: &Path, home: &Path, dir: &Path) -> Result<(), String> {
    let copy = dir.join(path.strip_prefix(home).unwrap_or(path.strip_prefix("/").unwrap_or(path)));
    let failed = |error: std::io::Error| format!("could not save a copy as {}: {error}", copy.display());
    private_folder(dir)?;
    if let Some(parent) = copy.parent() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(parent).map_err(failed)?;
    }
    let found = path.symlink_metadata().map_err(failed)?;
    if found.is_symlink() {
        let target = std::fs::read_link(path).map_err(failed)?;
        return std::os::unix::fs::symlink(target, &copy).map_err(failed);
    }
    if !found.is_file() {
        return Err("something that is not a file is in its place; move it away first".into());
    }
    let mut from = std::fs::File::open(path).map_err(failed)?;
    let mut into = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&copy).map_err(failed)?;
    std::io::copy(&mut from, &mut into).and_then(|_| into.sync_all()).map_err(failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Captured, Sandbox};

    #[test]
    fn private_folders_are_refused_through_parents_and_links() {
        let sandbox = Sandbox::new();
        let protected = Protected::new(&sandbox.machine, &sandbox.store);
        let key = sandbox.write(".local/share/tileception/private/age.key", "");
        let home = sandbox.home();
        std::os::unix::fs::symlink(&key, home.join("key-link")).expect("link");
        std::os::unix::fs::symlink(sandbox.machine.private_dir(), home.join("dir-link")).expect("link");
        std::os::unix::fs::symlink(&home, sandbox.dir.path().join("other-home")).expect("link");
        for refused in [
            ".local/share/tileception/private/age.key",
            ".local/share/tileception/private/new",
            ".local/share",
            ".local/state/tileception/workstation/chezmoi.toml",
            "Sync/store/home/dot_bashrc",
            "Sync",
            "key-link",
            "dir-link/age.key",
            "../other-home/Sync/store/x",
        ] {
            assert!(protected.check(&home.join(refused)).is_err(), "{refused}");
        }
        for allowed in [".bashrc", ".local/share/other/x", ".local/share/tileception/themes.toml", "Sync/notes"] {
            assert_eq!(protected.check(&home.join(allowed)), Ok(()), "{allowed}");
        }
    }

    #[test]
    fn only_single_files_in_the_home_folder_can_be_named() {
        let sandbox = Sandbox::new();
        let runner = Captured::default();
        let context = sandbox.context(&runner);
        let settings = sandbox.write(".t3/userdata/settings.json", "{}");
        // An app's state folder is refused as a whole, but not a file in it.
        assert!(named_file(&context, "~/.t3/userdata").expect_err("a folder").contains("name the files"));
        assert_eq!(named_file(&context, "~/.t3/userdata/settings.json"), Ok(settings));
        assert!(named_file(&context, "~/../x").is_err());
        assert!(named_file(&context, ".bashrc").is_err());
        assert!(named_file(&context, "/etc/hostname").expect_err("outside").contains("only files in"));
        assert!(named_file(&context, "~/missing").is_err());
    }
}
