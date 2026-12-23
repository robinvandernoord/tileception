//! Num Lock when Tileception starts: as it was left (the default), on or off
//! (`[keyboard] num_lock`). The session keeps it in the state folder and the
//! login screen in its own memory, since they run as different users.
//!
//! Only toggles on this machine's own keyboard are saved, in `handle_key`:
//! the keymap here also changes for another machine's keyboard and for a
//! layout picked on the login screen, which are not the user's choice.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Tileception;

/// `[keyboard] num_lock`: Num Lock at startup.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NumLock {
    /// As it was left; off the first time.
    #[default]
    Remember,
    On,
    Off,
}

impl NumLock {
    /// Whether Num Lock starts on, given what was saved, if anything.
    pub fn starts_on(self, saved: Option<bool>) -> bool {
        match self {
            NumLock::Remember => saved.unwrap_or(false),
            NumLock::On => true,
            NumLock::Off => false,
        }
    }
}

/// The state file as written.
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

/// How the last session left Num Lock, if it was ever toggled.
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

/// Written to a temporary file first, so a crash never leaves half of it.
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
    /// Sets Num Lock as the setting says. `saved` reads how it was left; a
    /// nested instance does not ask, as that is the real desktop's. Called
    /// before the input devices are added, whose lights then match.
    pub(crate) fn start_num_lock(&mut self, saved: impl FnOnce() -> Option<bool>) {
        let saved = if self.nested { None } else { saved() };
        if self.config.file.keyboard.num_lock.starts_on(saved) {
            self.set_num_lock(true);
        }
    }

    /// Num Lock was toggled on this machine's own keyboard: kept for the next
    /// start, by the login screen for itself and by a session (its lock
    /// screen included) for the session.
    pub(crate) fn num_lock_toggled(&mut self, num_lock: bool) {
        if self.nested || self.config.file.keyboard.num_lock != NumLock::Remember {
            return;
        }
        if self.greeter_remembers_num_lock(num_lock) {
            return;
        }
        let Some(path) = state_file() else { return };
        if let Err(error) = write(&path, num_lock) {
            tracing::warn!("could not remember Num Lock: {error}");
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
