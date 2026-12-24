//! At startup, `[keyboard] num_lock` restores the last state by default or
//! forces Num Lock on or off. The session saves its state in the state folder.
//! The login screen runs as a different user and saves its own state.
//!
//! `handle_key` saves only toggles from the local keyboard. Switching to a
//! remote keyboard or choosing a layout on the login screen also changes the
//! keymap without changing the saved Num Lock state.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Tileception;

/// Startup Num Lock policy for `[keyboard] num_lock`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NumLock {
    /// Restores the saved state or starts off if no state was saved.
    #[default]
    Remember,
    On,
    Off,
}

impl NumLock {
    /// Returns true if Num Lock should start on, given the saved state if available.
    pub fn starts_on(self, saved: Option<bool>) -> bool {
        match self {
            NumLock::Remember => saved.unwrap_or(false),
            NumLock::On => true,
            NumLock::Off => false,
        }
    }
}

/// Num Lock state stored on disk.
#[derive(Debug, Serialize, Deserialize)]
struct Saved {
    num_lock: bool,
}

fn state_file() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_STATE_HOME")
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))?;
    Some(root.join("tileception/num-lock.toml"))
}

/// Returns the last Num Lock state saved by a toggle in the session.
pub fn load() -> Option<bool> {
    read(&state_file()?)
}

fn read(path: &Path) -> Option<bool> {
    let text = std::fs::read_to_string(path).ok()?;
    match toml::from_str::<Saved>(&text) {
        Ok(saved) => Some(saved.num_lock),
        Err(error) => {
            tracing::warn!("could not read {}: {error}", path.display());
            None
        }
    }
}

/// Writes to a temporary file before replacing the state file to avoid partial writes.
fn write(path: &Path, num_lock: bool) -> Result<(), String> {
    let text = toml::to_string(&Saved { num_lock }).map_err(|error| error.to_string())?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    }
    let partial = path.with_extension("toml.part");
    std::fs::write(&partial, text).map_err(|error| error.to_string())?;
    std::fs::rename(&partial, path).map_err(|error| error.to_string())
}

impl Tileception {
    /// Applies the startup Num Lock setting before adding input devices so their
    /// LEDs match. Nested instances skip `saved` because that state belongs to the
    /// main desktop.
    pub(crate) fn start_num_lock(&mut self, saved: impl FnOnce() -> Option<bool>) {
        let saved = if self.nested { None } else { saved() };
        if self.config.file.keyboard.num_lock.starts_on(saved) {
            self.set_num_lock(true);
        }
    }

    /// Saves a local Num Lock toggle for the next startup in Remember mode. The
    /// login screen saves its own state. The session and its lock screen share
    /// the session's state.
    pub(crate) fn num_lock_toggled(&mut self, num_lock: bool) {
        if self.nested || self.config.file.keyboard.num_lock != NumLock::Remember {
            return;
        }
        if self.greeter_remembers_num_lock(num_lock) {
            return;
        }
        let Some(path) = state_file() else { return };
        if let Err(error) = write(&path, num_lock) {
            tracing::warn!("could not save Num Lock state: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_as_the_setting_says() {
        for (setting, never_saved, saved_off, saved_on) in [
            (NumLock::Remember, false, false, true),
            (NumLock::On, true, true, true),
            (NumLock::Off, false, false, false),
        ] {
            assert_eq!(setting.starts_on(None), never_saved, "{setting:?}");
            assert_eq!(setting.starts_on(Some(false)), saved_off, "{setting:?}");
            assert_eq!(setting.starts_on(Some(true)), saved_on, "{setting:?}");
        }
    }

    #[test]
    fn the_state_round_trips() {
        let folder = std::env::temp_dir().join(format!("tileception-num-lock-{}", std::process::id()));
        let path = folder.join("tileception/num-lock.toml");
        assert_eq!(read(&path), None);
        for num_lock in [true, false] {
            write(&path, num_lock).expect("saves");
            assert_eq!(read(&path), Some(num_lock));
        }
        std::fs::write(&path, "num_lock = \"maybe\"").expect("writes");
        assert_eq!(read(&path), None);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
