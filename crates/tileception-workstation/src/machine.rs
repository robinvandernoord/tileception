//! Machine-local workstation sync files kept outside the store.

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
    /// Resolves this user's local directories from their home directory.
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

    /// Local path for cloning a Git-backed store.
    pub fn clone_dir(&self) -> PathBuf {
        self.data.join("store")
    }

    /// Directory for last-applied state and backups of replaced files.
    pub fn sync_dir(&self) -> PathBuf {
        self.state.join("workstation")
    }

    /// Returns a backup path for this run, named by timestamp in seconds. The first backup creates
    /// the directory.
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

/// Creates a user-only directory and any missing parents.
pub(crate) fn private_folder(dir: &Path) -> Result<(), String> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .and_then(|()| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)))
        .map_err(|error| format!("{}: {error}", dir.display()))
}
