//! Where workstation sync keeps what belongs to this machine: nothing here is
//! ever in the store.

use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Tileception's own folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    /// `$XDG_DATA_HOME/tileception`.
    pub data: PathBuf,
    /// `$XDG_STATE_HOME/tileception`.
    pub state: PathBuf,
}

impl Machine {
    /// This machine's, for the user whose home folder this is.
    pub fn system(home: &Path) -> Machine {
        let base = |variable: &str, fallback: &str| {
            std::env::var_os(variable)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
                .join("tileception")
        };
        Machine { data: base("XDG_DATA_HOME", ".local/share"), state: base("XDG_STATE_HOME", ".local/state") }
    }

    /// Secrets that stay on this machine.
    pub fn private_dir(&self) -> PathBuf {
        self.data.join("private")
    }

    pub fn age_key(&self) -> PathBuf {
        self.private_dir().join("age.key")
    }

    /// Where a store that comes from a git remote is cloned.
    pub fn clone_dir(&self) -> PathBuf {
        self.data.join("store")
    }

    /// What was last applied, and copies of what was replaced.
    pub fn sync_dir(&self) -> PathBuf {
        self.state.join("workstation")
    }

    /// A new folder for copies of what one run replaces, named after the
    /// time in seconds. It is made when the first copy goes in.
    pub(crate) fn new_backup_dir(&self) -> PathBuf {
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map(|time| time.as_secs()).unwrap_or_default();
        let backups = self.sync_dir().join("backups");
        (0..)
            .map(|number| if number == 0 { format!("{seconds}") } else { format!("{seconds}-{number}") })
            .map(|name| backups.join(name))
            .find(|dir| !dir.exists())
            .unwrap_or(backups)
    }
}

/// Makes a folder and the missing ones above it, for the user alone.
pub(crate) fn private_folder(dir: &Path) -> Result<(), String> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .and_then(|()| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)))
        .map_err(|error| format!("{}: {error}", dir.display()))
}
